use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Command;

use crate::error::{Result, TauriError};
use crate::state::{AppState, TrackerProcess};

const CREATOR_BIN: &str = "vtorrent-create-torrent";
const TRACKER_BIN: &str = "vtorrent-tracker";
const ADOPT_BIN: &str = "vtorrent-adopt-torrent";
const TRACKER_PID_FILE: &str = "tracker.pid";
const APP_PID_FILE: &str = "app.pid";
const ADOPT_SUCCESS_MARKER: &str = "Verified and adopted complete torrent ";
const TOOL_OUTPUT_LIMIT: usize = 64 * 1024;
const CREATE_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const ADOPT_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const TRACKER_START_TIMEOUT: Duration = Duration::from_secs(10);
const TRACKER_RESTART_LIMIT: u32 = 3;
const TRACKER_RESTART_WINDOW: Duration = Duration::from_secs(600);
const MIN_PIECE_LENGTH: u64 = 16 * 1024;
const MAX_PIECE_LENGTH: u64 = 16 * 1024 * 1024;
const DEFAULT_PIECE_LENGTH: u64 = 256 * 1024;
const MAX_ANNOUNCE_URLS: usize = 32;
const MAX_ANNOUNCE_URL_LEN: usize = 2048;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTorrentResult {
    pub info_hash: String,
    pub name: String,
    pub piece_count: u32,
    pub piece_length: u64,
    pub total_size: u64,
    pub file_count: u64,
    pub output_path: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdoptTorrentResult {
    pub info_hash: String,
    pub output: String,
    /// Base64 of the source `.torrent`, so the desktop can add the adopted
    /// torrent and start seeding in the same action.
    pub torrent_base64: String,
    pub download_dir: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrateTorrentResult {
    pub info_hash: String,
    pub copied_pieces: u32,
    pub missing_pieces: u32,
    pub output: String,
    pub torrent_base64: String,
    pub download_dir: String,
}

fn is_info_hash(value: &str) -> bool {
    value.len() == 40 && value.chars().all(|c| c.is_ascii_hexdigit())
}

#[derive(Debug, Deserialize)]
struct CreatorJson {
    info_hash: String,
    name: String,
    piece_count: u32,
    piece_length: u64,
    total_size: u64,
    file_count: u64,
    output: String,
}

impl CreatorJson {
    fn into_result(self) -> Result<CreateTorrentResult> {
        if !is_info_hash(&self.info_hash) {
            return Err(TauriError::Torrent(
                "vtorrent-create-torrent returned an invalid info hash".into(),
            ));
        }
        Ok(CreateTorrentResult {
            info_hash: self.info_hash,
            name: self.name,
            piece_count: self.piece_count,
            piece_length: self.piece_length,
            total_size: self.total_size,
            file_count: self.file_count,
            output_path: self.output,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackerStatus {
    pub running: bool,
    pub bind_address: String,
    pub bound_address: Option<String>,
    pub announce_url: Option<String>,
    pub scrape_url: Option<String>,
}

impl TrackerStatus {
    fn stopped(bind_address: &str) -> Self {
        Self {
            running: false,
            bind_address: bind_address.to_string(),
            bound_address: None,
            announce_url: None,
            scrape_url: None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct CreationRequest {
    source: PathBuf,
    announce: String,
    announce_list: Vec<String>,
    output: PathBuf,
    piece_length: u64,
    private: bool,
}

pub(crate) fn validate_creation_request(
    source: &str,
    announce: &str,
    announce_list: &[String],
    output: &str,
    piece_length: Option<u64>,
    private: bool,
) -> Result<CreationRequest> {
    let source = source.trim();
    if source.is_empty() {
        return Err(TauriError::InvalidInput("Source path is required".into()));
    }
    let source = PathBuf::from(source);
    if !source.is_absolute() {
        return Err(TauriError::InvalidInput(
            "Source path must be an absolute path".into(),
        ));
    }
    let source_meta = std::fs::symlink_metadata(&source)
        .map_err(|error| TauriError::InvalidInput(format!("Cannot read source path: {error}")))?;
    if source_meta.file_type().is_symlink() {
        return Err(TauriError::InvalidInput(
            "Source path must not be a symlink".into(),
        ));
    }
    if !source_meta.is_dir() && !source_meta.is_file() {
        return Err(TauriError::InvalidInput(
            "Source path must be a regular file or directory".into(),
        ));
    }
    let source = source.canonicalize().map_err(|error| {
        TauriError::InvalidInput(format!("Cannot resolve source path: {error}"))
    })?;

    let announce = announce.trim();
    if announce.is_empty() {
        return Err(TauriError::InvalidInput("Announce URL is required".into()));
    }
    validate_announce_url(announce)?;
    let mut total_urls = 1usize;
    let mut tiers = Vec::with_capacity(announce_list.len());
    for value in announce_list {
        let tier = value.trim();
        if tier.is_empty() {
            return Err(TauriError::InvalidInput(
                "Empty announce-list tier; remove the blank line".into(),
            ));
        }
        for url in tier.split(',').map(str::trim) {
            if url.is_empty() {
                return Err(TauriError::InvalidInput(
                    "Announce-list tier contains an empty URL".into(),
                ));
            }
            validate_announce_url(url)?;
            total_urls += 1;
        }
        tiers.push(tier.to_string());
    }
    if total_urls > MAX_ANNOUNCE_URLS {
        return Err(TauriError::InvalidInput(format!(
            "At most {MAX_ANNOUNCE_URLS} announce URLs are accepted"
        )));
    }

    let output = output.trim();
    if output.is_empty() {
        return Err(TauriError::InvalidInput("Output path is required".into()));
    }
    let output = PathBuf::from(output);
    if !output.is_absolute() {
        return Err(TauriError::InvalidInput(
            "Output path must be an absolute path".into(),
        ));
    }
    if output.extension().and_then(|ext| ext.to_str()) != Some("torrent") {
        return Err(TauriError::InvalidInput(
            "Output path must end in .torrent".into(),
        ));
    }
    if output == source {
        return Err(TauriError::InvalidInput(
            "Output path must differ from the source path".into(),
        ));
    }
    if output.is_dir() {
        return Err(TauriError::InvalidInput(
            "Output path points to a directory; supply a .torrent file path".into(),
        ));
    }
    let parent = output.parent().ok_or_else(|| {
        TauriError::InvalidInput("Output path must have a parent directory".into())
    })?;
    if !parent.is_dir() {
        return Err(TauriError::InvalidInput(format!(
            "Output directory does not exist: {}",
            parent.display()
        )));
    }

    let piece_length = piece_length.unwrap_or(DEFAULT_PIECE_LENGTH);
    if !(MIN_PIECE_LENGTH..=MAX_PIECE_LENGTH).contains(&piece_length) {
        return Err(TauriError::InvalidInput(format!(
            "Piece length must be between {MIN_PIECE_LENGTH} and {MAX_PIECE_LENGTH} bytes"
        )));
    }

    Ok(CreationRequest {
        source,
        announce: announce.to_string(),
        announce_list: tiers,
        output,
        piece_length,
        private,
    })
}

fn validate_announce_url(url: &str) -> Result<()> {
    if url.len() > MAX_ANNOUNCE_URL_LEN {
        return Err(TauriError::InvalidInput(format!(
            "Announce URL is longer than {MAX_ANNOUNCE_URL_LEN} characters"
        )));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(TauriError::InvalidInput(
            "Announce URL contains whitespace or control characters".into(),
        ));
    }
    let lower = url.to_ascii_lowercase();
    let scheme_len = if lower.starts_with("https://") {
        8
    } else if lower.starts_with("http://") {
        7
    } else if lower.starts_with("udp://") {
        6
    } else {
        return Err(TauriError::InvalidInput(
            "Announce URL must start with http://, https://, or udp://".into(),
        ));
    };
    let host = url[scheme_len..]
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if host.is_empty() {
        return Err(TauriError::InvalidInput("Announce URL has no host".into()));
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct AdoptRequest {
    torrent_path: PathBuf,
    download_dir: PathBuf,
}

#[derive(Debug)]
pub(crate) struct MigrateRequest {
    torrent_path: PathBuf,
    source_dir: PathBuf,
    download_dir: PathBuf,
}

pub(crate) fn validate_adopt_request(
    torrent_path: &str,
    download_dir: &str,
) -> Result<AdoptRequest> {
    let torrent_path = torrent_path.trim();
    if torrent_path.is_empty() {
        return Err(TauriError::InvalidInput("Torrent path is required".into()));
    }
    let torrent = PathBuf::from(torrent_path);
    if !torrent.is_absolute() {
        return Err(TauriError::InvalidInput(
            "Torrent path must be an absolute path".into(),
        ));
    }
    let meta = std::fs::symlink_metadata(&torrent)
        .map_err(|error| TauriError::InvalidInput(format!("Cannot read torrent path: {error}")))?;
    if meta.file_type().is_symlink() {
        return Err(TauriError::InvalidInput(
            "Torrent path must not be a symlink".into(),
        ));
    }
    if !meta.is_file() {
        return Err(TauriError::InvalidInput(
            "Torrent path must be a regular file".into(),
        ));
    }
    if torrent.extension().and_then(|ext| ext.to_str()) != Some("torrent") {
        return Err(TauriError::InvalidInput(
            "Torrent path must end in .torrent".into(),
        ));
    }
    let torrent = torrent.canonicalize().map_err(|error| {
        TauriError::InvalidInput(format!("Cannot resolve torrent path: {error}"))
    })?;

    let download_dir = download_dir.trim();
    if download_dir.is_empty() {
        return Err(TauriError::InvalidInput(
            "Download directory is required".into(),
        ));
    }
    let download = PathBuf::from(download_dir);
    if !download.is_absolute() {
        return Err(TauriError::InvalidInput(
            "Download directory must be an absolute path".into(),
        ));
    }
    match std::fs::symlink_metadata(&download) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(TauriError::InvalidInput(
                "Download directory must not be a symlink".into(),
            ))
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(TauriError::InvalidInput(
                "Download directory path is not a directory".into(),
            ))
        }
        _ => {}
    }
    std::fs::create_dir_all(&download).map_err(|error| {
        TauriError::InvalidInput(format!("Cannot create download directory: {error}"))
    })?;
    let download = download.canonicalize().map_err(|error| {
        TauriError::InvalidInput(format!("Cannot resolve download directory: {error}"))
    })?;
    if download == torrent {
        return Err(TauriError::InvalidInput(
            "Download directory must differ from the torrent file".into(),
        ));
    }

    Ok(AdoptRequest {
        torrent_path: torrent,
        download_dir: download,
    })
}

pub(crate) fn validate_migrate_request(
    torrent_path: &str,
    source_dir: &str,
    download_dir: &str,
) -> Result<MigrateRequest> {
    let adopt = validate_adopt_request(torrent_path, download_dir)?;
    let source = source_dir.trim();
    if source.is_empty() {
        return Err(TauriError::InvalidInput(
            "Legacy source directory is required".into(),
        ));
    }
    let source = PathBuf::from(source);
    if !source.is_absolute() {
        return Err(TauriError::InvalidInput(
            "Legacy source directory must be an absolute path".into(),
        ));
    }
    let meta = std::fs::symlink_metadata(&source).map_err(|error| {
        TauriError::InvalidInput(format!("Cannot read the legacy source directory: {error}"))
    })?;
    if meta.file_type().is_symlink() {
        return Err(TauriError::InvalidInput(
            "Legacy source directory must not be a symlink".into(),
        ));
    }
    if !meta.is_dir() {
        return Err(TauriError::InvalidInput(
            "Legacy source path must be a directory".into(),
        ));
    }
    let source = source.canonicalize().map_err(|error| {
        TauriError::InvalidInput(format!(
            "Cannot resolve the legacy source directory: {error}"
        ))
    })?;
    if source == adopt.download_dir {
        return Err(TauriError::InvalidInput(
            "Legacy source and download directories must differ".into(),
        ));
    }
    if source.starts_with(&adopt.download_dir) {
        return Err(TauriError::InvalidInput(
            "Legacy source must not be inside the download directory".into(),
        ));
    }
    if adopt.download_dir.starts_with(&source) {
        return Err(TauriError::InvalidInput(
            "Download directory must not be inside the legacy source".into(),
        ));
    }
    Ok(MigrateRequest {
        torrent_path: adopt.torrent_path,
        source_dir: source,
        download_dir: adopt.download_dir,
    })
}

fn read_torrent_base64(path: &Path) -> Result<String> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine};
    let data = std::fs::read(path)
        .map_err(|error| TauriError::Torrent(format!("Cannot read the torrent file: {error}")))?;
    if data.len() > 4 * 1024 * 1024 {
        return Err(TauriError::Torrent("torrent exceeds 4 MiB".into()));
    }
    Ok(B64.encode(data))
}

pub(crate) fn parse_migrate_output(stdout: &str) -> Result<(u32, u32)> {
    let line = stdout
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("Copied "))
        .ok_or_else(|| {
            TauriError::Torrent(format!("{ADOPT_BIN} did not report the migration result"))
        })?;
    let mut words = line.split_whitespace();
    let copied = words
        .nth(1)
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(|| TauriError::Torrent("unreadable copied-piece count".into()))?;
    let missing = line
        .find("verified pieces; ")
        .and_then(|index| {
            line[index + "verified pieces; ".len()..]
                .split_whitespace()
                .next()
        })
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(|| TauriError::Torrent("unreadable missing-piece count".into()))?;
    Ok((copied, missing))
}

pub(crate) fn validate_tracker_bind(bind_address: &str) -> Result<SocketAddr> {
    let bind_address = bind_address.trim();
    if bind_address.is_empty() {
        return Ok("127.0.0.1:0".parse().expect("loopback default"));
    }
    let addr: SocketAddr = bind_address.parse().map_err(|_| {
        TauriError::InvalidInput(format!(
            "Tracker bind address must be host:port with a numeric IP, got {bind_address:?}"
        ))
    })?;
    if !addr.ip().is_loopback() {
        return Err(TauriError::InvalidInput(
            "The local tracker currently binds loopback addresses only".into(),
        ));
    }
    Ok(addr)
}

pub(crate) fn resolve_tool_binary(name: &str, resource_dir: Option<&Path>) -> Result<PathBuf> {
    let file_name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = Vec::new();
    if let Ok(dir) = std::env::var("VTORRENT_TORRENT_TOOLS_DIR") {
        if !dir.trim().is_empty() {
            candidates.push(PathBuf::from(dir).join(&file_name));
        }
    }
    if let Some(dir) = resource_dir {
        candidates.push(dir.join("binaries").join(&file_name));
        candidates.push(dir.join(&file_name));
    }
    if let Ok(executable) = std::env::current_exe() {
        if let Some(parent) = executable.parent() {
            candidates.push(parent.join("binaries").join(&file_name));
            candidates.push(parent.join(&file_name));
        }
    }
    #[cfg(debug_assertions)]
    {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tools/torrent-tools/target");
        candidates.push(target.join("release").join(&file_name));
        candidates.push(target.join("debug").join(&file_name));
    }
    if let Some(path) = candidates.iter().find(|path| is_executable_file(path)) {
        return Ok(path.clone());
    }
    Err(TauriError::InvalidInput(format!(
        "{name} is not installed next to the app. Run \
         scripts/build-desktop-torrent-tools.sh before packaging, or set \
         VTORRENT_TORRENT_TOOLS_DIR to the directory that contains it."
    )))
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

async fn read_bounded<R>(mut reader: R, limit: usize) -> String
where
    R: AsyncRead + Unpin,
{
    let mut stored = Vec::with_capacity(limit.min(8192));
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(read) => {
                let room = limit.saturating_sub(stored.len());
                if room > 0 {
                    stored.extend_from_slice(&chunk[..read.min(room)]);
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&stored).into_owned()
}

fn tool_error_detail(output: &str) -> String {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return "no error output".into();
    }
    trimmed.chars().take(2000).collect()
}

fn spawn_error(name: &str, error: std::io::Error) -> TauriError {
    TauriError::Torrent(format!("Could not start {name}: {error}"))
}

async fn spawn_tool(mut command: Command, name: &str) -> Result<tokio::process::Child> {
    for attempt in 0..3 {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 2 => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => return Err(spawn_error(name, error)),
        }
    }
    Err(TauriError::Torrent(format!(
        "Could not start {name}: the executable stayed busy"
    )))
}

struct ToolOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

async fn run_tool(command: Command, name: &str, timeout: Duration) -> Result<ToolOutput> {
    let mut child = spawn_tool(command, name).await?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| TauriError::Torrent(format!("{name} produced no stdout")))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| TauriError::Torrent(format!("{name} produced no stderr")))?;
    let stdout_task = tokio::spawn(read_bounded(stdout, TOOL_OUTPUT_LIMIT));
    let stderr_task = tokio::spawn(read_bounded(stderr, TOOL_OUTPUT_LIMIT));

    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(TauriError::Torrent(format!(
                "{name} failed to run: {error}"
            )));
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(TauriError::Torrent(format!(
                "{name} timed out after {}s",
                timeout.as_secs()
            )));
        }
    };

    Ok(ToolOutput {
        success: status.success(),
        stdout: stdout_task.await.unwrap_or_default(),
        stderr: stderr_task.await.unwrap_or_default(),
    })
}

async fn run_creator(binary: &Path, request: &CreationRequest) -> Result<CreateTorrentResult> {
    let mut command = Command::new(binary);
    command
        .arg(&request.source)
        .arg("--announce")
        .arg(&request.announce)
        .arg("--piece-length")
        .arg(request.piece_length.to_string())
        .arg("--output")
        .arg(&request.output)
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if request.private {
        command.arg("--private");
    }
    for tier in &request.announce_list {
        command.arg("--announce-list").arg(tier);
    }

    let output = run_tool(command, CREATOR_BIN, CREATE_TIMEOUT).await?;
    if !output.success {
        return Err(TauriError::Torrent(format!(
            "{CREATOR_BIN} failed: {}",
            tool_error_detail(&output.stderr)
        )));
    }
    let parsed: CreatorJson = serde_json::from_str(output.stdout.trim()).map_err(|error| {
        TauriError::Torrent(format!("{CREATOR_BIN} returned unreadable output: {error}"))
    })?;
    parsed.into_result()
}

pub(crate) fn parse_adopt_hash(stdout: &str) -> Result<String> {
    stdout
        .lines()
        .filter_map(|line| line.trim().strip_prefix(ADOPT_SUCCESS_MARKER))
        .map(str::trim)
        .find(|hash| is_info_hash(hash))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| {
            TauriError::Torrent(format!("{ADOPT_BIN} did not report the adopted info hash"))
        })
}

async fn run_adopt(binary: &Path, request: &AdoptRequest) -> Result<AdoptTorrentResult> {
    let mut command = Command::new(binary);
    command
        .arg(&request.torrent_path)
        .arg(&request.download_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = run_tool(command, ADOPT_BIN, ADOPT_TIMEOUT).await?;
    if !output.success {
        return Err(TauriError::Torrent(format!(
            "{ADOPT_BIN} failed: {}",
            tool_error_detail(&output.stderr)
        )));
    }
    let info_hash = parse_adopt_hash(&output.stdout)?;
    Ok(AdoptTorrentResult {
        info_hash,
        output: output.stdout.trim().to_string(),
        torrent_base64: String::new(),
        download_dir: String::new(),
    })
}

async fn run_migrate(binary: &Path, request: &MigrateRequest) -> Result<MigrateTorrentResult> {
    let mut command = Command::new(binary);
    command
        .arg("--partial")
        .arg(&request.torrent_path)
        .arg(&request.source_dir)
        .arg(&request.download_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = run_tool(command, ADOPT_BIN, ADOPT_TIMEOUT).await?;
    if !output.success {
        return Err(TauriError::Torrent(format!(
            "{ADOPT_BIN} failed: {}",
            tool_error_detail(&output.stderr)
        )));
    }
    let (copied_pieces, missing_pieces) = parse_migrate_output(&output.stdout)?;
    let bytes = std::fs::read(&request.torrent_path)
        .map_err(|error| TauriError::Torrent(format!("Cannot read the torrent file: {error}")))?;
    let metainfo = vtorrent_torrent::metainfo::Metainfo::from_bytes(&bytes)
        .map_err(|error| TauriError::Torrent(error.to_string()))?;
    Ok(MigrateTorrentResult {
        info_hash: hex::encode(metainfo.info_hash),
        copied_pieces,
        missing_pieces,
        output: output.stdout.trim().to_string(),
        torrent_base64: read_torrent_base64(&request.torrent_path)?,
        download_dir: request.download_dir.to_string_lossy().into_owned(),
    })
}

#[tauri::command]
pub async fn create_torrent(
    app: tauri::AppHandle,
    source: String,
    announce: String,
    announce_list: Option<Vec<String>>,
    output: String,
    piece_length: Option<u64>,
    private: Option<bool>,
) -> Result<CreateTorrentResult> {
    use tauri::Manager;

    let request = validate_creation_request(
        &source,
        &announce,
        announce_list.as_deref().unwrap_or(&[]),
        &output,
        piece_length,
        private.unwrap_or(false),
    )?;
    let resource_dir = app.path().resource_dir().ok();
    let binary = resolve_tool_binary(CREATOR_BIN, resource_dir.as_deref())?;
    tracing::info!(
        source = %request.source.display(),
        output = %request.output.display(),
        "Creating torrent from the desktop"
    );
    run_creator(&binary, &request).await
}

async fn resolve_download_dir(state: &AppState, download_dir: Option<String>) -> Result<String> {
    match download_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(dir) => Ok(dir.to_string()),
        None => {
            let guard = state.node.lock().await;
            let handle = guard
                .as_ref()
                .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
            let dir = handle
                .rpc_state
                .download_dir
                .read()
                .await
                .to_string_lossy()
                .into_owned();
            if dir.trim().is_empty() {
                return Err(TauriError::InvalidInput(
                    "Download directory is not configured; start the node or set one first".into(),
                ));
            }
            Ok(dir)
        }
    }
}

#[tauri::command]
pub async fn adopt_torrent(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    torrent_path: String,
    download_dir: Option<String>,
) -> Result<AdoptTorrentResult> {
    use tauri::Manager;

    let download_dir = resolve_download_dir(state.inner(), download_dir).await?;
    let request = validate_adopt_request(&torrent_path, &download_dir)?;
    let resource_dir = app.path().resource_dir().ok();
    let binary = resolve_tool_binary(ADOPT_BIN, resource_dir.as_deref())?;
    tracing::info!(
        torrent = %request.torrent_path.display(),
        download_dir = %request.download_dir.display(),
        "Adopting existing torrent data from the desktop"
    );
    let mut result = run_adopt(&binary, &request).await?;
    result.torrent_base64 = read_torrent_base64(&request.torrent_path)?;
    result.download_dir = request.download_dir.to_string_lossy().into_owned();
    Ok(result)
}

#[tauri::command]
pub async fn migrate_partial_torrent(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    torrent_path: String,
    source_dir: String,
    download_dir: Option<String>,
) -> Result<MigrateTorrentResult> {
    use tauri::Manager;

    if !cfg!(target_os = "linux") {
        return Err(TauriError::InvalidInput(
            "Guided partial migration is only available on Linux; use the command-line tool on this platform".into(),
        ));
    }
    let download_dir = resolve_download_dir(state.inner(), download_dir).await?;
    let request = validate_migrate_request(&torrent_path, &source_dir, &download_dir)?;
    let resource_dir = app.path().resource_dir().ok();
    let binary = resolve_tool_binary(ADOPT_BIN, resource_dir.as_deref())?;
    tracing::info!(
        torrent = %request.torrent_path.display(),
        source = %request.source_dir.display(),
        download_dir = %request.download_dir.display(),
        "Migrating verified pieces from legacy partial torrent data"
    );
    run_migrate(&binary, &request).await
}

pub(crate) fn parse_listening_address(line: &str) -> Option<String> {
    let marker = "listening on ";
    let start = line.find(marker)? + marker.len();
    let url = line[start..].trim();
    let host = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    if host.is_empty() {
        return None;
    }
    Some(host.trim_end_matches('/').to_string())
}

pub(crate) fn parse_tracker_pid(contents: &str) -> Option<u32> {
    let pid = contents.trim().parse::<u32>().ok()?;
    (pid > 1).then_some(pid)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn is_tracker_command(arg0: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(arg0) else {
        return false;
    };
    matches!(
        Path::new(text).file_name().and_then(|name| name.to_str()),
        Some("vtorrent-tracker") | Some("vtorrent-tracker.exe")
    )
}

pub(crate) fn is_app_command(arg0: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(arg0) else {
        return false;
    };
    matches!(
        Path::new(text).file_name().and_then(|name| name.to_str()),
        Some("vtorrent-tauri") | Some("vtorrent-tauri.exe")
    )
}

#[cfg(target_os = "linux")]
fn process_arg0(pid: u32) -> Option<String> {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let arg0 = cmdline.split(|byte| *byte == 0).next().unwrap_or_default();
    Some(String::from_utf8_lossy(arg0).into_owned())
}

#[cfg(target_os = "macos")]
fn process_arg0(pid: u32) -> Option<String> {
    let output = std::process::Command::new("ps")
        .args(["-o", "comm=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!name.is_empty()).then_some(name)
}

#[cfg(windows)]
fn process_arg0(pid: u32) -> Option<String> {
    let output = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().next()?.trim();
    let name = line.split(',').next()?.trim_matches('"').to_string();
    (!name.is_empty()).then_some(name)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn process_arg0(_pid: u32) -> Option<String> {
    None
}

fn tracker_pid_is_live(pid: u32) -> bool {
    process_arg0(pid).is_some_and(|name| is_tracker_command(name.as_bytes()))
}

fn app_pid_is_live(pid: u32) -> bool {
    process_arg0(pid).is_some_and(|name| is_app_command(name.as_bytes()))
}

#[cfg(unix)]
fn kill_tracker_pid(pid: u32) -> bool {
    // SAFETY: kill(2) only delivers a signal to a PID whose command line was
    // just verified to be the tracker; failures (ESRCH, EPERM) are ignored.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) == 0 }
}

#[cfg(windows)]
fn kill_tracker_pid(pid: u32) -> bool {
    std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(not(any(unix, windows)))]
fn kill_tracker_pid(_pid: u32) -> bool {
    false
}

/// Claim the single application instance. A second UI instance must not reap
/// the first instance's live loopback tracker.
pub fn claim_app_instance(app_data_dir: &Path) -> bool {
    let path = app_data_dir.join(APP_PID_FILE);
    if let Ok(contents) = std::fs::read_to_string(&path) {
        if let Some(pid) = parse_tracker_pid(&contents) {
            if app_pid_is_live(pid) {
                return false;
            }
        }
    }
    if let Err(error) = std::fs::create_dir_all(app_data_dir) {
        tracing::warn!("Could not create the app data directory for the instance PID: {error}");
        return false;
    }
    match std::fs::write(&path, std::process::id().to_string()) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!("Could not record the application instance PID: {error}");
            false
        }
    }
}

fn tracker_pid_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(TRACKER_PID_FILE)
}

fn record_tracker_pid(app_data_dir: &Path, pid: u32) {
    if let Err(error) = std::fs::create_dir_all(app_data_dir) {
        tracing::warn!("Could not create the app data directory for the tracker PID: {error}");
        return;
    }
    if let Err(error) = std::fs::write(tracker_pid_path(app_data_dir), pid.to_string()) {
        tracing::warn!("Could not record the local tracker PID: {error}");
    }
}

fn clear_tracker_pid(app_data_dir: &Path) {
    match std::fs::remove_file(tracker_pid_path(app_data_dir)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => tracing::debug!("Could not remove the tracker PID file: {error}"),
    }
}

fn state_app_data_dir(state: &AppState) -> Option<PathBuf> {
    state
        .app_data_dir
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
}

/// Stop a tracker orphaned by a hard app kill (SIGKILL) and clear its PID file.
///
/// This is best effort: an unreadable file, a PID that is not the tracker, or a
/// platform without `/proc` all leave startup unaffected.
pub fn cleanup_stale_tracker(app_data_dir: &Path) {
    let path = tracker_pid_path(app_data_dir);
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return;
    };
    if let Some(pid) = parse_tracker_pid(&contents) {
        if tracker_pid_is_live(pid) && kill_tracker_pid(pid) {
            tracing::info!(pid, "Stopped an orphaned local tracker from a previous run");
        }
    }
    if let Err(error) = std::fs::remove_file(&path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::debug!("Could not remove the stale tracker PID file: {error}");
        }
    }
}

fn allow_tracker_restart(state: &AppState) -> bool {
    let mut restart = state
        .tracker_restarts
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let now = std::time::Instant::now();
    if restart
        .last
        .is_some_and(|last| now.duration_since(last) >= TRACKER_RESTART_WINDOW)
    {
        restart.attempts = 0;
    }
    if restart.attempts >= TRACKER_RESTART_LIMIT {
        return false;
    }
    restart.attempts += 1;
    restart.last = Some(now);
    true
}

async fn current_tracker_status(state: &AppState) -> Option<TrackerStatus> {
    let (current, crashed) = {
        let mut guard = state.tracker.lock().await;
        let process = guard.as_mut()?;
        match process.child.try_wait() {
            Ok(Some(status)) => {
                tracing::warn!("Local tracker exited unexpectedly: {status}");
                let crashed = (process.binary.clone(), process.bind_address.clone());
                *guard = None;
                (None, Some(crashed))
            }
            Ok(None) => (Some(process.status()), None),
            Err(error) => {
                tracing::warn!("Could not inspect the local tracker process: {error}");
                (Some(process.status()), None)
            }
        }
    };
    let Some((binary, bind)) = crashed else {
        return current;
    };
    if let Some(dir) = state_app_data_dir(state) {
        clear_tracker_pid(&dir);
    }
    if !allow_tracker_restart(state) {
        tracing::error!(
            "Local tracker crashed too often; automatic restarts are paused for {} seconds",
            TRACKER_RESTART_WINDOW.as_secs()
        );
        return None;
    }
    let Ok(bind) = bind.parse() else {
        tracing::warn!("Cannot restart the local tracker: unreadable bind address {bind:?}");
        return None;
    };
    match start_tracker_with_binary(state, bind, &binary).await {
        Ok(status) => {
            tracing::info!("Restarted the local tracker after an unexpected exit");
            Some(status)
        }
        Err(error) => {
            tracing::warn!("Could not restart the local tracker: {error}");
            None
        }
    }
}

pub(crate) async fn start_tracker_with_binary(
    state: &AppState,
    bind: SocketAddr,
    binary: &Path,
) -> Result<TrackerStatus> {
    let mut guard = state.tracker.lock().await;
    if let Some(process) = guard.as_mut() {
        if process.child.try_wait().ok().flatten().is_none() {
            return Ok(process.status());
        }
        *guard = None;
    }

    let mut child = spawn_tool(
        {
            let mut command = Command::new(binary);
            command
                .arg("--listen")
                .arg(bind.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            command
        },
        TRACKER_BIN,
    )
    .await?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| TauriError::Torrent("Local tracker produced no stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| TauriError::Torrent("Local tracker produced no stderr".into()))?;

    let mut lines = BufReader::new(stdout).lines();
    let bound = tokio::time::timeout(TRACKER_START_TIMEOUT, async {
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    if let Some(address) = parse_listening_address(&line) {
                        break Ok(address);
                    }
                }
                Ok(None) => {
                    break Err("Local tracker exited before reporting its address".to_string())
                }
                Err(error) => break Err(format!("Could not read local tracker output: {error}")),
            }
        }
    })
    .await;

    let bound_address = match bound {
        Ok(Ok(address)) => address,
        Ok(Err(message)) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let detail = read_bounded(stderr, TOOL_OUTPUT_LIMIT).await;
            return Err(TauriError::Torrent(format!(
                "{message}: {}",
                tool_error_detail(&detail)
            )));
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let detail = read_bounded(stderr, TOOL_OUTPUT_LIMIT).await;
            return Err(TauriError::Torrent(format!(
                "Local tracker did not report its bound address within 10s: {}",
                tool_error_detail(&detail)
            )));
        }
    };

    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::debug!(target: "vtorrent_tracker", "{line}");
        }
    });

    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::debug!(target: "vtorrent_tracker", "{line}");
        }
    });

    if let Some(dir) = state_app_data_dir(state) {
        if let Some(pid) = child.id() {
            record_tracker_pid(&dir, pid);
        }
    }

    let process = TrackerProcess {
        child,
        binary: binary.to_path_buf(),
        bind_address: bind.to_string(),
        bound_address: bound_address.clone(),
        announce_url: format!("http://{bound_address}/announce"),
        scrape_url: format!("http://{bound_address}/scrape"),
    };
    let status = process.status();
    *guard = Some(process);
    Ok(status)
}

