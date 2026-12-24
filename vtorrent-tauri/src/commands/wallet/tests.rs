use super::*;
use tauri::Manager;

fn unique_wallet_dir(tag: &str) -> std::path::PathBuf {
    tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join(format!("vtr-tauri-{tag}"))
}

fn arm_selection_probe(
    state: &AppState,
) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Receiver<()>) {
    let (attempt_tx, attempt_rx) = std::sync::mpsc::channel();
    let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
    *state.selection_probe.lock().unwrap() = Some(attempt_tx);
    *state.selection_acquired_probe.lock().unwrap() = Some(acquired_tx);
    (attempt_rx, acquired_rx)
}

/// Upper bound for a paused-repair rendezvous. These tests wait on real
/// Argon2 work, and CI runners under load can take several seconds per
/// derivation; restore now derives twice (backup and the 2FA guard).
/// Bound for the barrier-synchronised repair tests.
///
/// These perform real Argon2id wallet operations, so the bound is
/// wall-clock rather than a correctness limit. 30 seconds is ample at normal
/// speed and was exceeded under instrumentation, where the same work takes
/// several times longer.
const REPAIR_TEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

fn wait_for_selection_attempt(
    state: &AppState,
    attempt: &std::sync::mpsc::Receiver<()>,
    acquired: &std::sync::mpsc::Receiver<()>,
) {
    attempt
        .recv_timeout(REPAIR_TEST_TIMEOUT)
        .expect("the command must acquire the wallet selection guard");
    assert!(
        state.try_lock_wallet_selection().is_err(),
        "the repair must still hold the selection guard when the command attempts to enter"
    );
    assert!(
        acquired
            .recv_timeout(std::time::Duration::from_millis(500))
            .is_err(),
        "the competing command acquired the selection guard before repair released it"
    );
    *state.selection_probe.lock().unwrap() = None;
    *state.selection_acquired_probe.lock().unwrap() = None;
}

struct RepairRelease<'a> {
    barrier: &'a std::sync::Barrier,
    armed: bool,
}

impl RepairRelease<'_> {
    fn release(&mut self) {
        if self.armed {
            self.armed = false;
            self.barrier.wait();
        }
    }
}

impl Drop for RepairRelease<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.barrier.wait();
        }
    }
}

fn spawn_command<'scope, 'env, F, T>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    command: F,
) -> (
    std::thread::ScopedJoinHandle<'scope, T>,
    std::sync::mpsc::Receiver<()>,
)
where
    F: FnOnce() -> T + Send + 'scope,
    T: Send + 'scope,
{
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let handle = scope.spawn(move || {
        let result = command();
        let _ = done_tx.send(());
        result
    });
    (handle, done_rx)
}

fn finish_command<T>(
    handle: std::thread::ScopedJoinHandle<'_, T>,
    done: std::sync::mpsc::Receiver<()>,
) -> T {
    done.recv_timeout(REPAIR_TEST_TIMEOUT)
        .expect("the competing command must finish after the repair releases the guard");
    handle.join().unwrap()
}

/// Run a repair paused after authorization and invoke `attempt` while its
/// selection guard is held. `attempt` must release the barrier when done.
fn with_paused_repair(
    state: &tauri::State<'_, AppState>,
    passphrase: &str,
    attempt: impl FnOnce(&mut RepairRelease<'_>),
) -> String {
    use std::sync::{Arc, Barrier};
    let (authorized_tx, authorized_rx) = std::sync::mpsc::channel();
    let release = Arc::new(Barrier::new(2));
    {
        let release = Arc::clone(&release);
        *state.repair_authorized_hook.lock().unwrap() = Some(Box::new(move || {
            let _ = authorized_tx.send(());
            release.wait();
        }));
    }
    std::thread::scope(|scope| {
        let repair = scope.spawn({
            let state = state.clone();
            let passphrase = passphrase.to_owned();
            move || repair_btc_state(state, passphrase, None, true)
        });
        authorized_rx
            .recv_timeout(REPAIR_TEST_TIMEOUT)
            .expect("the repair must reach the authorization hook");
        let mut release = RepairRelease {
            barrier: release.as_ref(),
            armed: true,
        };
        attempt(&mut release);
        release.release();
        repair.join().unwrap().unwrap()
    })
}

fn assert_repair_states(wallet_path: &std::path::Path, seed: &[u8; 64]) {
    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
        let path = crate::commands::node::btc_utxo_path(Some(wallet_path), network, seed);
        assert!(path.is_file(), "missing {}", path.display());
        assert_eq!(
            std::fs::read(path.with_extension("initialized")).unwrap(),
            b"vtorrent-btc-initialized-v1\n"
        );
        let set = vtorrent_btc::utxo::UtxoSet::load(&path).unwrap();
        assert!(
            set.list().is_empty(),
            "{} is not the empty attested state",
            path.display()
        );
    }
}

fn snapshot_wallet_files(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().is_file())
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    entries.sort();
    entries
}

