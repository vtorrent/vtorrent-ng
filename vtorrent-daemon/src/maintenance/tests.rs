use crate::maintenance::{router, Service};
use axum::{body::Body, http::Request};
use serde_json::{json, Value};
use std::sync::{Arc, Barrier};
use tower::ServiceExt;
use vtorrent_store::store::checkpoint::Report;
use zeroize::Zeroizing;

const URL: &str = "/api/v1/admin/reindex";
fn request(body: String, key: &str) -> Request<Body> {
    Request::post(URL)
        .header("content-type", "application/json")
        .header("x-admin-key", key)
        .body(Body::from(body))
        .unwrap()
}
fn valid() -> Value {
    json!({"mode":"full","expected_tip_hash":hex::encode([1;32]),"confirm":true})
}

#[tokio::test]
async fn maintenance_auth_and_schema() {
    let secret = rand::random::<[u8; 32]>();
    let key = hex::encode(secret);
    let svc = Service::new(
        Zeroizing::new(secret),
        "regtest",
        "regtest",
        (2, [1; 32]),
        Arc::new(|_, _| panic!("must not run")),
    );
    let app = router(svc.clone());
    let mut duplicate = request(valid().to_string(), &key);
    duplicate
        .headers_mut()
        .append("x-admin-key", key.parse().unwrap());
    let ordinary = Request::post(URL)
        .header("x-api-key", &key)
        .body(Body::from("bad"))
        .unwrap();
    for req in [
        ordinary,
        duplicate,
        request("bad".into(), "bad"),
        request(valid().to_string(), &hex::encode([0; 32])),
    ] {
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), 401);
    }
    for (field, value) in [
        ("from_height", json!(0)),
        ("from_height", Value::Null),
        ("mode", json!("checkpoint")),
        ("mode", json!("create")),
        ("path", json!("x")),
        ("expected_tip_hash", json!("abc")),
        ("confirm", json!(false)),
    ] {
        let mut body = valid();
        body[field] = value;
        assert_eq!(
            app.clone()
                .oneshot(request(body.to_string(), &key))
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert_eq!(
        app.oneshot(request(" ".repeat(4097), &key))
            .await
            .unwrap()
            .status(),
        413
    );
    assert_eq!(svc.status().state, "idle");
}

#[tokio::test]
async fn maintenance_normal_router_excludes_reindex() {
    let app = vtorrent_rpc::server::build_router(vtorrent_rpc::state::AppState::new());
    for method in ["GET", "POST"] {
        let req = Request::builder()
            .method(method)
            .uri(URL)
            .body(Body::empty())
            .unwrap();
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), 404);
    }
}

#[tokio::test]
async fn maintenance_rejects_trailing_and_duplicate_json() {
    let secret = rand::random::<[u8; 32]>();
    let key = hex::encode(secret);
    let app = router(Service::new(
        Zeroizing::new(secret),
        "regtest",
        "regtest",
        (2, [1; 32]),
        Arc::new(|_, _| panic!("must not run")),
    ));
    for body in [
        format!("{}{{}}", valid()),
        valid().to_string().replacen('{', "{\"confirm\":true,", 1),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(request(body, &key))
                .await
                .unwrap()
                .status(),
            400
        );
    }
}

#[tokio::test]
async fn maintenance_disconnect_busy_and_drain() {
    let secret = rand::random::<[u8; 32]>();
    let key = hex::encode(secret);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let gate = Arc::new(Barrier::new(2));
    let wait = gate.clone();
    let svc = Service::new(
        Zeroizing::new(secret),
        "regtest",
        "regtest",
        (2, [1; 32]),
        Arc::new(move |_, progress| {
            progress("replay", 1);
            tx.send(()).unwrap();
            wait.wait();
            Ok(Report {
                height: 2,
                hash: [1; 32],
                replayed: 2,
            })
        }),
    );
    let app = router(svc.clone());
    let send = || app.clone().oneshot(request(valid().to_string(), &key));
    let (a, b) = tokio::join!(send(), send());
    let mut codes = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    codes.sort();
    rx.recv().await.unwrap();
    let running = svc.status();
    let busy = send().await.unwrap().status();
    svc.stop();
    let draining = svc.drain();
    tokio::pin!(draining);
    let early = tokio::select! {biased; _=&mut draining=>true,_=std::future::ready(())=>false};
    gate.wait();
    assert!(!early);
    draining.await;
    assert_eq!(codes, [202, 409]);
    assert_eq!(busy, 409);
    assert_eq!(running.state, "running");
    assert_eq!(running.current_height, 1);
    assert_eq!(svc.status().state, "succeeded");
    assert_eq!(send().await.unwrap().status(), 503);
}

