//! Torrent creator integration tests: round-trip through the node parser,
//! deterministic bytes and info hashes, cross-file pieces, and error paths.

use std::fs;
use std::path::Path;

use sha1::{Digest, Sha1};
use vtorrent_torrent::metainfo::Metainfo;
use vtorrent_torrent_tools::creator::{
    create_torrent, validate_component, CreateError, CreateOptions, DEFAULT_PIECE_LENGTH,
    MIN_PIECE_LENGTH,
};

const PIECE_LEN: u64 = 16 * 1024;
const CREATED_AT: u64 = 1_700_000_000;

fn pattern(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| ((index as u64 * 31 + u64::from(seed)) % 251) as u8)
        .collect()
}

fn expected_pieces(data: &[u8], piece_length: u64) -> Vec<[u8; 20]> {
    data.chunks(piece_length as usize)
        .map(|chunk| {
            let digest = Sha1::digest(chunk);
            let mut piece = [0u8; 20];
            piece.copy_from_slice(&digest);
            piece
        })
        .collect()
}

fn options(output: &Path) -> CreateOptions {
    CreateOptions {
        announce: Some("http://tracker.example.com/announce".into()),
        piece_length: PIECE_LEN,
        comment: Some("vtorrent creator test".into()),
        created_by: "vtorrent-test".into(),
        creation_date: Some(CREATED_AT),
        output: Some(output.to_path_buf()),
        ..CreateOptions::default()
    }
}

#[test]
fn single_file_round_trips_and_is_byte_stable() {
    let directory = tempfile::tempdir().unwrap();
    let payload = pattern(50_000, 7);
    let input = directory.path().join("payload.bin");
    fs::write(&input, &payload).unwrap();
    let output = directory.path().join("payload.torrent");

    let first = create_torrent(&input, &options(&output)).unwrap();
    let bytes = fs::read(&output).unwrap();
    assert_eq!(bytes, first.torrent_bytes, "written bytes must be exact");
    assert_eq!(first.name, "payload.bin");
    assert_eq!(first.total_size, payload.len() as u64);
    assert_eq!(first.file_count, 1);
    assert_eq!(first.piece_count, 4);

    let metainfo = Metainfo::from_bytes(&bytes).unwrap();
    assert_eq!(metainfo.info_hash, first.info_hash);
    assert_eq!(metainfo.name, "payload.bin");
    assert_eq!(metainfo.total_size, payload.len() as u64);
    assert_eq!(metainfo.piece_length, PIECE_LEN);
    assert_eq!(metainfo.piece_count, first.piece_count);
    assert_eq!(metainfo.pieces, expected_pieces(&payload, PIECE_LEN));
    assert_eq!(
        metainfo.announce.as_deref(),
        Some("http://tracker.example.com/announce")
    );
    assert_eq!(metainfo.created_at, Some(CREATED_AT));
    assert_eq!(metainfo.comment.as_deref(), Some("vtorrent creator test"));
    assert!(!metainfo.is_private);
    assert_eq!(metainfo.files.len(), 1);
    assert_eq!(metainfo.files[0].path, vec!["payload.bin".to_string()]);
    assert_eq!(metainfo.files[0].length, payload.len() as u64);

    // Same inputs and fixed creation date must produce identical bytes and the
    // same v1 info hash (path metadata, mtimes, and walk order never leak in).
    let second = create_torrent(&input, &options(&output)).unwrap();
    assert_eq!(second.torrent_bytes, first.torrent_bytes);
    assert_eq!(second.info_hash, first.info_hash);
    assert_eq!(
        sha1_hex(&second.info_hash),
        sha1_hex(&metainfo.info_hash),
        "info hash must match the parser's SHA-1 over the encoded info dict"
    );
}