#[test]
fn repair_authorization_failures_create_no_intent() {
    use vtorrent_wallet::otp::TotpSecret;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("repair-auth");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wallet.vtr");
    let mut wallet = Wallet::create("test-pass").unwrap();
    let config = wallet.enable_2fa().unwrap();
    let secret = TotpSecret::from_base32(&config.secret_base32()).unwrap();
    let code = secret.current_code().unwrap();
    assert!(wallet.confirm_pending_2fa(&code).unwrap());
    wallet.save(&path).unwrap();
    let seed = crate::commands::node::wallet_btc_seed(&wallet).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(path.clone());

    let mainnet =
        crate::commands::node::btc_utxo_path(Some(&path), bitcoin::Network::Bitcoin, &seed);
    let regtest =
        crate::commands::node::btc_utxo_path(Some(&path), bitcoin::Network::Regtest, &seed);
    let intent = mainnet.with_extension("repair-pending");
    let assert_untouched = |label: &str| {
        assert!(!intent.exists(), "{label} created a repair intent");
        for state_path in [&mainnet, &regtest] {
            assert!(
                !state_path.exists(),
                "{label} created {}",
                state_path.display()
            );
            assert!(
                !state_path.with_extension("initialized").exists(),
                "{label} created an initialization marker"
            );
        }
        assert!(
            !std::fs::read_dir(&dir).unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".btc-repair-")),
            "{label} left repair staging"
        );
    };

    let error =
        repair_btc_state(state.clone(), "wrong-pass".into(), Some(code.clone()), true).unwrap_err();
    assert!(matches!(error, TauriError::Unauthorized(_)), "{error}");
    assert_untouched("a failed passphrase");

    let error = repair_btc_state(state.clone(), "test-pass".into(), None, true).unwrap_err();
    assert!(matches!(error, TauriError::TwoFAFailed), "{error}");
    assert_untouched("a missing OTP");

    let error = repair_btc_state(state.clone(), "test-pass".into(), Some(code), false).unwrap_err();
    assert!(matches!(error, TauriError::InvalidInput(_)), "{error}");
    assert_untouched("a false attestation");

    // Failed authorization must not rewrite existing states or a pending record.
    crate::commands::node::create_initial_btc_states(&path, &seed).unwrap();
    std::fs::write(&intent, b"pending-intent-bytes").unwrap();
    let snapshot = || {
        let mut entries: Vec<(String, Vec<u8>)> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.path().is_file())
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect();
        entries.sort();
        entries
    };
    let before = snapshot();
    for (passphrase, otp, attest) in [
        ("wrong-pass", Some("000000"), true),
        ("test-pass", None, true),
        ("test-pass", Some("000000"), false),
    ] {
        assert!(repair_btc_state(
            state.clone(),
            passphrase.into(),
            otp.map(str::to_owned),
            attest
        )
        .is_err());
        assert_eq!(
            snapshot(),
            before,
            "failed authorization changed wallet files"
        );
    }

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn authorized_repair_stays_bound_to_the_authenticated_wallet() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("repair-bound");
    std::fs::create_dir_all(&dir).unwrap();
    let first_path = dir.join("first.vtr");
    let second_path = dir.join("second.vtr");
    let first = Wallet::create("first-pass").unwrap();
    let second = Wallet::create("second-pass").unwrap();
    first.save(&first_path).unwrap();
    second.save(&second_path).unwrap();
    let first_seed = crate::commands::node::wallet_btc_seed(&first).unwrap();
    let second_seed = crate::commands::node::wallet_btc_seed(&second).unwrap();
    *state.wallet.lock().unwrap() = Some(first);
    *state.wallet_path.lock().unwrap() = Some(first_path.clone());
    state.set_app_data_dir(dir.clone());

    let message = with_paused_repair(&state, "first-pass", |release| {
        let (receiver, acquired) = arm_selection_probe(state.inner());
        std::thread::scope(|scope| {
            let (switch, done) = spawn_command(scope, {
                let state = state.clone();
                let second_path = second_path.to_string_lossy().into_owned();
                move || {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap()
                        .block_on(open_wallet(state, second_path, "second-pass".into(), None))
                }
            });
            wait_for_selection_attempt(state.inner(), &receiver, &acquired);
            assert_eq!(
                state.wallet_path.lock().unwrap().as_deref(),
                Some(first_path.as_path()),
                "open_wallet changed the selection before repair released it"
            );
            release.release();
            finish_command(switch, done).unwrap();
        });
    });
    assert!(message.contains("restart the node"));
    assert_eq!(
        state.wallet_path.lock().unwrap().as_deref(),
        Some(second_path.as_path())
    );
    assert_repair_states(&first_path, &first_seed);
    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
        let untouched =
            crate::commands::node::btc_utxo_path(Some(&second_path), network, &second_seed);
        assert!(
            !untouched.exists(),
            "the repair was redirected to {}",
            untouched.display()
        );
    }

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn repair_btc_state_creates_missing_state_and_refuses_overwrite() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("repair-btc");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wallet.vtr");
    let wallet = Wallet::create("test-pass").unwrap();
    wallet.save(&path).unwrap();
    let seed = crate::commands::node::wallet_btc_seed(&wallet).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(path.clone());

    let mainnet =
        crate::commands::node::btc_utxo_path(Some(&path), bitcoin::Network::Bitcoin, &seed);
    let held = vtorrent_btc::utxo::lock_state_path(&mainnet).unwrap();
    let error = repair_btc_state(state.clone(), "test-pass".into(), None, true).unwrap_err();
    assert!(matches!(error, TauriError::Wallet(_)), "{error:?}");
    assert!(
        error
            .to_string()
            .contains("close other app instances or quit"),
        "{error}"
    );
    assert!(
        !mainnet.with_extension("repair-pending").exists(),
        "a refused repair must not publish an intent"
    );
    drop(held);

    let message = repair_btc_state(state.clone(), "test-pass".into(), None, true).unwrap();
    assert!(message.contains("ready"));
    assert!(!message.contains("created"), "{message}");
    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
        let state_path = crate::commands::node::btc_utxo_path(Some(&path), network, &seed);
        assert!(state_path.exists(), "missing {}", state_path.display());
        let opened =
            crate::commands::node::open_btc_wallet_for_startup(&path, &seed, network).unwrap();
        drop(opened);
    }
    let completed = snapshot_wallet_files(&dir);
    let error = repair_btc_state(state.clone(), "test-pass".into(), None, true).unwrap_err();
    assert!(
        matches!(error, TauriError::BtcAssistedRecovery(_)),
        "{error:?}"
    );
    assert!(
        error
            .to_string()
            .contains("preserve all files and use assisted recovery"),
        "an existing state must require review: {error}"
    );
    assert!(
        repair_btc_state(state.clone(), "test-pass".into(), None, false).is_err(),
        "repair requires an explicit attestation"
    );
    assert_eq!(
        snapshot_wallet_files(&dir),
        completed,
        "a refused repeat request changed wallet files"
    );
    assert!(!mainnet.with_extension("repair-pending").exists());
    // Stage cleanup is best-effort; the success bar is the retired intent
    // and the durable states, not the absence of inert staging debris.
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn repair_success_with_totp_consumes_the_step_and_reports_ready() {
    use totp_rs::{Algorithm, TOTP};
    use vtorrent_wallet::otp::TotpSecret;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("repair-totp-ok");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wallet.vtr");
    let mut wallet = Wallet::create("test-pass").unwrap();
    let config = wallet.enable_2fa().unwrap();
    let secret = TotpSecret::from_base32(&config.secret_base32()).unwrap();
    let enrollment_code = secret.current_code().unwrap();
    assert!(wallet.confirm_pending_2fa(&enrollment_code).unwrap());
    wallet.save(&path).unwrap();
    let seed = crate::commands::node::wallet_btc_seed(&wallet).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(path.clone());

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let totp = TOTP::new(
        Algorithm::SHA1,
        6,
        1,
        30,
        secret.as_bytes().to_vec(),
        Some("vTorrent".into()),
        "vTorrent-Wallet".into(),
    )
    .unwrap();
    let repair_code = totp.generate((now / 30 + 1) * 30);

    let message = repair_btc_state(
        state.clone(),
        "test-pass".into(),
        Some(repair_code.clone()),
        true,
    )
    .unwrap();
    assert!(message.contains("ready"), "{message}");
    assert!(!message.contains("created"), "{message}");
    assert_repair_states(&path, &seed);

    let error =
        repair_btc_state(state.clone(), "test-pass".into(), Some(repair_code), true).unwrap_err();
    assert!(matches!(error, TauriError::Unauthorized(_)), "{error:?}");
    assert!(error.to_string().contains("already been used"), "{error}");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn contended_repair_with_a_pending_record_reports_the_pending_class() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("repair-contended");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wallet.vtr");
    let wallet = Wallet::create("test-pass").unwrap();
    wallet.save(&path).unwrap();
    let seed = crate::commands::node::wallet_btc_seed(&wallet).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(path.clone());

    let mainnet =
        crate::commands::node::btc_utxo_path(Some(&path), bitcoin::Network::Bitcoin, &seed);
    let regtest =
        crate::commands::node::btc_utxo_path(Some(&path), bitcoin::Network::Regtest, &seed);
    let intent = mainnet.with_extension("repair-pending");
    std::fs::write(&intent, b"pending").unwrap();
    let main_lock = vtorrent_btc::utxo::lock_state_path(&mainnet).unwrap();
    let reg_lock = vtorrent_btc::utxo::lock_state_path(&regtest).unwrap();
    let error = repair_btc_state(state.clone(), "test-pass".into(), None, true).unwrap_err();
    assert!(
        matches!(error, TauriError::BtcRepairPending(_)),
        "{error:?}"
    );
    assert!(
        error
            .to_string()
            .contains("process holds this wallet's state lock"),
        "{error}"
    );
    assert!(error.to_string().contains("pending"), "{error}");
    assert!(
        error
            .to_string()
            .contains("close other app instances or quit"),
        "{error}"
    );
    drop(main_lock);
    drop(reg_lock);
    std::fs::remove_file(&intent).unwrap();

    let main_lock = vtorrent_btc::utxo::lock_state_path(&mainnet).unwrap();
    let reg_lock = vtorrent_btc::utxo::lock_state_path(&regtest).unwrap();
    let error = repair_btc_state(state.clone(), "test-pass".into(), None, true).unwrap_err();
    assert!(matches!(error, TauriError::Wallet(_)), "{error:?}");
    assert!(
        error
            .to_string()
            .contains("close other app instances or quit"),
        "{error}"
    );
    drop(main_lock);
    drop(reg_lock);
    assert!(!mainnet.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn repair_error_classes_use_wrapper_text_and_variants() {
    let dir = unique_wallet_dir("repair-error-classes");
    std::fs::create_dir_all(&dir).unwrap();
    let mainnet = dir.join("btc_utxos-mainnet-0000000000000000.json");
    let regtest = dir.join("btc_utxos-regtest-0000000000000000.json");
    let paths = vtorrent_btc::repair::RepairPaths::new(mainnet.clone(), regtest).unwrap();
    std::fs::write(mainnet.with_extension("repair-pending"), b"pending").unwrap();
    let held = vtorrent_btc::utxo::lock_state_path(&mainnet).unwrap();
    let pending_contention = vtorrent_btc::utxo::lock_state_path(&mainnet).unwrap_err();
    let writer_contention = vtorrent_btc::utxo::lock_state_path(&mainnet).unwrap_err();
    drop(held);

    let error = btc_repair_error(pending_contention, &paths);
    assert!(
        matches!(error, TauriError::BtcRepairPending(_)),
        "{error:?}"
    );
    assert!(
        error
            .to_string()
            .contains("process holds this wallet's state lock"),
        "{error}"
    );
    assert!(error.to_string().contains("pending"), "{error}");
    assert!(
        error
            .to_string()
            .contains("close other app instances or quit"),
        "{error}"
    );

    std::fs::remove_file(mainnet.with_extension("repair-pending")).unwrap();
    let error = btc_repair_error(writer_contention, &paths);
    assert!(matches!(error, TauriError::Wallet(_)), "{error:?}");
    assert!(
        error
            .to_string()
            .contains("close other app instances or quit"),
        "{error}"
    );

    // A bare errno/kind is not the lock layer's typed marker; Unix errno
    // 33 is EDOM and must not be reported as contention.
    let error = btc_repair_error(std::io::Error::from_raw_os_error(33), &paths);
    assert!(matches!(error, TauriError::Io(_)), "{error:?}");
    let error = btc_repair_error(std::io::Error::from(std::io::ErrorKind::WouldBlock), &paths);
    assert!(matches!(error, TauriError::Io(_)), "{error:?}");

    std::fs::write(dir.join("btc_utxos.json"), b"legacy").unwrap();
    let assisted = paths.run(&[0u8; 32]).unwrap_err();
    assert!(vtorrent_btc::repair::requires_assisted_recovery(&assisted));
    let error = btc_repair_error(assisted, &paths);
    assert!(
        matches!(error, TauriError::BtcAssistedRecovery(_)),
        "{error:?}"
    );
    assert!(error.to_string().contains("preserve all files"), "{error}");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn startup_waits_for_an_authorized_repair() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("repair-startup");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wallet.vtr");
    let wallet = Wallet::create("test-pass").unwrap();
    wallet.save(&path).unwrap();
    let seed = crate::commands::node::wallet_btc_seed(&wallet).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(path.clone());

    let message = with_paused_repair(&state, "test-pass", |release| {
        let (receiver, acquired) = arm_selection_probe(state.inner());
        std::thread::scope(|scope| {
            let (startup, done) = spawn_command(scope, {
                let state = state.clone();
                move || {
                    let mut opened = true;
                    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
                        opened &=
                            crate::commands::node::load_btc_wallet_for_node(state.inner(), network)
                                .map(|loaded| loaded.is_some())
                                .unwrap_or(false);
                    }
                    opened
                }
            });
            wait_for_selection_attempt(state.inner(), &receiver, &acquired);
            release.release();
            assert!(
                finish_command(startup, done),
                "startup must open both networks after the repair completes"
            );
        });
    });
    assert!(message.contains("restart the node"));
    assert_repair_states(&path, &seed);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn create_wallet_waits_for_an_authorized_repair() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("repair-create-race");
    std::fs::create_dir_all(&dir).unwrap();
    let first_path = dir.join("first.vtr");
    let created_path = dir.join("created.vtr");
    let first = Wallet::create("first-pass").unwrap();
    first.save(&first_path).unwrap();
    let first_seed = crate::commands::node::wallet_btc_seed(&first).unwrap();
    *state.wallet.lock().unwrap() = Some(first);
    *state.wallet_path.lock().unwrap() = Some(first_path.clone());
    state.set_app_data_dir(dir.clone());

    let message = with_paused_repair(&state, "first-pass", |release| {
        let (receiver, acquired) = arm_selection_probe(state.inner());
        std::thread::scope(|scope| {
            let (command, done) = spawn_command(scope, {
                let state = state.clone();
                let created_path = created_path.to_string_lossy().into_owned();
                move || create_wallet(state, "new-pass".into(), created_path)
            });
            wait_for_selection_attempt(state.inner(), &receiver, &acquired);
            assert_eq!(
                state.wallet_path.lock().unwrap().as_deref(),
                Some(first_path.as_path()),
                "create_wallet changed the selection before repair released it"
            );
            release.release();
            finish_command(command, done).unwrap();
        });
    });
    assert!(message.contains("restart the node"));
    assert_eq!(
        state.wallet_path.lock().unwrap().as_deref(),
        Some(created_path.as_path())
    );
    assert!(created_path.exists());
    assert_repair_states(&first_path, &first_seed);
    let created_seed = {
        let guard = state.wallet.lock().unwrap();
        crate::commands::node::wallet_btc_seed(guard.as_ref().unwrap()).unwrap()
    };
    assert_repair_states(&created_path, &created_seed);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn import_legacy_wallet_waits_for_an_authorized_repair() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("repair-import-race");
    std::fs::create_dir_all(&dir).unwrap();
    let first_path = dir.join("first.vtr");
    let imported_path = dir.join("imported.vtr");
    let first = Wallet::create("first-pass").unwrap();
    first.save(&first_path).unwrap();
    let first_seed = crate::commands::node::wallet_btc_seed(&first).unwrap();
    *state.wallet.lock().unwrap() = Some(first);
    *state.wallet_path.lock().unwrap() = Some(first_path.clone());
    state.set_app_data_dir(dir.clone());
    let payload = B64.encode(b"not a berkeley wallet");

    let message = with_paused_repair(&state, "first-pass", |release| {
        let (receiver, acquired) = arm_selection_probe(state.inner());
        std::thread::scope(|scope| {
            let (command, done) = spawn_command(scope, {
                let state = state.clone();
                let imported_path = imported_path.to_string_lossy().into_owned();
                move || import_legacy_wallet(state, payload, None, "new-pass".into(), imported_path)
            });
            wait_for_selection_attempt(state.inner(), &receiver, &acquired);
            assert_eq!(
                state.wallet_path.lock().unwrap().as_deref(),
                Some(first_path.as_path()),
                "import changed the selection before repair released it"
            );
            release.release();
            let error = finish_command(command, done).unwrap_err();
            assert!(matches!(error, TauriError::Migration(_)), "{error:?}");
        });
    });
    assert!(message.contains("restart the node"));
    assert_eq!(
        state.wallet_path.lock().unwrap().as_deref(),
        Some(first_path.as_path())
    );
    assert!(!imported_path.exists());
    assert_repair_states(&first_path, &first_seed);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn restore_backup_waits_for_an_authorized_repair() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("repair-restore-race");
    let source = dir.join("source");
    let target = dir.join("target");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();

    let source_path = source.join("wallet.vtr");
    let source_wallet = Wallet::create("source-pass").unwrap();
    source_wallet.save(&source_path).unwrap();
    *state.wallet.lock().unwrap() = Some(source_wallet);
    *state.wallet_path.lock().unwrap() = Some(source_path);
    state.set_app_data_dir(source.clone());
    let backup =
        crate::commands::backup::create_backup(state.clone(), "source-pass".into(), None).unwrap();
    let encoded = B64.encode(std::fs::read(backup.path).unwrap());

    let first_path = dir.join("first.vtr");
    let first = Wallet::create("first-pass").unwrap();
    first.save(&first_path).unwrap();
    let first_seed = crate::commands::node::wallet_btc_seed(&first).unwrap();
    *state.wallet.lock().unwrap() = Some(first);
    *state.wallet_path.lock().unwrap() = Some(first_path.clone());
    state.set_app_data_dir(target.clone());

    let message = with_paused_repair(&state, "first-pass", |release| {
        let (receiver, acquired) = arm_selection_probe(state.inner());
        std::thread::scope(|scope| {
            let (command, done) = spawn_command(scope, {
                let state = state.clone();
                move || {
                    crate::commands::backup::restore_backup(
                        state,
                        encoded,
                        "source-pass".into(),
                        None,
                        false,
                        None,
                        None,
                    )
                }
            });
            wait_for_selection_attempt(state.inner(), &receiver, &acquired);
            assert_eq!(
                state.wallet_path.lock().unwrap().as_deref(),
                Some(first_path.as_path()),
                "restore changed the selection before repair released it"
            );
            release.release();
            finish_command(command, done).unwrap();
        });
    });
    assert!(message.contains("restart the node"));
    assert!(target.join("wallet.vtr").exists());
    assert!(state.wallet_path.lock().unwrap().is_none());
    assert_repair_states(&first_path, &first_seed);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn fund_cold_stake_builds_a_p2cs_output() {
    use crate::state::NodeHandle;
    use std::sync::Arc;
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::chain::Chain;
    use vtorrent_node::consensus::{compute_stake_modifier, COIN};
    use vtorrent_node::genesis::GENESIS_BITS;
    use vtorrent_node::mempool::Mempool;
    use vtorrent_rpc::state::AppState as RpcAppState;

    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![create_cold_stake, fund_cold_stake])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let invoke = |cmd: &str, body: serde_json::Value| {
        tauri::test::get_ipc_response(
            &webview,
            tauri::webview::InvokeRequest {
                cmd: cmd.into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: if cfg!(any(windows, target_os = "android")) {
                    "http://tauri.localhost"
                } else {
                    "tauri://localhost"
                }
                .parse()
                .unwrap(),
                body: tauri::ipc::InvokeBody::Json(body),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.into(),
            },
        )
    };

    let wallet = Wallet::create("pw").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    *state.wallet.lock().unwrap() = Some(wallet);

    let mut chain = Chain::new_regtest().unwrap();
    let genesis = chain.best_hash().unwrap();
    let script = vtorrent_wallet::tx_builder::p2pkh_script_pubkey(&address).unwrap();
    let mut funding = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: genesis,
            merkle_root: [0; 32],
            utxo_root: [0; 32],
            timestamp: 1_700_000_001,
            bits: GENESIS_BITS,
            nonce: 1,
            stake_modifier: compute_stake_modifier(0, &genesis),
        },
        transactions: vec![Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0; 32],
                prev_vout: u32::MAX,
                script_sig: vec![1],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: 10 * COIN,
                script_pubkey: script,
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }],
    };
    funding.header.merkle_root = funding.compute_merkle_root();
    chain.add_block(funding.clone()).unwrap();

    let chain = Arc::new(tokio::sync::Mutex::new(chain));
    let mempool = Arc::new(tokio::sync::Mutex::new(Mempool::new(10_000)));
    let mut rpc = RpcAppState::new_with_shared(chain, mempool);
    let (sender, mut submitted) = tokio::sync::mpsc::channel(1);
    rpc.tx_submit = Some(sender);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".to_string(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop: tokio::sync::watch::channel(false).0,
        tasks: Default::default(),
    });

    let registry_dir = unique_wallet_dir("cold-stake-fund");
    std::fs::create_dir_all(&registry_dir).unwrap();
    let wallet_path = registry_dir.join("wallet.vtr");
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());

    let foreign = vtorrent_wallet::wallet::generate_cold_stake_keys(0, None).unwrap();
    let error = fund_cold_stake(
        state.clone(),
        hex::encode(foreign.script_pubkey),
        COIN,
        "pw".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::InvalidInput(_)));
    assert!(submitted.try_recv().is_err());

    let keys = invoke(
        "create_cold_stake",
        serde_json::json!({
            "locktime": 0,
            "spendingKeyPassphrase": "test-pass",
        }),
    )
    .expect("create command accepts omitted optional label")
    .deserialize::<serde_json::Value>()
    .unwrap();
    let script_hash = keys["script_hash"].as_str().unwrap();
    assert!(vtorrent_wallet::cold_stake_registry::contains(
        &wallet_path,
        script_hash
    ));
    state.cold_stake_scripts.lock().unwrap().clear();
    let script_hex = keys["script_pubkey"].as_str().unwrap();
    assert!(
        invoke(
            "fund_cold_stake",
            serde_json::json!({ "scriptPubkey": script_hex, "amountSatoshis": COIN }),
        )
        .is_err(),
        "cold-stake funding must require a wallet passphrase"
    );
    assert!(invoke(
        "fund_cold_stake",
        serde_json::json!({ "scriptPubkey": script_hex, "amountSatoshis": COIN, "passphrase": "wrong" }),
    ).is_err(), "cold-stake funding must reject an incorrect wallet passphrase");
    assert!(submitted.try_recv().is_err());
    let otp = {
        use vtorrent_wallet::otp::TotpSecret;
        let mut guard = state.wallet.lock().unwrap();
        let wallet = guard.as_mut().unwrap();
        let config = wallet.enable_2fa().unwrap();
        let secret = TotpSecret::from_base32(&config.secret_base32()).unwrap();
        assert!(wallet
            .confirm_pending_2fa(&secret.current_code().unwrap())
            .unwrap());
        let totp = totp_rs::TOTP::new(
            totp_rs::Algorithm::SHA1,
            6,
            1,
            30,
            secret.as_bytes().to_vec(),
            Some("vTorrent".into()),
            "test".into(),
        )
        .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        totp.generate(now + 30)
    };
    let missing = fund_cold_stake(state.clone(), script_hex.into(), COIN, "pw".into(), None)
        .await
        .unwrap_err();
    assert!(matches!(missing, TauriError::TwoFAFailed));
    let invalid = fund_cold_stake(
        state.clone(),
        script_hex.into(),
        COIN,
        "pw".into(),
        Some("invalid".into()),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        invalid,
        TauriError::TwoFAFailed | TauriError::Unauthorized(_)
    ));
    assert!(submitted.try_recv().is_err());
    let txid = invoke(
        "fund_cold_stake",
        serde_json::json!({ "scriptPubkey": script_hex, "amountSatoshis": COIN, "passphrase": "pw", "otpCode": otp }),
    )
    .expect("fund command accepts frontend camelCase arguments")
    .deserialize::<String>()
    .unwrap();
    let replay = fund_cold_stake(
        state.clone(),
        script_hex.into(),
        COIN,
        "pw".into(),
        Some(otp),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        replay,
        TauriError::TwoFAFailed | TauriError::Unauthorized(_)
    ));

    let node = state.node.lock().await;
    let handle = node.as_ref().unwrap();
    let mempool = handle.rpc_state.mempool.lock().await;
    let txid_bytes: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
    let tx = mempool.get_transaction(&txid_bytes).unwrap().clone();
    let relayed = submitted
        .try_recv()
        .expect("funding submitted for peer relay");
    assert_eq!(relayed.txid(), txid_bytes);
    let script = hex::decode(script_hex).unwrap();
    assert!(tx
        .outputs
        .iter()
        .any(|out| out.value == COIN && out.script_pubkey == script));
    drop(mempool);

    let mut chain = handle.rpc_state.chain.lock().await;
    let previous = chain.best_hash().unwrap();
    let modifier = chain.get_block(&previous).unwrap().header.stake_modifier;
    let mut confirmation = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: previous,
            merkle_root: [0; 32],
            utxo_root: [0; 32],
            timestamp: 1_700_000_002,
            bits: GENESIS_BITS,
            nonce: 2,
            stake_modifier: compute_stake_modifier(modifier, &previous),
        },
        transactions: vec![
            Transaction {
                version: 1,
                tx_type: TxType::Coinbase,
                inputs: vec![TxInput {
                    prev_txid: [0; 32],
                    prev_vout: u32::MAX,
                    script_sig: vec![1],
                    sequence: u32::MAX,
                }],
                outputs: vec![TxOutput {
                    value: 50 * COIN,
                    script_pubkey: script.clone(),
                }],
                lock_time: 2,
                claim_address: None,
                claim_signature: None,
                auth: Vec::new(),
            },
            tx,
        ],
    };
    confirmation.header.merkle_root = confirmation.compute_merkle_root();
    chain.add_block(confirmation).unwrap();
    let confirmed = chain
        .get_utxo(&txid_bytes, 0)
        .expect("confirmed funding output");
    assert_eq!(confirmed.height, 2);
    assert_eq!(confirmed.value, COIN);
    assert_eq!(confirmed.script_pubkey, script);
    let _ = std::fs::remove_dir_all(&registry_dir);
}