#[tauri::command]
pub async fn start_tracker(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    bind_address: Option<String>,
) -> Result<TrackerStatus> {
    use tauri::Manager;

    let requested = bind_address.as_deref().unwrap_or_default();
    let bind = validate_tracker_bind(requested)?;
    if let Some(status) = current_tracker_status(state.inner()).await {
        return Ok(status);
    }
    *state
        .tracker_restarts
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Default::default();
    let resource_dir = app.path().resource_dir().ok();
    let binary = resolve_tool_binary(TRACKER_BIN, resource_dir.as_deref())?;
    start_tracker_with_binary(state.inner(), bind, &binary).await
}

#[tauri::command]
pub async fn get_tracker_status(state: tauri::State<'_, AppState>) -> Result<TrackerStatus> {
    Ok(current_tracker_status(state.inner())
        .await
        .unwrap_or_else(|| TrackerStatus::stopped("127.0.0.1:0")))
}

pub(crate) async fn stop_tracker_state(state: &AppState) -> Option<TrackerStatus> {
    let process = state.tracker.lock().await.take();
    if let Some(dir) = state_app_data_dir(state) {
        clear_tracker_pid(&dir);
    }
    let process = process?;
    let status = process.status();
    process.stop().await;
    Some(TrackerStatus {
        running: false,
        bind_address: status.bind_address,
        bound_address: None,
        announce_url: None,
        scrape_url: None,
    })
}

