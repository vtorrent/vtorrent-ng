//! Disk I/O for the torrent engine: piece persistence, resume checkpoints,
//! and on-disk verification.

use crate::engine::FileLayout;
use crate::metainfo::Metainfo;
use crate::scheduler::PieceTracker;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

pub fn resume_file_path(
    download_dir: &std::path::Path,
    info_hash: &[u8; 20],
) -> std::path::PathBuf {
    download_dir.join(format!("{}.vtorrent", hex::encode(info_hash)))
}

/// Verify a piece's bytes on disk hash to the expected SHA1. Used to validate
/// resume bitfields: stale bits must not mark missing/corrupt data as had.
pub async fn piece_on_disk_matches(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
    piece_index: u32,
) -> bool {
    let Some(data) = read_piece_from_disk(metainfo, download_dir, piece_index).await else {
        return false;
    };
    if data.len() != piece_length(metainfo, piece_index) as usize {
        return false;
    }
    match metainfo.pieces.get(piece_index as usize) {
        Some(expected) => {
            use sha1::{Digest as _, Sha1};
            let computed: [u8; 20] = Sha1::digest(&data).into();
            &computed == expected
        }
        None => false,
    }
}

/// Move a complete torrent's payload to another directory, then verify every
/// piece at the destination. The source is removed only after a copy has been
/// verified; a same-filesystem rename is verified in place and rolled back on
/// failure.
pub async fn move_completed_torrent(
    metainfo: &Metainfo,
    old_download_dir: &std::path::Path,
    new_download_dir: &std::path::Path,
) -> Result<(), String> {
    move_completed_torrent_inner(metainfo, old_download_dir, new_download_dir, false).await
}

async fn move_completed_torrent_inner(
    metainfo: &Metainfo,
    old_download_dir: &std::path::Path,
    new_download_dir: &std::path::Path,
    force_copy: bool,
) -> Result<(), String> {
    if !old_download_dir.is_absolute() || !new_download_dir.is_absolute() {
        return Err("source and destination directories must be absolute".into());
    }
    if metainfo.piece_count == 0 {
        return Err("torrent has no pieces".into());
    }
    let old_dir = tokio::fs::canonicalize(old_download_dir)
        .await
        .map_err(|error| format!("could not resolve the source directory: {error}"))?;
    let old_base = torrent_base(&old_dir, metainfo, false)
        .await
        .ok_or_else(|| "torrent source directory is missing or unsafe".to_string())?;
    let old_payload = if metainfo.single_file {
        old_base.join(&metainfo.name)
    } else {
        old_base.clone()
    };
    let metadata = tokio::fs::symlink_metadata(&old_payload)
        .await
        .map_err(|error| format!("torrent payload is missing: {error}"))?;
    if metadata.file_type().is_symlink()
        || (metainfo.single_file && !metadata.is_file())
        || (!metainfo.single_file && !metadata.is_dir())
    {
        return Err("torrent payload has an unsafe file type".into());
    }

    let old_marker = marker_path(&old_base, metainfo);
    let expected_marker = marker_value(&metainfo.info_hash);
    match read_marker(&old_marker).await {
        Ok(value) if value == expected_marker => {}
        _ => return Err("torrent data is not owned by this info hash; refusing to move".into()),
    }

    tokio::fs::create_dir_all(new_download_dir)
        .await
        .map_err(|error| format!("could not create the destination directory: {error}"))?;
    let new_dir = tokio::fs::canonicalize(new_download_dir)
        .await
        .map_err(|error| format!("could not resolve the destination directory: {error}"))?;
    if new_dir == old_dir {
        return Err("source and destination are the same directory".into());
    }
    if !metainfo.single_file && new_dir.starts_with(&old_payload) {
        return Err("cannot move a torrent directory into itself".into());
    }
    let new_payload = new_dir.join(&metainfo.name);
    let new_marker = marker_path(&new_dir, metainfo);
    let new_resume = resume_file_path(&new_dir, &metainfo.info_hash);
    if tokio::fs::try_exists(&new_payload).await.unwrap_or(true) {
        return Err(format!(
            "destination already exists: {}",
            new_payload.display()
        ));
    }
    if metainfo.single_file && tokio::fs::try_exists(&new_marker).await.unwrap_or(true) {
        return Err("destination ownership marker already exists".into());
    }

    let old_resume = resume_file_path(&old_dir, &metainfo.info_hash);
    let resume = match tokio::fs::symlink_metadata(&old_resume).await {
        Ok(metadata) if metadata.is_file() && metadata.len() <= 4 * 1024 * 1024 => {
            tokio::fs::read(&old_resume).await.ok()
        }
        Ok(_) => {
            tracing::warn!(
                path = %old_resume.display(),
                "Ignoring an oversized or unsafe resume file while moving a torrent"
            );
            None
        }
        Err(_) => None,
    };

    if !force_copy {
        match tokio::fs::rename(&old_payload, &new_payload).await {
            Ok(()) => {
                if !verify_moved_payload(metainfo, &new_dir).await {
                    return Err(match tokio::fs::rename(&new_payload, &old_payload).await {
                        Ok(()) => "moved data failed SHA-1 verification; source restored".into(),
                        Err(rollback) => format!(
                            "moved data failed SHA-1 verification and could not be restored to the source: {rollback}"
                        ),
                    });
                }
                if metainfo.single_file
                    && !ensure_torrent_marker(&new_dir, &new_marker, metainfo, false).await
                {
                    return Err(match tokio::fs::rename(&new_payload, &old_payload).await {
                        Ok(()) => "could not write the destination ownership marker; source restored"
                            .into(),
                        Err(rollback) => format!(
                            "could not write the destination ownership marker and could not restore the source: {rollback}"
                        ),
                    });
                }
                if let Some(bytes) = resume.as_deref() {
                    if let Err(error) = write_resume_copy(&new_resume, bytes).await {
                        tracing::warn!(
                            path = %new_resume.display(),
                            "Could not move the resume bitfield: {error}"
                        );
                    }
                }
                if metainfo.single_file {
                    let _ = tokio::fs::remove_file(&old_marker).await;
                }
                let _ = tokio::fs::remove_file(&old_resume).await;
                return Ok(());
            }
            Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {}
            Err(error) => {
                return Err(format!("could not move the torrent payload: {error}"));
            }
        }
    }

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staging = new_dir.join(format!(
        ".vtorrent-move-{}-{stamp}",
        hex::encode(metainfo.info_hash)
    ));
    tokio::fs::create_dir(&staging)
        .await
        .map_err(|error| format!("could not create the move staging directory: {error}"))?;
    let staged_payload = staging.join(&metainfo.name);
    let copy_result = {
        let source = old_payload.clone();
        let target = staged_payload.clone();
        tokio::task::spawn_blocking(move || copy_tree_blocking(&source, &target)).await
    };
    match copy_result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let _ = tokio::fs::remove_dir_all(&staging).await;
            return Err(format!("could not copy the torrent payload: {error}"));
        }
        Err(error) => {
            let _ = tokio::fs::remove_dir_all(&staging).await;
            return Err(format!("could not run the torrent copy: {error}"));
        }
    }
    if !verify_moved_payload(metainfo, &staging).await {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err("copied data failed SHA-1 verification; source left untouched".into());
    }
    if metainfo.single_file
        && !ensure_torrent_marker(&staging, &marker_path(&staging, metainfo), metainfo, false).await
    {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err("could not write the staged ownership marker".into());
    }
    if let Some(bytes) = resume.as_deref() {
        if let Err(error) =
            write_resume_copy(&resume_file_path(&staging, &metainfo.info_hash), bytes).await
        {
            let _ = tokio::fs::remove_dir_all(&staging).await;
            return Err(format!("could not write the staged resume file: {error}"));
        }
    }
    if let Err(error) = tokio::fs::rename(&staged_payload, &new_payload).await {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(format!("could not promote the moved payload: {error}"));
    }
    if metainfo.single_file {
        let staged_marker = marker_path(&staging, metainfo);
        if let Err(error) = tokio::fs::rename(&staged_marker, &new_marker).await {
            let _ = tokio::fs::remove_dir_all(&new_payload).await;
            let _ = tokio::fs::remove_dir_all(&staging).await;
            return Err(format!("could not promote the ownership marker: {error}"));
        }
    }
    if resume.is_some() {
        let staged_resume = resume_file_path(&staging, &metainfo.info_hash);
        if let Err(error) = tokio::fs::rename(&staged_resume, &new_resume).await {
            tracing::warn!(
                path = %new_resume.display(),
                "Could not promote the resume bitfield: {error}"
            );
        }
    }
    let _ = tokio::fs::remove_dir(&staging).await;

    if metainfo.single_file {
        if let Err(error) = tokio::fs::remove_file(&old_payload).await {
            tracing::warn!(
                path = %old_payload.display(),
                "Moved torrent data but could not remove the source file: {error}"
            );
        }
        let _ = tokio::fs::remove_file(&old_marker).await;
    } else if let Err(error) = tokio::fs::remove_dir_all(&old_payload).await {
        tracing::warn!(
            path = %old_payload.display(),
            "Moved torrent data but could not remove the source directory: {error}"
        );
    }
    let _ = tokio::fs::remove_file(&old_resume).await;
    Ok(())
}

