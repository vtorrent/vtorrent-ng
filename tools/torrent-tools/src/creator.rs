//! Deterministic BEP-3 torrent creation.
//!
//! Walks a file or directory without following symlinks, hashes the payload
//! with SHA-1 across file boundaries, and emits a canonical `.torrent` file.
//! Every bound is enforced before the payload is read, so a hostile tree
//! cannot drive unbounded memory or piece counts.

use sha1::{Digest, Sha1};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use vtorrent_torrent::metainfo::{Metainfo, MAX_PIECE_COUNT, MAX_PIECE_LENGTH};

/// Default piece length (256 KiB).
pub const DEFAULT_PIECE_LENGTH: u64 = 256 * 1024;
/// Smallest accepted piece length.
pub const MIN_PIECE_LENGTH: u64 = 16 * 1024;
/// Maximum number of files in one torrent.
pub const MAX_FILES: usize = 100_000;
/// Maximum total payload size in bytes (1 TiB).
pub const MAX_TOTAL_SIZE: u64 = 1 << 40;
/// Maximum directory nesting depth while walking.
pub const MAX_DEPTH: usize = 64;
/// Read buffer used while hashing. The only per-creation buffer.
const HASH_BUFFER_SIZE: usize = 64 * 1024;
/// Default `created by` marker.
pub const CREATED_BY: &str = concat!("vTorrent-NG torrent-tools ", env!("CARGO_PKG_VERSION"));

/// Errors returned by torrent creation.
#[derive(Debug, thiserror::Error)]
pub enum CreateError {
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("unsupported input {0}: expected a regular file or directory")]
    UnsupportedInput(PathBuf),
    #[error("refusing symlink {0}")]
    Symlink(PathBuf),
    #[error("selection contains no files")]
    EmptySelection,
    #[error("selection contains no data (total size is zero)")]
    EmptyData,
    #[error("selection has more than 100000 files")]
    TooManyFiles,
    #[error("selection is larger than 1 TiB")]
    TooLarge,
    #[error("piece length {0} is outside the allowed range 16384..=16777216 bytes")]
    InvalidPieceLength(u64),
    #[error("torrent would need more than 1000000 pieces")]
    TooManyPieces,
    #[error("unsafe torrent path component {0:?}")]
    UnsafePath(String),
    #[error("file {0} changed while it was being hashed")]
    FileChanged(PathBuf),
    #[error("invalid output path {0}")]
    InvalidOutput(PathBuf),
    #[error("cannot write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("generated torrent failed validation: {0}")]
    Validation(String),
}

/// Options for [`create_torrent`].
#[derive(Debug, Clone)]
pub struct CreateOptions {
    /// Primary announce URL.
    pub announce: Option<String>,
    /// BEP-12 tracker tiers. Each inner vector is one tier.
    pub announce_list: Vec<Vec<String>>,
    /// Piece length in bytes. Must be within 16384 and 16777216.
    pub piece_length: u64,
    /// Set the BEP-27 `private` flag.
    pub private: bool,
    /// Optional free-form comment.
    pub comment: Option<String>,
    /// Value of the `created by` field.
    pub created_by: String,
    /// Value of the `creation date` field. `None` uses the current time; tests
    /// pass a fixed value for byte-identical output.
    pub creation_date: Option<u64>,
    /// Output path. A directory receives `<name>.torrent`. `None` writes
    /// `<name>.torrent` into the current directory.
    pub output: Option<PathBuf>,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            announce: None,
            announce_list: Vec::new(),
            piece_length: DEFAULT_PIECE_LENGTH,
            private: false,
            comment: None,
            created_by: CREATED_BY.to_string(),
            creation_date: None,
            output: None,
        }
    }
}

/// A successfully written torrent.
#[derive(Debug, Clone)]
pub struct CreatedTorrent {
    /// Path the torrent was written to.
    pub path: PathBuf,
    /// Torrent display name (root file or directory name).
    pub name: String,
    /// SHA-1 hash over the exact encoded info dictionary.
    pub info_hash: [u8; 20],
    /// Number of pieces.
    pub piece_count: u32,
    /// Total payload size in bytes.
    pub total_size: u64,
    /// Number of files in the selection.
    pub file_count: usize,
    /// The exact bytes written to disk.
    pub torrent_bytes: Vec<u8>,
}

impl CreatedTorrent {
    /// Return the info hash as a lowercase hex string.
    pub fn info_hash_hex(&self) -> String {
        hex::encode(self.info_hash)
    }
}

#[derive(Debug, Clone)]
struct SourceFile {
    relative: Vec<String>,
    path: PathBuf,
    length: u64,
}

#[derive(Debug)]
struct Selection {
    name: String,
    files: Vec<SourceFile>,
    multi_file: bool,
}

