use tauri::State;

use crate::{
    error::{Result, TauriError},
    state::AppState,
};

fn rpc_state(
    handle: Option<&crate::state::NodeHandle>,
) -> Result<std::sync::Arc<vtorrent_rpc::state::AppState>> {
    handle
        .map(|handle| std::sync::Arc::new(handle.rpc_state.clone()))
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))
}

#[tauri::command]
pub async fn list_names(
    state: State<'_, AppState>,
) -> Result<Vec<vtorrent_rpc::names::NameRecord>> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response = vtorrent_rpc::names::list_names(axum::extract::State(rpc.clone())).await?;
    Ok(response.0)
}

#[tauri::command]
pub async fn resolve_name(
    state: State<'_, AppState>,
    name: String,
) -> Result<vtorrent_rpc::names::NameRecord> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response = vtorrent_rpc::names::resolve_name_endpoint(
        axum::extract::State(rpc),
        axum::extract::Path(name),
    )
    .await?;
    Ok(response.0)
}

#[tauri::command]
pub async fn register_name(
    state: State<'_, AppState>,
    name: String,
    address: Option<String>,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<vtorrent_rpc::names::NameSubmissionResponse> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response = vtorrent_rpc::names::register_name(
        axum::extract::State(rpc),
        axum::Json(vtorrent_rpc::names::NameSubmissionRequest {
            name,
            address,
            passphrase: zeroize::Zeroizing::new(passphrase),
            otp_code,
        }),
    )
    .await?;
    Ok(response.0)
}

#[tauri::command]
pub async fn update_name(
    state: State<'_, AppState>,
    name: String,
    address: Option<String>,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<vtorrent_rpc::names::NameSubmissionResponse> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response = vtorrent_rpc::names::update_name(
        axum::extract::State(rpc),
        axum::Json(vtorrent_rpc::names::NameSubmissionRequest {
            name,
            address,
            passphrase: zeroize::Zeroizing::new(passphrase),
            otp_code,
        }),
    )
    .await?;
    Ok(response.0)
}