async fn verify_moved_payload(metainfo: &Metainfo, download_dir: &std::path::Path) -> bool {
    for index in 0..metainfo.piece_count {
        if !piece_on_disk_matches(metainfo, download_dir, index).await {
            return false;
        }
    }
    true
}

async fn write_resume_copy(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path).await?;
    file.write_all(bytes).await?;
    file.sync_all().await
}

fn copy_tree_blocking(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        return Err(std::io::Error::other(
            "refusing to move a torrent payload containing a symlink",
        ));
    }
    if metadata.is_dir() {
        std::fs::create_dir_all(target)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            if entry.file_type()?.is_symlink() {
                return Err(std::io::Error::other(
                    "refusing to move a torrent payload containing a symlink",
                ));
            }
            copy_tree_blocking(&entry.path(), &target.join(entry.file_name()))?;
        }
        Ok(())
    } else if metadata.is_file() {
        std::fs::copy(source, target)?;
        Ok(())
    } else {
        Err(std::io::Error::other(
            "refusing to move a torrent payload containing a special file",
        ))
    }
}

/// The length of a piece (the last piece may be shorter).
///
/// Returns 0 for an out-of-range index or when the offset would overflow, so
/// a peer-supplied `Piece` index can never panic the task under
/// `overflow-checks`.
pub fn piece_length(metainfo: &Metainfo, index: u32) -> u64 {
    let Some(start) = (index as u64).checked_mul(metainfo.piece_length) else {
        return 0;
    };
    if start >= metainfo.total_size {
        return 0;
    }
    let remaining = metainfo.total_size - start;
    remaining.min(metainfo.piece_length)
}

/// Write a verified piece's data to the correct file(s) on disk.
///
/// Returns `false` if any segment could not be written (open, seek, or write
/// failure — disk full, permissions, IO error). The caller must NOT mark the
/// piece as had when this fails, otherwise the download is permanently
/// corrupted: the hole is never re-requested and gets served to peers.
async fn prepare_piece_write(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    // The torrent name is also untrusted and must not escape the download dir.
    let base = torrent_base(download_dir, metainfo, true).await?;
    let marker = marker_path(&base, metainfo);
    if metainfo.single_file {
        let target = base.join(&metainfo.name);
        let expected = marker_value(&metainfo.info_hash);
        let owned = marker_matches_or_absent(&marker, &expected)
            .await
            .unwrap_or(false);
        if !owned && tokio::fs::symlink_metadata(&target).await.is_ok() {
            tracing::warn!(
                "Refusing to overwrite unowned single-file torrent data {}; explicit verified adoption is required",
                target.display()
            );
            return None;
        }
    }
    if !ensure_torrent_marker(&base, &marker, metainfo, !metainfo.single_file).await {
        return None;
    }
    Some(base)
}

/// Write a verified piece directly from its ordered block slices.
///
/// Unlike assembling a contiguous piece buffer and cloning each file segment,
/// this streams the existing block buffers into one buffered writer per file
/// segment, so the assembly budget continues to cover the only retained copy
/// of the piece data while the write is in flight.
pub async fn write_piece_blocks_to_disk(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
    piece_index: u32,
    blocks: &[(u32, &[u8])],
) -> bool {
    let layout = FileLayout::new(&metainfo.files, metainfo.piece_length);
    let piece_len = piece_length(metainfo, piece_index);
    if piece_len == 0 {
        return false;
    }
    let mut expected_begin = 0u64;
    for &(begin, data) in blocks {
        if data.is_empty() || begin as u64 != expected_begin {
            return false;
        }
        let Some(end) = expected_begin.checked_add(data.len() as u64) else {
            return false;
        };
        expected_begin = end;
    }
    if expected_begin != piece_len {
        return false;
    }
    let Some(base) = prepare_piece_write(metainfo, download_dir).await else {
        return false;
    };
    let mut block_index = 0usize;
    let mut data_offset = 0u64;
    for (file_index, file_offset, byte_count) in layout.piece_segment_ranges(piece_index, piece_len)
    {
        let segment_start = data_offset;
        let segment_end = data_offset.saturating_add(byte_count);
        data_offset = segment_end;
        let file = &metainfo.files[file_index];
        let Some(path) = safe_file_path(&base, &file.path, true).await else {
            return false;
        };
        let write_result = write_block_segment(
            &path,
            file_offset,
            segment_start,
            segment_end,
            blocks,
            &mut block_index,
        )
        .await;
        if let Err(e) = write_result {
            tracing::error!(
                "Piece {}: writing {:?} failed: {} — piece will be re-requested",
                piece_index,
                path,
                e
            );
            return false;
        }
    }
    data_offset == piece_len
}

async fn write_block_segment(
    path: &std::path::Path,
    file_offset: u64,
    mut cursor: u64,
    segment_end: u64,
    blocks: &[(u32, &[u8])],
    block_index: &mut usize,
) -> std::io::Result<()> {
    use tokio::io::AsyncSeekExt;
    let mut options = tokio::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    let mut file = options.open(path).await?;
    file.seek(std::io::SeekFrom::Start(file_offset)).await?;
    let mut writer = tokio::io::BufWriter::with_capacity(256 * 1024, file);
    while cursor < segment_end {
        let Some(&(begin, data)) = blocks.get(*block_index) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "piece blocks ended before the segment",
            ));
        };
        let block_start = begin as u64;
        let block_end = block_start + data.len() as u64;
        if cursor < block_start || cursor >= block_end {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "piece blocks do not cover the segment",
            ));
        }
        let start = (cursor - block_start) as usize;
        let take = ((block_end.min(segment_end) - cursor) as usize).min(data.len() - start);
        if take == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "zero-length piece block slice",
            ));
        }
        writer.write_all(&data[start..start + take]).await?;
        cursor += take as u64;
        if cursor == block_end {
            *block_index += 1;
        }
    }
    writer.flush().await
}

pub async fn write_piece_to_disk(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
    piece_index: u32,
    piece_data: &[u8],
) -> bool {
    let layout = FileLayout::new(&metainfo.files, metainfo.piece_length);
    let Some(base) = prepare_piece_write(metainfo, download_dir).await else {
        return false;
    };
    let mut all_ok = true;
    for (file_index, file_offset, bytes) in layout.piece_segments(piece_index, piece_data) {
        let file = &metainfo.files[file_index];
        // Resolve and create the parent with no symlink components; the final
        // open also uses O_NOFOLLOW on Unix.
        let Some(path) = safe_file_path(&base, &file.path, true).await else {
            all_ok = false;
            continue;
        };
        use tokio::io::AsyncSeekExt;
        let write_result: std::result::Result<(), std::io::Error> = async {
            let mut options = tokio::fs::OpenOptions::new();
            options.create(true).truncate(false).write(true);
            #[cfg(unix)]
            options.custom_flags(libc::O_NOFOLLOW);
            let mut f = options.open(&path).await?;
            f.seek(std::io::SeekFrom::Start(file_offset)).await?;
            f.write_all(&bytes).await?;
            f.flush().await?;
            Ok(())
        }
        .await;
        if let Err(e) = write_result {
            tracing::error!(
                "Piece {}: writing {:?} failed: {} — piece will be re-requested",
                piece_index,
                path,
                e
            );
            all_ok = false;
        }
    }
    all_ok
}

/// Result of copying verified pieces into a fresh managed download directory.
pub struct PartialMigration {
    pub copied_pieces: u32,
    pub missing_pieces: u32,
}