/// Create a torrent for `input` and write it to disk.
pub fn create_torrent(
    input: &Path,
    options: &CreateOptions,
) -> Result<CreatedTorrent, CreateError> {
    validate_piece_length(options.piece_length)?;
    let selection = collect_selection(input)?;
    let total_size = selection
        .files
        .iter()
        .try_fold(0u64, |total, file| total.checked_add(file.length))
        .ok_or(CreateError::TooLarge)?;
    if total_size == 0 {
        return Err(CreateError::EmptyData);
    }
    if total_size > MAX_TOTAL_SIZE {
        return Err(CreateError::TooLarge);
    }
    let piece_count = total_size.div_ceil(options.piece_length);
    if piece_count > MAX_PIECE_COUNT {
        return Err(CreateError::TooManyPieces);
    }

    let pieces = hash_pieces(&selection.files, options.piece_length)?;
    let info_bytes = encode_info(&selection, options.piece_length, &pieces, options.private);
    let info_hash = sha1_digest(&info_bytes);
    let creation_date = match options.creation_date {
        Some(date) => date,
        None => unix_now(),
    };
    let torrent_bytes = encode_outer(&info_bytes, options, creation_date);

    // Round-trip through the shared parser before writing: the tool must never
    // emit a torrent the node itself would reject or interpret differently.
    let parsed = Metainfo::from_bytes(&torrent_bytes)
        .map_err(|error| CreateError::Validation(error.to_string()))?;
    if parsed.info_hash != info_hash
        || parsed.name != selection.name
        || parsed.total_size != total_size
        || u64::from(parsed.piece_count) != piece_count
        || parsed.piece_length != options.piece_length
        || parsed.pieces != pieces
        || parsed.is_private != options.private
    {
        return Err(CreateError::Validation(
            "parser result differs from the built dictionary".into(),
        ));
    }

    let path = resolve_output(input, &selection.name, options.output.as_deref())?;
    write_atomically(&path, &torrent_bytes)?;

    Ok(CreatedTorrent {
        path,
        name: selection.name,
        info_hash,
        piece_count: piece_count as u32,
        total_size,
        file_count: selection.files.len(),
        torrent_bytes,
    })
}

/// Validate a piece length against the accepted bounds.
pub fn validate_piece_length(piece_length: u64) -> Result<(), CreateError> {
    if !(MIN_PIECE_LENGTH..=MAX_PIECE_LENGTH).contains(&piece_length) {
        return Err(CreateError::InvalidPieceLength(piece_length));
    }
    Ok(())
}

/// Parse a piece length such as `262144`, `256KiB`, or `1MiB`.
pub fn parse_piece_length(raw: &str) -> Result<u64, CreateError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CreateError::InvalidPieceLength(0));
    }
    let digits_end = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let (digits, suffix) = trimmed.split_at(digits_end);
    if digits.is_empty() {
        return Err(CreateError::InvalidPieceLength(0));
    }
    let value: u64 = digits
        .parse()
        .map_err(|_| CreateError::InvalidPieceLength(0))?;
    let multiplier = match suffix.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1u64,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        _ => return Err(CreateError::InvalidPieceLength(value)),
    };
    let bytes = value
        .checked_mul(multiplier)
        .ok_or(CreateError::InvalidPieceLength(value))?;
    validate_piece_length(bytes)?;
    Ok(bytes)
}

/// Reject a single torrent path component that could escape the download
/// directory or collide with a bencode delimiter.
pub fn validate_component(component: &str) -> Result<(), CreateError> {
    if component.is_empty()
        || component == "."
        || component == ".."
        || component.contains('/')
        || component.contains('\\')
        || component.contains('\0')
    {
        return Err(CreateError::UnsafePath(component.to_string()));
    }
    Ok(())
}

fn collect_selection(input: &Path) -> Result<Selection, CreateError> {
    let metadata = fs::symlink_metadata(input).map_err(|source| CreateError::Io {
        path: input.to_path_buf(),
        source,
    })?;
    if metadata.file_type().is_symlink() {
        return Err(CreateError::Symlink(input.to_path_buf()));
    }
    let canonical = fs::canonicalize(input).map_err(|source| CreateError::Io {
        path: input.to_path_buf(),
        source,
    })?;
    let metadata = fs::metadata(&canonical).map_err(|source| CreateError::Io {
        path: canonical.clone(),
        source,
    })?;
    let name = canonical
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| CreateError::UnsafePath(canonical.display().to_string()))?
        .to_string();
    validate_component(&name)?;

    if metadata.is_file() {
        if metadata.len() == 0 {
            return Err(CreateError::EmptyData);
        }
        return Ok(Selection {
            name,
            files: vec![SourceFile {
                relative: Vec::new(),
                path: canonical,
                length: metadata.len(),
            }],
            multi_file: false,
        });
    }
    if !metadata.is_dir() {
        return Err(CreateError::UnsupportedInput(canonical));
    }

    let mut files = Vec::new();
    walk_directory(&canonical, &mut files)?;
    if files.is_empty() {
        return Err(CreateError::EmptySelection);
    }
    files.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(Selection {
        name,
        files,
        multi_file: true,
    })
}