#[tokio::test]
async fn create_cold_stake_records_the_script() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("cold-stake-records");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());
    *state.wallet.lock().unwrap() = Some(Wallet::create("pw").unwrap());
    let keys = create_cold_stake(state.clone(), 0, None, "test-pass".into(), None)
        .await
        .unwrap();
    assert!(std::path::Path::new(&keys.spending_key_file).exists());
    let second = create_cold_stake(state.clone(), 0, None, "test-pass".into(), None)
        .await
        .unwrap();
    assert_ne!(keys.spending_key_file, second.spending_key_file);
    for entry in [&keys, &second] {
        let export = vtorrent_wallet::cold_stake_export::load_spending_key(
            std::path::Path::new(&entry.spending_key_file),
            "test-pass",
        )
        .unwrap();
        assert_eq!(export.spending_address, entry.spending_address);
    }
    // Locktime 0 uses the minimal OP_0 encoding, so the script is shorter
    // than the legacy fixed PUSH4 form.
    assert!(keys.script_pubkey.len() < 120);
    assert_eq!(keys.script_hash.len(), 40);
    let script = hex::decode(&keys.script_pubkey).unwrap();
    assert!(state.cold_stake_scripts.lock().unwrap().contains(&script));
    assert!(vtorrent_wallet::cold_stake_registry::load_scripts(&wallet_path).contains(&script));
    assert!(state
        .wallet
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .has_cold_stake_script(&script));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn broadcast_btc_tx_requires_a_peer_for_non_mainnet() {
    let rpc = vtorrent_rpc::state::AppState::new();
    *rpc.btc_network.write().await = bitcoin::Network::Regtest;
    let error = broadcast_btc_tx(&rpc, &[]).await.unwrap_err();
    assert!(error.contains("peer required"), "{error}");
}