/// Copy only verified legacy pieces into a new directory without modifying the source.
#[cfg(target_os = "linux")]
pub async fn migrate_partial_torrent(
    metainfo: &Metainfo,
    source: &std::path::Path,
    target: &std::path::Path,
) -> std::io::Result<PartialMigration> {
    use sha1::{Digest, Sha1};
    use std::os::unix::ffi::OsStrExt;
    let invalid =
        || std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid torrent metainfo");
    if metainfo.piece_length == 0
        || metainfo.piece_length > 16 * 1024 * 1024
        || metainfo.total_size == 0
        || metainfo.piece_count == 0
        || metainfo.piece_count > 1_000_000
        || metainfo.pieces.len() != metainfo.piece_count as usize
        || metainfo
            .total_size
            .checked_add(metainfo.piece_length - 1)
            .map(|n| n / metainfo.piece_length)
            != Some(u64::from(metainfo.piece_count))
        || metainfo
            .files
            .iter()
            .try_fold(0u64, |total, file| total.checked_add(file.length))
            != Some(metainfo.total_size)
    {
        return Err(invalid());
    }
    if std::fs::symlink_metadata(source)?.file_type().is_symlink() {
        return Err(std::io::Error::other(
            "source directory must not be a symlink",
        ));
    }
    let source = std::fs::canonicalize(source)?;
    if metainfo.single_file {
        // The CLI and desktop pass the new download directory. The file is
        // installed at <download-dir>/<name>, unlike a multi-file root.
        let target_dir = match std::fs::symlink_metadata(target) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(std::io::Error::other(
                    "destination must be a non-symlink directory",
                ))
            }
            Ok(_) => std::fs::canonicalize(target)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(target)?;
                std::fs::canonicalize(target)?
            }
            Err(error) => return Err(error),
        };
        let target_file = target_dir.join(&metainfo.name);
        if target_file.starts_with(&source) {
            return Err(std::io::Error::other(
                "source and destination must be separate directories",
            ));
        }
        return migrate_single_file_partial(metainfo, &source, &target_dir, &target_file).await;
    }
    let parent = std::fs::canonicalize(target.parent().ok_or_else(invalid)?)?;
    let name = target.file_name().ok_or_else(invalid)?;
    let target = parent.join(name);
    if target.starts_with(&source) || source.starts_with(&target) {
        return Err(std::io::Error::other(
            "source and destination must be separate directories",
        ));
    }
    let stage = parent.join(format!(".vtorrent-migration-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&stage)?;
    let result = async {
        let base = safe_directory(&stage, std::slice::from_ref(&metainfo.name), true)
            .await
            .ok_or_else(invalid)?;
        let marker = marker_path(&base, metainfo);
        if !ensure_torrent_marker(&base, &marker, metainfo, true).await {
            return Err(invalid());
        }
        let mut tracker = crate::scheduler::PieceTracker::new(metainfo.piece_count);
        let mut copied = 0u32;
        for index in 0..metainfo.piece_count {
            if let Some(data) = read_piece_from_disk(metainfo, &source, index).await {
                if data.len() == piece_length(metainfo, index) as usize
                    && <[u8; 20]>::from(Sha1::digest(&data)) == metainfo.pieces[index as usize]
                {
                    if !write_piece_to_disk(metainfo, &stage, index, &data).await {
                        return Err(std::io::Error::other("failed to write verified piece"));
                    }
                    tracker.mark_have(index);
                    copied += 1;
                }
            }
        }
        let resume = resume_file_path(&stage, &metainfo.info_hash);
        let mut file = tokio::fs::File::create(&resume).await?;
        file.write_all(&tracker.serialize_have_bitfield()).await?;
        file.sync_all().await?;
        for index in 0..metainfo.piece_count {
            if tracker.has_piece(index) && !piece_on_disk_matches(metainfo, &stage, index).await {
                return Err(std::io::Error::other("copied piece failed verification"));
            }
        }
        let source_name =
            std::ffi::CString::new(stage.as_os_str().as_bytes()).map_err(|_| invalid())?;
        let target_name =
            std::ffi::CString::new(target.as_os_str().as_bytes()).map_err(|_| invalid())?;
        // RENAME_NOREPLACE prevents an existing destination from being replaced even under a race.
        let status = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                source_name.as_ptr(),
                libc::AT_FDCWD,
                target_name.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if status != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(PartialMigration {
            copied_pieces: copied,
            missing_pieces: metainfo.piece_count - copied,
        })
    }
    .await;
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&stage);
    }
    result
}

/// Copy verified pieces of a single-file legacy download into a fresh file in
/// the new download directory. The target is the file itself, so the staged
/// file is renamed with `RENAME_NOREPLACE` rather than moving a directory.
#[cfg(target_os = "linux")]
async fn migrate_single_file_partial(
    metainfo: &Metainfo,
    source: &std::path::Path,
    parent: &std::path::Path,
    target: &std::path::Path,
) -> std::io::Result<PartialMigration> {
    use sha1::{Digest, Sha1};
    use std::os::unix::ffi::OsStrExt;
    let invalid =
        || std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid torrent metainfo");
    if target.file_name() != Some(std::ffi::OsStr::new(&metainfo.name)) {
        return Err(invalid());
    }
    // Standard legacy layout: <source>/<name>. The old vTorrent layout was
    // <source>/<name>/<name>; accept both without following symlinks.
    let standard = source.join(&metainfo.name);
    let old_layout = standard.join(&metainfo.name);
    let source_base = match std::fs::symlink_metadata(&standard) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => source.to_path_buf(),
        _ => match std::fs::symlink_metadata(&old_layout) {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => standard,
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "single-file source data was not found",
                ))
            }
        },
    };
    let stage = parent.join(format!(".vtorrent-migration-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&stage)?;
    let resume = resume_file_path(parent, &metainfo.info_hash);
    let marker = marker_path(parent, metainfo);
    let marker_existed = tokio::fs::try_exists(&marker).await.unwrap_or(false);
    let resume_existed = tokio::fs::try_exists(&resume).await.unwrap_or(false);
    let result = async {
        let mut tracker = crate::scheduler::PieceTracker::new(metainfo.piece_count);
        let mut copied = 0u32;
        for index in 0..metainfo.piece_count {
            if let Some(data) = read_piece_from_disk(metainfo, &source_base, index).await {
                if data.len() == piece_length(metainfo, index) as usize
                    && <[u8; 20]>::from(Sha1::digest(&data)) == metainfo.pieces[index as usize]
                {
                    if !write_piece_to_disk(metainfo, &stage, index, &data).await {
                        return Err(std::io::Error::other("failed to write verified piece"));
                    }
                    tracker.mark_have(index);
                    copied += 1;
                }
            }
        }
        let staged_file = stage.join(&metainfo.name);
        if !tokio::fs::try_exists(&staged_file).await.unwrap_or(false) {
            // No usable pieces: install an empty file and an all-missing
            // resume so the engine can download into the managed target.
            tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&staged_file)
                .await?;
        }
        for index in 0..metainfo.piece_count {
            if tracker.has_piece(index) && !piece_on_disk_matches(metainfo, &stage, index).await {
                return Err(std::io::Error::other("copied piece failed verification"));
            }
        }
        let source_name =
            std::ffi::CString::new(staged_file.as_os_str().as_bytes()).map_err(|_| invalid())?;
        let target_name =
            std::ffi::CString::new(target.as_os_str().as_bytes()).map_err(|_| invalid())?;
        // RENAME_NOREPLACE prevents an existing target file from being replaced.
        let status = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                source_name.as_ptr(),
                libc::AT_FDCWD,
                target_name.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if status != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // The target is installed; create metadata only now. create_new avoids
        // clobbering a resume/marker left by an unrelated earlier attempt.
        let resume_result = async {
            let mut options = tokio::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            options.custom_flags(libc::O_NOFOLLOW);
            let mut file = options.open(&resume).await?;
            file.write_all(&tracker.serialize_have_bitfield()).await?;
            file.sync_all().await
        }
        .await;
        if let Err(error) = resume_result {
            let _ = tokio::fs::remove_file(target).await;
            return Err(error);
        }
        if !ensure_torrent_marker(parent, &marker, metainfo, false).await {
            let _ = tokio::fs::remove_file(&resume).await;
            let _ = tokio::fs::remove_file(target).await;
            return Err(invalid());
        }
        Ok(PartialMigration {
            copied_pieces: copied,
            missing_pieces: metainfo.piece_count - copied,
        })
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&stage).await;
    if result.is_err() {
        if !resume_existed {
            let _ = tokio::fs::remove_file(&resume).await;
        }
        if !marker_existed {
            let _ = tokio::fs::remove_file(&marker).await;
        }
    }
    result
}

/// Partial migration is unavailable without an atomic no-replace directory rename.
#[cfg(not(target_os = "linux"))]
pub async fn migrate_partial_torrent(
    _: &Metainfo,
    _: &std::path::Path,
    _: &std::path::Path,
) -> std::io::Result<PartialMigration> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "partial migration requires Linux renameat2",
    ))
}

/// Read a complete piece back from disk so it can be served to peers.
///
/// This is the inverse of `write_piece_to_disk`: it opens each file touched by
/// the piece and reads the bytes back, reassembling the full piece.
pub async fn read_piece_from_disk(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
    piece_index: u32,
) -> Option<Vec<u8>> {
    let layout = FileLayout::new(&metainfo.files, metainfo.piece_length);
    let base = torrent_base(download_dir, metainfo, false).await?;
    let piece_len = piece_length(metainfo, piece_index);
    let mut out = Vec::with_capacity(piece_len as usize);
    for (file_index, file_offset, byte_count) in layout.piece_segment_ranges(piece_index, piece_len)
    {
        let file = &metainfo.files[file_index];
        let path = safe_file_path(&base, &file.path, false).await?;
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let mut options = tokio::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        options.custom_flags(libc::O_NOFOLLOW);
        let mut f = options.open(&path).await.ok()?;
        let _ = f.seek(std::io::SeekFrom::Start(file_offset)).await;
        let mut buf = vec![0u8; byte_count as usize];
        f.read_exact(&mut buf).await.ok()?;
        out.extend_from_slice(&buf);
    }
    Some(out)
}

