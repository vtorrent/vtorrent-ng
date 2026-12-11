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
const TOOL_OUTPUT_LIMIT: usize = 64 * 1024;
const CREATE_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const TRACKER_START_TIMEOUT: Duration = Duration::from_secs(10);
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
        if self.info_hash.len() != 40 || !self.info_hash.chars().all(|c| c.is_ascii_hexdigit()) {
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

    let mut child = spawn_tool(command, CREATOR_BIN).await?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| TauriError::Torrent("Torrent creator produced no stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| TauriError::Torrent("Torrent creator produced no stderr".into()))?;
    let stdout_task = tokio::spawn(read_bounded(stdout, TOOL_OUTPUT_LIMIT));
    let stderr_task = tokio::spawn(read_bounded(stderr, TOOL_OUTPUT_LIMIT));

    let status = match tokio::time::timeout(CREATE_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(TauriError::Torrent(format!(
                "Torrent creator failed to run: {error}"
            )));
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(TauriError::Torrent(
                "Torrent creation timed out after one hour".into(),
            ));
        }
    };
    let stdout = stdout_task.await.unwrap_or_default();
    let stderr = stderr_task.await.unwrap_or_default();
    if !status.success() {
        return Err(TauriError::Torrent(format!(
            "{CREATOR_BIN} failed: {}",
            tool_error_detail(&stderr)
        )));
    }
    let parsed: CreatorJson = serde_json::from_str(stdout.trim()).map_err(|error| {
        TauriError::Torrent(format!("{CREATOR_BIN} returned unreadable output: {error}"))
    })?;
    parsed.into_result()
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

async fn current_tracker_status(state: &AppState) -> Option<TrackerStatus> {
    let mut guard = state.tracker.lock().await;
    let process = guard.as_mut()?;
    match process.child.try_wait() {
        Ok(Some(status)) => {
            tracing::info!("Local tracker exited: {status}");
            *guard = None;
            None
        }
        Ok(None) => Some(process.status()),
        Err(error) => {
            tracing::warn!("Could not inspect the local tracker process: {error}");
            Some(process.status())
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

    let process = TrackerProcess {
        child,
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
    let process = state.tracker.lock().await.take()?;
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
}