#[tokio::test]
async fn dex_and_swap_commands_require_desktop_wallet_auth() {
    use crate::state::NodeHandle;
    use vtorrent_rpc::state::AppState as RpcAppState;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("desktop-swap-auth");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet = Wallet::create("pw").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    let wallet_path = dir.join("wallet.vtr");
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: RpcAppState::new(),
        network: "vtorrent-regtest".to_string(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop: tokio::sync::watch::channel(false).0,
        tasks: Default::default(),
    });

    let taker_pq = vtorrent_pq::PqKeypair::from_seed([7u8; 32])
        .address()
        .encode();
    let error = crate::commands::dex::match_dex_order(
        state.clone(),
        "00".repeat(32),
        address.clone(),
        taker_pq.clone(),
        "wrong".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::Unauthorized(_)), "{error:?}");

    let error = crate::commands::dex::vtr_claim(
        state.clone(),
        "00".repeat(32),
        "00".repeat(32),
        "wrong".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::Unauthorized(_)), "{error:?}");

    let error = crate::commands::dex::btc_fund(
        state.clone(),
        "00".repeat(32),
        "bcrt1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh".into(),
        "wrong".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::Unauthorized(_)), "{error:?}");

    let foreign = Wallet::create("other")
        .unwrap()
        .default_address()
        .unwrap()
        .to_string();
    let error = crate::commands::dex::place_dex_order(
        state.clone(),
        vtorrent_rpc::models::PlaceOrderRequest {
            maker_address: foreign,
            maker_btc_address: None,
            offer_amount_satoshis: 100_000_000,
            offer_asset: "VTR".into(),
            request_amount_satoshis: 100_000_000,
            request_asset: "BTC".into(),
            expiry_secs: 86400,
            passphrase: String::from("pw").into(),
            otp_code: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::Unauthorized(_)), "{error:?}");

    // Correct credentials must pass authorization; the missing order is the
    // next failure, proving the guard is not a blanket refusal.
    let error = crate::commands::dex::match_dex_order(
        state.clone(),
        "00".repeat(32),
        address.clone(),
        taker_pq.clone(),
        "pw".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::NotFound(_)), "{error:?}");

    // A 2FA wallet must reject a swap action without a code.
    {
        use vtorrent_wallet::otp::TotpSecret;
        let mut guard = state.wallet.lock().unwrap();
        let wallet = guard.as_mut().unwrap();
        let config = wallet.enable_2fa().unwrap();
        let secret = TotpSecret::from_base32(&config.secret_base32()).unwrap();
        assert!(wallet
            .confirm_pending_2fa(&secret.current_code().unwrap())
            .unwrap());
    }
    let error = crate::commands::dex::match_dex_order(
        state.clone(),
        "00".repeat(32),
        address,
        taker_pq,
        "pw".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::TwoFAFailed), "{error:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn quote_vtr_reports_fee_and_change_without_broadcasting() {
    use crate::state::NodeHandle;
    use std::sync::Arc;
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::chain::Chain;
    use vtorrent_node::consensus::{compute_stake_modifier, COIN};
    use vtorrent_node::genesis::GENESIS_BITS;
    use vtorrent_node::mempool::Mempool;
    use vtorrent_rpc::state::AppState as RpcAppState;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();

    let wallet = Wallet::create("pw").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    *state.wallet.lock().unwrap() = Some(wallet);

    let mut chain = Chain::new_regtest().unwrap();
    let genesis = chain.best_hash().unwrap();
    let script = vtorrent_wallet::tx_builder::p2pkh_script_pubkey(&address).unwrap();
    let mut funding = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: genesis,
            merkle_root: [0; 32],
            utxo_root: [0; 32],
            timestamp: 1_700_000_001,
            bits: GENESIS_BITS,
            nonce: 1,
            stake_modifier: compute_stake_modifier(0, &genesis),
        },
        transactions: vec![Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0; 32],
                prev_vout: u32::MAX,
                script_sig: vec![1],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: 10 * COIN,
                script_pubkey: script.clone(),
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }],
    };
    funding.header.merkle_root = funding.compute_merkle_root();
    chain.add_block(funding).unwrap();

    // A second independent funding block. Sends correctly exclude inputs
    // already spent in the mempool, so the 2FA assertion below needs a
    // second spendable coin once the first send is broadcast.
    let second = {
        let prev = chain.best_hash().unwrap();
        let parent = chain
            .get_header_at_height(chain.best_height())
            .expect("parent header");
        let timestamp = parent.timestamp.saturating_add(1);
        let mut block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: prev,
                merkle_root: [0; 32],
                utxo_root: [0; 32],
                timestamp,
                bits: GENESIS_BITS,
                nonce: 2,
                stake_modifier: compute_stake_modifier(parent.stake_modifier, &prev),
            },
            transactions: vec![Transaction {
                version: 1,
                tx_type: TxType::Coinbase,
                inputs: vec![TxInput {
                    prev_txid: [0; 32],
                    prev_vout: u32::MAX,
                    script_sig: vec![2],
                    sequence: u32::MAX,
                }],
                outputs: vec![TxOutput {
                    value: 10 * COIN,
                    script_pubkey: script.clone(),
                }],
                lock_time: 2,
                claim_address: None,
                claim_signature: None,
                auth: Vec::new(),
            }],
        };
        block.header.merkle_root = block.compute_merkle_root();
        block
    };
    chain.add_block(second).unwrap();

    let chain = Arc::new(tokio::sync::Mutex::new(chain));
    let mempool = Arc::new(tokio::sync::Mutex::new(Mempool::new(10_000)));
    let mut rpc = RpcAppState::new_with_shared(chain, mempool);
    let (sender, mut submitted) = tokio::sync::mpsc::channel(1);
    rpc.tx_submit = Some(sender);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".to_string(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop: tokio::sync::watch::channel(false).0,
        tasks: Default::default(),
    });

    let recipient = Wallet::create("other")
        .unwrap()
        .default_address()
        .unwrap()
        .to_string();
    let quote = quote_vtr(state.clone(), recipient.clone(), COIN)
        .await
        .unwrap();
    assert_eq!(quote.from_address, address);
    assert_eq!(quote.to_address, recipient);
    assert_eq!(quote.amount_satoshis, COIN);
    assert!(quote.fee_satoshis > 0);
    assert_eq!(quote.total_debit_satoshis, COIN + quote.fee_satoshis);
    assert!(quote.change_satoshis > 0);
    assert_eq!(quote.input_count, 1);
    assert_eq!(quote.network, "vtorrent-regtest");
    assert!(
        submitted.try_recv().is_err(),
        "a quote must not admit or broadcast the transaction"
    );
    assert!(!quote.quote_id.is_empty());

    let missing = send_vtr(
        state.clone(),
        recipient.clone(),
        COIN,
        Some("missing-quote".into()),
        "pw".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(missing, TauriError::InvalidInput(_)));

    let wrong = send_vtr(
        state.clone(),
        recipient.clone(),
        COIN,
        Some(quote.quote_id.clone()),
        "wrong".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(wrong, TauriError::Unauthorized(_)));

    let original_wallet = state.wallet.lock().unwrap().take().unwrap();
    *state.wallet.lock().unwrap() = Some(Wallet::create("other-pass").unwrap());
    let cross_wallet = send_vtr(
        state.clone(),
        recipient.clone(),
        COIN,
        Some(quote.quote_id.clone()),
        "other-pass".into(),
        None,
    )
    .await;
    *state.wallet.lock().unwrap() = Some(original_wallet);
    let cross_wallet =
        cross_wallet.expect_err("a quote prepared by another wallet must not be broadcast");
    assert!(
        matches!(
            cross_wallet,
            TauriError::InvalidInput(_) | TauriError::Unauthorized(_)
        ),
        "{cross_wallet:?}"
    );
    assert!(
        submitted.try_recv().is_err(),
        "a quote prepared by another wallet must not be relayed"
    );

    let txid = send_vtr(
        state.clone(),
        recipient.clone(),
        COIN,
        Some(quote.quote_id),
        "pw".into(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(txid.len(), 64);
    assert!(
        submitted.try_recv().is_ok(),
        "the reviewed transaction must be relayed"
    );

    // A 2FA wallet must not send without a code, even with the correct
    // passphrase.
    {
        use vtorrent_wallet::otp::TotpSecret;
        let mut guard = state.wallet.lock().unwrap();
        let wallet = guard.as_mut().unwrap();
        let config = wallet.enable_2fa().unwrap();
        let secret = TotpSecret::from_base32(&config.secret_base32()).unwrap();
        let code = secret.current_code().unwrap();
        assert!(wallet.confirm_pending_2fa(&code).unwrap());
    }
    let second_quote = quote_vtr(state.clone(), recipient.clone(), COIN)
        .await
        .unwrap();
    let missing_otp = send_vtr(
        state.clone(),
        recipient.clone(),
        COIN,
        Some(second_quote.quote_id),
        "pw".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(missing_otp, TauriError::TwoFAFailed));
}

/// Wait until the current TOTP step has most of its window left.
///
/// This test enrols with a code and then replays it. A code is only valid
/// inside its 30-second step, so starting near the end of one makes the
/// replay look like an *invalid* code rather than a *replayed* one. That is
/// a wall-clock assumption, and it is why this test failed under
/// instrumentation, where the same work takes longer.
fn wait_for_fresh_totp_step() {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    loop {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if now % 30 <= 5 {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[test]
fn staged_2fa_enrollment_persists_only_after_confirmation() {
    wait_for_fresh_totp_step();
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = std::env::temp_dir().join(format!("vtr-tauri-2fa-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wallet.vtr");
    *state.wallet.lock().unwrap() = Some(Wallet::create("password").unwrap());
    *state.wallet_path.lock().unwrap() = Some(path.clone());

    let error = enable_2fa(state.clone(), "wrong".into()).unwrap_err();
    assert!(matches!(error, TauriError::Unauthorized(_)));
    let result = enable_2fa(state.clone(), "password".into()).unwrap();
    assert!(!state.wallet.lock().unwrap().as_ref().unwrap().has_2fa());
    assert!(
        !path.exists(),
        "setup must not persist an active 2FA config"
    );

    let secret = vtorrent_wallet::otp::TotpSecret::from_base32(&result.secret).unwrap();
    let code = secret.current_code().unwrap();
    assert!(verify_2fa(state.clone(), code.clone(), "wrong".into()).is_err());
    assert!(verify_2fa(state.clone(), code.clone(), "password".into()).unwrap());
    assert!(state.wallet.lock().unwrap().as_ref().unwrap().has_2fa());
    assert!(path.exists(), "confirmation must persist the active config");

    assert!(
        verify_2fa(state.clone(), code.clone(), "password".into()).is_err(),
        "enrollment code must not be accepted twice"
    );
    assert!(
        disable_2fa(state.clone(), code.clone(), "wrong".into()).is_err(),
        "a wrong passphrase must not disable 2FA"
    );
    assert!(state.wallet.lock().unwrap().as_ref().unwrap().has_2fa());
    assert!(
        disable_2fa(state.clone(), code.clone(), "password".into()).is_err(),
        "enrollment code must not disable 2FA"
    );
    assert!(
        Wallet::load(&path, "password", Some(&code)).is_err(),
        "enrollment code must not unlock after restart"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn import_cold_stake_rebuilds_and_rejects_a_mismatched_locktime() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    use tauri::Manager;
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("import-cold-stake");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    let wallet = Wallet::create("test-pass").unwrap();
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path);

    let created = create_cold_stake(state.clone(), 500_000, None, "cold-pass".into(), None)
        .await
        .unwrap();

    // A second wallet imports the export; the P2CS script must match.
    let restored_path = dir.join("restored.vtr");
    Wallet::create("other-pass")
        .unwrap()
        .save(&restored_path)
        .unwrap();
    *state.wallet.lock().unwrap() = Some(Wallet::load(&restored_path, "other-pass", None).unwrap());
    *state.wallet_path.lock().unwrap() = Some(restored_path);

    let wrong = import_cold_stake(
        state.clone(),
        created.spending_key_file.clone(),
        "cold-pass".into(),
        1,
        None,
    )
    .expect_err("a different locktime must not rebuild a different script");
    assert!(wrong.to_string().contains("Locktime"), "{wrong}");

    let imported = import_cold_stake(
        state.clone(),
        created.spending_key_file.clone(),
        "cold-pass".into(),
        500_000,
        None,
    )
    .unwrap();
    assert_eq!(imported.script_pubkey, created.script_pubkey);
    assert_eq!(imported.staking_address, created.staking_address);
    assert_eq!(imported.spending_address, created.spending_address);
    assert!(state
        .wallet
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .has_cold_stake_script(&hex::decode(&imported.script_pubkey).unwrap()));

    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn create_cold_stake_requires_an_active_wallet() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let error = create_cold_stake(state.clone(), 0, None, "test-pass".into(), None)
        .await
        .unwrap_err();
    assert!(matches!(error, TauriError::WalletNotInitialized));
}

#[tokio::test]
async fn lock_wallet_clears_session_cold_stake_scripts() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    state.cold_stake_scripts.lock().unwrap().insert(vec![0x51]);
    lock_wallet(state.clone()).await.unwrap();
    assert!(state.cold_stake_scripts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn open_wallet_clears_prepared_sends() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("open-clears-sends");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wallet.vtr");
    Wallet::create("pw").unwrap().save(&path).unwrap();
    state.set_app_data_dir(dir.clone());
    state.prepared_sends.lock().unwrap().insert(
        "stale-quote".into(),
        crate::state::PreparedSend {
            tx: vtorrent_node::block::Transaction {
                version: 1,
                tx_type: vtorrent_node::block::TxType::Standard,
                inputs: Vec::new(),
                outputs: Vec::new(),
                lock_time: 0,
                claim_address: None,
                claim_signature: None,
                auth: Vec::new(),
            },
            created_at: std::time::Instant::now(),
            from_address: "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        },
    );

    let info = open_wallet(
        state.clone(),
        path.to_string_lossy().into_owned(),
        "pw".into(),
        None,
    )
    .await
    .unwrap();
    assert!(info.is_unlocked);
    assert!(
        state.prepared_sends.lock().unwrap().is_empty(),
        "opening a wallet must discard quotes signed by the previous session"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn open_wallet_rearms_incentive_preparation_for_a_running_node() {
    use crate::state::NodeHandle;
    use vtorrent_node::chain::Chain;
    use vtorrent_rpc::incentive::ledger::IncentiveLedger;
    use vtorrent_rpc::incentive::worker::{
        shutdown, start, RetryPolicy, DEFAULT_INCENTIVE_BUDGET_SATS,
        DEFAULT_INCENTIVE_PAYMENT_CAP_SATS,
    };
    use vtorrent_rpc::state::AppState as RpcAppState;
    use vtorrent_torrent::incentive::{PeerBandwidthAccount, MIN_PAYMENT_SATS};

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("app");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wallet.vtr");
    let wallet = Wallet::create("pw").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    wallet.save(&path).unwrap();
    state.set_app_data_dir(dir.clone());
    *state.wallet_path.lock().unwrap() = Some(path.clone());

    let mut chain = Chain::new_regtest().unwrap();
    chain.mint_to_address(&address, 100_000_000).unwrap();
    let rpc = RpcAppState::new();
    *rpc.chain.lock().await = chain;
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc.clone(),
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop: tokio::sync::watch::channel(false).0,
        tasks: Default::default(),
    });

    let info = open_wallet(
        state.clone(),
        path.to_string_lossy().into_owned(),
        "pw".into(),
        None,
    )
    .await
    .unwrap();
    assert!(info.is_unlocked);
    assert!(rpc.wallet_wif.read().await.is_some());
    assert!(rpc.wallet_change_address.read().await.is_some());
    assert!(
        !rpc.incentive_lock_cancel.read().await.is_cancelled(),
        "open_wallet must re-arm incentive preparation after locking the running node"
    );

    let incentive_dir = tempfile::tempdir().unwrap();
    let ledger_path = incentive_dir.path().join("incentive-ledger.json");
    let peer = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
    let mut account = PeerBandwidthAccount::new(peer.into());
    account.unpaid_satoshis = MIN_PAYMENT_SATS;
    let mut ledger = IncentiveLedger::default();
    ledger.add_account(&[23; 20], peer, &account);
    ledger.save(&ledger_path).unwrap();
    let worker = start(
        &rpc,
        incentive_dir.path(),
        DEFAULT_INCENTIVE_BUDGET_SATS,
        DEFAULT_INCENTIVE_PAYMENT_CAP_SATS,
        RetryPolicy::Desktop,
    )
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if !rpc.mempool.lock().await.get_transactions().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("re-armed desktop node did not select and admit a due incentive payment");
    assert!(shutdown(worker).await);
    assert!(state.node.lock().await.take().is_some());
}

#[tokio::test]
async fn direct_send_clears_prepared_sends() {
    use crate::state::{NodeHandle, PreparedSend};
    use std::sync::Arc;
    use vtorrent_node::chain::Chain;
    use vtorrent_node::consensus::COIN;
    use vtorrent_node::mempool::Mempool;
    use vtorrent_rpc::state::AppState as RpcAppState;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let wallet = Wallet::create("pw").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    *state.wallet.lock().unwrap() = Some(wallet);

    let mut chain = Chain::new_regtest().unwrap();
    chain.mint_to_address(&address, 10 * COIN).unwrap();
    let chain = Arc::new(tokio::sync::Mutex::new(chain));
    let mempool = Arc::new(tokio::sync::Mutex::new(Mempool::new(10_000)));
    let mut rpc = RpcAppState::new_with_shared(chain, mempool);
    let (sender, mut submitted) = tokio::sync::mpsc::channel(1);
    rpc.tx_submit = Some(sender);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".to_string(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop: tokio::sync::watch::channel(false).0,
        tasks: Default::default(),
    });

    state.prepared_sends.lock().unwrap().insert(
        "stale-quote".into(),
        PreparedSend {
            tx: vtorrent_node::block::Transaction {
                version: 1,
                tx_type: vtorrent_node::block::TxType::Standard,
                inputs: Vec::new(),
                outputs: Vec::new(),
                lock_time: 0,
                claim_address: None,
                claim_signature: None,
                auth: Vec::new(),
            },
            created_at: std::time::Instant::now(),
            from_address: address.clone(),
        },
    );

    let recipient = Wallet::create("other")
        .unwrap()
        .default_address()
        .unwrap()
        .to_string();
    let txid = send_vtr(state.clone(), recipient, COIN, None, "pw".into(), None)
        .await
        .unwrap();
    assert_eq!(txid.len(), 64);
    assert!(
        state.prepared_sends.lock().unwrap().is_empty(),
        "a direct send must discard quotes prepared before it"
    );
    assert!(
        submitted.try_recv().is_ok(),
        "the direct transaction must be relayed"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn open_wallet_rejects_a_symlink_outside_app_data() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let root = std::env::temp_dir().join(format!("vtr-tauri-symlink-root-{}", std::process::id()));
    let outside = std::env::temp_dir().join(format!(
        "vtr-tauri-symlink-outside-{}.vtr",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(&outside, b"not a wallet").unwrap();
    let link = root.join("wallet.vtr");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    state.set_app_data_dir(root.clone());
    let error = open_wallet(
        state.clone(),
        link.to_string_lossy().to_string(),
        "password".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::InvalidInput(_)));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&outside);
}

#[test]
fn create_wallet_validates_before_creating_parents() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let root = std::env::temp_dir().join(format!("vtr-tauri-confine-root-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    state.set_app_data_dir(root.clone());
    let outside =
        std::env::temp_dir().join(format!("vtr-tauri-confine-outside-{}", std::process::id()));
    let path = outside.join("nested").join("wallet.vtr");
    let error = create_wallet(
        state.clone(),
        "password".into(),
        path.to_string_lossy().to_string(),
    )
    .unwrap_err();
    assert!(matches!(error, TauriError::InvalidInput(_)));
    assert!(!outside.exists(), "rejected path must not create parents");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stopped_node_guard_excludes_concurrent_startup() {
    let state = AppState::new();
    let _guard = ensure_node_stopped(&state).unwrap();
    assert!(
        state.node.try_lock().is_err(),
        "wallet lifecycle must retain exclusive node access"
    );
}

#[tokio::test]
async fn lock_wallet_revokes_access_before_node_startup_finishes() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    *state.wallet.lock().unwrap() = Some(Wallet::create("password").unwrap());
    let startup_guard = state.node.lock().await;
    let operation = lock_wallet(state.clone());
    tokio::pin!(operation);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), &mut operation)
            .await
            .is_err()
    );
    assert!(state.wallet.lock().unwrap().is_none());
    assert!(matches!(
        state.command_rpc().await,
        Err(TauriError::WalletLocked)
    ));
    drop(startup_guard);
    operation.await.unwrap();
    assert!(state.wallet.lock().unwrap().is_none());
}

#[tokio::test]
async fn lock_wallet_denies_ipc_until_shutdown_finishes() {
    let app = tauri::test::mock_builder()
        .invoke_handler(crate::guard_wallet_commands(tauri::generate_handler![
            get_wallet_info,
            lock_wallet
        ]))
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let info = || {
        tauri::test::get_ipc_response(
            &webview,
            tauri::webview::InvokeRequest {
                cmd: "get_wallet_info".into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "tauri://localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::Json(serde_json::json!({})),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.into(),
            },
        )
    };
    assert!(info().is_ok());
    let startup = state.node.lock().await;
    let mut lock = Box::pin(lock_wallet(state.clone()));
    tokio::select! {biased; _ = &mut lock => panic!("startup still running"), _ = tokio::task::yield_now() => {}}
    assert!(matches!(info(), Err(e) if e["type"] == "WalletLocked"));
    drop(startup);
    lock.await.unwrap();
    assert!(info().is_ok());
}

#[tokio::test]
async fn lock_wallet_requires_retry_after_service_failure() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let mut tasks = crate::state::NodeTasks::default();
    let dir = tempfile::tempdir().unwrap();
    tasks
        .node_and_bridge
        .spawn(async { panic!("test service failure") });
    *state.node.lock().await = Some(crate::state::NodeHandle {
        rpc_state: vtorrent_rpc::state::AppState::new(),
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: Some(dir.path().join("absent/mempool.json")),
        stop: tokio::sync::watch::channel(false).0,
        tasks,
    });
    assert!(lock_wallet(state.clone()).await.is_err());
    assert!(matches!(
        state.command_rpc().await,
        Err(TauriError::WalletLocked)
    ));
    let result = lock_wallet(state.clone()).await.unwrap();
    assert!(result.recovery_warning);
    assert!(matches!(
        state.command_rpc().await,
        Err(TauriError::NodeError(_))
    ));
}

#[tokio::test]
async fn lock_wallet_reports_failed_final_save_as_a_warning() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    *state.node.lock().await = Some(crate::state::NodeHandle {
        rpc_state: vtorrent_rpc::state::AppState::new(),
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: Some(dir.path().join("absent/mempool.json")),
        stop: tokio::sync::watch::channel(false).0,
        tasks: Default::default(),
    });
    let result = lock_wallet(state.clone()).await.unwrap();
    assert_eq!(
        serde_json::to_value(result).unwrap()["recoveryWarning"],
        true
    );
    assert!(state.node.lock().await.is_none());
}

#[tokio::test]
async fn lock_wallet_drains_a_btc_reader_and_stops_the_node() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let rpc = vtorrent_rpc::state::AppState::new();
    let btc = rpc.btc_wallet.clone().write_owned().await;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(crate::state::NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: Default::default(),
    });
    let mut read = Box::pin(get_btc_status(state.clone()));
    tokio::select! {biased; _ = &mut read => panic!("BTC read did not block"), _ = tokio::task::yield_now() => {}}
    let mut lock = Box::pin(lock_wallet(state.clone()));
    tokio::select! {biased; _ = &mut lock => panic!("lock returned before the reader finished"), _ = tokio::task::yield_now() => {}}
    drop(btc);
    read.await.unwrap();
    lock.await.unwrap();
    assert!(*stopped.borrow());
    assert!(state.node.lock().await.is_none());
    lock_wallet(state.clone()).await.unwrap();
}