#[tokio::test]
async fn maintenance_worker_failure_is_terminal() {
    if std::env::var_os("VTR_TEST_PANIC_CHILD").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "maintenance::tests::maintenance_worker_failure_is_terminal",
                "--nocapture",
            ])
            .env("VTR_TEST_PANIC_CHILD", "1")
            .output()
            .unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("private failure"));
        assert!(stderr.contains("maintenance panic"));
        return;
    }
    super::install_panic_hook();
    let secret = rand::random::<[u8; 32]>();
    let key = hex::encode(secret);
    let svc = Service::new(
        Zeroizing::new(secret),
        "regtest",
        "regtest",
        (2, [1; 32]),
        Arc::new(|h, _| {
            if h.is_none() {
                panic!("private failure")
            }
            Err(vtorrent_store::error::StoreError::Corrupted(
                "private failure".into(),
            ))
        }),
    );
    for i in 1..=2 {
        let mut body = valid();
        if i == 2 {
            body["mode"] = json!("checkpoint");
            body["from_height"] = json!(1);
        }
        assert_eq!(
            router(svc.clone())
                .oneshot(request(body.to_string(), &key))
                .await
                .unwrap()
                .status(),
            202
        );
        svc.drain().await;
        let status = serde_json::to_value(svc.status()).unwrap();
        assert_eq!(status["state"], "failed");
        assert_eq!(status["job_id"], i);
        assert!(!status.to_string().contains("private"));
    }
}

#[cfg(unix)]
fn terminate_self() {
    assert!(std::process::Command::new("kill")
        .args(["-TERM", &std::process::id().to_string()])
        .status()
        .unwrap()
        .success());
}

#[cfg(unix)]
#[tokio::test]
async fn maintenance_ready_and_disconnect_shutdown() {
    use std::time::Duration;
    use vtorrent_store::store::{
        checkpoint::{MaintenanceStore, ReplayMode},
        BlockStore,
    };
    let Ok(case) = std::env::var("VTR_TEST_SHUTDOWN_CHILD") else {
        for case in ["ready", "active"] {
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "maintenance::tests::maintenance_ready_and_disconnect_shutdown",
                    "--nocapture",
                ])
                .env("VTR_TEST_SHUTDOWN_CHILD", case)
                .kill_on_drop(true);
            let result = tokio::time::timeout(Duration::from_secs(90), child.output())
                .await
                .unwrap()
                .unwrap();
            assert!(result.status.success(), "{case}: {}", result.status);
            assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        }
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chain.db");
    drop(BlockStore::open(&path).unwrap());
    let store = MaintenanceStore::open(&path, ReplayMode::Normal).unwrap();
    let hash = hex::encode(store.tip().1);
    let secret = rand::random::<[u8; 32]>();
    let key = hex::encode(secret);
    let (staged, mut reached) = tokio::sync::mpsc::unbounded_channel();
    let (release, gate) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(gate);
    let svc = Service::new(
        Zeroizing::new(secret),
        "mainnet",
        "normal",
        store.tip(),
        Arc::new(move |h, progress| {
            store.reindex(h, |phase, height| {
                progress(phase, height);
                if phase == "stage" {
                    staged.send(()).unwrap();
                    gate.lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(30))
                        .unwrap();
                }
            })
        }),
    );
    let addr = "127.0.0.1:0".parse().unwrap();
    if case == "ready" {
        super::listen(svc, addr, |_| terminate_self())
            .await
            .unwrap();
        return;
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(super::listen(svc.clone(), addr, move |bound| {
        tx.send(bound).unwrap()
    }));
    let url = format!("http://{}{URL}", rx.await.unwrap());
    let submit = || {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(&url)
            .header("connection", "close")
            .header("x-admin-key", &key)
            .json(&json!({"mode":"full","confirm":true,"expected_tip_hash":hash}))
            .send()
    };
    assert_eq!(submit().await.unwrap().status(), 202);
    reached.recv().await.unwrap();
    assert_eq!(submit().await.unwrap().status(), 409);
    terminate_self();
    while !svc.jobs.lock().unwrap().stopping {
        tokio::task::yield_now().await;
    }
    assert!(!server.is_finished());
    assert!(MaintenanceStore::open(&path, ReplayMode::Normal).is_err());
    release.send(()).unwrap();
    server.await.unwrap().unwrap();
    assert_eq!(svc.status().state, "succeeded");
    drop(svc);
    assert!(MaintenanceStore::open(&path, ReplayMode::Normal).is_ok());
}