fn walk_directory(root: &Path, files: &mut Vec<SourceFile>) -> Result<(), CreateError> {
    let mut stack: Vec<(PathBuf, Vec<String>, usize)> = vec![(root.to_path_buf(), Vec::new(), 0)];
    while let Some((directory, prefix, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(CreateError::UnsafePath(format!(
                "directory nesting deeper than {MAX_DEPTH} in {}",
                directory.display()
            )));
        }
        let mut entries = fs::read_dir(&directory)
            .map_err(|source| CreateError::Io {
                path: directory.clone(),
                source,
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| CreateError::Io {
                path: directory.clone(),
                source,
            })?;
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            let file_name = entry.file_name();
            let name = file_name
                .to_str()
                .ok_or_else(|| CreateError::UnsafePath(file_name.to_string_lossy().into_owned()))?
                .to_string();
            validate_component(&name)?;
            let path = entry.path();
            let file_type = entry.file_type().map_err(|source| CreateError::Io {
                path: path.clone(),
                source,
            })?;
            if file_type.is_symlink() {
                return Err(CreateError::Symlink(path));
            }
            let mut relative = prefix.clone();
            relative.push(name);
            if file_type.is_dir() {
                stack.push((path, relative, depth + 1));
            } else if file_type.is_file() {
                let metadata = entry.metadata().map_err(|source| CreateError::Io {
                    path: path.clone(),
                    source,
                })?;
                if files.len() >= MAX_FILES {
                    return Err(CreateError::TooManyFiles);
                }
                files.push(SourceFile {
                    relative,
                    path,
                    length: metadata.len(),
                });
            } else {
                return Err(CreateError::UnsupportedInput(path));
            }
        }
    }
    Ok(())
}

fn open_source(path: &Path) -> Result<File, CreateError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(|source| CreateError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let metadata = file.metadata().map_err(|source| CreateError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !metadata.is_file() {
        return Err(CreateError::UnsupportedInput(path.to_path_buf()));
    }
    Ok(file)
}

fn hash_pieces(files: &[SourceFile], piece_length: u64) -> Result<Vec<[u8; 20]>, CreateError> {
    let mut pieces = Vec::new();
    let mut hasher = Sha1::new();
    let mut filled = 0u64;
    let mut buffer = vec![0u8; HASH_BUFFER_SIZE];

    for file in files {
        let mut handle = open_source(&file.path)?;
        let mut remaining = file.length;
        while remaining > 0 {
            let want = remaining.min(buffer.len() as u64) as usize;
            handle.read_exact(&mut buffer[..want]).map_err(|source| {
                if source.kind() == std::io::ErrorKind::UnexpectedEof {
                    CreateError::FileChanged(file.path.clone())
                } else {
                    CreateError::Io {
                        path: file.path.clone(),
                        source,
                    }
                }
            })?;
            let mut chunk = &buffer[..want];
            while !chunk.is_empty() {
                let take = (piece_length - filled).min(chunk.len() as u64) as usize;
                hasher.update(&chunk[..take]);
                filled += take as u64;
                chunk = &chunk[take..];
                if filled == piece_length {
                    pieces.push(finish_piece(&mut hasher));
                    filled = 0;
                }
            }
            remaining -= want as u64;
        }
        // The declared length is authoritative. A file that grew after the
        // walk must not silently produce a torrent with the wrong bytes.
        let mut extra = [0u8; 1];
        match handle.read(&mut extra) {
            Ok(0) => {}
            Ok(_) => return Err(CreateError::FileChanged(file.path.clone())),
            Err(source) => {
                return Err(CreateError::Io {
                    path: file.path.clone(),
                    source,
                })
            }
        }
    }

    if filled > 0 {
        pieces.push(finish_piece(&mut hasher));
    }
    Ok(pieces)
}

fn finish_piece(hasher: &mut Sha1) -> [u8; 20] {
    let digest = hasher.finalize_reset();
    let mut piece = [0u8; 20];
    piece.copy_from_slice(&digest);
    piece
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let digest = Sha1::digest(data);
    let mut hash = [0u8; 20];
    hash.copy_from_slice(&digest);
    hash
}

fn encode_info(
    selection: &Selection,
    piece_length: u64,
    pieces: &[[u8; 20]],
    private: bool,
) -> Vec<u8> {
    let mut info = Vec::with_capacity(64 + pieces.len() * 20 + selection.files.len() * 64);
    info.push(b'd');

    if selection.multi_file {
        bencode_key(&mut info, b"files");
        info.push(b'l');
        for file in &selection.files {
            info.push(b'd');
            bencode_key(&mut info, b"length");
            bencode_integer(&mut info, file.length as i64);
            bencode_key(&mut info, b"path");
            info.push(b'l');
            for component in &file.relative {
                bencode_bytes(&mut info, component.as_bytes());
            }
            info.extend_from_slice(b"ee");
        }
        info.push(b'e');
    } else {
        bencode_key(&mut info, b"length");
        bencode_integer(&mut info, selection.files[0].length as i64);
    }

    bencode_key(&mut info, b"name");
    bencode_bytes(&mut info, selection.name.as_bytes());
    bencode_key(&mut info, b"piece length");
    bencode_integer(&mut info, piece_length as i64);
    bencode_key(&mut info, b"pieces");
    let mut piece_bytes = Vec::with_capacity(pieces.len() * 20);
    for piece in pieces {
        piece_bytes.extend_from_slice(piece);
    }
    bencode_bytes(&mut info, &piece_bytes);
    if private {
        bencode_key(&mut info, b"private");
        bencode_integer(&mut info, 1);
    }
    info.push(b'e');
    info
}

fn encode_outer(info_bytes: &[u8], options: &CreateOptions, creation_date: u64) -> Vec<u8> {
    let mut outer = Vec::with_capacity(info_bytes.len() + 256);
    outer.push(b'd');
    if let Some(announce) = &options.announce {
        bencode_key(&mut outer, b"announce");
        bencode_bytes(&mut outer, announce.as_bytes());
    }
    if !options.announce_list.is_empty() {
        bencode_key(&mut outer, b"announce-list");
        outer.push(b'l');
        for tier in &options.announce_list {
            outer.push(b'l');
            for url in tier {
                bencode_bytes(&mut outer, url.as_bytes());
            }
            outer.push(b'e');
        }
        outer.push(b'e');
    }
    if let Some(comment) = &options.comment {
        bencode_key(&mut outer, b"comment");
        bencode_bytes(&mut outer, comment.as_bytes());
    }
    bencode_key(&mut outer, b"created by");
    bencode_bytes(&mut outer, options.created_by.as_bytes());
    bencode_key(&mut outer, b"creation date");
    bencode_integer(&mut outer, creation_date as i64);
    bencode_key(&mut outer, b"info");
    outer.extend_from_slice(info_bytes);
    outer.push(b'e');
    outer
}

fn bencode_key(out: &mut Vec<u8>, key: &[u8]) {
    bencode_bytes(out, key);
}

fn bencode_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(bytes);
}