#[test]
fn create_wallet_refuses_while_the_node_is_running() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = std::env::temp_dir().join(format!("vtr-tauri-node-running-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    state.set_app_data_dir(dir.clone());
    tauri::async_runtime::block_on(async {
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: vtorrent_rpc::state::AppState::new(),
            network: "vtorrent-regtest".to_string(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });
    });
    let error = create_wallet(
        state.clone(),
        "password".into(),
        dir.join("wallet.vtr").to_string_lossy().to_string(),
    )
    .unwrap_err();
    assert!(matches!(error, TauriError::NodeError(_)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn create_wallet_refuses_to_overwrite_an_existing_wallet() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = std::env::temp_dir().join(format!("vtr-tauri-create-wallet-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wallet.vtr");
    state.set_app_data_dir(dir.clone());
    let path_string = path.to_string_lossy().to_string();
    create_wallet(state.clone(), "password".into(), path_string.clone()).unwrap();
    let error = create_wallet(state.clone(), "password".into(), path_string).unwrap_err();
    assert!(matches!(error, TauriError::InvalidInput(_)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn create_pq_cold_stake_exports_and_records_the_script() {
    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![create_pq_cold_stake])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("pq-cold-create");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());
    let wallet = Wallet::create("pw").unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);

    let keys = create_pq_cold_stake(
        state.clone(),
        0,
        Some("cold".into()),
        "spending-pass".into(),
        None,
    )
    .await
    .unwrap();

    assert!(keys.staking_address.starts_with('Q'));
    assert!(keys.spending_address.starts_with('Q'));
    assert!(keys
        .staking_seed
        .as_ref()
        .is_some_and(|seed| !seed.is_empty()));
    assert!(keys.spending_key_file.is_some());
    let script = hex::decode(&keys.script_pubkey).unwrap();
    let export = vtorrent_wallet::pq_cold_stake_export::load_pq_spending_key(
        std::path::Path::new(keys.spending_key_file.as_ref().unwrap()),
        "spending-pass",
    )
    .unwrap();
    assert_eq!(export.spending_address, keys.spending_address);
    let wallet = state.wallet.lock().unwrap();
    let wallet = wallet.as_ref().unwrap();
    assert!(wallet.has_pq_cold_stake_script(&script));
    assert!(vtorrent_wallet::cold_stake_registry::contains(
        &wallet_path,
        &keys.script_hash
    ));
    assert!(state.cold_stake_scripts.lock().unwrap().contains(&script));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn import_pq_cold_stake_is_spend_only_and_preserves_the_label() {
    let dir = unique_wallet_dir("pq-cold-import");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    let path = dir.join("spending-key");
    let keys = vtorrent_wallet::wallet::generate_pq_cold_stake_keys(0, None).unwrap();
    vtorrent_wallet::pq_cold_stake_export::export_pq_spending_key(
        &path,
        keys.spending_seed.as_str(),
        &keys.spending_address,
        &keys.staking_address,
        keys.locktime,
        "spending-pass",
    )
    .unwrap();

    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![import_pq_cold_stake])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());
    *state.wallet.lock().unwrap() = Some(Wallet::create("pw").unwrap());

    let imported = import_pq_cold_stake(
        state.clone(),
        path.display().to_string(),
        "spending-pass".into(),
        Some("Imported".into()),
    )
    .await
    .unwrap();
    assert!(imported.staking_seed.is_none());
    assert_eq!(imported.label.as_deref(), Some("Imported"));
    let wallet = state.wallet.lock().unwrap();
    let wallet = wallet.as_ref().unwrap();
    assert_eq!(wallet.pq_cold_stake_keys().len(), 1);
    assert!(wallet.pq_cold_stake_keys()[0].staking_seed.is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn get_pq_cold_stake_contracts_lists_owner_and_spend_only_records() {
    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![
            get_pq_cold_stake_contracts,
            reveal_pq_cold_stake_package
        ])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let mut wallet = Wallet::create("pw").unwrap();
    let owner = wallet
        .generate_pq_cold_stake_keys(0, Some("owner"))
        .unwrap();
    let owner_script = owner.script_pubkey.clone();
    wallet.record_pq_cold_stake(&owner);
    let mut imported = wallet
        .generate_pq_cold_stake_keys(0, Some("imported"))
        .unwrap();
    let imported_script = imported.script_pubkey.clone();
    let spending = imported.spending_seed.to_string();
    imported.staking_seed = zeroize::Zeroizing::new(String::new());
    wallet.restore_pq_cold_stake(imported, &spending).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);

    let contracts = get_pq_cold_stake_contracts(state.clone()).await.unwrap();
    assert_eq!(contracts.len(), 2);
    assert!(contracts.iter().all(|c| c.staking_seed.is_none()));
    assert!(contracts
        .iter()
        .any(|c| c.label.as_deref() == Some("owner") && c.has_staking_key));
    assert!(contracts
        .iter()
        .any(|c| c.label.as_deref() == Some("imported") && !c.has_staking_key));

    let revealed = reveal_pq_cold_stake_package(state.clone(), hex::encode(&owner_script))
        .await
        .unwrap();
    assert!(revealed.staking_seed.is_some());
    let spend_only =
        reveal_pq_cold_stake_package(state.clone(), hex::encode(imported_script)).await;
    assert!(matches!(spend_only, Err(TauriError::InvalidInput(_))));
}

#[test]
fn pq_cold_stake_dto_debug_redacts_the_hot_seed() {
    let dto = PqColdStakeKeys {
        script_pubkey: "63".into(),
        script_hash: "00".repeat(20),
        has_staking_key: true,
        staking_seed: Some(zeroize::Zeroizing::new("deadbeef".into())),
        spending_key_file: Some("/tmp/key".into()),
        staking_address: "Qstaking".into(),
        spending_address: "Qspending".into(),
        locktime: 0,
        label: None,
        created_at: 1,
    };
    let text = format!("{dto:?}");
    assert!(!text.contains("deadbeef"));
    assert!(text.contains("[REDACTED]"));
}

#[tokio::test]
async fn fund_pq_cold_stake_builds_a_p2pqcs_output_from_a_q_utxo() {
    use crate::state::NodeHandle;
    use std::sync::Arc;
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::chain::Chain;
    use vtorrent_node::consensus::{compute_stake_modifier, COIN};
    use vtorrent_node::genesis::GENESIS_BITS;
    use vtorrent_node::mempool::Mempool;
    use vtorrent_rpc::state::AppState as RpcAppState;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("pq-cold-fund");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    *state.wallet_path.lock().unwrap() = Some(wallet_path);
    let wallet = Wallet::create("pw").unwrap();
    let default_address = wallet.default_address().unwrap().to_string();
    let q_address = wallet.pq_addresses()[0].to_string();
    let q_key = wallet.pq_keypair_for_address(&q_address).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);

    let q_script = vtorrent_script::build_p2pqh(&q_key.address().hash)
        .unwrap()
        .as_bytes()
        .to_vec();
    let mut chain = Chain::new_regtest().unwrap();
    let genesis = chain.best_hash().unwrap();
    let mut funding = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: genesis,
            merkle_root: [0; 32],
            utxo_root: [0; 32],
            timestamp: 1_700_000_001,
            bits: GENESIS_BITS,
            nonce: 1,
            stake_modifier: compute_stake_modifier(0, &genesis),
        },
        transactions: vec![Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0; 32],
                prev_vout: u32::MAX,
                script_sig: vec![1],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: 10 * COIN,
                script_pubkey: q_script,
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }],
    };
    funding.header.merkle_root = funding.compute_merkle_root();
    chain.add_block(funding).unwrap();
    let chain = Arc::new(tokio::sync::Mutex::new(chain));
    let mempool = Arc::new(tokio::sync::Mutex::new(Mempool::new(10_000)));
    let mut rpc = RpcAppState::new_with_shared(chain, mempool);
    let (sender, mut submitted) = tokio::sync::mpsc::channel(1);
    rpc.tx_submit = Some(sender);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".to_string(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop: tokio::sync::watch::channel(false).0,
        tasks: Default::default(),
    });

    let keys = create_pq_cold_stake(state.clone(), 0, None, "spending-pass".into(), None)
        .await
        .unwrap();
    let txid = fund_pq_cold_stake(
        state.clone(),
        keys.script_pubkey.clone(),
        COIN,
        "pw".into(),
        None,
    )
    .await
    .unwrap();

    let node = state.node.lock().await;
    let handle = node.as_ref().unwrap();
    let mempool = handle.rpc_state.mempool.lock().await;
    let txid_bytes: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
    let tx = mempool.get_transaction(&txid_bytes).unwrap().clone();
    let script = hex::decode(&keys.script_pubkey).unwrap();
    assert!(tx
        .outputs
        .iter()
        .any(|output| output.value == COIN && output.script_pubkey == script));
    assert!(
        !tx.auth.is_empty(),
        "the Q input must carry an ML-DSA witness"
    );
    assert_eq!(tx.inputs.len(), 1, "only the Q UTXO is available");
    let total_out: u64 = tx.outputs.iter().map(|output| output.value).sum();
    let fee = 10 * COIN - total_out;
    assert!(fee >= 1_000, "fee {fee} is below the relay floor");
    let change_script = vtorrent_wallet::tx_builder::p2pkh_script_pubkey(&default_address).unwrap();
    let change = tx
        .outputs
        .iter()
        .find(|output| output.script_pubkey == change_script)
        .expect("change must return to the default V address");
    assert_eq!(change.value, 10 * COIN - COIN - fee);
    assert!(change.value > 0);
    let relayed = submitted
        .try_recv()
        .expect("PQ funding submitted for peer relay");
    assert_eq!(relayed.txid(), txid_bytes);
    drop(mempool);
    drop(node);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pq_cold_stake_funding_can_be_spent_on_chain() {
    use crate::state::NodeHandle;
    use std::sync::Arc;
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::chain::Chain;
    use vtorrent_node::consensus::{compute_stake_modifier, COIN};
    use vtorrent_node::genesis::GENESIS_BITS;
    use vtorrent_node::mempool::Mempool;
    use vtorrent_rpc::state::AppState as RpcAppState;
    use vtorrent_wallet::pq_cold_stake_export::load_pq_spending_key;
    use vtorrent_wallet::tx_builder::{build_p2pqcs_spend, P2pqcsSpendInput};

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("pq-cold-spend");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    *state.wallet_path.lock().unwrap() = Some(wallet_path);
    let wallet = Wallet::create("pw").unwrap();
    let default_address = wallet.default_address().unwrap().to_string();
    let q_address = wallet.pq_addresses()[0].to_string();
    let q_key = wallet.pq_keypair_for_address(&q_address).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);

    let default_script =
        vtorrent_wallet::tx_builder::p2pkh_script_pubkey(&default_address).unwrap();
    let q_script = vtorrent_script::build_p2pqh(&q_key.address().hash)
        .unwrap()
        .as_bytes()
        .to_vec();
    let mut chain = Chain::new_regtest().unwrap();
    let genesis = chain.best_hash().unwrap();
    let mut funding = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: genesis,
            merkle_root: [0; 32],
            utxo_root: [0; 32],
            timestamp: 1_700_000_001,
            bits: GENESIS_BITS,
            nonce: 1,
            stake_modifier: compute_stake_modifier(0, &genesis),
        },
        transactions: vec![Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0; 32],
                prev_vout: u32::MAX,
                script_sig: vec![1],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: 10 * COIN,
                script_pubkey: q_script,
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }],
    };
    funding.header.merkle_root = funding.compute_merkle_root();
    chain.add_block(funding).unwrap();
    let chain = Arc::new(tokio::sync::Mutex::new(chain));
    let mempool = Arc::new(tokio::sync::Mutex::new(Mempool::new(10_000)));
    let mut rpc = RpcAppState::new_with_shared(chain, mempool);
    let (sender, mut submitted) = tokio::sync::mpsc::channel(1);
    rpc.tx_submit = Some(sender);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".to_string(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop: tokio::sync::watch::channel(false).0,
        tasks: Default::default(),
    });

    let keys = create_pq_cold_stake(state.clone(), 0, None, "spending-pass".into(), None)
        .await
        .unwrap();
    let script = hex::decode(&keys.script_pubkey).unwrap();
    let txid = fund_pq_cold_stake(
        state.clone(),
        keys.script_pubkey.clone(),
        COIN,
        "pw".into(),
        None,
    )
    .await
    .unwrap();

    let (chain_arc, funding_tx, vout) = {
        let node = state.node.lock().await;
        let handle = node.as_ref().unwrap();
        let funding_txid: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
        let mempool = handle.rpc_state.mempool.lock().await;
        let tx = mempool
            .get_transaction(&funding_txid)
            .expect("funding tx in mempool")
            .clone();
        let vout = tx
            .outputs
            .iter()
            .position(|output| output.value == COIN && output.script_pubkey == script)
            .expect("P2PQCS funding output") as u32;
        (handle.rpc_state.chain.clone(), tx, vout)
    };
    let funding_txid: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
    assert_eq!(funding_tx.txid(), funding_txid);
    assert!(
        !funding_tx.auth.is_empty(),
        "the Q input must carry an ML-DSA witness"
    );

    // Confirm the funding transaction, then spend the P2PQCS output with the
    // cold key in the next block. Chain::add_block runs the consensus script
    // check, so a bad cold-branch signature cannot be accepted.
    {
        let mut chain = chain_arc.lock().await;
        let previous = chain.best_hash().unwrap();
        let modifier = chain.get_block(&previous).unwrap().header.stake_modifier;
        let mut confirmation = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: previous,
                merkle_root: [0; 32],
                utxo_root: [0; 32],
                timestamp: 1_700_000_002,
                bits: GENESIS_BITS,
                nonce: 2,
                stake_modifier: compute_stake_modifier(modifier, &previous),
            },
            transactions: vec![
                Transaction {
                    version: 1,
                    tx_type: TxType::Coinbase,
                    inputs: vec![TxInput {
                        prev_txid: [0; 32],
                        prev_vout: u32::MAX,
                        script_sig: vec![1],
                        sequence: u32::MAX,
                    }],
                    outputs: vec![TxOutput {
                        value: 50 * COIN,
                        script_pubkey: default_script.clone(),
                    }],
                    lock_time: 2,
                    claim_address: None,
                    claim_signature: None,
                    auth: Vec::new(),
                },
                funding_tx.clone(),
            ],
        };
        confirmation.header.merkle_root = confirmation.compute_merkle_root();
        chain.add_block(confirmation).unwrap();
        let confirmed = chain
            .get_utxo(&funding_tx.txid(), vout)
            .expect("confirmed P2PQCS output");
        assert_eq!(confirmed.value, COIN);
    }

    let export = load_pq_spending_key(
        std::path::Path::new(keys.spending_key_file.as_ref().unwrap()),
        "spending-pass",
    )
    .unwrap();
    let seed: [u8; vtorrent_pq::SEED_LEN] = hex::decode(export.seed.as_str())
        .unwrap()
        .try_into()
        .unwrap();
    let cold = vtorrent_pq::PqKeypair::from_seed(seed);
    assert_eq!(cold.address().encode(), keys.spending_address);
    let input = P2pqcsSpendInput {
        txid: funding_tx.txid(),
        vout,
        value_satoshis: COIN,
        script_pubkey: script.clone(),
        redeem_script: None,
    };
    let spend = build_p2pqcs_spend(
        &input,
        &cold,
        &default_address,
        COIN - 10_000,
        10_000,
        None,
        0,
    )
    .unwrap();

    {
        let mut chain = chain_arc.lock().await;
        let previous = chain.best_hash().unwrap();
        let modifier = chain.get_block(&previous).unwrap().header.stake_modifier;
        let mut spend_block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: previous,
                merkle_root: [0; 32],
                utxo_root: [0; 32],
                timestamp: 1_700_000_003,
                bits: GENESIS_BITS,
                nonce: 3,
                stake_modifier: compute_stake_modifier(modifier, &previous),
            },
            transactions: vec![
                Transaction {
                    version: 1,
                    tx_type: TxType::Coinbase,
                    inputs: vec![TxInput {
                        prev_txid: [0; 32],
                        prev_vout: u32::MAX,
                        script_sig: vec![1],
                        sequence: u32::MAX,
                    }],
                    outputs: vec![TxOutput {
                        value: 50 * COIN,
                        script_pubkey: default_script,
                    }],
                    lock_time: 3,
                    claim_address: None,
                    claim_signature: None,
                    auth: Vec::new(),
                },
                spend.clone(),
            ],
        };
        spend_block.header.merkle_root = spend_block.compute_merkle_root();
        chain.add_block(spend_block).unwrap();
        assert!(
            chain.get_utxo(&funding_tx.txid(), vout).is_none(),
            "the P2PQCS output must be spent on chain"
        );
        assert!(
            chain.get_transaction_owned(&spend.txid()).is_some(),
            "the cold-branch spend must be in the chain"
        );
    }
    let relayed = submitted
        .try_recv()
        .expect("PQ funding submitted for peer relay");
    assert_eq!(relayed.txid(), funding_tx.txid());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn fund_pq_cold_stake_rejects_a_foreign_script() {
    use vtorrent_node::consensus::COIN;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    *state.wallet.lock().unwrap() = Some(Wallet::create("pw").unwrap());
    let foreign = vtorrent_wallet::wallet::generate_pq_cold_stake_keys(0, None).unwrap();
    let error = fund_pq_cold_stake(
        state.clone(),
        hex::encode(foreign.script_pubkey),
        COIN,
        "pw".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::InvalidInput(_)));
}

