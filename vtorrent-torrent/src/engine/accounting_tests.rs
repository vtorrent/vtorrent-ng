use super::*;
use crate::incentive::{build_receipt, PeerBandwidthAccount};
use crate::metadata::{build_ut_vtr_address, build_ut_vtr_handshake, OUR_UT_VTR_ID};
use crate::session::TorrentSession;

const PIECE: u64 = 256 * 1024;
const FIRST: &str = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
const SECOND: &str = "VH6w62jDRYpYHjR2eJjFzXRC4MQvvs93a6";
const THIRD: &str = "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh";
const FOURTH: &str = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
const TINY_PIECE: u64 = 32 * 1024;
const TINY_LIMIT: usize = 64 * 1024;

fn tiny_piece_byte(piece: u32) -> u8 {
    piece as u8 + 1
}

fn tiny_transfer(dir: &std::path::Path, piece_count: u32) -> PeerTaskContext {
    let total = TINY_PIECE * piece_count as u64;
    let info = Metainfo {
        info_hash: [6; 20],
        name: "tiny".into(),
        total_size: total,
        piece_length: TINY_PIECE,
        piece_count,
        pieces: (0..piece_count)
            .map(|piece| Sha1::digest(vec![tiny_piece_byte(piece); TINY_PIECE as usize]).into())
            .collect(),
        announce: None,
        announce_list: vec![],
        files: vec![TorrentFile {
            path: vec!["tiny".into()],
            length: total,
            md5sum: None,
        }],
        created_at: None,
        comment: None,
        single_file: false,
        is_private: false,
    };
    let mut sessions = SessionManager::new();
    let session_id = sessions
        .add_session(TorrentSession::new(info.clone(), "local".into()))
        .unwrap();
    let mut scheduler = SchedulerState::new(piece_count);
    scheduler.max_pipelined_blocks = 1;
    scheduler.set_assembling_limit(TINY_LIMIT);
    PeerTaskContext {
        source: PeerSource::Ordinary,
        metainfo: Arc::new(info),
        peer_id: [1; 20],
        task_id: [2; 20],
        scheduler: Arc::new(StdMutex::new(scheduler)),
        download_dir: dir.into(),
        sessions: Arc::new(RwLock::new(sessions)),
        session_id,
        limits: Arc::new(crate::limits::TorrentRateLimiter::new(0, 0)),
        seed_ratio_target: Default::default(),
        cancel: CancellationToken::new(),
        finish: CancellationToken::new(),
        receipt_key: None,
        pex_tx: mpsc::channel(1).0,
        known_peers: Default::default(),
        pex_enabled: false,
    }
}

fn single_piece_bitfield(piece: u32, piece_count: u32) -> Vec<u8> {
    let mut bits = vec![0u8; (piece_count as usize).div_ceil(8)];
    bits[piece as usize / 8] |= 0x80 >> (piece % 8);
    bits
}

fn transfer(dir: &std::path::Path) -> PeerTaskContext {
    let info = Metainfo {
        info_hash: [5; 20],
        name: "transfer".into(),
        total_size: PIECE,
        piece_length: PIECE,
        piece_count: 1,
        pieces: vec![Sha1::digest(vec![42; PIECE as usize]).into()],
        announce: None,
        announce_list: vec![],
        files: vec![TorrentFile {
            path: vec!["data".into()],
            length: PIECE,
            md5sum: None,
        }],
        created_at: None,
        comment: None,
        single_file: false,
        is_private: false,
    };
    let mut sessions = SessionManager::new();
    let session_id = sessions
        .add_session(TorrentSession::new(info.clone(), "local".into()))
        .unwrap();
    let mut scheduler = SchedulerState::new(1);
    scheduler.max_pipelined_blocks = 1;
    PeerTaskContext {
        source: PeerSource::Ordinary,
        metainfo: Arc::new(info),
        peer_id: [1; 20],
        task_id: [2; 20],
        scheduler: Arc::new(StdMutex::new(scheduler)),
        download_dir: dir.into(),
        sessions: Arc::new(RwLock::new(sessions)),
        session_id,
        limits: Arc::new(crate::limits::TorrentRateLimiter::new(0, 0)),
        seed_ratio_target: Default::default(),
        cancel: CancellationToken::new(),
        finish: CancellationToken::new(),
        receipt_key: None,
        pex_tx: mpsc::channel(1).0,
        known_peers: Default::default(),
        pex_enabled: false,
    }
}

