//! Test-only commands for driving the desktop app from an automated harness.
//!
//! These exist so an external script can reach the post-unlock screens without
//! a UI automation stack. They are compiled only with the `test-util` feature,
//! which release builds do not enable.
//!
//! Every command refuses to leave the app data directory and never accepts a
//! wallet path from the caller.

use serde::Serialize;
use tauri::State;

use crate::{error::Result, state::AppState};

/// The wallet path this app will use, derived from the managed data directory.
fn wallet_path(state: &AppState) -> Result<std::path::PathBuf> {
    let dir = state
        .app_data_dir
        .lock()
        .map_err(|_| crate::error::TauriError::WalletLocked)?
        .clone()
        .ok_or_else(|| {
            crate::error::TauriError::InvalidInput("app data directory is not set".into())
        })?;
    Ok(dir.join("wallet.vtr"))
}

#[derive(Debug, Serialize)]
pub struct TestWalletState {
    pub wallet_path: String,
    pub exists: bool,
    pub unlocked: bool,
}

/// Report where the test wallet lives and whether it exists.
#[tauri::command]
pub fn test_wallet_state(state: State<'_, AppState>) -> Result<TestWalletState> {
    let path = wallet_path(state.inner())?;
    let unlocked = state
        .wallet
        .lock()
        .map_err(|_| crate::error::TauriError::WalletLocked)?
        .is_some();
    Ok(TestWalletState {
        wallet_path: path.display().to_string(),
        exists: path.exists(),
        unlocked,
    })
}

/// Create a wallet with a fixed passphrase for automated journeys.
///
/// Refuses to overwrite an existing wallet, so a journey can call it
/// unconditionally on a fresh data directory.
#[tauri::command]
pub fn test_create_wallet(
    state: State<'_, AppState>,
    passphrase: String,
    start_node: bool,
) -> Result<String> {
    let path = wallet_path(state.inner())?;
    if path.exists() {
        return Err(crate::error::TauriError::InvalidInput(
            "test wallet already exists".into(),
        ));
    }
    let info = crate::commands::wallet::create_wallet(
        state.clone(),
        passphrase,
        path.display().to_string(),
    )?;
    if start_node {
        let _ = info;
        return Ok("wallet created; start the node from the UI or leave it stopped".into());
    }
    Ok("wallet created".into())
}

/// Unlock the existing test wallet and start the node.
#[tauri::command]
pub async fn test_unlock_and_start(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    passphrase: String,
) -> Result<String> {
    let path = wallet_path(state.inner())?;
    let info = crate::commands::wallet::open_wallet(
        state.clone(),
        path.display().to_string(),
        passphrase,
        None,
    )
    .await?;
    let _ = info;
    crate::commands::node::start_node(
        app,
        state,
        Some("mainnet".into()),
        Some(Vec::new()),
        None,
        None,
    )
    .await?;
    Ok("unlocked and node started".into())
}