#[tokio::test]
async fn fund_pq_cold_stake_requires_the_wallet_passphrase() {
    use vtorrent_node::consensus::COIN;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("pq-cold-fund-passphrase");
    std::fs::create_dir_all(&dir).unwrap();
    *state.wallet_path.lock().unwrap() = Some(dir.join("wallet.vtr"));
    *state.wallet.lock().unwrap() = Some(Wallet::create("pw").unwrap());
    let keys = create_pq_cold_stake(state.clone(), 0, None, "spending-pass".into(), None)
        .await
        .unwrap();
    let error = fund_pq_cold_stake(
        state.clone(),
        keys.script_pubkey,
        COIN,
        "wrong".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::Unauthorized(_)));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn fund_pq_cold_stake_builds_a_p2pqcs_output_from_a_v_utxo() {
    use crate::state::NodeHandle;
    use std::sync::Arc;
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::chain::Chain;
    use vtorrent_node::consensus::{compute_stake_modifier, COIN};
    use vtorrent_node::genesis::GENESIS_BITS;
    use vtorrent_node::mempool::Mempool;
    use vtorrent_rpc::state::AppState as RpcAppState;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("pq-cold-fund-v");
    std::fs::create_dir_all(&dir).unwrap();
    *state.wallet_path.lock().unwrap() = Some(dir.join("wallet.vtr"));
    let wallet = Wallet::create("pw").unwrap();
    let default_address = wallet.default_address().unwrap().to_string();
    *state.wallet.lock().unwrap() = Some(wallet);

    let v_script = vtorrent_wallet::tx_builder::p2pkh_script_pubkey(&default_address).unwrap();
    let mut chain = Chain::new_regtest().unwrap();
    let genesis = chain.best_hash().unwrap();
    let mut funding = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: genesis,
            merkle_root: [0; 32],
            utxo_root: [0; 32],
            timestamp: 1_700_000_001,
            bits: GENESIS_BITS,
            nonce: 1,
            stake_modifier: compute_stake_modifier(0, &genesis),
        },
        transactions: vec![Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0; 32],
                prev_vout: u32::MAX,
                script_sig: vec![1],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: 10 * COIN,
                script_pubkey: v_script,
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }],
    };
    funding.header.merkle_root = funding.compute_merkle_root();
    chain.add_block(funding).unwrap();
    let chain = Arc::new(tokio::sync::Mutex::new(chain));
    let mempool = Arc::new(tokio::sync::Mutex::new(Mempool::new(10_000)));
    let mut rpc = RpcAppState::new_with_shared(chain, mempool);
    let (sender, mut submitted) = tokio::sync::mpsc::channel(1);
    rpc.tx_submit = Some(sender);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".to_string(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop: tokio::sync::watch::channel(false).0,
        tasks: Default::default(),
    });

    let keys = create_pq_cold_stake(state.clone(), 0, None, "spending-pass".into(), None)
        .await
        .unwrap();
    let txid = fund_pq_cold_stake(
        state.clone(),
        keys.script_pubkey.clone(),
        COIN,
        "pw".into(),
        None,
    )
    .await
    .unwrap();

    let node = state.node.lock().await;
    let handle = node.as_ref().unwrap();
    let mempool = handle.rpc_state.mempool.lock().await;
    let txid_bytes: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
    let tx = mempool.get_transaction(&txid_bytes).unwrap().clone();
    let script = hex::decode(&keys.script_pubkey).unwrap();
    assert!(tx
        .outputs
        .iter()
        .any(|output| output.value == COIN && output.script_pubkey == script));
    assert!(
        tx.auth.is_empty(),
        "a V input must not append an ML-DSA witness"
    );
    let relayed = submitted
        .try_recv()
        .expect("PQ funding submitted for peer relay");
    assert_eq!(relayed.txid(), txid_bytes);
    drop(mempool);
    drop(node);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn create_pq_cold_stake_rejects_a_locktime_above_the_ceiling() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    *state.wallet.lock().unwrap() = Some(Wallet::create("pw").unwrap());
    let error = create_pq_cold_stake(
        state.clone(),
        2_100_000_001,
        None,
        "spending-pass".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::InvalidInput(_)));
}