async fn connect_with_bitfield(
    ctx: &PeerTaskContext,
    peer: &str,
    bits: Vec<u8>,
    unchoke: bool,
) -> (PeerConnection, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let task = tokio::spawn(run_peer_task(listener.local_addr().unwrap(), ctx.clone()));
    let (stream, _) = listener.accept().await.unwrap();
    let (hash, _, mut conn) = PeerConnection::accept(stream, &[ctx.metainfo.info_hash])
        .await
        .unwrap();
    conn.accept_reply(hash, [8; 20]).await.unwrap();
    let mut messages = vec![PeerMessage::Bitfield { bits }];
    if unchoke {
        messages.push(PeerMessage::Unchoke);
    }
    messages.extend([
        PeerMessage::Extended {
            id: 0,
            payload: build_ut_vtr_handshake(OUR_UT_VTR_ID),
        },
        PeerMessage::Extended {
            id: OUR_UT_VTR_ID,
            payload: build_ut_vtr_address(peer),
        },
    ]);
    for message in messages {
        conn.send(&message).await.unwrap();
    }
    (conn, task)
}

async fn connect_with_choke(
    ctx: &PeerTaskContext,
    peer: &str,
    unchoke: bool,
) -> (PeerConnection, tokio::task::JoinHandle<()>) {
    connect_with_bitfield(ctx, peer, vec![0x80], unchoke).await
}

async fn connect(
    ctx: &PeerTaskContext,
    peer: &str,
) -> (PeerConnection, tokio::task::JoinHandle<()>) {
    connect_with_choke(ctx, peer, true).await
}

async fn next_request(conn: &mut PeerConnection) -> (u32, u32, usize) {
    loop {
        if let PeerMessage::Request {
            index,
            begin,
            length,
        } = conn.recv().await.unwrap()
        {
            return (index, begin, length as usize);
        }
    }
}

async fn request(conn: &mut PeerConnection) -> (u32, usize) {
    loop {
        if let PeerMessage::Request {
            index: 0,
            begin,
            length,
        } = conn.recv().await.unwrap()
        {
            return (begin, length as usize);
        }
    }
}

async fn blocks(conn: &mut PeerConnection, count: usize, byte: u8) {
    for _ in 0..count {
        let (begin, len) = request(conn).await;
        conn.send(&PeerMessage::Piece {
            index: 0,
            begin,
            data: vec![byte; len],
        })
        .await
        .unwrap();
    }
}

async fn send_tiny_block(conn: &mut PeerConnection, piece: u32, begin: u32, len: usize) {
    conn.send(&PeerMessage::Piece {
        index: piece,
        begin,
        data: vec![tiny_piece_byte(piece); len],
    })
    .await
    .unwrap();
}

async fn wait_until(mut condition: impl FnMut() -> bool, message: &str) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if condition() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{message}"));
}

async fn claim(
    ctx: &PeerTaskContext,
    peer: &str,
    epoch: u64,
    id: u64,
    bytes: u64,
) -> PeerBandwidthAccount {
    let mut remote = PeerBandwidthAccount::new("local".into());
    remote.receipt_epoch = epoch;
    remote.record_upload(bytes);
    let mut guard = ctx.sessions.write().await;
    let session = guard.get_session_mut(&ctx.session_id).unwrap();
    let account = session
        .incentive_accounts
        .get_mut(peer)
        .expect("accepted blocks must belong to this peer");
    assert!(account.record_receipt(build_receipt(
        &remote,
        ctx.metainfo.info_hash,
        0,
        id,
        peer,
        id
    )));
    account.clone()
}

#[tokio::test]
async fn failed_hash_or_write_retires_only_the_failed_attempt() {
    tokio::time::timeout(Duration::from_secs(10), async {
        for bad_hash in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let ctx = transfer(dir.path());
            let conflict = dir.path().join("transfer");
            if !bad_hash {
                std::fs::write(&conflict, b"occupied").unwrap();
            }
            let (mut conn, task) = connect(&ctx, FIRST).await;
            blocks(&mut conn, 16, if bad_hash { 43 } else { 42 }).await;
            let (begin, len) = request(&mut conn).await;
            assert_eq!(begin, 0);
            assert_eq!(
                claim(&ctx, FIRST, 1, 1, PIECE)
                    .await
                    .agreed_owed()
                    .unwrap()
                    .bytes,
                0
            );
            if !bad_hash {
                std::fs::remove_file(&conflict).unwrap();
            }
            conn.send(&PeerMessage::Piece {
                index: 0,
                begin,
                data: vec![42; len],
            })
            .await
            .unwrap();
            blocks(&mut conn, 15, 42).await;
            drop(conn);
            task.await.unwrap();
            let account = claim(&ctx, FIRST, 1, 2, 2 * PIECE).await;
            assert_eq!(account.agreed_owed().unwrap().bytes, PIECE);
            assert_eq!(account.total_bytes_downloaded, PIECE);
        }
    })
    .await
    .unwrap();
}