/// Read one byte range of a piece, without materialising the whole piece.
///
/// The caller must have verified the piece first. This keeps block serving
/// proportional to the requested block instead of re-reading a multi-megabyte
/// piece for every 16 KiB request.
pub async fn read_block_from_disk(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
    piece_index: u32,
    begin: u32,
    length: u32,
) -> Option<Vec<u8>> {
    if length == 0 {
        return None;
    }
    let layout = FileLayout::new(&metainfo.files, metainfo.piece_length);
    let base = torrent_base(download_dir, metainfo, false).await?;
    let piece_len = piece_length(metainfo, piece_index);
    let block_start = begin as u64;
    let block_end = block_start.checked_add(length as u64)?;
    if block_end > piece_len {
        return None;
    }
    let mut out = Vec::with_capacity(length as usize);
    let mut cursor = 0u64;
    for (file_index, file_offset, byte_count) in layout.piece_segment_ranges(piece_index, piece_len)
    {
        let segment_start = cursor;
        let segment_end = cursor.checked_add(byte_count)?;
        cursor = segment_end;
        let want_start = block_start.max(segment_start);
        let want_end = block_end.min(segment_end);
        if want_start >= want_end {
            continue;
        }
        let offset = file_offset.checked_add(want_start - segment_start)?;
        let count = (want_end - want_start) as usize;
        let file = &metainfo.files[file_index];
        let path = safe_file_path(&base, &file.path, false).await?;
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let mut options = tokio::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        options.custom_flags(libc::O_NOFOLLOW);
        let mut f = options.open(&path).await.ok()?;
        if f.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
            return None;
        }
        let mut buf = vec![0u8; count];
        f.read_exact(&mut buf).await.ok()?;
        out.extend_from_slice(&buf);
    }
    (out.len() == length as usize).then_some(out)
}

async fn safe_directory(
    base: &std::path::Path,
    components: &[String],
    create: bool,
) -> Option<std::path::PathBuf> {
    let base = tokio::fs::canonicalize(base).await.ok()?;
    let mut current = base.clone();
    for component in components {
        if !valid_component(component) {
            return None;
        }
        current.push(component);
        match tokio::fs::symlink_metadata(&current).await {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => return None,
            Ok(_) => {}
            Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => {
                tokio::fs::create_dir(&current).await.ok()?;
            }
            Err(_) => return None,
        }
    }
    let current = tokio::fs::canonicalize(&current).await.ok()?;
    current.starts_with(&base).then_some(current)
}

async fn safe_file_path(
    base: &std::path::Path,
    components: &[String],
    create: bool,
) -> Option<std::path::PathBuf> {
    let (name, parents) = components.split_last()?;
    if !valid_component(name) || name == ".vtorrent-torrent" {
        return None;
    }
    let parent = safe_directory(base, parents, create).await?;
    let path = parent.join(name);
    if let Ok(metadata) = tokio::fs::symlink_metadata(&path).await {
        if metadata.file_type().is_symlink() || metadata.is_dir() {
            return None;
        }
    }
    Some(path)
}

fn marker_value(info_hash: &[u8; 20]) -> String {
    format!("v1:{}\n", hex::encode(info_hash))
}

async fn read_marker(path: &std::path::Path) -> std::io::Result<String> {
    use tokio::io::AsyncReadExt;
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    let mut file = options.open(path).await?;
    if file.metadata().await?.len() > 128 {
        return Err(std::io::Error::other(
            "torrent ownership marker is too large",
        ));
    }
    let mut value = String::new();
    file.read_to_string(&mut value).await?;
    Ok(value)
}

/// Resolve the directory that holds the torrent's files. Multi-file torrents
/// use `name` as their root directory; a single-file torrent has no root
/// directory and its file lives directly under the download directory.
async fn torrent_base(
    download_dir: &std::path::Path,
    metainfo: &Metainfo,
    create: bool,
) -> Option<std::path::PathBuf> {
    if metainfo.single_file {
        if create {
            tokio::fs::create_dir_all(download_dir).await.ok()?;
        }
        tokio::fs::canonicalize(download_dir).await.ok()
    } else {
        safe_directory(download_dir, std::slice::from_ref(&metainfo.name), create).await
    }
}

/// The ownership marker is inside the torrent root for multi-file torrents and
/// a per-info-hash sidecar for single-file torrents, which share the download
/// directory with other files.
fn marker_path(base: &std::path::Path, metainfo: &Metainfo) -> std::path::PathBuf {
    if metainfo.single_file {
        base.join(format!(
            ".vtorrent-torrent-{}",
            hex::encode(metainfo.info_hash)
        ))
    } else {
        base.join(".vtorrent-torrent")
    }
}

/// Read an existing ownership marker, waiting briefly for a concurrent writer
/// that created the file but has not finished writing and syncing its value.
/// Returns `None` only when the marker is absent.
async fn marker_matches_or_absent(marker: &std::path::Path, expected: &str) -> Option<bool> {
    let mut existed = false;
    for attempt in 0..40 {
        match read_marker(marker).await {
            Ok(value) => {
                existed = true;
                if value == expected {
                    return Some(true);
                }
                if !value.is_empty() && !expected.starts_with(&value) {
                    return Some(false);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !existed => {
                return None;
            }
            Err(_) => return Some(false),
        }
        if attempt < 39 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
    existed.then_some(false)
}

async fn ensure_torrent_marker(
    base: &std::path::Path,
    marker: &std::path::Path,
    metainfo: &Metainfo,
    refuse_nonempty: bool,
) -> bool {
    let expected = marker_value(&metainfo.info_hash);
    if let Some(matched) = marker_matches_or_absent(marker, &expected).await {
        return matched;
    }
    if refuse_nonempty
        && base
            .read_dir()
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(true)
    {
        tracing::warn!(
            "Refusing unowned torrent directory {}; explicit verified adoption is required",
            base.display()
        );
        return false;
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    match options.open(marker).await {
        Ok(mut file) => {
            file.write_all(expected.as_bytes()).await.is_ok() && file.sync_all().await.is_ok()
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            marker_matches_or_absent(marker, &expected)
                .await
                .unwrap_or(false)
        }
        Err(_) => false,
    }
}

/// Check for reusable data before starting the engine. Stop between piece
/// reads, never in the middle of a marker or resume-file write.
pub async fn adopt_for_download(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
    cancel: &CancellationToken,
) -> std::io::Result<u32> {
    adopt_for_download_observed(metainfo, download_dir, cancel, &|_| {}).await
}

/// Same adoption path with an observation callback after each verified piece.
#[doc(hidden)]
pub async fn adopt_for_download_observed<F: Fn(u32) + Send + Sync>(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
    cancel: &CancellationToken,
    after_piece: &F,
) -> std::io::Result<u32> {
    match adopt_complete(metainfo, download_dir, cancel, after_piece).await {
        Ok(()) => Ok(metainfo.piece_count),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            match adopt_owned_pieces(metainfo, download_dir, cancel, after_piece).await? {
                0 => adopt_unowned_pieces(metainfo, download_dir, cancel, after_piece).await,
                verified => Ok(verified),
            }
        }
        Err(error) => Err(error),
    }
}

fn check_cancelled(cancel: &CancellationToken) -> std::io::Result<()> {
    if cancel.is_cancelled() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

/// Adopt a complete legacy download only after verifying every torrent piece.
pub async fn adopt_existing_torrent(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
) -> std::io::Result<()> {
    adopt_complete(metainfo, download_dir, &CancellationToken::new(), &|_| {}).await
}

async fn adopt_complete<F: Fn(u32) + Send + Sync>(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
    cancel: &CancellationToken,
    after_piece: &F,
) -> std::io::Result<()> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "existing torrent data is incomplete, mismatched, or unsafe",
        )
    };
    if metainfo.piece_length == 0
        || metainfo.piece_length > 16 * 1024 * 1024
        || metainfo.total_size == 0
        || metainfo.piece_count == 0
        || metainfo.piece_count > 1_000_000
        || metainfo.pieces.len() != metainfo.piece_count as usize
        || metainfo
            .total_size
            .checked_add(metainfo.piece_length - 1)
            .map(|n| n / metainfo.piece_length)
            != Some(u64::from(metainfo.piece_count))
        || metainfo
            .files
            .iter()
            .try_fold(0u64, |total, file| total.checked_add(file.length))
            != Some(metainfo.total_size)
    {
        return Err(invalid());
    }
    let base = torrent_base(download_dir, metainfo, false)
        .await
        .ok_or_else(invalid)?;
    for piece in 0..metainfo.piece_count {
        check_cancelled(cancel)?;
        if !piece_on_disk_matches(metainfo, download_dir, piece).await {
            return Err(invalid());
        }
        after_piece(piece);
    }
    check_cancelled(cancel)?;
    let marker = marker_path(&base, metainfo);
    match read_marker(&marker).await {
        Ok(value) if value == marker_value(&metainfo.info_hash) => return Ok(()),
        Ok(value) if value == "vtorrent\n" => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(invalid()),
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    let mut file = options.open(&marker).await?;
    file.write_all(marker_value(&metainfo.info_hash).as_bytes())
        .await?;
    file.sync_all().await?;
    // The adopt marker only guards the torrent directory. The engine resumes
    // from the bitfield at the download root, so adoption must create it too;
    // otherwise a verified complete torrent is downloaded again.
    let mut tracker = PieceTracker::new(metainfo.piece_count);
    for index in 0..metainfo.piece_count {
        tracker.mark_have(index);
    }
    let resume_path = resume_file_path(download_dir, &metainfo.info_hash);
    let mut resume_options = tokio::fs::OpenOptions::new();
    resume_options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    resume_options.custom_flags(libc::O_NOFOLLOW);
    let mut resume_file = resume_options.open(&resume_path).await?;
    resume_file
        .write_all(&tracker.serialize_have_bitfield())
        .await?;
    resume_file.sync_all().await
}

/// Adopt the verified pieces of an incomplete directory download. Returns the
/// number of pieces marked as have; zero means there was no usable data.
pub async fn adopt_partial_torrent(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
) -> std::io::Result<u32> {
    adopt_owned_pieces(metainfo, download_dir, &CancellationToken::new(), &|_| {}).await
}

async fn adopt_owned_pieces<F: Fn(u32) + Send + Sync>(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
    cancel: &CancellationToken,
    after_piece: &F,
) -> std::io::Result<u32> {
    let Some(tracker) = verified_owned_pieces(metainfo, download_dir, cancel, after_piece).await?
    else {
        return Ok(0);
    };
    let verified = tracker.have_count() as u32;
    if verified == 0 {
        return Ok(0);
    }
    let resume_path = resume_file_path(download_dir, &metainfo.info_hash);
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    let mut file = options.open(&resume_path).await?;
    file.write_all(&tracker.serialize_have_bitfield()).await?;
    file.sync_all().await?;
    Ok(verified)
}

pub(crate) async fn verified_owned_pieces<F: Fn(u32) + Send + Sync>(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
    cancel: &CancellationToken,
    after_piece: &F,
) -> std::io::Result<Option<PieceTracker>> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "existing torrent data is incomplete, mismatched, or unsafe",
        )
    };
    if metainfo.piece_length == 0
        || metainfo.piece_length > 16 * 1024 * 1024
        || metainfo.total_size == 0
        || metainfo.piece_count == 0
        || metainfo.piece_count > 1_000_000
        || metainfo.pieces.len() != metainfo.piece_count as usize
        || metainfo
            .total_size
            .checked_add(metainfo.piece_length - 1)
            .map(|n| n / metainfo.piece_length)
            != Some(u64::from(metainfo.piece_count))
        || metainfo
            .files
            .iter()
            .try_fold(0u64, |total, file| total.checked_add(file.length))
            != Some(metainfo.total_size)
    {
        return Err(invalid());
    }
    let Some(base) = torrent_base(download_dir, metainfo, false).await else {
        return Ok(None);
    };
    // Only repair data that already carries this torrent's ownership marker.
    // Legacy unowned partial data must go through the explicit migration tool,
    // so an automatic add cannot claim another torrent's directory.
    let marker = marker_path(&base, metainfo);
    let expected_marker = marker_value(&metainfo.info_hash);
    match read_marker(&marker).await {
        Ok(value) if value == expected_marker => {}
        _ => return Ok(None),
    }

    let mut tracker = PieceTracker::new(metainfo.piece_count);
    for piece in 0..metainfo.piece_count {
        check_cancelled(cancel)?;
        if piece_on_disk_matches(metainfo, download_dir, piece).await {
            after_piece(piece);
            tracker.mark_have(piece);
        }
    }
    check_cancelled(cancel)?;
    Ok(Some(tracker))
}