#[test]
fn multi_file_pieces_cross_file_boundaries() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("album");
    fs::create_dir_all(root.join("sub")).unwrap();
    let first = pattern(20_000, 1);
    let second = pattern(20_000, 2);
    let third = pattern(7_000, 3);
    fs::write(root.join("a.bin"), &first).unwrap();
    fs::write(root.join("b.bin"), &second).unwrap();
    fs::write(root.join("sub").join("c.bin"), &third).unwrap();
    let output = directory.path().join("album.torrent");

    let created = create_torrent(&root, &options(&output)).unwrap();
    let bytes = fs::read(&output).unwrap();
    let metainfo = Metainfo::from_bytes(&bytes).unwrap();

    let mut concatenated = Vec::new();
    concatenated.extend_from_slice(&first);
    concatenated.extend_from_slice(&second);
    concatenated.extend_from_slice(&third);

    assert_eq!(metainfo.name, "album");
    assert_eq!(metainfo.total_size, concatenated.len() as u64);
    assert_eq!(metainfo.piece_length, PIECE_LEN);
    assert_eq!(metainfo.piece_count, 3);
    assert_eq!(created.piece_count, 3);
    assert_eq!(created.file_count, 3);
    assert_eq!(
        metainfo
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>(),
        vec![
            vec!["a.bin".to_string()],
            vec!["b.bin".to_string()],
            vec!["sub".to_string(), "c.bin".to_string()],
        ]
    );
    assert_eq!(
        metainfo
            .files
            .iter()
            .map(|file| file.length)
            .collect::<Vec<_>>(),
        vec![20_000, 20_000, 7_000]
    );
    assert_eq!(
        metainfo.pieces,
        expected_pieces(&concatenated, PIECE_LEN),
        "pieces must hash across file boundaries"
    );
    assert_eq!(metainfo.info_hash, created.info_hash);

    // The second piece genuinely spans the end of a.bin and the start of
    // b.bin; verify the concatenation assumption independently.
    let piece_two_start = PIECE_LEN as usize;
    let piece_two_end = piece_two_start + PIECE_LEN as usize;
    let piece_two = Sha1::digest(&concatenated[piece_two_start..piece_two_end]);
    assert_eq!(metainfo.pieces[1], <[u8; 20]>::from(piece_two));
}

#[test]
fn announce_list_private_flag_and_comment_round_trip() {
    let directory = tempfile::tempdir().unwrap();
    let payload = pattern(32_000, 5);
    let input = directory.path().join("private.bin");
    fs::write(&input, &payload).unwrap();
    let output = directory.path().join("private.torrent");

    let mut options = options(&output);
    options.private = true;
    options.announce_list = vec![
        vec![
            "http://tracker-a.example/announce".into(),
            "http://tracker-b.example/announce".into(),
        ],
        vec!["udp://tracker-c.example:6969".into()],
    ];
    let created = create_torrent(&input, &options).unwrap();
    let metainfo = Metainfo::from_bytes(&fs::read(&output).unwrap()).unwrap();

    assert!(metainfo.is_private);
    assert_eq!(metainfo.announce_list, options.announce_list);
    assert_eq!(metainfo.created_at, Some(CREATED_AT));
    assert_eq!(metainfo.info_hash, created.info_hash);
}

#[test]
fn creation_order_does_not_change_the_torrent() {
    let directory = tempfile::tempdir().unwrap();
    let first_root = directory.path().join("first").join("album");
    let second_root = directory.path().join("second").join("album");
    fs::create_dir_all(first_root.join("sub")).unwrap();
    fs::create_dir_all(second_root.join("sub")).unwrap();
    let files = [
        ("a.bin", pattern(18_000, 1)),
        ("b.bin", pattern(19_000, 2)),
        ("sub/c.bin", pattern(20_000, 3)),
    ];
    // Write in one order, then the reverse order.
    for (relative, bytes) in &files {
        fs::write(first_root.join(relative), bytes).unwrap();
    }
    for (relative, bytes) in files.iter().rev() {
        fs::write(second_root.join(relative), bytes).unwrap();
    }

    let first = create_torrent(&first_root, &options(&directory.path().join("a.torrent")))
        .expect("first tree");
    let second = create_torrent(&second_root, &options(&directory.path().join("b.torrent")))
        .expect("second tree");
    assert_eq!(first.info_hash, second.info_hash);
    assert_eq!(first.torrent_bytes, second.torrent_bytes);
}

