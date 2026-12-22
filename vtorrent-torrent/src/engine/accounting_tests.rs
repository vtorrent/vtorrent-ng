use super::*;
use crate::incentive::{build_receipt, PeerBandwidthAccount};
use crate::metadata::{build_ut_vtr_address, build_ut_vtr_handshake, OUR_UT_VTR_ID};
use crate::session::TorrentSession;

const PIECE: u64 = 256 * 1024;
const FIRST: &str = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
const SECOND: &str = "VH6w62jDRYpYHjR2eJjFzXRC4MQvvs93a6";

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

async fn connect_with_choke(
    ctx: &PeerTaskContext,
    peer: &str,
    unchoke: bool,
) -> (PeerConnection, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let task = tokio::spawn(run_peer_task(listener.local_addr().unwrap(), ctx.clone()));
    let (stream, _) = listener.accept().await.unwrap();
    let (hash, _, mut conn) = PeerConnection::accept(stream, &[ctx.metainfo.info_hash])
        .await
        .unwrap();
    conn.accept_reply(hash, [8; 20]).await.unwrap();
    let mut messages = vec![PeerMessage::Bitfield { bits: vec![0x80] }];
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

async fn connect(
    ctx: &PeerTaskContext,
    peer: &str,
) -> (PeerConnection, tokio::task::JoinHandle<()>) {
    connect_with_choke(ctx, peer, true).await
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