#[tauri::command]
pub async fn stop_tracker(state: tauri::State<'_, AppState>) -> Result<TrackerStatus> {
    stop_tracker_state(state.inner())
        .await
        .ok_or_else(|| TauriError::InvalidInput("Local tracker is not running".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request_for(source: &Path, output: &Path) -> CreationRequest {
        CreationRequest {
            source: source.to_path_buf(),
            announce: "http://127.0.0.1:8000/announce".into(),
            announce_list: Vec::new(),
            output: output.to_path_buf(),
            piece_length: DEFAULT_PIECE_LENGTH,
            private: false,
        }
    }

    fn write_source(dir: &Path) -> PathBuf {
        let file = dir.join("payload.bin");
        std::fs::write(&file, b"payload").unwrap();
        file
    }

    #[test]
    fn creator_rejects_relative_and_missing_sources() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("out.torrent");
        let error = validate_creation_request(
            "payload.bin",
            "http://tracker.example/announce",
            &[],
            output.to_str().unwrap(),
            None,
            false,
        )
        .expect_err("relative source must fail");
        assert!(error.to_string().contains("absolute"), "{error}");

        let missing = directory.path().join("missing.bin");
        let error = validate_creation_request(
            missing.to_str().unwrap(),
            "http://tracker.example/announce",
            &[],
            output.to_str().unwrap(),
            None,
            false,
        )
        .expect_err("missing source must fail");
        assert!(error.to_string().contains("Cannot read source"), "{error}");
    }

    #[test]
    fn creator_validates_announce_urls_and_limits() {
        let directory = tempfile::tempdir().unwrap();
        let source = write_source(directory.path());
        let output = directory.path().join("out.torrent");
        let source = source.to_str().unwrap();
        let output = output.to_str().unwrap();

        for announce in [
            "",
            "ftp://tracker.example/announce",
            "http:///announce",
            "http://a b",
        ] {
            assert!(
                validate_creation_request(source, announce, &[], output, None, false).is_err(),
                "announce {announce:?} must be rejected"
            );
        }

        let accepted = validate_creation_request(
            source,
            "https://tracker.example/announce",
            &["udp://backup.example:6969/announce".to_string()],
            output,
            Some(512 * 1024),
            true,
        )
        .unwrap();
        assert_eq!(accepted.piece_length, 512 * 1024);
        assert!(accepted.private);
        assert_eq!(accepted.announce_list.len(), 1);
    }

    #[test]
    fn creator_validates_the_output_path() {
        let directory = tempfile::tempdir().unwrap();
        let source = write_source(directory.path());
        let source = source.to_str().unwrap();
        let valid_output = directory.path().join("out.torrent");
        let valid_output = valid_output.to_str().unwrap();

        for output in [
            "out.torrent".to_string(),
            directory.path().join("out.bin").display().to_string(),
            directory
                .path()
                .join("missing/out.torrent")
                .display()
                .to_string(),
            directory.path().display().to_string(),
        ] {
            let error = validate_creation_request(
                source,
                "http://tracker.example/a",
                &[],
                &output,
                None,
                false,
            )
            .expect_err("invalid output must fail");
            assert!(
                matches!(error, TauriError::InvalidInput(_)),
                "unexpected error for {output}: {error}"
            );
        }

        assert!(validate_creation_request(
            source,
            "http://tracker.example/a",
            &[],
            valid_output,
            None,
            false
        )
        .is_ok());
    }

    #[test]
    fn creator_rejects_out_of_range_piece_lengths() {
        let directory = tempfile::tempdir().unwrap();
        let source = write_source(directory.path());
        let output = directory.path().join("out.torrent");
        for piece_length in [0, MIN_PIECE_LENGTH - 1, MAX_PIECE_LENGTH + 1] {
            assert!(validate_creation_request(
                source.to_str().unwrap(),
                "http://tracker.example/a",
                &[],
                output.to_str().unwrap(),
                Some(piece_length),
                false,
            )
            .is_err());
        }
    }

    #[test]
    fn creator_json_is_validated_before_it_reaches_the_ui() {
        let parsed: CreatorJson = serde_json::from_str(
            r#"{"info_hash":"0123456789abcdef0123456789abcdef01234567","name":"payload","piece_count":4,"piece_length":262144,"total_size":1048576,"file_count":1,"output":"/tmp/payload.torrent"}"#,
        )
        .unwrap();
        let result = parsed.into_result().unwrap();
        assert_eq!(result.piece_count, 4);
        assert_eq!(result.file_count, 1);
        assert_eq!(result.output_path, "/tmp/payload.torrent");

        let parsed: CreatorJson = serde_json::from_str(
            r#"{"info_hash":"not-a-hash","name":"payload","piece_count":4,"piece_length":262144,"total_size":1048576,"file_count":1,"output":"/tmp/payload.torrent"}"#,
        )
        .unwrap();
        assert!(parsed.into_result().is_err());
    }

    #[test]
    fn tracker_binds_loopback_only() {
        assert!(validate_tracker_bind("").is_ok());
        assert!(validate_tracker_bind("127.0.0.1:0").is_ok());
        assert!(validate_tracker_bind("[::1]:7777").is_ok());
        assert!(validate_tracker_bind("0.0.0.0:7777").is_err());
        assert!(validate_tracker_bind("192.168.1.10:7777").is_err());
        assert!(validate_tracker_bind("localhost:7777").is_err());
    }

    #[test]
    fn tracker_listening_line_yields_the_bound_address() {
        assert_eq!(
            parse_listening_address("vtorrent-tracker listening on http://127.0.0.1:43211"),
            Some("127.0.0.1:43211".into())
        );
        assert_eq!(
            parse_listening_address("vtorrent-tracker listening on http://[::1]:43211/"),
            Some("[::1]:43211".into())
        );
        assert_eq!(parse_listening_address("starting up"), None);
    }

    #[test]
    fn the_binary_resolver_accepts_the_staged_resource_layout() {
        let directory = tempfile::tempdir().unwrap();
        let binaries = directory.path().join("binaries");
        std::fs::create_dir_all(&binaries).unwrap();
        let binary = binaries.join(format!("{TRACKER_BIN}{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&binary, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let resolved = resolve_tool_binary(TRACKER_BIN, Some(directory.path())).unwrap();
        assert_eq!(resolved, binary);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_bundled_creator_process_is_parsed_without_a_shell() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let source = write_source(directory.path());
        let output = directory.path().join("out.torrent");
        let script = directory.path().join(CREATOR_BIN);
        std::fs::write(
            &script,
            "#!/bin/sh\necho '{\"info_hash\":\"0123456789abcdef0123456789abcdef01234567\",\"name\":\"payload.bin\",\"piece_count\":1,\"piece_length\":262144,\"total_size\":7,\"file_count\":1,\"output\":\"/tmp/out.torrent\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let result = run_creator(&script, &request_for(&source, &output))
            .await
            .expect("the fake creator reports a valid result");
        assert_eq!(result.info_hash.len(), 40);
        assert_eq!(result.total_size, 7);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn creator_failures_surface_the_bounded_stderr() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let source = write_source(directory.path());
        let output = directory.path().join("out.torrent");
        let script = directory.path().join(CREATOR_BIN);
        std::fs::write(&script, "#!/bin/sh\necho 'input changed' >&2\nexit 3\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let error = run_creator(&script, &request_for(&source, &output))
            .await
            .expect_err("a non-zero creator must fail");
        assert!(error.to_string().contains("input changed"), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_tracker_child_is_spawned_and_stopped() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join(TRACKER_BIN);
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'vtorrent-tracker listening on http://127.0.0.1:43211'\nwhile true; do sleep 1; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let state = AppState::new();
        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let status = start_tracker_with_binary(&state, bind, &script)
            .await
            .expect("the fake tracker reports its bound address");
        assert!(status.running);
        assert_eq!(status.bound_address.as_deref(), Some("127.0.0.1:43211"));
        assert_eq!(
            status.announce_url.as_deref(),
            Some("http://127.0.0.1:43211/announce")
        );
        assert_eq!(
            status.scrape_url.as_deref(),
            Some("http://127.0.0.1:43211/scrape")
        );

        let stopped = stop_tracker_state(&state)
            .await
            .expect("the running tracker is stopped");
        assert!(!stopped.running);
        assert!(state.tracker.lock().await.is_none());
        assert!(stop_tracker_state(&state).await.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_tracker_that_exits_before_binding_fails_clearly() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join(TRACKER_BIN);
        std::fs::write(&script, "#!/bin/sh\necho 'bind failed' >&2\nexit 2\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let state = AppState::new();
        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let error = start_tracker_with_binary(&state, bind, &script)
            .await
            .expect_err("a tracker that never binds must fail");
        assert!(error.to_string().contains("before reporting"), "{error}");
        assert!(error.to_string().contains("bind failed"), "{error}");
        assert!(state.tracker.lock().await.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unexpected_tracker_exit_is_restarted_once() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join(TRACKER_BIN);
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'vtorrent-tracker listening on http://127.0.0.1:43211'\nsleep 0.2\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let state = AppState::new();
        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        start_tracker_with_binary(&state, bind, &script)
            .await
            .expect("the first tracker starts");
        tokio::time::sleep(Duration::from_millis(400)).await;

        let status = current_tracker_status(&state)
            .await
            .expect("a crashed tracker is restarted");
        assert!(status.running);
        assert_eq!(status.bound_address.as_deref(), Some("127.0.0.1:43211"));

        stop_tracker_state(&state).await.expect("the tracker stops");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_tracker_restart_budget_is_bounded() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join(TRACKER_BIN);
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'vtorrent-tracker listening on http://127.0.0.1:43211'\nsleep 0.1\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let state = AppState::new();
        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        start_tracker_with_binary(&state, bind, &script)
            .await
            .expect("the tracker starts");
        state.tracker_restarts.lock().unwrap().attempts = TRACKER_RESTART_LIMIT;
        tokio::time::sleep(Duration::from_millis(250)).await;

        assert!(
            current_tracker_status(&state).await.is_none(),
            "an exhausted restart budget leaves the tracker stopped"
        );
        assert!(stop_tracker_state(&state).await.is_none());
    }

    #[test]
    fn migrate_output_parses_copied_and_missing_counts() {
        assert_eq!(
            parse_migrate_output("Copied 12 verified pieces; 3 pieces need downloading\n").unwrap(),
            (12, 3)
        );
        assert!(parse_migrate_output("nothing useful").is_err());
        assert!(
            parse_migrate_output("Copied x verified pieces; 3 pieces need downloading").is_err()
        );
    }

    #[test]
    fn migrate_validation_requires_a_separate_absolute_source() {
        let directory = tempfile::tempdir().unwrap();
        let torrent = directory.path().join("payload.torrent");
        std::fs::write(&torrent, b"d4:infod4:name0:e").unwrap();
        let download = directory.path().join("downloads");
        std::fs::create_dir_all(&download).unwrap();
        let source = directory.path().join("legacy");
        std::fs::create_dir_all(&source).unwrap();

        let error = validate_migrate_request(
            torrent.to_str().unwrap(),
            "legacy",
            download.to_str().unwrap(),
        )
        .expect_err("relative source must fail");
        assert!(error.to_string().contains("absolute"), "{error}");

        let error = validate_migrate_request(
            torrent.to_str().unwrap(),
            download.to_str().unwrap(),
            download.to_str().unwrap(),
        )
        .expect_err("source and download must differ");
        assert!(error.to_string().contains("differ"), "{error}");

        let valid = validate_migrate_request(
            torrent.to_str().unwrap(),
            source.to_str().unwrap(),
            download.to_str().unwrap(),
        )
        .expect("separate source and download are accepted");
        assert_eq!(valid.source_dir, source.canonicalize().unwrap());
    }

    #[test]
    fn adopt_rejects_relative_missing_and_non_torrent_paths() {
        let directory = tempfile::tempdir().unwrap();
        let download = directory.path().join("downloads");
        let download = download.to_str().unwrap();

        let error = validate_adopt_request("payload.torrent", download)
            .expect_err("relative torrent path must fail");
        assert!(error.to_string().contains("absolute"), "{error}");

        let missing = directory.path().join("missing.torrent");
        let error = validate_adopt_request(missing.to_str().unwrap(), download)
            .expect_err("missing torrent path must fail");
        assert!(
            error.to_string().contains("Cannot read torrent path"),
            "{error}"
        );

        let wrong_extension = directory.path().join("payload.bin");
        std::fs::write(&wrong_extension, b"not a torrent").unwrap();
        let error = validate_adopt_request(wrong_extension.to_str().unwrap(), download)
            .expect_err("non-torrent path must fail");
        assert!(error.to_string().contains(".torrent"), "{error}");

        let torrent = directory.path().join("payload.torrent");
        std::fs::write(&torrent, b"d4:infod4:name0:e").unwrap();
        let error = validate_adopt_request(torrent.to_str().unwrap(), "downloads")
            .expect_err("relative download directory must fail");
        assert!(error.to_string().contains("absolute"), "{error}");
    }

    #[test]
    fn adopt_accepts_a_regular_torrent_and_creates_the_download_directory() {
        let directory = tempfile::tempdir().unwrap();
        let torrent = directory.path().join("payload.torrent");
        std::fs::write(&torrent, b"d4:infod4:name0:e").unwrap();
        let download = directory.path().join("downloads");

        let request = validate_adopt_request(torrent.to_str().unwrap(), download.to_str().unwrap())
            .expect("a regular torrent and a new download directory are accepted");
        assert_eq!(request.torrent_path, torrent.canonicalize().unwrap());
        assert_eq!(request.download_dir, download.canonicalize().unwrap());
        assert!(download.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn adopt_rejects_symlinked_torrents_and_download_directories() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let torrent = directory.path().join("payload.torrent");
        std::fs::write(&torrent, b"d4:infod4:name0:e").unwrap();
        let link = directory.path().join("link.torrent");
        symlink(&torrent, &link).unwrap();
        let download = directory.path().join("downloads");

        let error = validate_adopt_request(link.to_str().unwrap(), download.to_str().unwrap())
            .expect_err("a symlinked torrent must fail");
        assert!(error.to_string().contains("symlink"), "{error}");

        let real_download = directory.path().join("real-downloads");
        std::fs::create_dir_all(&real_download).unwrap();
        let download_link = directory.path().join("downloads-link");
        symlink(&real_download, &download_link).unwrap();
        let error =
            validate_adopt_request(torrent.to_str().unwrap(), download_link.to_str().unwrap())
                .expect_err("a symlinked download directory must fail");
        assert!(error.to_string().contains("symlink"), "{error}");
    }

    #[test]
    fn adopt_output_hash_is_parsed_and_validated() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let stdout = format!("Verified and adopted complete torrent {hash}\n");
        assert_eq!(parse_adopt_hash(&stdout).unwrap(), hash);
        assert_eq!(
            parse_adopt_hash(&format!(
                "noise\nVerified and adopted complete torrent {hash}\n"
            ))
            .unwrap(),
            hash
        );

        for stdout in [
            "",
            "Verified and adopted complete torrent not-a-hash\n",
            "Verified and adopted complete torrent 0123\n",
            "Copied 4 verified pieces; 2 pieces need downloading\n",
        ] {
            assert!(
                parse_adopt_hash(stdout).is_err(),
                "{stdout:?} must not produce an info hash"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_adopt_tool_is_invoked_without_a_shell() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let torrent = directory.path().join("payload.torrent");
        std::fs::write(&torrent, b"d4:infod4:name0:e").unwrap();
        let download = directory.path().join("downloads");
        let script = directory.path().join(ADOPT_BIN);
        std::fs::write(
            &script,
            "#!/bin/sh\necho \"Verified and adopted complete torrent 0123456789abcdef0123456789abcdef01234567\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let request =
            validate_adopt_request(torrent.to_str().unwrap(), download.to_str().unwrap()).unwrap();

        let result = run_adopt(&script, &request)
            .await
            .expect("the fake adopt tool reports a valid result");
        assert_eq!(result.info_hash, "0123456789abcdef0123456789abcdef01234567");
        assert!(result.output.contains("Verified and adopted"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn adopt_failures_surface_the_bounded_stderr() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let torrent = directory.path().join("payload.torrent");
        std::fs::write(&torrent, b"d4:infod4:name0:e").unwrap();
        let download = directory.path().join("downloads");
        let script = directory.path().join(ADOPT_BIN);
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'Torrent adoption refused: existing torrent data is incomplete' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let request =
            validate_adopt_request(torrent.to_str().unwrap(), download.to_str().unwrap()).unwrap();

        let error = run_adopt(&script, &request)
            .await
            .expect_err("a non-zero adopt must fail");
        assert!(error.to_string().contains("incomplete"), "{error}");
    }

    #[test]
    fn tracker_pid_file_contents_are_validated() {
        assert_eq!(parse_tracker_pid("4321\n"), Some(4321));
        assert_eq!(parse_tracker_pid("  77 "), Some(77));
        for contents in ["", "0", "1", "-5", "not-a-pid", "999999999999999999999"] {
            assert_eq!(parse_tracker_pid(contents), None, "{contents:?}");
        }
    }

    #[test]
    fn tracker_command_lines_are_recognized() {
        for arg0 in [
            &b"vtorrent-tracker"[..],
            &b"/usr/lib/vTorrent/binaries/vtorrent-tracker"[..],
            &b"./target/release/vtorrent-tracker.exe"[..],
        ] {
            assert!(is_tracker_command(arg0), "{arg0:?}");
        }
        for arg0 in [
            &b""[..],
            &b"vtorrent-tracker-helper"[..],
            &b"/usr/bin/vtorrent-tauri"[..],
            &b"not a path"[..],
        ] {
            assert!(!is_tracker_command(arg0), "{arg0:?}");
        }
    }

    #[test]
    fn a_stale_tracker_pid_file_is_cleaned_up() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(TRACKER_PID_FILE);

        cleanup_stale_tracker(directory.path());
        assert!(!path.exists(), "a missing PID file is not an error");

        std::fs::write(&path, "999999999").unwrap();
        cleanup_stale_tracker(directory.path());
        assert!(!path.exists(), "a stale PID file is removed");

        std::fs::write(&path, "not-a-pid").unwrap();
        cleanup_stale_tracker(directory.path());
        assert!(!path.exists(), "an unreadable PID file is removed");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cleanup_kills_a_process_that_claims_to_be_the_tracker() {
        use std::os::unix::process::CommandExt;

        let directory = tempfile::tempdir().unwrap();
        // `sleep` with a forged argv[0] gives /proc/<pid>/cmdline the tracker
        // name without depending on the staged binaries in a test run.
        let mut child = std::process::Command::new("sleep")
            .arg0("vtorrent-tracker")
            .arg("30")
            .spawn()
            .expect("the test can spawn sleep");
        let pid = child.id();
        // The parent can observe the PID before the child's /proc cmdline has
        // been replaced with the forged argv[0]; wait for the tracker name so
        // this test exercises the cleanup rather than a startup race.
        for _ in 0..100 {
            if let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) {
                if is_tracker_command(cmdline.split(|byte| *byte == 0).next().unwrap_or_default()) {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::write(directory.path().join(TRACKER_PID_FILE), pid.to_string()).unwrap();

        cleanup_stale_tracker(directory.path());
        assert!(!directory.path().join(TRACKER_PID_FILE).exists());

        let mut exit = None;
        for _ in 0..200 {
            if let Ok(Some(status)) = child.try_wait() {
                exit = Some(status);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let exit = exit.expect("the orphaned tracker is killed");
        assert!(
            !exit.success(),
            "the orphaned tracker is killed with a signal"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_live_second_app_instance_does_not_claim_the_tracker_cleanup() {
        use std::os::unix::process::CommandExt;

        let directory = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg0("vtorrent-tauri")
            .arg("30")
            .spawn()
            .expect("the test can spawn sleep");
        let pid = child.id();
        for _ in 0..100 {
            if let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) {
                if is_app_command(cmdline.split(|byte| *byte == 0).next().unwrap_or_default()) {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::write(directory.path().join(APP_PID_FILE), pid.to_string()).unwrap();
        assert!(
            !claim_app_instance(directory.path()),
            "a live first instance keeps ownership"
        );
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            claim_app_instance(directory.path()),
            "a dead first instance releases ownership"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn starting_and_stopping_the_tracker_tracks_its_pid_file() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join(TRACKER_BIN);
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'vtorrent-tracker listening on http://127.0.0.1:43211'\nwhile true; do sleep 1; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let app_data = tempfile::tempdir().unwrap();
        let state = AppState::new();
        state.set_app_data_dir(app_data.path().to_path_buf());
        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        start_tracker_with_binary(&state, bind, &script)
            .await
            .expect("the fake tracker reports its bound address");

        let pid_path = app_data.path().join(TRACKER_PID_FILE);
        let pid = std::fs::read_to_string(&pid_path).expect("the tracker PID is recorded");
        assert!(parse_tracker_pid(&pid).is_some());

        stop_tracker_state(&state).await.expect("the tracker stops");
        assert!(!pid_path.exists(), "the PID file is removed on stop");
        cleanup_stale_tracker(app_data.path());
    }
}