/// Adopt verified pieces from a legacy partial download that has no ownership
/// marker, but only when the directory contains no foreign files. Multi-file
/// roots are checked recursively; a single-file torrent only claims its target
/// file. The caller must already have tried complete and owned-partial
/// adoption. Returns 0 when the data is absent, unsafe, or foreign.
pub async fn adopt_unowned_partial_torrent(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
) -> std::io::Result<u32> {
    adopt_unowned_pieces(metainfo, download_dir, &CancellationToken::new(), &|_| {}).await
}

async fn adopt_unowned_pieces<F: Fn(u32) + Send + Sync>(
    metainfo: &Metainfo,
    download_dir: &std::path::Path,
    cancel: &CancellationToken,
    after_piece: &F,
) -> std::io::Result<u32> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "existing torrent data is incomplete, mismatched, or unsafe",
        )
    };
    if metainfo.piece_length == 0
        || metainfo.piece_length > 16 * 1024 * 1024
        || metainfo.total_size == 0
        || metainfo.piece_count == 0
        || metainfo.piece_count > 1_000_000
        || metainfo.pieces.len() != metainfo.piece_count as usize
        || metainfo
            .total_size
            .checked_add(metainfo.piece_length - 1)
            .map(|n| n / metainfo.piece_length)
            != Some(u64::from(metainfo.piece_count))
        || metainfo
            .files
            .iter()
            .try_fold(0u64, |total, file| total.checked_add(file.length))
            != Some(metainfo.total_size)
    {
        return Err(invalid());
    }
    let Some(base) = torrent_base(download_dir, metainfo, false).await else {
        return Ok(0);
    };
    let marker = marker_path(&base, metainfo);
    match read_marker(&marker).await {
        Ok(value) if value == marker_value(&metainfo.info_hash) => return Ok(0),
        Ok(value) if value == "vtorrent\n" => {}
        Ok(_) => return Ok(0),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Ok(0),
    }

    if metainfo.single_file {
        let target = base.join(&metainfo.name);
        match tokio::fs::symlink_metadata(&target).await {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {}
            _ => return Ok(0),
        }
    } else {
        let mut expected_files = std::collections::HashSet::new();
        let mut expected_dirs = std::collections::HashSet::new();
        for file in &metainfo.files {
            let mut prefix = String::new();
            for (index, component) in file.path.iter().enumerate() {
                if index + 1 == file.path.len() {
                    expected_files.insert(format!("{prefix}{component}"));
                } else {
                    prefix.push_str(component);
                    expected_dirs.insert(prefix.clone());
                    prefix.push('/');
                }
            }
        }
        if !tree_belongs_to_torrent(&base, "", &expected_files, &expected_dirs) {
            return Ok(0);
        }
    }

    let mut tracker = PieceTracker::new(metainfo.piece_count);
    let mut verified = 0u32;
    for piece in 0..metainfo.piece_count {
        check_cancelled(cancel)?;
        if piece_on_disk_matches(metainfo, download_dir, piece).await {
            after_piece(piece);
            tracker.mark_have(piece);
            verified += 1;
        }
    }
    check_cancelled(cancel)?;
    if verified == 0 {
        return Ok(0);
    }

    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    let mut marker_file = options.open(&marker).await?;
    marker_file
        .write_all(marker_value(&metainfo.info_hash).as_bytes())
        .await?;
    marker_file.sync_all().await?;

    let resume_path = resume_file_path(download_dir, &metainfo.info_hash);
    let mut resume_options = tokio::fs::OpenOptions::new();
    resume_options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    resume_options.custom_flags(libc::O_NOFOLLOW);
    let mut resume_file = resume_options.open(&resume_path).await?;
    resume_file
        .write_all(&tracker.serialize_have_bitfield())
        .await?;
    resume_file.sync_all().await?;
    Ok(verified)
}

fn tree_belongs_to_torrent(
    directory: &std::path::Path,
    prefix: &str,
    expected_files: &std::collections::HashSet<String>,
    expected_dirs: &std::collections::HashSet<String>,
) -> bool {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(_) => return false,
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => return false,
        };
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => return false,
        };
        if file_type.is_symlink() {
            return false;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if file_type.is_dir() {
            if !expected_dirs.contains(&relative) {
                return false;
            }
            if !tree_belongs_to_torrent(&entry.path(), &relative, expected_files, expected_dirs) {
                return false;
            }
        } else if file_type.is_file() {
            if relative != ".vtorrent-torrent" && !expected_files.contains(&relative) {
                return false;
            }
        } else {
            return false;
        }
    }
    true
}

fn valid_component(component: &str) -> bool {
    !component.is_empty()
        && component != "."
        && component != ".."
        && !component.contains('/')
        && !component.contains('\\')
        && !component.contains(':')
        && !std::path::Path::new(component).is_absolute()
}

pub fn sanitize_path(base: &std::path::Path, components: &[String]) -> Option<std::path::PathBuf> {
    let mut path = base.to_path_buf();
    for comp in components {
        if !valid_component(comp) {
            return None;
        }
        path.push(comp);
    }
    Some(path)
}

#[cfg(test)]
mod adoption_tests {
    use super::*;
    use crate::metainfo::TorrentFile;
    use sha1::{Digest, Sha1};