#[tokio::test]
async fn import_pq_cold_stake_rejects_a_wrong_passphrase() {
    let dir = unique_wallet_dir("pq-cold-import-wrong-pass");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("spending-key");
    let keys = vtorrent_wallet::wallet::generate_pq_cold_stake_keys(0, None).unwrap();
    vtorrent_wallet::pq_cold_stake_export::export_pq_spending_key(
        &path,
        keys.spending_seed.as_str(),
        &keys.spending_address,
        &keys.staking_address,
        keys.locktime,
        "spending-pass",
    )
    .unwrap();
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    *state.wallet.lock().unwrap() = Some(Wallet::create("pw").unwrap());

    let error = import_pq_cold_stake(
        state.clone(),
        path.display().to_string(),
        "wrong-pass".into(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::Wallet(_)));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn fund_pq_cold_stake_requires_2fa_when_enabled() {
    use vtorrent_node::consensus::COIN;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("pq-cold-fund-2fa");
    std::fs::create_dir_all(&dir).unwrap();
    *state.wallet_path.lock().unwrap() = Some(dir.join("wallet.vtr"));
    *state.wallet.lock().unwrap() = Some(Wallet::create("pw").unwrap());
    let keys = create_pq_cold_stake(state.clone(), 0, None, "spending-pass".into(), None)
        .await
        .unwrap();
    {
        use vtorrent_wallet::otp::TotpSecret;
        let mut guard = state.wallet.lock().unwrap();
        let wallet = guard.as_mut().unwrap();
        let config = wallet.enable_2fa().unwrap();
        let secret = TotpSecret::from_base32(&config.secret_base32()).unwrap();
        assert!(wallet
            .confirm_pending_2fa(&secret.current_code().unwrap())
            .unwrap());
        assert!(wallet.has_2fa());
    }

    let error = fund_pq_cold_stake(state.clone(), keys.script_pubkey, COIN, "pw".into(), None)
        .await
        .unwrap_err();
    assert!(matches!(error, TauriError::TwoFAFailed));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn create_pq_cold_stake_accepts_frontend_camel_case_arguments() {
    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![create_pq_cold_stake])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("pq-cold-ipc");
    std::fs::create_dir_all(&dir).unwrap();
    *state.wallet_path.lock().unwrap() = Some(dir.join("wallet.vtr"));
    *state.wallet.lock().unwrap() = Some(Wallet::create("pw").unwrap());
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let response = tauri::test::get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "create_pq_cold_stake".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: if cfg!(any(windows, target_os = "android")) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "locktime": 0,
                "label": null,
                "spendingKeyPassphrase": "spending-pass",
                "exportPath": null,
            })),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.into(),
        },
    )
    .expect("create command accepts frontend camelCase arguments")
    .deserialize::<serde_json::Value>()
    .unwrap();
    assert!(response["staking_address"]
        .as_str()
        .unwrap()
        .starts_with('Q'));
    assert!(response["has_staking_key"].as_bool().unwrap());
    assert!(response["staking_seed"].as_str().is_some());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pq_cold_stake_quote_rejects_over_budget_and_subdust_change() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let (dir, keys, _funding, _vout, _chain) =
        setup_funded_pq_contract(state.clone(), "pq-quote-errors", 0).await;

    let error = quote_pq_cold_stake_spend(
        state.clone(),
        keys.script_pubkey.clone(),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        100_000_000,
        10_000,
        None,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("exceeds"), "{error}");
    assert!(state.prepared_pq_spends.lock().unwrap().is_empty());

    let error = quote_pq_cold_stake_spend(
        state,
        keys.script_pubkey,
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        99_989_999,
        10_000,
        Some("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into()),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("dust"), "{error}");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pq_cold_stake_quote_then_spend_broadcasts_and_spends_on_chain() {
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::consensus::{compute_stake_modifier, COIN};
    use vtorrent_node::genesis::GENESIS_BITS;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let (dir, keys, funding, vout, chain) =
        setup_funded_pq_contract(state.clone(), "pq-spend", 0).await;

    let quote = quote_pq_cold_stake_spend(
        state.clone(),
        keys.script_pubkey.clone(),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        99_990_000,
        10_000,
        None,
    )
    .await
    .unwrap();

    let txid = spend_pq_cold_stake(
        state.clone(),
        quote.quote_id,
        keys.spending_key_file.clone().unwrap(),
        "spending-pass".into(),
    )
    .await
    .unwrap();
    assert_eq!(txid.len(), 64);

    let txid_bytes: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
    let spend = {
        let node = state.node.lock().await;
        let mempool = node.as_ref().unwrap().rpc_state.mempool.lock().await;
        mempool
            .get_transaction(&txid_bytes)
            .expect("spend in mempool")
            .clone()
    };

    let coinbase_script =
        vtorrent_wallet::tx_builder::p2pkh_script_pubkey("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k")
            .unwrap();
    {
        let mut chain = chain.lock().await;
        let previous = chain.best_hash().unwrap();
        let modifier = chain.get_block(&previous).unwrap().header.stake_modifier;
        let mut block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: previous,
                merkle_root: [0; 32],
                utxo_root: [0; 32],
                timestamp: 1_700_000_003,
                bits: GENESIS_BITS,
                nonce: 3,
                stake_modifier: compute_stake_modifier(modifier, &previous),
            },
            transactions: vec![
                Transaction {
                    version: 1,
                    tx_type: TxType::Coinbase,
                    inputs: vec![TxInput {
                        prev_txid: [0; 32],
                        prev_vout: u32::MAX,
                        script_sig: vec![1],
                        sequence: u32::MAX,
                    }],
                    outputs: vec![TxOutput {
                        value: 50 * COIN,
                        script_pubkey: coinbase_script,
                    }],
                    lock_time: 3,
                    claim_address: None,
                    claim_signature: None,
                    auth: Vec::new(),
                },
                spend.clone(),
            ],
        };
        block.header.merkle_root = block.compute_merkle_root();
        chain.add_block(block).unwrap();
        assert!(
            chain.get_utxo(&funding.txid(), vout).is_none(),
            "the contract output must be spent"
        );
        assert!(
            chain.get_transaction_owned(&spend.txid()).is_some(),
            "the cold-branch spend must be in the chain"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Mine a block containing a signed P2PQCS spend, with a coinbase paying the
/// standard test address.
async fn mine_spend_block(
    chain: &std::sync::Arc<tokio::sync::Mutex<vtorrent_node::chain::Chain>>,
    spend: vtorrent_node::block::Transaction,
) {
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::consensus::{compute_stake_modifier, COIN};
    use vtorrent_node::genesis::GENESIS_BITS;

    let mut chain = chain.lock().await;
    let previous = chain.best_hash().unwrap();
    let modifier = chain.get_block(&previous).unwrap().header.stake_modifier;
    let coinbase_script =
        vtorrent_wallet::tx_builder::p2pkh_script_pubkey("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k")
            .unwrap();
    let mut block = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: previous,
            merkle_root: [0; 32],
            utxo_root: [0; 32],
            timestamp: 1_700_000_003,
            bits: GENESIS_BITS,
            nonce: 3,
            stake_modifier: compute_stake_modifier(modifier, &previous),
        },
        transactions: vec![
            Transaction {
                version: 1,
                tx_type: TxType::Coinbase,
                inputs: vec![TxInput {
                    prev_txid: [0; 32],
                    prev_vout: u32::MAX,
                    script_sig: vec![1],
                    sequence: u32::MAX,
                }],
                outputs: vec![TxOutput {
                    value: 50 * COIN,
                    script_pubkey: coinbase_script,
                }],
                lock_time: 3,
                claim_address: None,
                claim_signature: None,
                auth: Vec::new(),
            },
            spend,
        ],
    };
    block.header.merkle_root = block.compute_merkle_root();
    chain.add_block(block).unwrap();
}