#[test]
fn empty_directory_and_empty_file_are_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let empty_dir = directory.path().join("empty-dir");
    fs::create_dir(&empty_dir).unwrap();
    let output = directory.path().join("empty.torrent");

    assert!(matches!(
        create_torrent(&empty_dir, &options(&output)),
        Err(CreateError::EmptySelection)
    ));

    let empty_file = directory.path().join("empty.bin");
    fs::write(&empty_file, b"").unwrap();
    assert!(matches!(
        create_torrent(&empty_file, &options(&output)),
        Err(CreateError::EmptyData)
    ));

    // A directory with only empty files also has no payload.
    let all_empty = directory.path().join("all-empty");
    fs::create_dir(&all_empty).unwrap();
    fs::write(all_empty.join("zero.bin"), b"").unwrap();
    assert!(matches!(
        create_torrent(&all_empty, &options(&output)),
        Err(CreateError::EmptyData)
    ));
}

#[test]
fn missing_input_and_piece_length_bounds_are_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing.bin");
    assert!(matches!(
        create_torrent(&missing, &options(&directory.path().join("x.torrent"))),
        Err(CreateError::Io { .. })
    ));

    let input = directory.path().join("data.bin");
    fs::write(&input, pattern(64_000, 4)).unwrap();
    let output = directory.path().join("data.torrent");

    let mut too_small = options(&output);
    too_small.piece_length = MIN_PIECE_LENGTH - 1;
    assert!(matches!(
        create_torrent(&input, &too_small),
        Err(CreateError::InvalidPieceLength(_))
    ));

    let mut too_large = options(&output);
    too_large.piece_length = 32 * 1024 * 1024;
    assert!(matches!(
        create_torrent(&input, &too_large),
        Err(CreateError::InvalidPieceLength(_))
    ));

    let mut default_length = options(&output);
    default_length.piece_length = DEFAULT_PIECE_LENGTH;
    assert!(create_torrent(&input, &default_length).is_ok());
}

#[test]
fn path_traversal_components_are_rejected() {
    for component in ["..", ".", "", "dir/file", "dir\\file", "nul\0byte"] {
        assert!(
            validate_component(component).is_err(),
            "{component:?} must be rejected as a torrent path component"
        );
    }
    for component in ["file.bin", "sub", "payload-01", "..hidden"] {
        assert!(
            validate_component(component).is_ok(),
            "{component:?} is a valid single path component"
        );
    }
}

#[cfg(unix)]
#[test]
fn symlinks_are_rejected_and_cannot_escape_the_selection() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let outside = directory.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.bin"), pattern(40_000, 8)).unwrap();

    let root = directory.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("real.bin"), pattern(40_000, 9)).unwrap();

    // A symlinked directory entry inside the selection.
    symlink(&outside, root.join("escape")).unwrap();
    let output = directory.path().join("symlink.torrent");
    let error = create_torrent(&root, &options(&output)).unwrap_err();
    assert!(
        matches!(error, CreateError::Symlink(_)),
        "unexpected error: {error}"
    );

    // A symlinked file entry.
    fs::remove_file(root.join("escape")).unwrap();
    symlink(outside.join("secret.bin"), root.join("secret-link.bin")).unwrap();
    let error = create_torrent(&root, &options(&output)).unwrap_err();
    assert!(
        matches!(error, CreateError::Symlink(_)),
        "unexpected error: {error}"
    );

    // A symlink passed as the root input is rejected before canonicalization.
    let root_link = directory.path().join("root-link");
    symlink(&root, &root_link).unwrap();
    let error = create_torrent(&root_link, &options(&output)).unwrap_err();
    assert!(
        matches!(error, CreateError::Symlink(_)),
        "unexpected error: {error}"
    );
}

#[test]
fn output_directory_receives_name_dot_torrent() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("named.bin");
    fs::write(&input, pattern(20_000, 11)).unwrap();
    let output_dir = directory.path().join("out");
    fs::create_dir(&output_dir).unwrap();

    let created = create_torrent(&input, &options(&output_dir)).unwrap();
    assert_eq!(created.path, output_dir.join("named.bin.torrent"));
    assert!(created.path.is_file());
}

fn sha1_hex(bytes: &[u8; 20]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
