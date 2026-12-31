/// vTorrent 2.0 Tauri Backend
///
/// This crate exposes Tauri IPC commands that the React frontend can call
/// via `invoke()`. All sensitive operations (key extraction, encryption,
/// TOTP verification) happen here in Rust — never in JavaScript.
pub mod activity_journal;
pub mod chat_runtime;
pub mod commands;
#[cfg(all(feature = "e2e-discovery-fixture", target_os = "linux"))]
pub mod discovery_fixture;
pub mod error;
pub use vtorrent_rpc::incentive;
pub mod state;

pub fn guard_wallet_commands<R: tauri::Runtime>(
    handler: impl Fn(tauri::ipc::Invoke<R>) -> bool,
) -> impl Fn(tauri::ipc::Invoke<R>) -> bool {
    use tauri::Manager;
    move |invoke| {
        if invoke.message.command() != "lock_wallet"
            && invoke
                .message
                .webview_ref()
                .state::<state::AppState>()
                .wallet_access()
                .is_err()
        {
            invoke.resolver.reject(error::TauriError::WalletLocked);
            return true;
        }
        handler(invoke)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_capability_grants_core_path_and_event() {
        let raw = include_str!("../capabilities/default.json");
        let value: serde_json::Value =
            serde_json::from_str(raw).expect("default capability must be valid JSON");
        let permissions = value["permissions"]
            .as_array()
            .expect("default capability must list permissions");
        assert!(permissions.iter().any(|permission| {
            permission
                .as_str()
                .is_some_and(|p| p == "core:default" || p == "core:path:default")
        }));
        let has_default_event_permission = permissions.iter().any(|permission| {
            permission
                .as_str()
                .is_some_and(|p| p == "core:event:default")
        });
        let has_explicit_event_commands = ["core:event:allow-listen", "core:event:allow-unlisten"]
            .iter()
            .all(|required| {
                permissions
                    .iter()
                    .any(|permission| permission.as_str() == Some(required))
            });
        assert!(
            has_default_event_permission || has_explicit_event_commands,
            "default capability must grant desktop event listen/unlisten"
        );
    }
}