#[tokio::test]
async fn pq_cold_stake_spend_rejects_a_wrong_key() {
    use vtorrent_wallet::pq_cold_stake_export::export_pq_spending_key;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let (dir, keys, funding, vout, _chain) =
        setup_funded_pq_contract(state.clone(), "pq-spend-wrong-key", 0).await;
    let other = vtorrent_wallet::wallet::generate_pq_cold_stake_keys(0, None).unwrap();
    let other_path = dir.join("other.pq-spending-key");
    export_pq_spending_key(
        &other_path,
        other.spending_seed.as_str(),
        &other.spending_address,
        &other.staking_address,
        other.locktime,
        "other-pass",
    )
    .unwrap();

    let quote = quote_pq_cold_stake_spend(
        state.clone(),
        keys.script_pubkey.clone(),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        99_990_000,
        10_000,
        None,
    )
    .await
    .unwrap();
    let error = spend_pq_cold_stake(
        state.clone(),
        quote.quote_id,
        other_path.display().to_string(),
        "other-pass".into(),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("does not match"), "{error}");
    let node = state.node.lock().await;
    let mempool = node.as_ref().unwrap().rpc_state.mempool.lock().await;
    assert!(
        !mempool.is_outpoint_spent(&funding.txid(), vout),
        "a rejected key must not admit a spend"
    );
    drop(mempool);
    drop(node);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pq_cold_stake_spend_rejects_an_expired_quote() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let (dir, keys, _funding, _vout, _chain) =
        setup_funded_pq_contract(state.clone(), "pq-spend-expired", 0).await;
    let quote = quote_pq_cold_stake_spend(
        state.clone(),
        keys.script_pubkey.clone(),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        99_990_000,
        10_000,
        None,
    )
    .await
    .unwrap();
    state
        .prepared_pq_spends
        .lock()
        .unwrap()
        .get_mut(&quote.quote_id)
        .unwrap()
        .created_at = std::time::Instant::now() - std::time::Duration::from_secs(301);

    let error = spend_pq_cold_stake(
        state,
        quote.quote_id,
        keys.spending_key_file.clone().unwrap(),
        "spending-pass".into(),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("expired"), "{error}");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pq_cold_stake_spend_rechecks_a_spent_outpoint() {
    use vtorrent_wallet::pq_cold_stake_export::load_pq_spending_key;
    use vtorrent_wallet::tx_builder::{build_p2pqcs_spend, P2pqcsSpendInput};

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let (dir, keys, funding, vout, chain) =
        setup_funded_pq_contract(state.clone(), "pq-spend-stale", 0).await;
    let quote = quote_pq_cold_stake_spend(
        state.clone(),
        keys.script_pubkey.clone(),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        99_990_000,
        10_000,
        None,
    )
    .await
    .unwrap();

    let export = load_pq_spending_key(
        std::path::Path::new(keys.spending_key_file.as_ref().unwrap()),
        "spending-pass",
    )
    .unwrap();
    let seed: [u8; vtorrent_pq::SEED_LEN] = hex::decode(export.seed.as_str())
        .unwrap()
        .try_into()
        .unwrap();
    let cold = vtorrent_pq::PqKeypair::from_seed(seed);
    let competing = build_p2pqcs_spend(
        &P2pqcsSpendInput {
            txid: hex::decode(&quote.utxo_txid).unwrap().try_into().unwrap(),
            vout: quote.utxo_vout,
            value_satoshis: quote.available_satoshis,
            script_pubkey: hex::decode(&keys.script_pubkey).unwrap(),
            redeem_script: None,
        },
        &cold,
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
        99_980_000,
        20_000,
        None,
        0,
    )
    .unwrap();
    mine_spend_block(&chain, competing).await;
    assert!(chain.lock().await.get_utxo(&funding.txid(), vout).is_none());

    let error = spend_pq_cold_stake(
        state,
        quote.quote_id,
        keys.spending_key_file.clone().unwrap(),
        "spending-pass".into(),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("no longer unspent"), "{error}");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pq_cold_stake_spend_carries_the_contract_locktime() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let (dir, keys, _funding, _vout, _chain) =
        setup_funded_pq_contract(state.clone(), "pq-spend-locktime", 1).await;
    let quote = quote_pq_cold_stake_spend(
        state.clone(),
        keys.script_pubkey.clone(),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        99_990_000,
        10_000,
        None,
    )
    .await
    .unwrap();
    assert_eq!(quote.lock_time, 1);

    let txid = spend_pq_cold_stake(
        state.clone(),
        quote.quote_id,
        keys.spending_key_file.clone().unwrap(),
        "spending-pass".into(),
    )
    .await
    .unwrap();
    let txid_bytes: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
    let node = state.node.lock().await;
    let mempool = node.as_ref().unwrap().rpc_state.mempool.lock().await;
    let spend = mempool.get_transaction(&txid_bytes).unwrap();
    assert_eq!(spend.lock_time, 1);
    drop(mempool);
    drop(node);
    let _ = std::fs::remove_dir_all(dir);
}

/// Fund a P2PQCS contract through the desktop commands and confirm the funding
/// transaction in the chain. Returns the temp dir, contract keys, funding tx,
/// the contract output index, and the shared chain.
async fn setup_funded_pq_contract(
    state: tauri::State<'_, AppState>,
    tag: &str,
    locktime: u32,
) -> (
    std::path::PathBuf,
    PqColdStakeKeys,
    vtorrent_node::block::Transaction,
    u32,
    std::sync::Arc<tokio::sync::Mutex<vtorrent_node::chain::Chain>>,
) {
    use crate::state::NodeHandle;
    use std::sync::Arc;
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::chain::Chain;
    use vtorrent_node::consensus::{compute_stake_modifier, COIN};
    use vtorrent_node::genesis::GENESIS_BITS;
    use vtorrent_node::mempool::Mempool;
    use vtorrent_rpc::state::AppState as RpcAppState;

    let dir = unique_wallet_dir(tag);
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    *state.wallet_path.lock().unwrap() = Some(wallet_path);
    let wallet = Wallet::create("pw").unwrap();
    let default_address = wallet.default_address().unwrap().to_string();
    let q_address = wallet.pq_addresses()[0].to_string();
    let q_key = wallet.pq_keypair_for_address(&q_address).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);

    let default_script =
        vtorrent_wallet::tx_builder::p2pkh_script_pubkey(&default_address).unwrap();
    let q_script = vtorrent_script::build_p2pqh(&q_key.address().hash)
        .unwrap()
        .as_bytes()
        .to_vec();
    let mut chain = Chain::new_regtest().unwrap();
    let genesis = chain.best_hash().unwrap();
    let mut funding = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: genesis,
            merkle_root: [0; 32],
            utxo_root: [0; 32],
            timestamp: 1_700_000_001,
            bits: GENESIS_BITS,
            nonce: 1,
            stake_modifier: compute_stake_modifier(0, &genesis),
        },
        transactions: vec![Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0; 32],
                prev_vout: u32::MAX,
                script_sig: vec![1],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: 10 * COIN,
                script_pubkey: q_script,
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }],
    };
    funding.header.merkle_root = funding.compute_merkle_root();
    chain.add_block(funding).unwrap();
    let chain = Arc::new(tokio::sync::Mutex::new(chain));
    let mempool = Arc::new(tokio::sync::Mutex::new(Mempool::new(10_000)));
    let mut rpc = RpcAppState::new_with_shared(chain.clone(), mempool);
    let (sender, _submitted) = tokio::sync::mpsc::channel(1);
    rpc.tx_submit = Some(sender);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".to_string(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop: tokio::sync::watch::channel(false).0,
        tasks: Default::default(),
    });

    let keys = create_pq_cold_stake(state.clone(), locktime, None, "spending-pass".into(), None)
        .await
        .unwrap();
    let script = hex::decode(&keys.script_pubkey).unwrap();
    let txid = fund_pq_cold_stake(
        state.clone(),
        keys.script_pubkey.clone(),
        COIN,
        "pw".into(),
        None,
    )
    .await
    .unwrap();

    let (funding_tx, vout) = {
        let node = state.node.lock().await;
        let handle = node.as_ref().unwrap();
        let funding_txid: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
        let mempool = handle.rpc_state.mempool.lock().await;
        let tx = mempool
            .get_transaction(&funding_txid)
            .expect("funding tx in mempool")
            .clone();
        let vout = tx
            .outputs
            .iter()
            .position(|output| output.value == COIN && output.script_pubkey == script)
            .expect("P2PQCS funding output") as u32;
        (tx, vout)
    };

    {
        let mut chain = chain.lock().await;
        let previous = chain.best_hash().unwrap();
        let modifier = chain.get_block(&previous).unwrap().header.stake_modifier;
        let mut confirmation = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: previous,
                merkle_root: [0; 32],
                utxo_root: [0; 32],
                timestamp: 1_700_000_002,
                bits: GENESIS_BITS,
                nonce: 2,
                stake_modifier: compute_stake_modifier(modifier, &previous),
            },
            transactions: vec![
                Transaction {
                    version: 1,
                    tx_type: TxType::Coinbase,
                    inputs: vec![TxInput {
                        prev_txid: [0; 32],
                        prev_vout: u32::MAX,
                        script_sig: vec![1],
                        sequence: u32::MAX,
                    }],
                    outputs: vec![TxOutput {
                        value: 50 * COIN,
                        script_pubkey: default_script,
                    }],
                    lock_time: 2,
                    claim_address: None,
                    claim_signature: None,
                    auth: Vec::new(),
                },
                funding_tx.clone(),
            ],
        };
        confirmation.header.merkle_root = confirmation.compute_merkle_root();
        chain.add_block(confirmation).unwrap();
    }

    (dir, keys, funding_tx, vout, chain)
}

#[tokio::test]
async fn pq_cold_stake_quote_rejects_terms_the_spend_cannot_execute() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let (dir, keys, _funding, _vout, _chain) =
        setup_funded_pq_contract(state.clone(), "pq-quote-unspendable", 0).await;

    let error = quote_pq_cold_stake_spend(
        state.clone(),
        keys.script_pubkey.clone(),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        99_980_000,
        10_000,
        None,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("change address"), "{error}");

    let error = quote_pq_cold_stake_spend(
        state,
        keys.script_pubkey,
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        500,
        10_000,
        Some("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into()),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("dust"), "{error}");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn lock_wallet_clears_prepared_pq_spends() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    state.prepared_pq_spends.lock().unwrap().insert(
        "quote".into(),
        crate::state::PreparedPqSpend {
            input: vtorrent_wallet::tx_builder::P2pqcsSpendInput {
                txid: [0; 32],
                vout: 0,
                value_satoshis: 1,
                script_pubkey: Vec::new(),
                redeem_script: None,
            },
            to_address: "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
            amount_satoshis: 1,
            fee_satoshis: 1_000,
            change_address: None,
            lock_time: 0,
            created_at: std::time::Instant::now(),
        },
    );
    lock_wallet(state.clone()).await.unwrap();
    assert!(state.prepared_pq_spends.lock().unwrap().is_empty());
}

#[tokio::test]
async fn pq_cold_stake_quote_requires_the_node() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let keys = vtorrent_wallet::wallet::generate_pq_cold_stake_keys(0, None).unwrap();
    let error = quote_pq_cold_stake_spend(
        state,
        hex::encode(&keys.script_pubkey),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        99_990_000,
        10_000,
        None,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("Node not running"), "{error}");
}

#[tokio::test]
async fn pq_cold_stake_quote_reports_available_fee_and_change() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let (dir, keys, funding, vout, _chain) =
        setup_funded_pq_contract(state.clone(), "pq-quote", 0).await;

    let quote = quote_pq_cold_stake_spend(
        state.clone(),
        keys.script_pubkey.clone(),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        99_990_000,
        10_000,
        Some("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into()),
    )
    .await
    .unwrap();

    assert_eq!(quote.available_satoshis, 100_000_000);
    assert_eq!(quote.utxo_txid, hex::encode(funding.txid()));
    assert_eq!(quote.utxo_vout, vout);
    assert_eq!(quote.change_satoshis, 0);
    assert_eq!(quote.amount_satoshis, 99_990_000);
    assert_eq!(quote.fee_satoshis, 10_000);
    assert_eq!(quote.lock_time, 0);
    assert_eq!(state.prepared_pq_spends.lock().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn change_passphrase_reencrypts_desktop_wallet_and_updates_session() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("change-passphrase");
    std::fs::create_dir_all(&dir).unwrap();
    state.set_app_data_dir(dir.clone());
    let path = dir.join("wallet.vtr");
    let wallet = Wallet::create("old-passphrase").unwrap();
    wallet.save(&path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(path.clone());

    let error = change_passphrase(
        state.clone(),
        "wrong-passphrase".into(),
        "new-passphrase".into(),
        None,
    )
    .unwrap_err();
    assert!(matches!(error, TauriError::Unauthorized(_)));
    assert!(Wallet::load(&path, "old-passphrase", None).is_ok());

    change_passphrase(
        state.clone(),
        "old-passphrase".into(),
        "new-passphrase".into(),
        None,
    )
    .unwrap();
    assert!(state
        .wallet
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .verify_passphrase("new-passphrase"));
    assert!(Wallet::load(&path, "old-passphrase", None).is_err());
    assert!(Wallet::load(&path, "new-passphrase", None).is_ok());
    let _ = std::fs::remove_dir_all(dir);
}
