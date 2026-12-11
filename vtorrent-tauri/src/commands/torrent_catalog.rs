use crate::{
    error::{Result, TauriError},
    state::AppState,
};

#[tauri::command]
pub async fn list_torrent_catalog(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<vtorrent_rpc::state::CatalogEntry>> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let entries = handle
        .rpc_state
        .torrent_catalog
        .read()
        .await
        .entries
        .clone();
    Ok(entries)
}

#[tauri::command]
pub async fn announce_torrent_catalog(
    state: tauri::State<'_, AppState>,
    info_hash: String,
    name: String,
    total_size: u64,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<vtorrent_rpc::handlers::torrent_catalog::AnnounceCatalogResponse> {
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let req = vtorrent_rpc::handlers::torrent_catalog::AnnounceCatalogRequest {
        info_hash,
        name,
        total_size,
        passphrase,
        otp_code,
    };
    vtorrent_rpc::handlers::torrent_catalog::announce_catalog_inner(&handle.rpc_state, req)
        .await
        .map_err(|error| TauriError::Torrent(error.to_string()))
}