    fn fixture(hash: u8) -> Metainfo {
        Metainfo {
            info_hash: [hash; 20],
            name: "payload".into(),
            total_size: 4,
            piece_length: 4,
            piece_count: 1,
            pieces: vec![Sha1::digest(b"good").into()],
            announce: None,
            announce_list: vec![],
            files: vec![TorrentFile {
                path: vec!["data".into()],
                length: 4,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        }
    }

    /// A unique scratch directory.
    ///
    /// A pid+nanos stamp is not enough: `SystemTime::now()` returns the same
    /// value for calls made concurrently on this host (verified by
    /// tests/temp_root_uniqueness.rs), and two tests sharing a root makes the
    /// adoption assertions read each other's bytes. An atomic counter is
    /// monotonic per process, and `create_dir` still fails loudly if a stale
    /// directory from a previous run claims the name.
    fn root() -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "vtr-adoption-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("payload")).unwrap();
        root
    }

    #[tokio::test]
    async fn verified_existing_torrent_can_be_adopted_but_other_hash_cannot_write() {
        let root = root();
        std::fs::write(root.join("payload/data"), b"good").unwrap();
        let torrent = fixture(1);
        adopt_existing_torrent(&torrent, &root).await.unwrap();
        let resume = std::fs::read(resume_file_path(&root, &torrent.info_hash)).unwrap();
        let mut tracker = PieceTracker::new(torrent.piece_count);
        tracker.load_have_bitfield(&resume);
        for index in 0..torrent.piece_count {
            assert!(tracker.has_piece(index), "adoption must mark piece {index}");
        }
        assert!(write_piece_to_disk(&torrent, &root, 0, b"good").await);
        assert!(!write_piece_to_disk(&fixture(2), &root, 0, b"evil").await);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn marker_creation_waits_for_a_concurrent_writer_to_finish() {
        let root = root();
        let torrent = fixture(0x71);
        let base = root.join("payload");
        let marker = marker_path(&base, &torrent);
        let expected = marker_value(&torrent.info_hash);
        let writer_marker = marker.clone();
        let writer = tokio::spawn(async move {
            let mut options = tokio::fs::OpenOptions::new();
            options.write(true).create_new(true);
            let mut file = options.open(&writer_marker).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            file.write_all(expected.as_bytes()).await.unwrap();
            file.sync_all().await.unwrap();
        });
        for _ in 0..10 {
            if marker.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        assert!(
            marker.exists(),
            "the concurrent writer must create the marker"
        );
        assert!(ensure_torrent_marker(&base, &marker, &torrent, false).await);
        writer.await.unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn single_file_write_waits_for_concurrent_owner_marker() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let torrent = single_fixture(0x72);
        let marker = marker_path(&base, &torrent);
        let expected = marker_value(&torrent.info_hash);
        let writer_marker = marker.clone();
        let writer = tokio::spawn(async move {
            let mut options = tokio::fs::OpenOptions::new();
            options.write(true).create_new(true);
            let mut file = options.open(&writer_marker).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            file.write_all(expected.as_bytes()).await.unwrap();
            file.sync_all().await.unwrap();
        });
        for _ in 0..10 {
            if marker.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        assert!(
            marker.exists(),
            "the concurrent writer must create the marker"
        );
        std::fs::write(base.join(&torrent.name), b"evil").unwrap();
        assert!(write_piece_to_disk(&torrent, &base, 0, b"good").await);
        assert_eq!(std::fs::read(base.join(&torrent.name)).unwrap(), b"good");
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn write_piece_blocks_spans_files_and_single_file() {
        let root = root();
        let torrent = Metainfo {
            info_hash: [0x73; 20],
            name: "payload".into(),
            total_size: 8,
            piece_length: 8,
            piece_count: 1,
            pieces: vec![Sha1::digest(b"abcdefgh").into()],
            announce: None,
            announce_list: vec![],
            files: vec![
                TorrentFile {
                    path: vec!["a".into()],
                    length: 5,
                    md5sum: None,
                },
                TorrentFile {
                    path: vec!["b".into()],
                    length: 3,
                    md5sum: None,
                },
            ],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        };
        assert!(
            write_piece_blocks_to_disk(
                &torrent,
                &root,
                0,
                &[(0, b"abcd".as_slice()), (4, b"efgh".as_slice())],
            )
            .await
        );
        assert_eq!(std::fs::read(root.join("payload/a")).unwrap(), b"abcde");
        assert_eq!(std::fs::read(root.join("payload/b")).unwrap(), b"fgh");

        let single_root = tempfile::tempdir().unwrap();
        let single = single_fixture(0x74);
        assert!(
            write_piece_blocks_to_disk(
                &single,
                single_root.path(),
                0,
                &[(0, b"go".as_slice()), (2, b"od".as_slice())],
            )
            .await
        );
        assert_eq!(
            std::fs::read(single_root.path().join("file.bin")).unwrap(),
            b"good"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn generic_legacy_marker_requires_full_verification_before_upgrade() {
        let root = root();
        std::fs::write(root.join("payload/data"), b"good").unwrap();
        std::fs::write(root.join("payload/.vtorrent-torrent"), b"vtorrent\n").unwrap();
        assert!(!write_piece_to_disk(&fixture(1), &root, 0, b"good").await);
        adopt_existing_torrent(&fixture(1), &root).await.unwrap();
        assert!(write_piece_to_disk(&fixture(1), &root, 0, b"good").await);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn partial_data_adopts_only_verified_pieces() {
        let root = root();
        std::fs::write(root.join("payload/data"), b"goodBAD!last").unwrap();
        let torrent = Metainfo {
            info_hash: [0x33; 20],
            name: "payload".into(),
            total_size: 12,
            piece_length: 4,
            piece_count: 3,
            pieces: vec![
                Sha1::digest(b"good").into(),
                Sha1::digest(b"bad!").into(),
                Sha1::digest(b"last").into(),
            ],
            announce: None,
            announce_list: vec![],
            files: vec![TorrentFile {
                path: vec!["data".into()],
                length: 12,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        };
        std::fs::write(
            root.join("payload/.vtorrent-torrent"),
            marker_value(&torrent.info_hash),
        )
        .unwrap();
        let verified = adopt_partial_torrent(&torrent, &root).await.unwrap();
        assert_eq!(verified, 2, "only the good pieces may be adopted");
        let resume = std::fs::read(resume_file_path(&root, &torrent.info_hash)).unwrap();
        let mut tracker = PieceTracker::new(torrent.piece_count);
        tracker.load_have_bitfield(&resume);
        assert!(tracker.has_piece(0));
        assert!(!tracker.has_piece(1), "corrupt piece must stay missing");
        assert!(tracker.has_piece(2));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn mismatched_or_incomplete_data_is_not_adopted() {
        let root = root();
        std::fs::write(root.join("payload/data"), b"bad!").unwrap();
        assert!(adopt_existing_torrent(&fixture(1), &root).await.is_err());
        assert!(!root.join("payload/.vtorrent-torrent").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn partial_migration_copies_only_verified_pieces_and_never_overwrites_target() {
        let source = root();
        std::fs::write(source.join("payload/data"), b"goodBAD!last").unwrap();
        let mut torrent = fixture(3);
        torrent.total_size = 12;
        torrent.piece_count = 3;
        torrent.files[0].length = 12;
        torrent.pieces = [b"good", b"miss", b"last"]
            .iter()
            .map(|p| Sha1::digest(p).into())
            .collect();
        let target = source.with_extension("migrated");
        let result = migrate_partial_torrent(&torrent, &source, &target)
            .await
            .unwrap();
        assert_eq!((result.copied_pieces, result.missing_pieces), (2, 1));
        assert_eq!(
            std::fs::read(source.join("payload/data")).unwrap(),
            b"goodBAD!last"
        );
        assert_eq!(
            std::fs::read(target.join("payload/data")).unwrap(),
            b"good\0\0\0\0last"
        );
        assert_eq!(
            std::fs::read(resume_file_path(&target, &torrent.info_hash)).unwrap(),
            [0xa0]
        );
        assert!(migrate_partial_torrent(&torrent, &source, &target)
            .await
            .is_err());
        std::fs::remove_dir_all(source).unwrap();
        std::fs::remove_dir_all(target).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn partial_migration_verifies_pieces_across_file_boundaries() {
        let source = root();
        std::fs::write(source.join("payload/a"), b"go").unwrap();
        std::fs::write(source.join("payload/b"), b"odBAD!last").unwrap();
        let mut torrent = fixture(4);
        torrent.total_size = 12;
        torrent.piece_count = 3;
        torrent.files = vec![
            TorrentFile {
                path: vec!["a".into()],
                length: 2,
                md5sum: None,
            },
            TorrentFile {
                path: vec!["b".into()],
                length: 10,
                md5sum: None,
            },
        ];
        torrent.pieces = [b"good", b"miss", b"last"]
            .iter()
            .map(|p| Sha1::digest(p).into())
            .collect();
        let target = source.with_extension("migrated");
        let result = migrate_partial_torrent(&torrent, &source, &target)
            .await
            .unwrap();
        assert_eq!((result.copied_pieces, result.missing_pieces), (2, 1));
        assert_eq!(std::fs::read(target.join("payload/a")).unwrap(), b"go");
        assert_eq!(
            std::fs::read(target.join("payload/b")).unwrap(),
            b"od\0\0\0\0last"
        );
        assert_eq!(
            std::fs::read(resume_file_path(&target, &torrent.info_hash)).unwrap(),
            [0xa0]
        );
        std::fs::remove_dir_all(source).unwrap();
        std::fs::remove_dir_all(target).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn partial_migration_does_not_copy_symlinked_source() {
        let source = root();
        let outside = source.join("outside");
        std::fs::write(&outside, b"good").unwrap();
        std::os::unix::fs::symlink(&outside, source.join("payload/data")).unwrap();
        let target = source.with_extension("migrated");
        let result = migrate_partial_torrent(&fixture(5), &source, &target)
            .await
            .unwrap();
        assert_eq!((result.copied_pieces, result.missing_pieces), (0, 1));
        assert!(!target.join("payload/data").exists());
        assert_eq!(std::fs::read(&outside).unwrap(), b"good");
        std::fs::remove_dir_all(source).unwrap();
        std::fs::remove_dir_all(target).unwrap();
    }

    #[tokio::test]
    async fn torrent_content_cannot_overwrite_the_ownership_marker() {
        let root = root();
        let mut torrent = fixture(1);
        torrent.files[0].path = vec![".vtorrent-torrent".into()];
        assert!(!write_piece_to_disk(&torrent, &root, 0, b"good").await);
        assert_eq!(
            std::fs::read_to_string(root.join("payload/.vtorrent-torrent")).unwrap(),
            marker_value(&torrent.info_hash)
        );
        assert!(adopt_existing_torrent(&torrent, &root).await.is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinked_data_is_never_adopted() {
        let root = root();
        let outside = root.join("outside");
        std::fs::write(&outside, b"good").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("payload/data")).unwrap();
        assert!(adopt_existing_torrent(&fixture(1), &root).await.is_err());
        assert!(!root.join("payload/.vtorrent-torrent").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_block_can_span_files_without_reading_the_whole_piece() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("multi");
        std::fs::create_dir_all(&base).unwrap();
        let a: Vec<u8> = (0..10).collect();
        let b: Vec<u8> = (100..110).collect();
        std::fs::write(base.join("a"), &a).unwrap();
        std::fs::write(base.join("b"), &b).unwrap();
        let piece0: Vec<u8> = [a.as_slice(), &b[..6]].concat();
        let piece1 = b[6..].to_vec();
        let metainfo = Metainfo {
            info_hash: [7; 20],
            name: "multi".into(),
            total_size: 20,
            piece_length: 16,
            piece_count: 2,
            pieces: vec![Sha1::digest(&piece0).into(), Sha1::digest(&piece1).into()],
            announce: None,
            announce_list: vec![],
            files: vec![
                TorrentFile {
                    path: vec!["a".into()],
                    length: 10,
                    md5sum: None,
                },
                TorrentFile {
                    path: vec!["b".into()],
                    length: 10,
                    md5sum: None,
                },
            ],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        };

        let block = read_block_from_disk(&metainfo, dir.path(), 0, 8, 6)
            .await
            .expect("block spanning both files");
        assert_eq!(block, [&a[8..10], &b[..4]].concat());
        assert!(
            read_block_from_disk(&metainfo, dir.path(), 0, 14, 4)
                .await
                .is_none(),
            "a block past the end of the piece must be rejected"
        );
    }

    fn single_file_fixture(hash: u8) -> Metainfo {
        Metainfo {
            info_hash: [hash; 20],
            name: "single.bin".into(),
            total_size: 4,
            piece_length: 4,
            piece_count: 1,
            pieces: vec![Sha1::digest(b"good").into()],
            announce: None,
            announce_list: vec![],
            files: vec![TorrentFile {
                path: vec!["single.bin".into()],
                length: 4,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: true,
            is_private: false,
        }
    }

    #[tokio::test]
    async fn single_file_pieces_write_and_read_at_the_download_root() {
        let root = tempfile::tempdir().unwrap();
        let torrent = single_file_fixture(0x51);
        assert!(write_piece_to_disk(&torrent, root.path(), 0, b"good").await);
        assert!(root.path().join("single.bin").is_file());
        assert!(!root.path().join("single.bin/single.bin").exists());
        assert_eq!(
            read_piece_from_disk(&torrent, root.path(), 0).await,
            Some(b"good".to_vec())
        );
        assert!(root
            .path()
            .join(format!(
                ".vtorrent-torrent-{}",
                hex::encode(torrent.info_hash)
            ))
            .is_file());
    }

    #[tokio::test]
    async fn single_file_complete_data_is_adopted_and_unowned_data_is_not_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let torrent = single_file_fixture(0x52);
        std::fs::write(root.path().join("single.bin"), b"good").unwrap();
        adopt_existing_torrent(&torrent, root.path()).await.unwrap();
        let resume = std::fs::read(resume_file_path(root.path(), &torrent.info_hash)).unwrap();
        let mut tracker = PieceTracker::new(torrent.piece_count);
        tracker.load_have_bitfield(&resume);
        assert!(tracker.has_piece(0));

        let other = single_file_fixture(0x53);
        assert!(
            !write_piece_to_disk(&other, root.path(), 0, b"evil").await,
            "an unowned single-file target must not be overwritten"
        );
        assert_eq!(
            std::fs::read(root.path().join("single.bin")).unwrap(),
            b"good"
        );
    }

    fn single_file_two_piece() -> Metainfo {
        Metainfo {
            info_hash: [0x61; 20],
            name: "single.bin".into(),
            total_size: 8,
            piece_length: 4,
            piece_count: 2,
            pieces: vec![Sha1::digest(b"good").into(), Sha1::digest(b"last").into()],
            announce: None,
            announce_list: vec![],
            files: vec![TorrentFile {
                path: vec!["single.bin".into()],
                length: 8,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: true,
            is_private: false,
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn single_file_partial_migration_copies_verified_pieces() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("legacy");
        let target_dir = root.path().join("new");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();
        let torrent = single_file_two_piece();
        std::fs::write(source.join("single.bin"), b"goodbad!").unwrap();

        let result = migrate_partial_torrent(&torrent, &source, &target_dir)
            .await
            .unwrap();
        assert_eq!(result.copied_pieces, 1);
        assert_eq!(result.missing_pieces, 1);
        let target = target_dir.join("single.bin");
        assert_eq!(&std::fs::read(&target).unwrap()[..4], b"good");
        let resume = std::fs::read(resume_file_path(&target_dir, &torrent.info_hash)).unwrap();
        let mut tracker = PieceTracker::new(torrent.piece_count);
        tracker.load_have_bitfield(&resume);
        assert!(tracker.has_piece(0));
        assert!(!tracker.has_piece(1));
        assert!(target_dir
            .join(format!(
                ".vtorrent-torrent-{}",
                hex::encode(torrent.info_hash)
            ))
            .is_file());
        assert_eq!(
            std::fs::read(source.join("single.bin")).unwrap(),
            b"goodbad!"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn single_file_migration_accepts_the_old_name_name_layout() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("legacy");
        let target_dir = root.path().join("new");
        let old = source.join("single.bin");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();
        let torrent = single_file_two_piece();
        std::fs::write(old.join("single.bin"), b"goodbad!").unwrap();

        let result = migrate_partial_torrent(&torrent, &source, &target_dir)
            .await
            .unwrap();
        assert_eq!(result.copied_pieces, 1);
        assert_eq!(
            &std::fs::read(target_dir.join("single.bin")).unwrap()[..4],
            b"good"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn single_file_migration_never_overwrites_the_target() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("legacy");
        let target_dir = root.path().join("new");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();
        let torrent = single_file_two_piece();
        std::fs::write(source.join("single.bin"), b"goodlast").unwrap();
        std::fs::write(target_dir.join("single.bin"), b"keep").unwrap();

        assert!(migrate_partial_torrent(&torrent, &source, &target_dir)
            .await
            .is_err());
        assert_eq!(
            std::fs::read(target_dir.join("single.bin")).unwrap(),
            b"keep"
        );
        assert!(!target_dir
            .join(format!(
                ".vtorrent-torrent-{}",
                hex::encode(torrent.info_hash)
            ))
            .exists());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn single_file_migration_does_not_clobber_an_existing_resume() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("legacy");
        let target_dir = root.path().join("new");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();
        let torrent = single_file_two_piece();
        std::fs::write(source.join("single.bin"), b"goodlast").unwrap();
        let resume = resume_file_path(&target_dir, &torrent.info_hash);
        std::fs::write(&resume, b"keep").unwrap();

        assert!(migrate_partial_torrent(&torrent, &source, &target_dir)
            .await
            .is_err());
        assert!(!target_dir.join("single.bin").exists());
        assert_eq!(std::fs::read(&resume).unwrap(), b"keep");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn single_file_complete_migration_copies_every_piece() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("legacy");
        let target_dir = root.path().join("new");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();
        let torrent = single_file_two_piece();
        std::fs::write(source.join("single.bin"), b"goodlast").unwrap();

        let result = migrate_partial_torrent(&torrent, &source, &target_dir)
            .await
            .unwrap();
        assert_eq!(result.copied_pieces, 2);
        assert_eq!(result.missing_pieces, 0);
        assert_eq!(
            std::fs::read(target_dir.join("single.bin")).unwrap(),
            b"goodlast"
        );
    }

    fn three_piece_fixture() -> Metainfo {
        Metainfo {
            info_hash: [0x71; 20],
            name: "payload".into(),
            total_size: 12,
            piece_length: 4,
            piece_count: 3,
            pieces: vec![
                Sha1::digest(b"good").into(),
                Sha1::digest(b"bad!").into(),
                Sha1::digest(b"last").into(),
            ],
            announce: None,
            announce_list: vec![],
            files: vec![TorrentFile {
                path: vec!["data".into()],
                length: 12,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        }
    }

    #[tokio::test]
    async fn unowned_partial_data_is_adopted_only_when_the_tree_is_clean() {
        let root = tempfile::tempdir().unwrap();
        let torrent = three_piece_fixture();
        let payload = root.path().join("payload");
        std::fs::create_dir_all(&payload).unwrap();
        std::fs::write(payload.join("data"), b"goodBAD!last").unwrap();

        let verified = adopt_unowned_partial_torrent(&torrent, root.path())
            .await
            .unwrap();
        assert_eq!(verified, 2);
        let resume = std::fs::read(resume_file_path(root.path(), &torrent.info_hash)).unwrap();
        let mut tracker = PieceTracker::new(torrent.piece_count);
        tracker.load_have_bitfield(&resume);
        assert!(tracker.has_piece(0));
        assert!(!tracker.has_piece(1));
        assert!(tracker.has_piece(2));
        assert_eq!(
            std::fs::read(payload.join(".vtorrent-torrent")).unwrap(),
            marker_value(&torrent.info_hash).as_bytes()
        );

        // A foreign file in the same root makes the directory unsafe.
        let other = tempfile::tempdir().unwrap();
        let other_payload = other.path().join("payload");
        std::fs::create_dir_all(&other_payload).unwrap();
        std::fs::write(other_payload.join("data"), b"goodBAD!last").unwrap();
        std::fs::write(other_payload.join("foreign.txt"), b"other").unwrap();
        assert_eq!(
            adopt_unowned_partial_torrent(&torrent, other.path())
                .await
                .unwrap(),
            0
        );
        assert!(!other_payload.join(".vtorrent-torrent").exists());

        // A foreign nested directory is also rejected.
        let third = tempfile::tempdir().unwrap();
        let third_payload = third.path().join("payload");
        std::fs::create_dir_all(third_payload.join("sub")).unwrap();
        std::fs::write(third_payload.join("data"), b"goodBAD!last").unwrap();
        std::fs::write(third_payload.join("sub/foreign"), b"other").unwrap();
        assert_eq!(
            adopt_unowned_partial_torrent(&torrent, third.path())
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn unowned_single_file_partial_data_is_adopted() {
        let root = tempfile::tempdir().unwrap();
        let torrent = single_file_two_piece();
        std::fs::write(root.path().join("single.bin"), b"goodbad!").unwrap();
        let verified = adopt_unowned_partial_torrent(&torrent, root.path())
            .await
            .unwrap();
        assert_eq!(verified, 1);
        let resume = std::fs::read(resume_file_path(root.path(), &torrent.info_hash)).unwrap();
        let mut tracker = PieceTracker::new(torrent.piece_count);
        tracker.load_have_bitfield(&resume);
        assert!(tracker.has_piece(0));
        assert!(!tracker.has_piece(1));
        assert!(root
            .path()
            .join(format!(
                ".vtorrent-torrent-{}",
                hex::encode(torrent.info_hash)
            ))
            .is_file());
    }

    #[tokio::test]
    async fn unowned_adoption_rejects_a_foreign_or_different_marker() {
        let root = tempfile::tempdir().unwrap();
        let torrent = three_piece_fixture();
        let payload = root.path().join("payload");
        std::fs::create_dir_all(&payload).unwrap();
        std::fs::write(payload.join("data"), b"goodBAD!last").unwrap();
        std::fs::write(payload.join(".vtorrent-torrent"), marker_value(&[0x72; 20])).unwrap();
        assert_eq!(
            adopt_unowned_partial_torrent(&torrent, root.path())
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            std::fs::read(payload.join(".vtorrent-torrent")).unwrap(),
            marker_value(&[0x72; 20]).as_bytes()
        );

        // A generic legacy marker is upgraded only after piece verification.
        std::fs::write(payload.join(".vtorrent-torrent"), b"vtorrent\n").unwrap();
        assert_eq!(
            adopt_unowned_partial_torrent(&torrent, root.path())
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            std::fs::read(payload.join(".vtorrent-torrent")).unwrap(),
            marker_value(&torrent.info_hash).as_bytes()
        );
    }

    fn single_fixture(hash: u8) -> Metainfo {
        Metainfo {
            info_hash: [hash; 20],
            name: "file.bin".into(),
            total_size: 4,
            piece_length: 4,
            piece_count: 1,
            pieces: vec![Sha1::digest(b"good").into()],
            announce: None,
            announce_list: vec![],
            files: vec![TorrentFile {
                path: vec!["file.bin".into()],
                length: 4,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: true,
            is_private: false,
        }
    }

    #[tokio::test]
    async fn move_completed_single_file_moves_payload_marker_and_resume() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        std::fs::create_dir_all(&source).unwrap();
        let torrent = single_fixture(0x41);
        assert!(write_piece_to_disk(&torrent, &source, 0, b"good").await);
        let resume = resume_file_path(&source, &torrent.info_hash);
        std::fs::write(&resume, [0x80]).unwrap();

        move_completed_torrent(&torrent, &source, &destination)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(destination.join("file.bin")).unwrap(),
            b"good"
        );
        assert!(destination
            .join(format!(
                ".vtorrent-torrent-{}",
                hex::encode(torrent.info_hash)
            ))
            .exists());
        assert!(destination
            .join(format!("{}.vtorrent", hex::encode(torrent.info_hash)))
            .exists());
        assert!(!source.join("file.bin").exists());
        assert!(!resume.exists());
    }

    #[tokio::test]
    async fn move_completed_multi_file_moves_root_marker_and_resume() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        std::fs::create_dir_all(&source).unwrap();
        let torrent = fixture(0x42);
        assert!(write_piece_to_disk(&torrent, &source, 0, b"good").await);
        let resume = resume_file_path(&source, &torrent.info_hash);
        std::fs::write(&resume, [0x80]).unwrap();

        move_completed_torrent(&torrent, &source, &destination)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(destination.join("payload/data")).unwrap(),
            b"good"
        );
        assert_eq!(
            std::fs::read(destination.join("payload/.vtorrent-torrent")).unwrap(),
            marker_value(&torrent.info_hash).as_bytes()
        );
        assert!(destination
            .join(format!("{}.vtorrent", hex::encode(torrent.info_hash)))
            .exists());
        assert!(!source.join("payload").exists());
        assert!(!resume.exists());
    }

    #[tokio::test]
    async fn move_copy_path_verifies_then_removes_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        std::fs::create_dir_all(&source).unwrap();
        let torrent = fixture(0x43);
        assert!(write_piece_to_disk(&torrent, &source, 0, b"good").await);

        move_completed_torrent_inner(&torrent, &source, &destination, true)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(destination.join("payload/data")).unwrap(),
            b"good"
        );
        assert!(!source.join("payload").exists());
    }

    #[tokio::test]
    async fn move_refuses_unowned_data_and_an_existing_destination() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        std::fs::create_dir_all(&source).unwrap();
        let torrent = single_fixture(0x44);
        std::fs::write(source.join("file.bin"), b"good").unwrap();

        assert!(
            move_completed_torrent(&torrent, &source, &destination)
                .await
                .is_err(),
            "data without the ownership marker must not move"
        );
        assert!(source.join("file.bin").exists());

        std::fs::remove_file(source.join("file.bin")).unwrap();
        assert!(write_piece_to_disk(&torrent, &source, 0, b"good").await);
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(destination.join("file.bin"), b"existing").unwrap();
        assert!(
            move_completed_torrent(&torrent, &source, &destination)
                .await
                .is_err(),
            "an existing destination file must not be overwritten"
        );
        assert!(source.join("file.bin").exists());
    }

    #[tokio::test]
    async fn move_rolls_back_when_the_moved_data_fails_verification() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        std::fs::create_dir_all(&source).unwrap();
        let torrent = single_fixture(0x45);
        assert!(write_piece_to_disk(&torrent, &source, 0, b"good").await);
        std::fs::write(source.join("file.bin"), b"evil").unwrap();

        assert!(
            move_completed_torrent(&torrent, &source, &destination)
                .await
                .is_err(),
            "corrupt data must not be accepted"
        );
        assert_eq!(std::fs::read(source.join("file.bin")).unwrap(), b"evil");
        assert!(!destination.join("file.bin").exists());
    }
}