#[test]
fn abort_while_disk_write_is_queued_releases_claim_without_debt() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let dir = tempfile::tempdir().unwrap();
            let ctx = transfer(dir.path());
            let (mut conn, task) = connect(&ctx, FIRST).await;
            let (release, wait) = std::sync::mpsc::channel::<()>();
            let blocker =
                tokio::task::spawn_blocking(move || wait.recv_timeout(Duration::from_secs(15)));
            blocks(&mut conn, 16, 42).await;
            while !ctx.scheduler.lock().unwrap().writing_pieces.contains(&0) {
                tokio::task::yield_now().await;
            }
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            release.send(()).unwrap();
            blocker.await.unwrap().unwrap();
            assert!(PieceWriteClaim::acquire(ctx.scheduler.clone(), 0).is_some());
            let account = claim(&ctx, FIRST, 1, 1, PIECE).await;
            assert_eq!(account.agreed_owed().unwrap().bytes, 0);
            assert_eq!(account.total_bytes_downloaded, 0);
        })
        .await
        .unwrap();
    });
}

#[tokio::test]
async fn completion_after_epoch_change_splits_credit() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let ctx = transfer(dir.path());
        let (mut conn, task) = connect(&ctx, FIRST).await;
        blocks(&mut conn, 8, 42).await;
        let (begin, len) = request(&mut conn).await;
        assert_eq!(begin, 128 * 1024);
        assert_eq!(
            claim(&ctx, FIRST, 1, 1, PIECE / 2)
                .await
                .agreed_owed()
                .unwrap()
                .bytes,
            0
        );
        claim(&ctx, FIRST, 2, 1, 0).await;
        conn.send(&PeerMessage::Piece {
            index: 0,
            begin,
            data: vec![42; len],
        })
        .await
        .unwrap();
        blocks(&mut conn, 7, 42).await;
        drop(conn);
        task.await.unwrap();
        assert!(crate::engine_disk::piece_on_disk_matches(&ctx.metainfo, dir.path(), 0).await);
        let account = claim(&ctx, FIRST, 2, 2, PIECE / 2).await;
        assert_eq!(
            ctx.sessions.read().await.list_sessions()[0].bytes_downloaded,
            256 * 1024
        );
        assert_eq!(account.total_bytes_downloaded, 256 * 1024);
        assert_eq!(account.agreed_owed().unwrap().bytes, 128 * 1024);
        assert_eq!(account.calculate_owed(), 6_103);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn abandoned_piece_cannot_be_paid_to_the_original_owner() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = transfer(dir.path());
        let (mut first, task) = connect(&ctx, FIRST).await;
        blocks(&mut first, 8, 42).await;
        assert_eq!(request(&mut first).await.0, 128 * 1024);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        ctx.task_id = [3; 20];
        let (mut second, task) = connect(&ctx, SECOND).await;
        blocks(&mut second, 16, 42).await;
        drop(second);
        task.await.unwrap();
        assert_eq!(
            claim(&ctx, FIRST, 1, 1, PIECE / 2).await.calculate_owed(),
            0
        );
        let winner = claim(&ctx, SECOND, 1, 1, PIECE).await;
        assert_eq!(winner.agreed_owed().unwrap().bytes, PIECE);
        assert_eq!(winner.calculate_owed(), 12_207);
        assert_eq!(
            ctx.sessions.read().await.list_sessions()[0].bytes_downloaded,
            PIECE
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn requests_wait_for_unchoke_and_choke_releases_them() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let ctx = transfer(dir.path());
        let (mut conn, task) = connect_with_choke(&ctx, FIRST, false).await;

        // No block request may be sent while the remote is choked. Drain any
        // extension/address message from the peer task, then require silence
        // until the peer sends Unchoke.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
        loop {
            match tokio::time::timeout_at(deadline, conn.recv()).await {
                Ok(Ok(PeerMessage::Request { .. })) => {
                    panic!("request sent before remote Unchoke")
                }
                Ok(Ok(_)) => continue,
                Ok(Err(_)) => panic!("peer connection closed before Unchoke"),
                Err(_) => break,
            }
        }

        conn.send(&PeerMessage::Unchoke).await.unwrap();
        let (first_begin, _) = tokio::time::timeout(Duration::from_secs(2), request(&mut conn))
            .await
            .expect("request after Unchoke");
        assert_eq!(first_begin, 0);
        assert_eq!(
            ctx.scheduler.lock().unwrap().outstanding_for(ctx.task_id),
            1
        );

        conn.send(&PeerMessage::Choke).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if ctx.scheduler.lock().unwrap().outstanding_for(ctx.task_id) == 0 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("Choke must release unanswered block leases");

        conn.send(&PeerMessage::Unchoke).await.unwrap();
        let (retry_begin, _) = tokio::time::timeout(Duration::from_secs(2), request(&mut conn))
            .await
            .expect("request reissued after second Unchoke");
        assert_eq!(retry_begin, 0);

        drop(conn);
        task.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn choke_hands_a_partial_piece_to_a_second_peer() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let ctx = transfer(dir.path());
        let (mut first, first_task) = connect(&ctx, FIRST).await;
        let (begin, len) = request(&mut first).await;
        assert_eq!(begin, 0);

        let mut second_ctx = ctx.clone();
        second_ctx.task_id = [3; 20];
        let (mut second, second_task) = connect(&second_ctx, SECOND).await;
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if ctx
                    .scheduler
                    .lock()
                    .unwrap()
                    .tracker
                    .peer_has_piece(&second_ctx.task_id, 0)
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the second peer must advertise the piece before the Choke");

        first
            .send(&PeerMessage::Piece {
                index: 0,
                begin,
                data: vec![42; len],
            })
            .await
            .unwrap();
        assert_eq!(request(&mut first).await.0, 16 * 1024);

        first.send(&PeerMessage::Choke).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let released = {
                    let scheduler = ctx.scheduler.lock().unwrap();
                    scheduler
                        .requested_block_length(0, 0, ctx.task_id)
                        .is_none()
                        && scheduler
                            .requested_block_length(0, 16 * 1024, ctx.task_id)
                            .is_none()
                };
                if released {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("Choke must hand off the partial piece when another peer has it");

        let (handoff_begin, handoff_len) =
            tokio::time::timeout(Duration::from_secs(2), request(&mut second))
                .await
                .expect("the second peer must receive the handed-off piece");
        assert_eq!(handoff_begin, 0);
        second
            .send(&PeerMessage::Piece {
                index: 0,
                begin: handoff_begin,
                data: vec![42; handoff_len],
            })
            .await
            .unwrap();
        blocks(&mut second, 15, 42).await;

        drop(second);
        second_task.await.unwrap();
        drop(first);
        first_task.await.unwrap();
        assert!(crate::engine_disk::piece_on_disk_matches(&ctx.metainfo, dir.path(), 0).await);
        assert_eq!(
            claim(&ctx, FIRST, 1, 1, 16 * 1024)
                .await
                .agreed_owed()
                .unwrap()
                .bytes,
            0
        );
        assert_eq!(
            claim(&ctx, SECOND, 1, 1, PIECE)
                .await
                .agreed_owed()
                .unwrap()
                .bytes,
            PIECE
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_later_advertising_peer_hands_off_a_choked_piece() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let ctx = transfer(dir.path());
        let (mut first, first_task) = connect(&ctx, FIRST).await;
        let (begin, len) = request(&mut first).await;
        assert_eq!(begin, 0);
        first
            .send(&PeerMessage::Piece {
                index: 0,
                begin,
                data: vec![42; len],
            })
            .await
            .unwrap();
        assert_eq!(request(&mut first).await.0, 16 * 1024);

        first.send(&PeerMessage::Choke).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let only_source = {
                    let scheduler = ctx.scheduler.lock().unwrap();
                    scheduler
                        .requested_block_length(0, 16 * 1024, ctx.task_id)
                        .is_none()
                        && scheduler
                            .requested_block_length(0, 0, ctx.task_id)
                            .is_some()
                };
                if only_source {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the only source must keep its received block after Choke");

        let mut second_ctx = ctx.clone();
        second_ctx.task_id = [3; 20];
        let (mut second, second_task) = connect(&second_ctx, SECOND).await;
        let (handoff_begin, handoff_len) =
            tokio::time::timeout(Duration::from_secs(2), request(&mut second))
                .await
                .expect("the later advertiser must receive the handed-off piece");
        assert_eq!(handoff_begin, 0);
        second
            .send(&PeerMessage::Piece {
                index: 0,
                begin: handoff_begin,
                data: vec![42; handoff_len],
            })
            .await
            .unwrap();
        blocks(&mut second, 15, 42).await;

        drop(second);
        second_task.await.unwrap();
        drop(first);
        first_task.await.unwrap();
        assert!(crate::engine_disk::piece_on_disk_matches(&ctx.metainfo, dir.path(), 0).await);
        assert_eq!(
            claim(&ctx, FIRST, 1, 1, 16 * 1024)
                .await
                .agreed_owed()
                .unwrap()
                .bytes,
            0
        );
        assert_eq!(
            claim(&ctx, SECOND, 1, 1, PIECE)
                .await
                .agreed_owed()
                .unwrap()
                .bytes,
            PIECE
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn saturated_shared_assembly_budget_completes_without_crediting_rejected_blocks() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let ctx = tiny_transfer(dir.path(), 4);
        let peers = [FIRST, SECOND, THIRD, FOURTH];
        let mut conns = Vec::new();
        let mut tasks = Vec::new();
        let mut task_ids = Vec::new();
        for (index, peer) in peers.iter().enumerate() {
            let mut peer_ctx = ctx.clone();
            peer_ctx.task_id = [index as u8 + 2; 20];
            task_ids.push(peer_ctx.task_id);
            let (conn, task) = connect_with_bitfield(
                &peer_ctx,
                peer,
                single_piece_bitfield(index as u32, 4),
                true,
            )
            .await;
            conns.push(conn);
            tasks.push(task);
        }

        let mut initial = Vec::new();
        for conn in conns.iter_mut() {
            initial.push(next_request(conn).await);
        }
        let mut pieces: Vec<u32> = initial.iter().map(|request| request.0).collect();
        pieces.sort_unstable();
        assert_eq!(pieces, vec![0, 1, 2, 3]);

        // Fill both committed capacity slots with active incomplete pieces.
        for index in 0..2 {
            let (piece, begin, len) = initial[index];
            send_tiny_block(&mut conns[index], piece, begin, len).await;
            let (next_piece, next_begin, _) = next_request(&mut conns[index]).await;
            assert_eq!(next_piece, piece);
            assert_eq!(next_begin, 16 * 1024);
        }

        // The other two peers cannot start new assemblers while saturated.
        for (index, conn) in conns.iter_mut().enumerate().skip(2) {
            let (piece, begin, len) = initial[index];
            send_tiny_block(conn, piece, begin, len).await;
            let task_id = task_ids[index];
            wait_until(
                || {
                    ctx.scheduler
                        .lock()
                        .unwrap()
                        .requested_block_length(piece, begin, task_id)
                        .is_none()
                },
                "a saturated budget must reject and clear the new piece block",
            )
            .await;
        }
        {
            let guard = ctx.sessions.read().await;
            let session = guard.get_session(&ctx.session_id).unwrap();
            for peer in [THIRD, FOURTH] {
                if let Some(account) = session.incentive_accounts.get(peer) {
                    assert_eq!(account.total_bytes_downloaded, 0);
                    assert_eq!(account.bytes_downloaded, 0);
                    assert_eq!(account.pieces.active_buffered(), 0);
                }
            }
        }

        // Active pieces keep requesting and complete, releasing capacity.
        for index in 0..2 {
            let (piece, _, _) = initial[index];
            send_tiny_block(&mut conns[index], piece, 16 * 1024, 16 * 1024).await;
            wait_until(
                || ctx.scheduler.lock().unwrap().tracker.have_count() > index,
                "active pieces must finish while the budget is saturated",
            )
            .await;
        }

        let mut remaining = Vec::new();
        for conn in conns.iter_mut().skip(2) {
            remaining.push(
                tokio::time::timeout(Duration::from_secs(2), next_request(conn))
                    .await
                    .expect("waiting peers must resume after capacity is released"),
            );
        }
        let mut remaining_pieces: Vec<u32> = remaining.iter().map(|request| request.0).collect();
        remaining_pieces.sort_unstable();
        assert_eq!(remaining_pieces, vec![2, 3]);
        for (index, &(piece, begin, len)) in remaining.iter().enumerate() {
            let peer_index = index + 2;
            send_tiny_block(&mut conns[peer_index], piece, begin, len).await;
            let (next_piece, next_begin, _) = next_request(&mut conns[peer_index]).await;
            assert_eq!(next_piece, piece);
            assert_eq!(next_begin, 16 * 1024);
            send_tiny_block(&mut conns[peer_index], piece, next_begin, 16 * 1024).await;
        }
        wait_until(
            || ctx.scheduler.lock().unwrap().tracker.is_complete(),
            "all pieces must complete after capacity is released",
        )
        .await;
        for piece in 0..4 {
            assert!(
                crate::engine_disk::piece_on_disk_matches(&ctx.metainfo, dir.path(), piece).await
            );
        }
        {
            let guard = ctx.sessions.read().await;
            let session = guard.get_session(&ctx.session_id).unwrap();
            for peer in peers {
                let account = session.incentive_accounts.get(peer).unwrap();
                assert_eq!(account.total_bytes_downloaded, TINY_PIECE);
                assert_eq!(account.bytes_downloaded, TINY_PIECE);
                assert_eq!(account.pieces.active_buffered(), 0);
            }
        }
        drop(conns);
        for task in tasks {
            task.await.unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn disconnecting_peer_releases_shared_budget_and_blocked_peer_resumes() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let ctx = tiny_transfer(dir.path(), 3);

        let mut first_ctx = ctx.clone();
        first_ctx.task_id = [2; 20];
        let (mut first, first_task) =
            connect_with_bitfield(&first_ctx, FIRST, single_piece_bitfield(0, 3), true).await;
        let mut second_ctx = ctx.clone();
        second_ctx.task_id = [3; 20];
        let (mut second, second_task) =
            connect_with_bitfield(&second_ctx, SECOND, single_piece_bitfield(1, 3), true).await;
        let mut third_ctx = ctx.clone();
        third_ctx.task_id = [4; 20];
        let (mut third, third_task) =
            connect_with_bitfield(&third_ctx, THIRD, single_piece_bitfield(2, 3), true).await;

        let first_request = next_request(&mut first).await;
        let second_request = next_request(&mut second).await;
        let third_request = next_request(&mut third).await;

        let (first_piece, first_begin, first_len) = first_request;
        send_tiny_block(&mut first, first_piece, first_begin, first_len).await;
        let (pending_piece, pending_begin, _) = next_request(&mut first).await;
        assert_eq!(pending_piece, first_piece);
        assert_eq!(pending_begin, 16 * 1024);

        let (second_piece, second_begin, second_len) = second_request;
        send_tiny_block(&mut second, second_piece, second_begin, second_len).await;
        let (second_pending_piece, second_pending_begin, _) = next_request(&mut second).await;
        assert_eq!(second_pending_piece, second_piece);
        assert_eq!(second_pending_begin, 16 * 1024);

        let (blocked_piece, blocked_begin, blocked_len) = third_request;
        send_tiny_block(&mut third, blocked_piece, blocked_begin, blocked_len).await;
        wait_until(
            || {
                ctx.scheduler
                    .lock()
                    .unwrap()
                    .requested_block_length(blocked_piece, blocked_begin, third_ctx.task_id)
                    .is_none()
            },
            "saturation must reject the third peer's block",
        )
        .await;
        {
            let guard = ctx.sessions.read().await;
            let session = guard.get_session(&ctx.session_id).unwrap();
            if let Some(account) = session.incentive_accounts.get(THIRD) {
                assert_eq!(account.total_bytes_downloaded, 0);
                assert_eq!(account.bytes_downloaded, 0);
                assert_eq!(account.pieces.active_buffered(), 0);
            }
        }

        first_task.abort();
        assert!(first_task.await.unwrap_err().is_cancelled());
        drop(first);

        let (resumed_piece, begin, len) =
            tokio::time::timeout(Duration::from_secs(2), next_request(&mut third))
                .await
                .expect(
                    "the blocked peer must resume after the disconnected peer releases capacity",
                );
        assert_eq!(resumed_piece, 2);
        assert_eq!(begin, 0);
        assert_eq!(len, 16 * 1024);
        send_tiny_block(&mut third, resumed_piece, begin, len).await;
        let (piece, next_begin, _) = next_request(&mut third).await;
        assert_eq!(piece, resumed_piece);
        assert_eq!(next_begin, 16 * 1024);
        send_tiny_block(&mut third, piece, next_begin, 16 * 1024).await;
        wait_until(
            || {
                ctx.scheduler
                    .lock()
                    .unwrap()
                    .tracker
                    .has_piece(resumed_piece)
            },
            "the blocked peer must complete the released piece",
        )
        .await;

        send_tiny_block(
            &mut second,
            second_pending_piece,
            second_pending_begin,
            16 * 1024,
        )
        .await;
        wait_until(
            || ctx.scheduler.lock().unwrap().tracker.have_count() == 2,
            "the remaining active peer must complete its piece",
        )
        .await;
        {
            let scheduler = ctx.scheduler.lock().unwrap();
            assert!(scheduler.tracker.has_piece(1));
            assert!(scheduler.tracker.has_piece(2));
            assert!(!scheduler.tracker.has_piece(0));
        }
        for piece in 1..3 {
            assert!(
                crate::engine_disk::piece_on_disk_matches(&ctx.metainfo, dir.path(), piece).await
            );
        }
        assert!(!crate::engine_disk::piece_on_disk_matches(&ctx.metainfo, dir.path(), 0).await);
        {
            let guard = ctx.sessions.read().await;
            let session = guard.get_session(&ctx.session_id).unwrap();
            assert!(session.incentive_accounts.get(FIRST).is_none_or(|account| {
                account.total_bytes_downloaded == 0
                    && account.bytes_downloaded == 0
                    && account.pieces.active_buffered() == 0
            }));
            let second_account = session.incentive_accounts.get(SECOND).unwrap();
            assert_eq!(second_account.total_bytes_downloaded, TINY_PIECE);
            assert_eq!(second_account.bytes_downloaded, TINY_PIECE);
            let third_account = session.incentive_accounts.get(THIRD).unwrap();
            assert_eq!(third_account.total_bytes_downloaded, TINY_PIECE);
            assert_eq!(third_account.bytes_downloaded, TINY_PIECE);
            assert_eq!(third_account.pieces.active_buffered(), 0);
        }
        drop(second);
        drop(third);
        second_task.await.unwrap();
        third_task.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stalled_owner_reclaim_releases_shared_budget_without_credit() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let ctx = tiny_transfer(dir.path(), 3);

        let mut first_ctx = ctx.clone();
        first_ctx.task_id = [2; 20];
        let (mut first, first_task) =
            connect_with_bitfield(&first_ctx, FIRST, single_piece_bitfield(0, 3), true).await;
        let mut second_ctx = ctx.clone();
        second_ctx.task_id = [3; 20];
        let (mut second, second_task) =
            connect_with_bitfield(&second_ctx, SECOND, single_piece_bitfield(1, 3), true).await;
        let mut third_ctx = ctx.clone();
        third_ctx.task_id = [4; 20];
        let (mut third, third_task) =
            connect_with_bitfield(&third_ctx, THIRD, single_piece_bitfield(2, 3), true).await;

        let first_request = next_request(&mut first).await;
        let second_request = next_request(&mut second).await;
        let third_request = next_request(&mut third).await;

        let (first_piece, first_begin, first_len) = first_request;
        send_tiny_block(&mut first, first_piece, first_begin, first_len).await;
        let (first_next_piece, first_next_begin, _) = next_request(&mut first).await;
        assert_eq!(first_next_piece, first_piece);
        assert_eq!(first_next_begin, 16 * 1024);

        let (second_piece, second_begin, second_len) = second_request;
        send_tiny_block(&mut second, second_piece, second_begin, second_len).await;
        let (second_next_piece, second_next_begin, _) = next_request(&mut second).await;
        assert_eq!(second_next_piece, second_piece);
        assert_eq!(second_next_begin, 16 * 1024);

        let (third_piece, third_begin, third_len) = third_request;
        send_tiny_block(&mut third, third_piece, third_begin, third_len).await;
        wait_until(
            || {
                ctx.scheduler
                    .lock()
                    .unwrap()
                    .requested_block_length(third_piece, third_begin, third_ctx.task_id)
                    .is_none()
            },
            "saturation must reject the third peer's block",
        )
        .await;

        ctx.scheduler
            .lock()
            .unwrap()
            .expire_piece_owner_for_test(first_piece);
        first.send(&PeerMessage::Choke).await.unwrap();
        wait_until(
            || {
                ctx.scheduler
                    .lock()
                    .unwrap()
                    .can_reserve_assembler_capacity(TINY_PIECE)
            },
            "reclaiming the stalled owner must release its committed capacity",
        )
        .await;

        let (resumed_piece, begin, len) =
            tokio::time::timeout(Duration::from_secs(2), next_request(&mut third))
                .await
                .expect("the blocked peer must resume after the stalled owner is reclaimed");
        assert_eq!(resumed_piece, 2);
        assert_eq!(begin, 0);
        assert_eq!(len, 16 * 1024);
        send_tiny_block(&mut third, resumed_piece, begin, len).await;
        let (piece, next_begin, _) = next_request(&mut third).await;
        assert_eq!(piece, resumed_piece);
        assert_eq!(next_begin, 16 * 1024);
        send_tiny_block(&mut third, piece, next_begin, 16 * 1024).await;
        wait_until(
            || {
                ctx.scheduler
                    .lock()
                    .unwrap()
                    .tracker
                    .has_piece(resumed_piece)
            },
            "the blocked peer must complete its piece after reclamation",
        )
        .await;

        send_tiny_block(&mut second, second_next_piece, second_next_begin, 16 * 1024).await;
        wait_until(
            || ctx.scheduler.lock().unwrap().tracker.have_count() == 2,
            "the other active peer must complete its piece",
        )
        .await;
        {
            let guard = ctx.sessions.read().await;
            let session = guard.get_session(&ctx.session_id).unwrap();
            assert!(session.incentive_accounts.get(FIRST).is_none_or(|account| {
                account.total_bytes_downloaded == 0
                    && account.bytes_downloaded == 0
                    && account.pieces.active_buffered() == 0
            }));
            let second_account = session.incentive_accounts.get(SECOND).unwrap();
            assert_eq!(second_account.total_bytes_downloaded, TINY_PIECE);
            assert_eq!(second_account.bytes_downloaded, TINY_PIECE);
            let third_account = session.incentive_accounts.get(THIRD).unwrap();
            assert_eq!(third_account.total_bytes_downloaded, TINY_PIECE);
            assert_eq!(third_account.bytes_downloaded, TINY_PIECE);
            assert_eq!(third_account.pieces.active_buffered(), 0);
        }
        drop(first);
        drop(second);
        drop(third);
        first_task.await.unwrap();
        second_task.await.unwrap();
        third_task.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn saturated_piece_rejection_clears_all_pipelined_leases() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let ctx = tiny_transfer(dir.path(), 3);
        ctx.scheduler.lock().unwrap().max_pipelined_blocks = 5;

        let mut first_ctx = ctx.clone();
        first_ctx.task_id = [2; 20];
        let (mut first, first_task) =
            connect_with_bitfield(&first_ctx, FIRST, single_piece_bitfield(0, 3), true).await;
        let mut second_ctx = ctx.clone();
        second_ctx.task_id = [3; 20];
        let (mut second, second_task) =
            connect_with_bitfield(&second_ctx, SECOND, single_piece_bitfield(1, 3), true).await;
        let mut third_ctx = ctx.clone();
        third_ctx.task_id = [4; 20];
        let (mut third, third_task) =
            connect_with_bitfield(&third_ctx, THIRD, single_piece_bitfield(2, 3), true).await;

        let first_request = next_request(&mut first).await;
        let second_request = next_request(&mut second).await;
        let third_request = next_request(&mut third).await;

        send_tiny_block(
            &mut first,
            first_request.0,
            first_request.1,
            first_request.2,
        )
        .await;
        send_tiny_block(
            &mut second,
            second_request.0,
            second_request.1,
            second_request.2,
        )
        .await;
        wait_until(
            || {
                !ctx.scheduler
                    .lock()
                    .unwrap()
                    .can_reserve_assembler_capacity(TINY_PIECE)
            },
            "the first two peers must saturate the assembly budget",
        )
        .await;
        send_tiny_block(
            &mut third,
            third_request.0,
            third_request.1,
            third_request.2,
        )
        .await;

        let third_piece = third_request.0;
        let third_task_id = third_ctx.task_id;
        wait_until(
            || {
                let scheduler = ctx.scheduler.lock().unwrap();
                scheduler.outstanding_for(third_task_id) == 0
                    && scheduler
                        .requested_block_length(third_piece, 0, third_task_id)
                        .is_none()
                    && scheduler
                        .requested_block_length(third_piece, 16 * 1024, third_task_id)
                        .is_none()
            },
            "saturated rejection must clear the third peer's pipelined leases",
        )
        .await;
        let responder = tokio::spawn(async move {
            let mut requests = 0usize;
            loop {
                match tokio::time::timeout(Duration::from_millis(120), third.recv()).await {
                    Ok(Ok(PeerMessage::Request {
                        index,
                        begin,
                        length,
                    })) => {
                        requests += 1;
                        if requests >= 50 {
                            break;
                        }
                        if third
                            .send(&PeerMessage::Piece {
                                index,
                                begin,
                                data: vec![tiny_piece_byte(index); length as usize],
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(Ok(_)) => continue,
                    Ok(Err(_)) | Err(_) => break,
                }
            }
            (requests, third)
        });
        let (requests, third) = responder.await.unwrap();
        assert!(
            requests <= 2,
            "saturated rejection must stop request churn after initial leases, saw {requests}"
        );
        {
            let scheduler = ctx.scheduler.lock().unwrap();
            assert_eq!(scheduler.outstanding_for(third_task_id), 0);
            assert!(scheduler
                .requested_block_length(third_piece, 0, third_task_id)
                .is_none());
            assert!(scheduler
                .requested_block_length(third_piece, 16 * 1024, third_task_id)
                .is_none());
        }
        drop(first);
        drop(second);
        drop(third);
        first_task.await.unwrap();
        second_task.await.unwrap();
        third_task.await.unwrap();
    })
    .await
    .unwrap();
}