fn bencode_integer(out: &mut Vec<u8>, value: i64) {
    out.push(b'i');
    out.extend_from_slice(value.to_string().as_bytes());
    out.push(b'e');
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn resolve_output(input: &Path, name: &str, output: Option<&Path>) -> Result<PathBuf, CreateError> {
    let path = match output {
        Some(output) if output.is_dir() => output.join(format!("{name}.torrent")),
        Some(output) => output.to_path_buf(),
        None => std::env::current_dir()
            .map_err(|source| CreateError::Io {
                path: PathBuf::from("."),
                source,
            })?
            .join(format!("{name}.torrent")),
    };
    if path.file_name().is_none() {
        return Err(CreateError::InvalidOutput(path));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            return Err(CreateError::InvalidOutput(path));
        }
    }
    if let (Ok(output), Ok(input)) = (fs::canonicalize(&path), fs::canonicalize(input)) {
        if output == input {
            return Err(CreateError::InvalidOutput(path));
        }
    }
    Ok(path)
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), CreateError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("torrent");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = parent.join(format!(".{file_name}.{}.{}.tmp", std::process::id(), nanos));

    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();

    if let Err(source) = result {
        let _ = fs::remove_file(&temporary);
        return Err(CreateError::Write {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_piece_length_suffixes() {
        assert_eq!(parse_piece_length("262144").unwrap(), 262_144);
        assert_eq!(parse_piece_length("256KiB").unwrap(), 262_144);
        assert_eq!(parse_piece_length("256 kib").unwrap(), 262_144);
        assert_eq!(parse_piece_length("16k").unwrap(), 16_384);
        assert_eq!(parse_piece_length("1MiB").unwrap(), 1_048_576);
        assert!(parse_piece_length("").is_err());
        assert!(parse_piece_length("abc").is_err());
        assert!(parse_piece_length("1024").is_err());
        assert!(parse_piece_length("32MiB").is_err());
        assert!(parse_piece_length("99999999999999999999999").is_err());
    }

    #[test]
    fn rejects_unsafe_components() {
        assert!(validate_component("ok").is_ok());
        for component in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(
                validate_component(component).is_err(),
                "{component:?} must be rejected"
            );
        }
    }
}
