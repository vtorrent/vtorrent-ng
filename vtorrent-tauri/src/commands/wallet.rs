use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::Serialize;
use tauri::State;

use vtorrent_migrate::extractor::extract_wallet;
use vtorrent_wallet::wallet::{Wallet, WatchOnlyXpub};

use crate::{
    error::{Result, TauriError},
    state::AppState,
};

fn persist_wallet(state: &State<AppState>, wallet: &Wallet) -> Result<()> {
    let path = state
        .wallet_path
        .lock()
        .unwrap()
        .clone()
        .ok_or(TauriError::WalletNotInitialized)?;
    wallet.save(&path).map_err(TauriError::from)
}

fn ensure_wallet_parent(path: &std::path::Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| TauriError::Io(error.to_string()))?;
    }
    Ok(())
}

pub(crate) fn ensure_node_stopped(
    state: &AppState,
) -> Result<tokio::sync::MutexGuard<'_, Option<crate::state::NodeHandle>>> {
    match state.node.try_lock() {
        Ok(guard) if guard.is_some() => Err(TauriError::NodeError(
            "Stop the node before switching wallets".into(),
        )),
        Ok(guard) => Ok(guard),
        Err(_) => Err(TauriError::NodeError(
            "Node is busy; stop it before switching wallets".into(),
        )),
    }
}

/// Verify the desktop wallet's passphrase and, when enrolled, a fresh TOTP code.
///
/// The desktop wallet is a seed-based `WalletData` file, which the RPC
/// `verify_wallet_auth` helper cannot parse (it expects an imported hot-wallet
/// payload). Desktop commands must authorize against the wallet they actually
/// hold and pass the resulting key explicitly.
pub(crate) fn authorize_wallet(
    state: &AppState,
    passphrase: &str,
    otp_code: Option<&str>,
) -> Result<zeroize::Zeroizing<String>> {
    let wallet_path = state
        .wallet_path
        .lock()
        .map_err(|_| TauriError::WalletLocked)?
        .clone();
    let mut guard = state.wallet.lock().map_err(|_| TauriError::WalletLocked)?;
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    verify_wallet_credentials(wallet, wallet_path.as_deref(), passphrase, otp_code)?;
    let wif = wallet
        .get_default_wif()
        .ok_or(TauriError::WalletNotInitialized)?;
    Ok(zeroize::Zeroizing::new(wif.to_string()))
}

fn verify_wallet_credentials(
    wallet: &mut Wallet,
    wallet_path: Option<&std::path::Path>,
    passphrase: &str,
    otp_code: Option<&str>,
) -> Result<()> {
    if !wallet.verify_passphrase(passphrase) {
        return Err(TauriError::Unauthorized(
            "Incorrect wallet passphrase".into(),
        ));
    }
    if wallet.has_2fa() {
        let code = otp_code.ok_or(TauriError::TwoFAFailed)?;
        let path = wallet_path.ok_or(TauriError::WalletLocked)?;
        let valid = wallet
            .verify_2fa_once(code, path)
            .map_err(|error| TauriError::Unauthorized(error.to_string()))?;
        if !valid {
            return Err(TauriError::TwoFAFailed);
        }
    }
    Ok(())
}

fn ensure_wallet_path_allowed(state: &AppState, path: &std::path::Path) -> Result<()> {
    if path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(TauriError::InvalidInput(
            "Wallet path must not contain '..'".into(),
        ));
    }
    let root =
        state.app_data_dir.lock().unwrap().clone().ok_or_else(|| {
            TauriError::InvalidInput("Wallet directory is not initialized".into())
        })?;
    let root = root.canonicalize().unwrap_or(root);
    let parent = path.parent().unwrap_or(path);
    let parent = parent
        .canonicalize()
        .unwrap_or_else(|_| parent.to_path_buf());
    if !parent.starts_with(&root) {
        return Err(TauriError::InvalidInput(
            "Wallet path must be inside the app data directory".into(),
        ));
    }
    if path.exists() {
        let target = path
            .canonicalize()
            .map_err(|error| TauriError::Io(error.to_string()))?;
        if !target.starts_with(&root) {
            return Err(TauriError::InvalidInput(
                "Wallet path must be inside the app data directory".into(),
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct ImportResult {
    pub keys_found: usize,
    pub addresses: Vec<String>,
    pub default_address: String,
    pub default_pq_address: Option<String>,
    pub had_encryption: bool,
    pub had_2fa: bool,
    pub claimable_balance: u64,
}

#[derive(Debug, Serialize)]
pub struct WalletInfo {
    pub is_unlocked: bool,
    pub has_2fa: bool,
    pub address_count: usize,
    pub default_address: Option<String>,
    pub default_pq_address: Option<String>,
    pub wallet_version: u32,
}

#[derive(Debug, Serialize)]
pub struct AddressInfo {
    pub address: String,
    pub label: String,
    pub balance: u64,
    pub is_legacy_import: bool,
    /// `"p2pkh"` for V… keys, `"p2pqh"` for Q… ML-DSA keys, `"watch-only"` for watched addresses.
    pub kind: String,
    pub watch_only: bool,
}

#[derive(Serialize)]
pub struct HdEnableResult {
    pub mnemonic: String,
    pub address: AddressInfo,
}

impl std::fmt::Debug for HdEnableResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HdEnableResult")
            .field("mnemonic", &"[REDACTED]")
            .field("address", &self.address)
            .finish()
    }
}

#[derive(Debug, Serialize)]
pub struct Enable2FAResult {
    pub uri: String,
    pub secret: String,
    pub qr_data: String,
}

#[derive(Debug, Serialize)]
pub struct BtcStatus {
    pub initialized: bool,
    pub balance_satoshis: u64,
    pub address: Option<String>,
    pub best_height: u32,
    pub synced: bool,
    /// True while `balance_satoshis` is withheld pending a rescan or blocked by
    /// the history guard, so the UI never renders a hidden balance as zero.
    pub balance_hidden: bool,
}

#[derive(Debug, Serialize)]
pub struct ClaimCheckResult {
    pub address: String,
    pub claimable_satoshis: u64,
    pub display: String,
    pub already_claimed: bool,
}

#[derive(Debug, Serialize)]
pub struct ClaimSubmitResult {
    pub txid: String,
    pub claimed_satoshis: u64,
    pub recipient_address: String,
}

// ─── UTXO snapshot helpers ──────────────────────────────────────────────────

static UTXO_SNAPSHOT: &[u8] = include_bytes!("../../utxo_snapshot.bin");

const SNAPSHOT_MAGIC: &[u8; 4] = b"VTRS";
const SNAPSHOT_HEADER_SIZE: usize = 12;
const ADDR_LEN: usize = 34;
const ENTRY_SIZE: usize = ADDR_LEN + 8;

fn lookup_snapshot_balances(addresses: &[String]) -> u64 {
    if UTXO_SNAPSHOT.len() < SNAPSHOT_HEADER_SIZE {
        return 0;
    }
    if &UTXO_SNAPSHOT[0..4] != SNAPSHOT_MAGIC {
        return 0;
    }

    let entry_count = u32::from_le_bytes([
        UTXO_SNAPSHOT[8],
        UTXO_SNAPSHOT[9],
        UTXO_SNAPSHOT[10],
        UTXO_SNAPSHOT[11],
    ]) as usize;

    let entries_start = SNAPSHOT_HEADER_SIZE;
    let entries_end = entries_start + entry_count * ENTRY_SIZE;
    if UTXO_SNAPSHOT.len() < entries_end {
        return 0;
    }
    let entries = &UTXO_SNAPSHOT[entries_start..entries_end];

    let mut total = 0u64;
    for address in addresses {
        let addr_bytes = address.as_bytes();
        if addr_bytes.len() > ADDR_LEN {
            continue;
        }

        let mut lo = 0usize;
        let mut hi = entry_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry_offset = mid * ENTRY_SIZE;
            let entry_addr = &entries[entry_offset..entry_offset + ADDR_LEN];

            let stored_len = entry_addr.iter().position(|&b| b == 0).unwrap_or(ADDR_LEN);
            let stored_addr = &entry_addr[..stored_len];

            match stored_addr.cmp(addr_bytes) {
                std::cmp::Ordering::Equal => {
                    let bal_offset = entry_offset + ADDR_LEN;
                    let bal = u64::from_le_bytes([
                        entries[bal_offset],
                        entries[bal_offset + 1],
                        entries[bal_offset + 2],
                        entries[bal_offset + 3],
                        entries[bal_offset + 4],
                        entries[bal_offset + 5],
                        entries[bal_offset + 6],
                        entries[bal_offset + 7],
                    ]);
                    total = total.saturating_add(bal);
                    break;
                }
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
    }
    total
}

// ─── Wallet lifecycle commands ───────────────────────────────────────────────

#[tauri::command]
pub fn create_wallet(
    state: State<AppState>,
    passphrase: String,
    wallet_path: String,
) -> Result<WalletInfo> {
    let _node_guard = ensure_node_stopped(state.inner())?;
    let _selection = state.lock_wallet_selection()?;
    state.cold_stake_scripts.lock().unwrap().clear();
    state.prepared_sends.lock().unwrap().clear();
    state.prepared_pq_spends.lock().unwrap().clear();
    let passphrase = zeroize::Zeroizing::new(passphrase);
    if let Err(error) = vtorrent_wallet::wallet::validate_new_passphrase(&passphrase) {
        return Err(TauriError::InvalidInput(error.to_string()));
    }

    let path = std::path::PathBuf::from(&wallet_path);
    if path.exists() {
        return Err(TauriError::InvalidInput(
            "A wallet already exists at this path; open it instead".into(),
        ));
    }
    ensure_wallet_path_allowed(state.inner(), &path)?;
    ensure_wallet_parent(&path)?;
    let wallet = Wallet::create(&passphrase).map_err(TauriError::from)?;

    {
        use zeroize::Zeroizing;
        let seed = Zeroizing::new(
            crate::commands::node::wallet_btc_seed(&wallet)
                .ok_or_else(|| TauriError::Wallet("Created wallet has no BTC seed".into()))?,
        );
        crate::commands::node::create_initial_btc_states(&path, &seed)?;
    }
    wallet.save(&path).map_err(TauriError::from)?;

    let default_address = wallet.default_address().map(|a| a.to_string());
    let default_pq_address = wallet.default_pq_address().map(|a| a.to_string());
    let address_count = wallet.address_count();
    let has_2fa = wallet.has_2fa();
    let wallet_version = wallet.format_version();

    *state.cpfp.lock().unwrap() = Default::default();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(path);

    Ok(WalletInfo {
        is_unlocked: true,
        has_2fa,
        address_count,
        default_address,
        default_pq_address,
        wallet_version,
    })
}

#[tauri::command]
pub async fn open_wallet(
    state: State<'_, AppState>,
    wallet_path: String,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<WalletInfo> {
    let path = std::path::PathBuf::from(&wallet_path);
    ensure_wallet_path_allowed(state.inner(), &path)?;

    let access = state.wallet_access()?;
    let node_guard = state.node.lock().await;
    if access.is_cancelled() {
        return Err(TauriError::WalletLocked);
    }
    if node_guard.is_some() {
        let current = state.wallet_path.lock().unwrap().clone();
        if current.as_deref() != Some(path.as_path()) {
            return Err(TauriError::NodeError(
                "Stop the node before switching wallets".into(),
            ));
        }
    }
    state.cold_stake_scripts.lock().unwrap().clear();
    state.prepared_sends.lock().unwrap().clear();
    state.prepared_pq_spends.lock().unwrap().clear();
    let selection = state.lock_wallet_selection()?;
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let otp_code = otp_code.map(zeroize::Zeroizing::new);

    let wallet = Wallet::load(
        &path,
        &passphrase,
        otp_code.as_ref().map(|code| code.as_str()),
    )
    .map_err(TauriError::from)?;

    let default_address = wallet.default_address().map(|a| a.to_string());
    let default_pq_address = wallet.default_pq_address().map(|a| a.to_string());
    let address_count = wallet.address_count();
    let has_2fa = wallet.has_2fa();
    let wallet_version = wallet.format_version();

    *state.cpfp.lock().unwrap() = Default::default();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(path);
    drop(selection);

    if let Some(handle) = node_guard.as_ref() {
        handle.rpc_state.lock_wallet().await;
        if let Some(control) = &handle.rpc_state.staking_control {
            let _ = control
                .send(vtorrent_node::staking::StakingCommand::Stop)
                .await;
        }
        state.sync_swap_wallet(&handle.rpc_state).await?;
    }

    Ok(WalletInfo {
        is_unlocked: true,
        has_2fa,
        address_count,
        default_address,
        default_pq_address,
        wallet_version,
    })
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LockResult {
    pub recovery_warning: bool,
}

#[tauri::command]
pub async fn lock_wallet(state: State<'_, AppState>) -> Result<LockResult> {
    let mut warning = state.wallet_lock.lock().await;
    let revoked = state.revoke_wallet();
    state.chat_sends.lock().await.revoke().await;
    let stopped =
        super::node::shutdown_node(state.inner(), super::node::Shutdown::Lock(&mut warning)).await;
    revoked?;
    stopped?;
    state.finish_wallet_lock()?;
    Ok(LockResult {
        recovery_warning: std::mem::take(&mut *warning),
    })
}

#[tauri::command]
pub fn get_wallet_info(state: State<AppState>) -> Result<WalletInfo> {
    let guard = state.wallet.lock().unwrap();
    match &*guard {
        Some(wallet) => Ok(WalletInfo {
            is_unlocked: true,
            has_2fa: wallet.has_2fa(),
            address_count: wallet.address_count(),
            default_address: wallet.default_address().map(|a| a.to_string()),
            default_pq_address: wallet.default_pq_address().map(|a| a.to_string()),
            wallet_version: wallet.format_version(),
        }),
        None => Ok(WalletInfo {
            is_unlocked: false,
            has_2fa: false,
            address_count: 0,
            default_address: None,
            default_pq_address: None,
            wallet_version: 0,
        }),
    }
}

// ─── Legacy wallet import commands ──────────────────────────────────────────

#[tauri::command]
pub fn import_legacy_wallet(
    state: State<AppState>,
    wallet_dat_base64: String,
    passphrase: Option<String>,
    new_wallet_passphrase: String,
    new_wallet_path: String,
) -> Result<ImportResult> {
    const MAX_LEGACY_WALLET_BASE64: usize = 32 * 1024 * 1024;
    if wallet_dat_base64.len() > MAX_LEGACY_WALLET_BASE64 {
        return Err(TauriError::InvalidInput(
            "wallet.dat payload is too large".into(),
        ));
    }
    let _node_guard = ensure_node_stopped(state.inner())?;
    let _selection = state.lock_wallet_selection()?;
    state.cold_stake_scripts.lock().unwrap().clear();
    state.prepared_sends.lock().unwrap().clear();
    state.prepared_pq_spends.lock().unwrap().clear();
    let wallet_dat_base64 = zeroize::Zeroizing::new(wallet_dat_base64);
    let passphrase = passphrase.map(zeroize::Zeroizing::new);
    let new_wallet_passphrase = zeroize::Zeroizing::new(new_wallet_passphrase);
    let wallet_bytes = zeroize::Zeroizing::new(
        B64.decode(&wallet_dat_base64)
            .map_err(|e| TauriError::InvalidInput(format!("Invalid base64: {}", e)))?,
    );

    if let Err(error) = vtorrent_wallet::wallet::validate_new_passphrase(&new_wallet_passphrase) {
        return Err(TauriError::InvalidInput(error.to_string()));
    }

    let extraction = extract_wallet(&wallet_bytes, passphrase.as_ref().map(|p| p.as_str()))
        .map_err(TauriError::from)?;

    if extraction.keys.is_empty() {
        return Err(TauriError::Migration("No keys found in wallet.dat".into()));
    }

    let path = std::path::PathBuf::from(&new_wallet_path);
    ensure_wallet_path_allowed(state.inner(), &path)?;
    ensure_wallet_parent(&path)?;
    if path.exists() {
        return Err(TauriError::InvalidInput(
            "A wallet already exists at this path; open it instead".into(),
        ));
    }
    let mut new_wallet = Wallet::create(&new_wallet_passphrase).map_err(TauriError::from)?;

    let mut addresses = Vec::new();
    for key in &extraction.keys {
        let addr = new_wallet
            .import_wif(&key.wif, Some(&key.legacy_address))
            .map_err(TauriError::from)?
            .to_string();
        if !addresses.contains(&addr) {
            addresses.push(addr);
        }
    }

    // The UI, `authorize_wallet`, and the swap identity must all use the same
    // key. Bind the first imported legacy address instead of leaving the
    // generated, unfunded primary address as the default.
    let default_address = addresses
        .first()
        .cloned()
        .ok_or_else(|| TauriError::Migration("No keys found in wallet.dat".into()))?;
    new_wallet
        .set_default_address(&default_address)
        .map_err(TauriError::from)?;

    {
        use zeroize::Zeroizing;
        let seed = Zeroizing::new(
            crate::commands::node::wallet_btc_seed(&new_wallet)
                .ok_or_else(|| TauriError::Wallet("Imported wallet has no BTC seed".into()))?,
        );
        crate::commands::node::create_initial_btc_states(&path, &seed)?;
    }
    new_wallet.save(&path).map_err(TauriError::from)?;

    let claimable_balance = lookup_snapshot_balances(&addresses);

    let default_pq_address = new_wallet.default_pq_address().map(|a| a.to_string());

    *state.cpfp.lock().unwrap() = Default::default();
    *state.wallet.lock().unwrap() = Some(new_wallet);
    *state.wallet_path.lock().unwrap() = Some(path);

    Ok(ImportResult {
        keys_found: extraction.keys.len(),
        addresses,
        default_address,
        default_pq_address,
        had_encryption: extraction.was_encrypted,
        had_2fa: extraction.had_2fa,
        claimable_balance,
    })
}

// ─── BTC state recovery ──────────────────────────────────────────────────────

/// Create the attested BTC state for a wallet imported before pass 13.
///
/// The operator must explicitly attest that the wallet has no prior BTC
/// history; this is a one-time recovery for a missing state file, not a
/// silent migration.
#[tauri::command]
pub fn repair_btc_state(
    state: State<AppState>,
    passphrase: String,
    otp_code: Option<String>,
    attest_no_prior_btc_history: bool,
) -> Result<String> {
    if !attest_no_prior_btc_history {
        return Err(TauriError::InvalidInput(
            "BTC state repair requires an explicit no-prior-history attestation".into(),
        ));
    }
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let otp_code = otp_code.map(zeroize::Zeroizing::new);
    // Wallet selection is fixed from this authenticated snapshot until the
    // repair finishes, so a concurrent switch cannot redirect its writes.
    let _selection = state.lock_wallet_selection()?;
    let (paths, wallet_id) = authorize_btc_repair(
        state.inner(),
        &passphrase,
        otp_code.as_deref().map(|c| c.as_str()),
    )?;
    #[cfg(test)]
    {
        let hook = state.repair_authorized_hook.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
    }
    paths
        .run(&wallet_id)
        .map_err(|error| btc_repair_error(error, &paths))?;
    Ok("BTC state is ready for mainnet and regtest; restart the node".into())
}

fn authorize_btc_repair(
    state: &AppState,
    passphrase: &str,
    otp_code: Option<&str>,
) -> Result<(vtorrent_btc::repair::RepairPaths, [u8; 32])> {
    let wallet_path = state
        .wallet_path
        .lock()
        .map_err(|_| TauriError::WalletLocked)?
        .clone()
        .ok_or(TauriError::WalletLocked)?;
    let mut guard = state.wallet.lock().map_err(|_| TauriError::WalletLocked)?;
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    verify_wallet_credentials(wallet, Some(&wallet_path), passphrase, otp_code)?;
    let seed = zeroize::Zeroizing::new(
        crate::commands::node::wallet_btc_seed(wallet)
            .ok_or_else(|| TauriError::Wallet("Wallet has no BTC identity key".into()))?,
    );
    let mainnet =
        crate::commands::node::btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed);
    let regtest =
        crate::commands::node::btc_utxo_path(Some(&wallet_path), bitcoin::Network::Regtest, &seed);
    let paths = vtorrent_btc::repair::RepairPaths::new(mainnet, regtest).map_err(|error| {
        TauriError::Wallet(format!(
            "BTC repair cannot be bound to the selected wallet: {error}"
        ))
    })?;
    Ok((paths, crate::commands::node::btc_wallet_id(&seed)))
}

fn btc_repair_error(
    error: std::io::Error,
    paths: &vtorrent_btc::repair::RepairPaths,
) -> TauriError {
    if vtorrent_btc::repair::requires_assisted_recovery(&error) {
        TauriError::BtcAssistedRecovery(format!(
            "BTC state conflicts with this repair; preserve all files and use assisted recovery: {error}"
        ))
    } else if vtorrent_btc::repair::is_writer_contention(&error) {
        match paths.ensure_idle() {
            Err(pending) if vtorrent_btc::repair::is_repair_pending(&pending) => {
                TauriError::BtcRepairPending(format!(
                    "Another process holds this wallet's state lock and a BTC repair is pending; close other app instances or quit them, then retry the authenticated repair: {error}"
                ))
            }
            _ => TauriError::Wallet(format!(
                "BTC state is in use by another process; close other app instances or quit them, then retry the repair: {error}"
            )),
        }
    } else {
        TauriError::Io(format!("BTC repair failed: {error}"))
    }
}

// ─── Address management commands ─────────────────────────────────────────────

#[tauri::command]
pub fn generate_address(state: State<AppState>, label: Option<String>) -> Result<AddressInfo> {
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;

    let address = wallet
        .generate_key(label.as_deref())
        .map_err(TauriError::from)?;
    let address_string = address.to_string();
    persist_wallet(&state, wallet)?;

    Ok(AddressInfo {
        address: address_string,
        label: label.unwrap_or_else(|| "New Address".into()),
        balance: 0,
        is_legacy_import: false,
        kind: "p2pkh".into(),
        watch_only: false,
    })
}

#[tauri::command]
pub fn add_watch_only_address(
    state: State<'_, AppState>,
    address: String,
    label: Option<String>,
    xpub: Option<String>,
) -> Result<AddressInfo> {
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    let entry = wallet
        .add_watch_only_address(&address, label.as_deref(), xpub.as_deref())
        .map_err(TauriError::from)?;
    persist_wallet(&state, wallet)?;
    Ok(AddressInfo {
        address: entry.address,
        label: entry.label.unwrap_or_else(|| "Watch-only".into()),
        balance: 0,
        is_legacy_import: false,
        kind: "watch-only".into(),
        watch_only: true,
    })
}

#[tauri::command]
pub fn remove_watch_only_address(state: State<'_, AppState>, address: String) -> Result<bool> {
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    let removed = wallet.remove_watch_only_address(&address);
    if removed {
        persist_wallet(&state, wallet)?;
    }
    Ok(removed)
}

#[tauri::command]
pub fn get_watch_only_xpubs(state: State<'_, AppState>) -> Result<Vec<WatchOnlyXpub>> {
    let guard = state.wallet.lock().unwrap();
    let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
    Ok(wallet.watch_only_xpubs().to_vec())
}

#[tauri::command]
pub fn add_watch_only_xpub(
    state: State<'_, AppState>,
    xpub: String,
    label: Option<String>,
) -> Result<WatchOnlyXpub> {
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    let entry = wallet
        .add_watch_only_xpub(&xpub, label.as_deref())
        .map_err(TauriError::from)?;
    persist_wallet(&state, wallet)?;
    Ok(entry)
}

#[tauri::command]
pub fn remove_watch_only_xpub(state: State<'_, AppState>, xpub: String) -> Result<bool> {
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    let removed = wallet.remove_watch_only_xpub(&xpub);
    if removed {
        persist_wallet(&state, wallet)?;
    }
    Ok(removed)
}

#[tauri::command]
pub fn generate_watch_only_xpub_address(
    state: State<'_, AppState>,
    xpub: String,
    change: Option<bool>,
) -> Result<AddressInfo> {
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    let chain = if change.unwrap_or(false) {
        vtorrent_wallet::hd::HdChain::Change
    } else {
        vtorrent_wallet::hd::HdChain::Receive
    };
    let entry = wallet
        .generate_watch_only_xpub_address(&xpub, chain)
        .map_err(TauriError::from)?;
    persist_wallet(&state, wallet)?;
    Ok(AddressInfo {
        address: entry.address,
        label: entry.label.unwrap_or_else(|| "Watch-only".into()),
        balance: entry.balance,
        is_legacy_import: false,
        kind: "watch-only".into(),
        watch_only: true,
    })
}

#[tauri::command]
pub fn get_hd_status(state: State<'_, AppState>) -> Result<vtorrent_wallet::hd::HdWalletStatus> {
    let guard = state.wallet.lock().unwrap();
    let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
    Ok(wallet.hd_status())
}

#[tauri::command]
pub fn export_hd_xpub(state: State<'_, AppState>) -> Result<String> {
    let guard = state.wallet.lock().unwrap();
    let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
    wallet.export_hd_xpub().map_err(TauriError::from)
}

fn ensure_node_stopped_for_hd(
    state: &AppState,
) -> Result<tokio::sync::MutexGuard<'_, Option<crate::state::NodeHandle>>> {
    match state.node.try_lock() {
        Ok(guard) if guard.is_some() => Err(TauriError::NodeError(
            "Stop the node before enabling or restoring HD".into(),
        )),
        Ok(guard) => Ok(guard),
        Err(_) => Err(TauriError::NodeError(
            "Node is busy; stop it before enabling or restoring HD".into(),
        )),
    }
}

fn check_btc_seed_change_is_safe(wallet: &Wallet, wallet_path: &std::path::Path) -> Result<()> {
    crate::commands::node::ensure_no_legacy_btc_wallet(Some(wallet_path))?;
    let old_seed = zeroize::Zeroizing::new(
        crate::commands::node::wallet_btc_seed(wallet)
            .ok_or_else(|| TauriError::Wallet("Wallet has no BTC identity key".into()))?,
    );
    let mainnet = crate::commands::node::btc_utxo_path(
        Some(wallet_path),
        bitcoin::Network::Bitcoin,
        &old_seed,
    );
    let regtest = crate::commands::node::btc_utxo_path(
        Some(wallet_path),
        bitcoin::Network::Regtest,
        &old_seed,
    );
    let paths = vtorrent_btc::repair::RepairPaths::new(mainnet.clone(), regtest.clone()).map_err(
        |error| {
            TauriError::InvalidInput(format!(
                "Cannot verify BTC state before enabling HD: {error}"
            ))
        },
    )?;
    if let Err(error) = paths.ensure_idle() {
        if vtorrent_btc::repair::is_repair_pending(&error) {
            return Err(TauriError::BtcRepairPending(
                "A BTC repair is pending; finish it before enabling HD".into(),
            ));
        }
        return Err(TauriError::InvalidInput(format!(
            "Cannot verify BTC repair state before enabling HD: {error}"
        )));
    }
    for path in [mainnet, regtest] {
        if !path.exists() {
            return Err(TauriError::InvalidInput(
                "The existing BTC wallet state is missing; resolve the BTC state before enabling HD."
                    .into(),
            ));
        }
        vtorrent_btc::utxo::UtxoSet::validate_wallet_state(&path).map_err(|error| {
            TauriError::InvalidInput(format!(
                "Cannot verify the existing BTC wallet state before enabling HD: {error}. Preserve the files and resolve the BTC state first."
            ))
        })?;
        let state = vtorrent_btc::utxo::UtxoSet::load(&path).map_err(|error| {
            TauriError::InvalidInput(format!(
                "Cannot verify the existing BTC wallet state before enabling HD: {error}. Preserve the files and resolve the BTC state first."
            ))
        })?;
        if state.has_wallet_history() {
            return Err(TauriError::InvalidInput(
                "This wallet has recorded BTC state history. Enabling HD changes the BTC seed, so create a new wallet for HD instead of changing this wallet's BTC wallet."
                    .into(),
            ));
        }
    }
    Ok(())
}

#[tauri::command]
pub fn enable_hd_wallet(state: State<'_, AppState>) -> Result<HdEnableResult> {
    let _node_guard = ensure_node_stopped_for_hd(state.inner())?;
    let _selection = state.lock_wallet_selection()?;
    state.prepared_sends.lock().unwrap().clear();
    state.prepared_pq_spends.lock().unwrap().clear();
    let wallet_path = state
        .wallet_path
        .lock()
        .map_err(|_| TauriError::WalletLocked)?
        .clone()
        .ok_or(TauriError::WalletNotInitialized)?;
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    if wallet.has_hd() {
        return Err(TauriError::InvalidInput(
            "HD wallet is already enabled".into(),
        ));
    }
    check_btc_seed_change_is_safe(wallet, &wallet_path)?;
    let mnemonic = vtorrent_wallet::hd::Mnemonic::generate().map_err(TauriError::from)?;
    let phrase = zeroize::Zeroizing::new(mnemonic.phrase().to_string());
    let seed = mnemonic.to_seed().map_err(TauriError::from)?;
    crate::commands::node::create_initial_btc_states(&wallet_path, &seed)?;
    wallet
        .restore_hd_mnemonic(&phrase)
        .map_err(TauriError::from)?;
    let address = wallet
        .hd_next_address(vtorrent_wallet::hd::HdChain::Receive)
        .map_err(TauriError::from)?;
    persist_wallet(&state, wallet)?;
    Ok(HdEnableResult {
        mnemonic: phrase.to_string(),
        address: AddressInfo {
            address,
            label: "HD Receive #0".into(),
            balance: 0,
            is_legacy_import: false,
            kind: "p2pkh".into(),
            watch_only: false,
        },
    })
}

#[tauri::command]
pub fn restore_hd_wallet(
    state: State<'_, AppState>,
    phrase: String,
) -> Result<vtorrent_wallet::hd::HdWalletStatus> {
    let phrase = zeroize::Zeroizing::new(phrase);
    let mnemonic = vtorrent_wallet::hd::Mnemonic::from_phrase(&phrase).map_err(TauriError::from)?;
    let word_count = mnemonic.phrase().split_whitespace().count();
    if word_count != 12 && word_count != 24 {
        return Err(TauriError::InvalidInput(
            "HD mnemonic must contain 12 or 24 words".into(),
        ));
    }
    let _node_guard = ensure_node_stopped_for_hd(state.inner())?;
    let _selection = state.lock_wallet_selection()?;
    state.prepared_sends.lock().unwrap().clear();
    state.prepared_pq_spends.lock().unwrap().clear();
    let wallet_path = state
        .wallet_path
        .lock()
        .map_err(|_| TauriError::WalletLocked)?
        .clone()
        .ok_or(TauriError::WalletNotInitialized)?;
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    if wallet.has_hd() {
        return Err(TauriError::InvalidInput(
            "HD wallet is already enabled".into(),
        ));
    }
    check_btc_seed_change_is_safe(wallet, &wallet_path)?;
    let seed = mnemonic.to_seed().map_err(TauriError::from)?;
    crate::commands::node::create_initial_btc_states(&wallet_path, &seed)?;
    wallet
        .restore_hd_mnemonic(&phrase)
        .map_err(TauriError::from)?;
    persist_wallet(&state, wallet)?;
    Ok(wallet.hd_status())
}

#[tauri::command]
pub fn generate_hd_address(
    state: State<'_, AppState>,
    change: Option<bool>,
) -> Result<AddressInfo> {
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    let chain = if change.unwrap_or(false) {
        vtorrent_wallet::hd::HdChain::Change
    } else {
        vtorrent_wallet::hd::HdChain::Receive
    };
    let status = wallet.hd_status();
    let index = if change.unwrap_or(false) {
        status.change_next
    } else {
        status.receive_next
    };
    let address = wallet.hd_next_address(chain).map_err(TauriError::from)?;
    persist_wallet(&state, wallet)?;
    let prefix = if change.unwrap_or(false) {
        "HD Change"
    } else {
        "HD Receive"
    };
    Ok(AddressInfo {
        address,
        label: format!("{prefix} #{index}"),
        balance: 0,
        is_legacy_import: false,
        kind: "p2pkh".into(),
        watch_only: false,
    })
}

#[tauri::command]
pub async fn scan_watch_only_xpub(
    state: State<'_, AppState>,
    xpub: String,
    gap_limit: Option<u32>,
) -> Result<vtorrent_wallet::hd::HdScanResult> {
    let chain = {
        let guard = state.node.lock().await;
        guard
            .as_ref()
            .ok_or_else(|| TauriError::NodeError("Node not running".into()))?
            .rpc_state
            .chain
            .clone()
    };
    let chain = chain.lock().await;
    let _selection = state.lock_wallet_selection()?;
    let mut wallet_guard = state.wallet.lock().unwrap();
    let wallet = wallet_guard
        .as_mut()
        .ok_or(TauriError::WalletNotInitialized)?;
    let result = wallet
        .scan_watch_only_xpub(&xpub, &chain, gap_limit)
        .map_err(TauriError::from)?;
    persist_wallet(&state, wallet)?;
    Ok(result)
}

#[tauri::command]
pub async fn scan_hd_wallet(
    state: State<'_, AppState>,
    gap_limit: Option<u32>,
) -> Result<vtorrent_wallet::hd::HdScanResult> {
    let chain = {
        let guard = state.node.lock().await;
        guard
            .as_ref()
            .ok_or_else(|| TauriError::NodeError("Node not running".into()))?
            .rpc_state
            .chain
            .clone()
    };
    let chain = chain.lock().await;
    let _selection = state.lock_wallet_selection()?;
    let mut wallet_guard = state.wallet.lock().unwrap();
    let wallet = wallet_guard
        .as_mut()
        .ok_or(TauriError::WalletNotInitialized)?;
    let result = wallet
        .scan_hd_addresses(&chain, gap_limit)
        .map_err(TauriError::from)?;
    persist_wallet(&state, wallet)?;
    Ok(result)
}

#[tauri::command]
pub async fn get_addresses(state: tauri::State<'_, AppState>) -> Result<Vec<AddressInfo>> {
    // (address, label, cached balance, legacy import, script override, kind, watch_only)
    type Entry = (String, String, u64, bool, Option<Vec<u8>>, String, bool);
    let wallet_addrs: Vec<Entry> = {
        let guard = state.wallet.lock().unwrap();
        let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
        let mut entries: Vec<Entry> = wallet
            .list_addresses()
            .into_iter()
            .map(|(address, label, balance, is_legacy_import)| {
                (
                    address,
                    label,
                    balance,
                    is_legacy_import,
                    None,
                    "p2pkh".to_string(),
                    false,
                )
            })
            .collect();
        for (address, label, balance) in wallet.list_pq_addresses() {
            let script = wallet.pq_script_pubkey_for_address(&address);
            entries.push((
                address,
                label,
                balance,
                false,
                script,
                "p2pqh".to_string(),
                false,
            ));
        }
        for entry in wallet.watch_only_entries() {
            let script =
                vtorrent_wallet::tx_builder::output_script_for_address(&entry.address).ok();
            entries.push((
                entry.address.clone(),
                entry.label.clone().unwrap_or_else(|| "Watch-only".into()),
                entry.balance,
                false,
                script,
                "watch-only".to_string(),
                true,
            ));
        }
        entries
    };

    let chain_guard = state.node.lock().await;
    let chain = chain_guard.as_ref().map(|h| h.rpc_state.chain.clone());
    drop(chain_guard);

    let balances: Vec<u64> = if let Some(chain) = chain {
        let chain = chain.lock().await;
        wallet_addrs
            .iter()
            .map(|(address, _, _, _, script, _, _)| {
                if let Some(script) = script {
                    chain
                        .get_utxos_for_script(script)
                        .iter()
                        .map(|utxo| utxo.value)
                        .sum()
                } else {
                    chain
                        .get_utxos_for_address(address)
                        .iter()
                        .map(|utxo| utxo.value)
                        .sum()
                }
            })
            .collect()
    } else {
        wallet_addrs
            .iter()
            .map(|(_, _, bal, _, _, _, _)| *bal)
            .collect()
    };

    Ok(wallet_addrs
        .into_iter()
        .zip(balances)
        .map(
            |((address, label, _, is_legacy_import, _, kind, watch_only), balance)| AddressInfo {
                address,
                label,
                balance,
                is_legacy_import,
                kind,
                watch_only,
            },
        )
        .collect())
}

// ─── 2FA commands ─────────────────────────────────────────────────────────────

#[tauri::command]
pub fn enable_2fa(state: State<AppState>, passphrase: String) -> Result<Enable2FAResult> {
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    if !wallet.verify_passphrase(&passphrase) {
        return Err(TauriError::Unauthorized(
            "Incorrect wallet passphrase".into(),
        ));
    }

    let config = wallet.enable_2fa().map_err(TauriError::from)?;

    Ok(Enable2FAResult {
        uri: config.to_uri("vTorrent-Wallet"),
        secret: config.secret_base32(),
        qr_data: config.to_uri("vTorrent-Wallet"),
    })
}

#[tauri::command]
pub fn verify_2fa(state: State<AppState>, code: String, passphrase: String) -> Result<bool> {
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    if !wallet.verify_passphrase(&passphrase) {
        return Err(TauriError::Unauthorized(
            "Incorrect wallet passphrase".into(),
        ));
    }

    if wallet.has_pending_2fa() {
        let pending = wallet.pending_2fa_config();
        let step = pending
            .as_ref()
            .ok_or(TauriError::TwoFAFailed)?
            .verify_step(&code)
            .map_err(TauriError::from)?;
        let Some(step) = step else { return Ok(false) };
        let path = state
            .wallet_path
            .lock()
            .unwrap()
            .clone()
            .ok_or(TauriError::WalletNotInitialized)?;
        let _replay_guard = pending
            .as_ref()
            .ok_or(TauriError::TwoFAFailed)?
            .consume_step(&path, step, None)
            .map_err(TauriError::from)?;
        let valid = wallet
            .confirm_pending_2fa(&code)
            .map_err(TauriError::from)?;
        if valid {
            if let Err(error) = persist_wallet(&state, wallet) {
                if let Some(pending) = pending {
                    wallet.restore_pending_2fa(pending);
                }
                return Err(error);
            }
        }
        return Ok(valid);
    }

    let path = state
        .wallet_path
        .lock()
        .unwrap()
        .clone()
        .ok_or(TauriError::WalletNotInitialized)?;
    let valid = wallet
        .verify_2fa_once(&code, &path)
        .map_err(TauriError::from)?;
    Ok(valid)
}

#[tauri::command]
pub fn disable_2fa(state: State<AppState>, code: String, passphrase: String) -> Result<()> {
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    if !wallet.verify_passphrase(&passphrase) {
        return Err(TauriError::Unauthorized(
            "Incorrect wallet passphrase".into(),
        ));
    }

    let path = state
        .wallet_path
        .lock()
        .unwrap()
        .clone()
        .ok_or(TauriError::WalletNotInitialized)?;
    if !wallet
        .verify_2fa_once(&code, &path)
        .map_err(TauriError::from)?
    {
        return Err(TauriError::TwoFAFailed);
    }

    wallet.disable_2fa().map_err(TauriError::from)?;
    persist_wallet(&state, wallet)?;
    Ok(())
}

#[tauri::command]
pub fn change_passphrase(
    state: State<AppState>,
    current_passphrase: String,
    new_passphrase: String,
    otp_code: Option<String>,
) -> Result<()> {
    let current_passphrase = zeroize::Zeroizing::new(current_passphrase);
    let new_passphrase = zeroize::Zeroizing::new(new_passphrase);
    let otp_code = otp_code.map(zeroize::Zeroizing::new);
    let _selection = state.lock_wallet_selection()?;
    let path = state
        .wallet_path
        .lock()
        .unwrap()
        .clone()
        .ok_or(TauriError::WalletNotInitialized)?;
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    wallet
        .change_passphrase(
            &path,
            current_passphrase.as_str(),
            new_passphrase.as_str(),
            otp_code.as_ref().map(|code| code.as_str()),
        )
        .map_err(|error| match error {
            vtorrent_wallet::error::WalletError::IncorrectPassphrase => {
                TauriError::Unauthorized("Incorrect wallet passphrase".into())
            }
            vtorrent_wallet::error::WalletError::WeakPassphrase
            | vtorrent_wallet::error::WalletError::EncryptionError(_) => {
                TauriError::InvalidInput(error.to_string())
            }
            vtorrent_wallet::error::WalletError::OtpRequired
            | vtorrent_wallet::error::WalletError::OtpInvalidCode
            | vtorrent_wallet::error::WalletError::OtpReplay
            | vtorrent_wallet::error::WalletError::IncorrectOtp
            | vtorrent_wallet::error::WalletError::OtpInvalid => TauriError::TwoFAFailed,
            other => TauriError::from(other),
        })
}

// ─── Send VTR ────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VtrQuote {
    pub quote_id: String,
    pub from_address: String,
    pub to_address: String,
    pub amount_satoshis: u64,
    pub fee_satoshis: u64,
    pub total_debit_satoshis: u64,
    pub change_satoshis: u64,
    pub input_count: usize,
    pub fee_rate: u64,
    pub network: String,
}

/// Build the transaction a send would broadcast and return its exact fee,
/// change, and total debit without admitting it to the mempool.
#[tauri::command]
pub async fn quote_vtr(
    state: tauri::State<'_, AppState>,
    to_address: String,
    amount_satoshis: u64,
) -> Result<VtrQuote> {
    let mut to_address = to_address;
    if to_address.trim().is_empty() {
        return Err(TauriError::InvalidInput(
            "Recipient address is required".into(),
        ));
    }
    if amount_satoshis == 0 {
        return Err(TauriError::InvalidInput("Amount must be non-zero".into()));
    }
    let (wifs, addresses, pq_scripts, pq_keys, from_address) = {
        let guard = state.wallet.lock().unwrap();
        let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
        let from = if to_address.starts_with('Q') {
            wallet
                .default_pq_address()
                .or_else(|| wallet.default_address())
        } else {
            wallet.default_address()
        }
        .ok_or(TauriError::WalletNotInitialized)?
        .to_string();
        let addresses: Vec<String> = wallet.addresses().iter().map(|a| a.to_string()).collect();
        let pq_scripts: Vec<Vec<u8>> = wallet
            .pq_addresses()
            .iter()
            .filter_map(|address| wallet.pq_script_pubkey_for_address(address))
            .collect();
        let pq_keys = wallet.pq_keypairs();
        let wifs: Vec<zeroize::Zeroizing<String>> = wallet
            .all_wifs()
            .into_iter()
            .map(|w| zeroize::Zeroizing::new(w.to_string()))
            .collect();
        (wifs, addresses, pq_scripts, pq_keys, from)
    };

    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    if to_address.trim().to_ascii_lowercase().ends_with(".vtr") {
        to_address = vtorrent_rpc::names::resolve_name(&handle.rpc_state, &to_address)
            .await
            .map_err(|error| TauriError::InvalidInput(error.to_string()))?
            .address;
    }
    // The chain does not reflect mempool spends; without this filter a second
    // send before the first confirms re-selects the same outpoint and is
    // rejected as a conflict.
    let utxos = {
        let chain = handle.rpc_state.chain.lock().await;
        let mempool = handle.rpc_state.mempool.lock().await;
        let mut utxos = Vec::new();
        for address in &addresses {
            utxos.extend(
                chain
                    .get_utxos_for_address(address)
                    .into_iter()
                    .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout)),
            );
        }
        for script in &pq_scripts {
            utxos.extend(
                chain
                    .get_utxos_for_script(script)
                    .into_iter()
                    .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout))
                    .cloned(),
            );
        }
        utxos
    };
    let fee_rate = {
        let mempool = handle.rpc_state.mempool.lock().await;
        mempool.recommended_fee_rate().max(1)
    };
    let wif_refs: Vec<&str> = wifs.iter().map(|wif| wif.as_str()).collect();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32;
    let staking_address = handle.rpc_state.staking_address.read().await.clone();
    let structural = {
        let chain = handle.rpc_state.chain.lock().await;
        vtorrent_wallet_service::structural_stakeable(&chain, staking_address.as_deref(), now)
    };
    let (tx, _used_stake) =
        vtorrent_wallet_service::build_with_reserve(&utxos, &structural, |candidates| {
            vtorrent_wallet_service::build_payment_with_keys_and_pq(
                candidates,
                &to_address,
                &from_address,
                amount_satoshis,
                fee_rate,
                &wif_refs,
                pq_keys.clone(),
            )
            .map_err(vtorrent_wallet_service::IncentivePaymentError::from)
        })
        .map_err(|e| TauriError::NodeError(format!("Transaction build failed: {}", e)))?;

    let input_total: u64 = tx
        .inputs
        .iter()
        .filter_map(|input| {
            utxos
                .iter()
                .find(|utxo| utxo.txid == input.prev_txid && utxo.vout == input.prev_vout)
                .map(|utxo| utxo.value)
        })
        .sum();
    let output_total: u64 = tx.outputs.iter().map(|output| output.value).sum();
    let fee_satoshis = input_total.saturating_sub(output_total);
    let change_script = vtorrent_wallet::tx_builder::output_script_for_address(&from_address)
        .map_err(|e| TauriError::NodeError(e.to_string()))?;
    let change_satoshis = tx
        .outputs
        .iter()
        .rev()
        .find(|output| output.script_pubkey == change_script)
        .map(|output| output.value)
        .unwrap_or(0);

    let input_count = tx.inputs.len();
    let quote_id = format!(
        "{:016x}{:016x}",
        rand::random::<u64>(),
        rand::random::<u64>()
    );
    {
        let mut prepared = state.prepared_sends.lock().unwrap();
        prepared
            .retain(|_, entry| entry.created_at.elapsed() < std::time::Duration::from_secs(300));
        prepared.insert(
            quote_id.clone(),
            crate::state::PreparedSend {
                tx,
                created_at: std::time::Instant::now(),
                from_address: from_address.clone(),
            },
        );
    }

    Ok(VtrQuote {
        quote_id,
        from_address,
        to_address,
        amount_satoshis,
        fee_satoshis,
        total_debit_satoshis: amount_satoshis.saturating_add(fee_satoshis),
        change_satoshis,
        input_count,
        fee_rate,
        network: handle.network.clone(),
    })
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PqColdStakeSpendQuote {
    pub quote_id: String,
    pub utxo_txid: String,
    pub utxo_vout: u32,
    pub available_satoshis: u64,
    pub amount_satoshis: u64,
    pub fee_satoshis: u64,
    pub change_satoshis: u64,
    pub change_address: Option<String>,
    pub lock_time: u32,
    pub network: String,
}

/// Build a P2PQCS withdrawal quote from the contract's largest unspent output.
///
/// The quote stores the exact input and terms for five minutes; the spend
/// command rechecks the outpoint before it signs. No key material is read here.
#[tauri::command]
pub async fn quote_pq_cold_stake_spend(
    state: tauri::State<'_, AppState>,
    script_pubkey: String,
    to_address: String,
    amount_satoshis: u64,
    fee_satoshis: u64,
    change_address: Option<String>,
) -> Result<PqColdStakeSpendQuote> {
    use vtorrent_wallet::tx_builder::{DUST_SATOSHIS, MIN_ABSOLUTE_FEE_SATS};

    let script = hex::decode(script_pubkey.trim())
        .map_err(|e| TauriError::InvalidInput(format!("script_pubkey is not valid hex: {e}")))?;
    let parsed = vtorrent_script::Script::from_bytes(script.clone()).map_err(|e| {
        TauriError::InvalidInput(format!("script_pubkey is not a valid script: {e}"))
    })?;
    let vtorrent_script::ScriptType::P2PQCS { locktime, .. } =
        vtorrent_script::classify_script(&parsed)
    else {
        return Err(TauriError::InvalidInput(
            "script_pubkey is not a raw P2PQCS cold-stake script".into(),
        ));
    };

    vtorrent_wallet::tx_builder::output_script_for_address(&to_address)?;
    if let Some(change) = change_address.as_deref() {
        vtorrent_wallet::tx_builder::output_script_for_address(change)?;
    }
    if amount_satoshis == 0 {
        return Err(TauriError::InvalidInput("Amount must be non-zero".into()));
    }
    if amount_satoshis < DUST_SATOSHIS {
        return Err(TauriError::InvalidInput(format!(
            "Amount {amount_satoshis} sat is below the {DUST_SATOSHIS} sat dust threshold"
        )));
    }
    if fee_satoshis < MIN_ABSOLUTE_FEE_SATS {
        return Err(TauriError::InvalidInput(format!(
            "Fee must be at least {MIN_ABSOLUTE_FEE_SATS} sat"
        )));
    }

    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let (utxo, network) = {
        let chain = handle.rpc_state.chain.lock().await;
        let mempool = handle.rpc_state.mempool.lock().await;
        let utxo = chain
            .get_utxos_for_script(&script)
            .into_iter()
            .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout))
            .max_by_key(|utxo| utxo.value)
            .cloned()
            .ok_or_else(|| {
                TauriError::InvalidInput("No unspent output for this P2PQCS contract".into())
            })?;
        (utxo, handle.network.clone())
    };

    if fee_satoshis > utxo.value / 10 {
        return Err(TauriError::InvalidInput(format!(
            "Fee {fee_satoshis} sat exceeds 10% of the {} sat funding output",
            utxo.value
        )));
    }
    let total = amount_satoshis
        .checked_add(fee_satoshis)
        .ok_or_else(|| TauriError::InvalidInput("Amount plus fee overflows".into()))?;
    if total > utxo.value {
        return Err(TauriError::InvalidInput(format!(
            "Amount plus fee {total} sat exceeds the {} sat funding output",
            utxo.value
        )));
    }
    let change = utxo.value - total;
    if change > 0 && change_address.is_none() {
        return Err(TauriError::InvalidInput(
            "A change address is required when amount plus fee does not equal the funding output"
                .into(),
        ));
    }
    if change > 0 && change < DUST_SATOSHIS {
        return Err(TauriError::InvalidInput(format!(
            "Change {change} sat is below the {DUST_SATOSHIS} sat dust threshold"
        )));
    }

    let quote_id = format!(
        "{:016x}{:016x}",
        rand::random::<u64>(),
        rand::random::<u64>()
    );
    {
        let mut prepared = state.prepared_pq_spends.lock().unwrap();
        prepared
            .retain(|_, entry| entry.created_at.elapsed() < std::time::Duration::from_secs(300));
        prepared.insert(
            quote_id.clone(),
            crate::state::PreparedPqSpend {
                input: vtorrent_wallet::tx_builder::P2pqcsSpendInput {
                    txid: utxo.txid,
                    vout: utxo.vout,
                    value_satoshis: utxo.value,
                    script_pubkey: utxo.script_pubkey.clone(),
                    redeem_script: None,
                },
                to_address,
                amount_satoshis,
                fee_satoshis,
                change_address: change_address.clone(),
                lock_time: locktime,
                created_at: std::time::Instant::now(),
            },
        );
    }

    Ok(PqColdStakeSpendQuote {
        quote_id,
        utxo_txid: hex::encode(utxo.txid),
        utxo_vout: utxo.vout,
        available_satoshis: utxo.value,
        amount_satoshis,
        fee_satoshis,
        change_satoshis: change,
        change_address,
        lock_time: locktime,
        network,
    })
}

/// Sign a reviewed P2PQCS withdrawal with the cold spending key and broadcast it.
///
/// The quote is single-use and expires after five minutes. The selected
/// outpoint is rechecked against the chain and mempool before signing, so a
/// quote cannot be replayed after the output is spent.
#[tauri::command]
pub async fn spend_pq_cold_stake(
    state: tauri::State<'_, AppState>,
    quote_id: String,
    spending_key_path: String,
    spending_key_passphrase: String,
) -> Result<String> {
    let prepared = {
        let mut prepared = state.prepared_pq_spends.lock().unwrap();
        match prepared.remove(&quote_id) {
            Some(entry) if entry.created_at.elapsed() < std::time::Duration::from_secs(300) => {
                entry
            }
            Some(_) => {
                return Err(TauriError::InvalidInput(
                    "PQ withdrawal quote expired; review it again".into(),
                ))
            }
            None => {
                return Err(TauriError::InvalidInput(
                    "PQ withdrawal quote not found; review it again".into(),
                ))
            }
        }
    };

    let passphrase = zeroize::Zeroizing::new(spending_key_passphrase);
    let export = vtorrent_wallet::pq_cold_stake_export::load_pq_spending_key(
        std::path::Path::new(&spending_key_path),
        &passphrase,
    )?;
    drop(passphrase);
    let seed_bytes = hex::decode(export.seed.as_str())
        .map_err(|_| TauriError::InvalidInput("PQ spending seed is not hexadecimal".into()))?;
    let seed: [u8; vtorrent_pq::SEED_LEN] = seed_bytes
        .try_into()
        .map_err(|_| TauriError::InvalidInput("PQ spending seed must be 32 bytes".into()))?;
    let spending_key = vtorrent_pq::PqKeypair::from_seed(seed);
    if spending_key.address().encode() != export.spending_address {
        return Err(TauriError::InvalidInput(
            "PQ spending key does not match the exported spending address".into(),
        ));
    }

    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let txid = {
        let chain = handle.rpc_state.chain.lock().await;
        let mut mempool = handle.rpc_state.mempool.lock().await;
        if chain
            .get_utxo(&prepared.input.txid, prepared.input.vout)
            .is_none()
            || mempool.is_outpoint_spent(&prepared.input.txid, prepared.input.vout)
        {
            return Err(TauriError::InvalidInput(
                "The contract output is no longer unspent; review the withdrawal again".into(),
            ));
        }
        let tx = vtorrent_wallet::tx_builder::build_p2pqcs_spend(
            &prepared.input,
            &spending_key,
            &prepared.to_address,
            prepared.amount_satoshis,
            prepared.fee_satoshis,
            prepared.change_address.as_deref(),
            prepared.lock_time,
        )?;
        mempool
            .admit_with_chain_fee(&chain, tx.clone())
            .map_err(|e| TauriError::NodeError(format!("Mempool rejected PQ withdrawal: {e}")))?;
        let txid = hex::encode(tx.txid());
        if let Some(sender) = &handle.rpc_state.tx_submit {
            if sender.try_send(tx).is_err() {
                tracing::warn!(
                    "tx_submit channel full; PQ withdrawal {txid} remains in the local mempool"
                );
            }
        }
        txid
    };
    Ok(txid)
}

#[tauri::command]
pub async fn send_vtr(
    state: tauri::State<'_, AppState>,
    to_address: String,
    amount_satoshis: u64,
    quote_id: Option<String>,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<String> {
    let mut to_address = to_address;
    if to_address.trim().is_empty() {
        return Err(TauriError::InvalidInput(
            "Recipient address is required".into(),
        ));
    }
    if amount_satoshis == 0 {
        return Err(TauriError::InvalidInput("Amount must be non-zero".into()));
    }
    // A direct send bypasses the reviewed-quote transaction, so any quote
    // prepared earlier must not remain broadcastable after it succeeds.
    let direct_send = quote_id.is_none();
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let wallet_path = state.wallet_path.lock().unwrap().clone();
    let (wifs, addresses, pq_scripts, pq_keys, from_address) = {
        let mut guard = state.wallet.lock().unwrap();
        let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
        if !wallet.verify_passphrase(&passphrase) {
            return Err(TauriError::Unauthorized(
                "Incorrect wallet passphrase".into(),
            ));
        }
        if wallet.has_2fa() {
            let code = otp_code.as_deref().ok_or(TauriError::TwoFAFailed)?;
            let path = wallet_path.as_ref().ok_or(TauriError::WalletLocked)?;
            let valid = wallet
                .verify_2fa_once(code, path)
                .map_err(|error| TauriError::Unauthorized(error.to_string()))?;
            if !valid {
                return Err(TauriError::TwoFAFailed);
            }
        }
        let from = if to_address.starts_with('Q') {
            wallet
                .default_pq_address()
                .or_else(|| wallet.default_address())
        } else {
            wallet.default_address()
        }
        .ok_or(TauriError::WalletNotInitialized)?
        .to_string();
        let addresses: Vec<String> = wallet.addresses().iter().map(|a| a.to_string()).collect();
        let pq_scripts: Vec<Vec<u8>> = wallet
            .pq_addresses()
            .iter()
            .filter_map(|address| wallet.pq_script_pubkey_for_address(address))
            .collect();
        let pq_keys = wallet.pq_keypairs();
        let wifs: Vec<zeroize::Zeroizing<String>> = wallet
            .all_wifs()
            .into_iter()
            .map(|w| zeroize::Zeroizing::new(w.to_string()))
            .collect();
        (wifs, addresses, pq_scripts, pq_keys, from)
    };

    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    if to_address.trim().to_ascii_lowercase().ends_with(".vtr") {
        to_address = vtorrent_rpc::names::resolve_name(&handle.rpc_state, &to_address)
            .await
            .map_err(|error| TauriError::InvalidInput(error.to_string()))?
            .address;
    }

    // The chain does not reflect mempool spends; without this filter a second
    // send before the first confirms re-selects the same outpoint and is
    // rejected as a conflict.
    let utxos = {
        let chain = handle.rpc_state.chain.lock().await;
        let mempool = handle.rpc_state.mempool.lock().await;
        let mut utxos = Vec::new();
        for address in &addresses {
            utxos.extend(
                chain
                    .get_utxos_for_address(address)
                    .into_iter()
                    .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout)),
            );
        }
        for script in &pq_scripts {
            utxos.extend(
                chain
                    .get_utxos_for_script(script)
                    .into_iter()
                    .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout))
                    .cloned(),
            );
        }
        utxos
    };

    let fee_rate = {
        let mempool = handle.rpc_state.mempool.lock().await;
        mempool.recommended_fee_rate().max(1)
    };
    let tx = if let Some(quote_id) = quote_id {
        let mut prepared = state.prepared_sends.lock().unwrap();
        prepared
            .retain(|_, entry| entry.created_at.elapsed() < std::time::Duration::from_secs(300));
        let authorized = prepared
            .get(&quote_id)
            .map(|entry| entry.from_address == from_address)
            .ok_or_else(|| {
                TauriError::InvalidInput(
                    "Send quote expired or not found; review the transaction again".into(),
                )
            })?;
        if !authorized {
            return Err(TauriError::Unauthorized(
                "Send quote was prepared by a different wallet".into(),
            ));
        }
        prepared
            .remove(&quote_id)
            .ok_or_else(|| {
                TauriError::InvalidInput(
                    "Send quote expired or not found; review the transaction again".into(),
                )
            })?
            .tx
    } else {
        let wif_refs: Vec<&str> = wifs.iter().map(|wif| wif.as_str()).collect();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as u32;
        let staking_address = handle.rpc_state.staking_address.read().await.clone();
        let structural = {
            let chain = handle.rpc_state.chain.lock().await;
            vtorrent_wallet_service::structural_stakeable(&chain, staking_address.as_deref(), now)
        };
        vtorrent_wallet_service::build_with_reserve(&utxos, &structural, |candidates| {
            vtorrent_wallet_service::build_payment_with_keys_and_pq(
                candidates,
                &to_address,
                &from_address,
                amount_satoshis,
                fee_rate,
                &wif_refs,
                pq_keys.clone(),
            )
            .map_err(vtorrent_wallet_service::IncentivePaymentError::from)
        })
        .map_err(|e| {
            let message = format!("Transaction build failed: {}", e);
            crate::activity_journal::record_failed(state.inner(), &message);
            TauriError::NodeError(message)
        })?
        .0
    };

    let recipient_script = vtorrent_wallet::tx_builder::output_script_for_address(&to_address)
        .map_err(|e| TauriError::NodeError(e.to_string()))?;
    if !tx
        .outputs
        .iter()
        .any(|output| output.script_pubkey == recipient_script && output.value == amount_satoshis)
    {
        return Err(TauriError::InvalidInput(
            "Send quote does not match the requested recipient or amount".into(),
        ));
    }

    // A quote is signed when it is prepared; staking may start or the staking
    // address may change before the send. Re-check the current reserve against
    // the quote's fixed inputs instead of trusting the state at quote time.
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as u32;
        let staking_address = handle.rpc_state.staking_address.read().await.clone();
        let structural = {
            let chain = handle.rpc_state.chain.lock().await;
            vtorrent_wallet_service::structural_stakeable(&chain, staking_address.as_deref(), now)
        };
        let available: std::collections::HashSet<([u8; 32], u32)> = structural
            .iter()
            .filter(|outpoint| {
                utxos
                    .iter()
                    .any(|utxo| (utxo.txid, utxo.vout) == **outpoint)
            })
            .copied()
            .collect();
        if vtorrent_wallet_service::spends_entire_reserve(&tx, &available) {
            return Err(TauriError::InvalidInput(
                "The stake reserve changed since this quote was prepared; review a new quote"
                    .into(),
            ));
        }
    }

    let txid = hex::encode(tx.txid());

    {
        let chain = handle.rpc_state.chain.lock().await;
        let mut mempool = handle.rpc_state.mempool.lock().await;
        mempool
            .admit_with_chain_fee(&chain, tx.clone())
            .map_err(|e| {
                let message = format!("Mempool rejected tx: {}", e);
                crate::activity_journal::record_failed(state.inner(), &message);
                TauriError::NodeError(message)
            })?;
    }

    if direct_send {
        state.prepared_sends.lock().unwrap().clear();
    }

    // Relay the transaction to peers. The RPC path uses the same channel; the
    // desktop path previously stopped at the local mempool.
    if let Some(sender) = &handle.rpc_state.tx_submit {
        if sender.try_send(tx).is_err() {
            tracing::warn!(
                "tx_submit channel full; transaction {} remains in the local mempool",
                txid
            );
        }
    }

    crate::activity_journal::record_broadcast(state.inner(), &txid, "send", amount_satoshis);
    tracing::info!(
        "Sent {} satoshis to {} (txid: {})",
        amount_satoshis,
        to_address,
        txid
    );
    Ok(txid)
}

// ─── Dust consolidation ──────────────────────────────────────────────────────

#[tauri::command]
pub async fn quote_consolidation(
    state: State<'_, AppState>,
    fresh_address: Option<bool>,
) -> Result<vtorrent_rpc::consolidation::ConsolidationQuote> {
    let fresh_requested = fresh_address.unwrap_or(false);
    let (addresses, pq_scripts, default_destination) = {
        let guard = state.wallet.lock().unwrap();
        let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
        let addresses: Vec<String> = wallet.addresses().iter().map(|a| a.to_string()).collect();
        let pq_scripts: Vec<Vec<u8>> = wallet
            .pq_addresses()
            .iter()
            .filter_map(|address| wallet.pq_script_pubkey_for_address(address))
            .collect();
        let default_destination = wallet.default_address().map(|a| a.to_string());
        (addresses, pq_scripts, default_destination)
    };
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let (utxos, fee_rate, min_stake_amount) = {
        let chain = handle.rpc_state.chain.lock().await;
        let mempool = handle.rpc_state.mempool.lock().await;
        let utxos = vtorrent_rpc::consolidation::collect_consolidatable_utxos(
            &chain,
            &mempool,
            &addresses,
            &pq_scripts,
        );
        (
            utxos,
            mempool.recommended_fee_rate().max(1),
            chain.params().min_stake_amount,
        )
    };
    let quote = if fresh_requested {
        let precheck_destination = default_destination
            .or_else(|| addresses.first().cloned())
            .ok_or(TauriError::WalletNotInitialized)?;
        vtorrent_rpc::consolidation::quote_dust_consolidation(
            &utxos,
            &precheck_destination,
            fee_rate,
            min_stake_amount,
        )?;
        let mut guard = state.wallet.lock().unwrap();
        let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
        let destination = wallet
            .fresh_receive_address("Consolidation")
            .map_err(TauriError::from)?;
        let quote = vtorrent_rpc::consolidation::quote_dust_consolidation(
            &utxos,
            &destination,
            fee_rate,
            min_stake_amount,
        )?;
        persist_wallet(&state, wallet)?;
        quote
    } else {
        let destination = default_destination.ok_or(TauriError::WalletNotInitialized)?;
        vtorrent_rpc::consolidation::quote_dust_consolidation(
            &utxos,
            &destination,
            fee_rate,
            min_stake_amount,
        )?
    };
    Ok(vtorrent_rpc::consolidation::record_consolidation_quote(
        &handle.rpc_state.consolidation_quotes,
        quote,
        vtorrent_core::time::now_secs(),
    )?)
}

#[tauri::command]
pub async fn consolidate_dust(
    state: State<'_, AppState>,
    quote_id: String,
    passphrase: String,
    otp_code: Option<String>,
    confirm: bool,
) -> Result<vtorrent_rpc::consolidation::ConsolidationResult> {
    if !confirm {
        return Err(TauriError::InvalidInput(
            "confirm must be true to consolidate dust UTXOs".into(),
        ));
    }
    if quote_id.trim().is_empty() {
        return Err(TauriError::InvalidInput(
            "quote_id is required; preview consolidation first".into(),
        ));
    }
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let wallet_path = state.wallet_path.lock().unwrap().clone();
    let (wifs, addresses, pq_scripts, pq_keys) = {
        let mut guard = state.wallet.lock().unwrap();
        let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
        if !wallet.verify_passphrase(&passphrase) {
            return Err(TauriError::Unauthorized(
                "Incorrect wallet passphrase".into(),
            ));
        }
        if wallet.has_2fa() {
            let code = otp_code.as_deref().ok_or(TauriError::TwoFAFailed)?;
            let path = wallet_path.as_ref().ok_or(TauriError::WalletLocked)?;
            let valid = wallet
                .verify_2fa_once(code, path)
                .map_err(|error| TauriError::Unauthorized(error.to_string()))?;
            if !valid {
                return Err(TauriError::TwoFAFailed);
            }
        }
        let addresses: Vec<String> = wallet.addresses().iter().map(|a| a.to_string()).collect();
        let pq_scripts: Vec<Vec<u8>> = wallet
            .pq_addresses()
            .iter()
            .filter_map(|address| wallet.pq_script_pubkey_for_address(address))
            .collect();
        let pq_keys = wallet.pq_keypairs();
        let wifs: Vec<zeroize::Zeroizing<String>> = wallet
            .all_wifs()
            .into_iter()
            .map(|w| zeroize::Zeroizing::new(w.to_string()))
            .collect();
        (wifs, addresses, pq_scripts, pq_keys)
    };
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let now = vtorrent_core::time::now_secs();
    let pending = vtorrent_rpc::consolidation::pending_consolidation_quote(
        &handle.rpc_state.consolidation_quotes,
        quote_id.trim(),
        now,
    )?;
    let destination = pending.destination;
    let (utxos, fee_rate, min_stake_amount) = {
        let chain = handle.rpc_state.chain.lock().await;
        let mempool = handle.rpc_state.mempool.lock().await;
        let utxos = vtorrent_rpc::consolidation::collect_consolidatable_utxos(
            &chain,
            &mempool,
            &addresses,
            &pq_scripts,
        );
        (
            utxos,
            mempool.recommended_fee_rate().max(1),
            chain.params().min_stake_amount,
        )
    };
    let fresh_quote = vtorrent_rpc::consolidation::quote_dust_consolidation(
        &utxos,
        &destination,
        fee_rate,
        min_stake_amount,
    )?;
    vtorrent_rpc::consolidation::validate_consolidation_quote(
        &handle.rpc_state.consolidation_quotes,
        quote_id.trim(),
        &fresh_quote,
        now,
    )?;
    let wif_refs: Vec<&str> = wifs.iter().map(|wif| wif.as_str()).collect();
    let (tx, quote) = vtorrent_rpc::consolidation::build_dust_consolidation(
        &utxos,
        &destination,
        fee_rate,
        min_stake_amount,
        &wif_refs,
        pq_keys,
    )?;
    let txid = hex::encode(tx.txid());
    {
        let chain = handle.rpc_state.chain.lock().await;
        let mut mempool = handle.rpc_state.mempool.lock().await;
        mempool
            .admit_with_chain_fee(&chain, tx.clone())
            .map_err(|error| {
                TauriError::NodeError(format!("Mempool rejected consolidation {txid}: {error}"))
            })?;
    }
    if let Some(sender) = &handle.rpc_state.tx_submit {
        let _ = sender.try_send(tx);
    }
    crate::activity_journal::record_broadcast(
        state.inner(),
        &txid,
        "consolidation",
        quote.input_sats,
    );
    tracing::info!(
        txid = %txid,
        inputs = quote.input_count,
        output_sats = quote.output_sats,
        "Consolidated dust UTXOs"
    );
    Ok(vtorrent_rpc::consolidation::ConsolidationResult {
        txid,
        destination: quote.destination,
        input_count: quote.input_count,
        input_sats: quote.input_sats,
        fee_sats: quote.fee_sats,
        output_sats: quote.output_sats,
    })
}

#[tauri::command]
pub fn get_consolidation_policy(
    state: State<'_, AppState>,
) -> Result<vtorrent_rpc::consolidation::ConsolidationPolicy> {
    let wallet_path = state.wallet_path.lock().unwrap().clone();
    Ok(vtorrent_rpc::consolidation::load_consolidation_policy(
        wallet_path.as_deref(),
    ))
}

#[tauri::command]
pub fn set_consolidation_policy(
    state: State<'_, AppState>,
    policy: vtorrent_rpc::consolidation::ConsolidationPolicy,
) -> Result<vtorrent_rpc::consolidation::ConsolidationPolicy> {
    let wallet_path = state
        .wallet_path
        .lock()
        .unwrap()
        .clone()
        .ok_or(TauriError::WalletNotInitialized)?;
    vtorrent_rpc::consolidation::save_consolidation_policy(&wallet_path, &policy)?;
    Ok(policy)
}

// ─── Cold staking (P2CS) ──────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct ColdStakeKeys {
    pub script_pubkey: String,
    pub script_hash: String,
    pub staking_wif: zeroize::Zeroizing<String>,
    pub spending_key_file: String,
    pub staking_address: String,
    pub spending_address: String,
    pub locktime: u32,
}

#[derive(Serialize)]
pub struct PqColdStakeKeys {
    pub script_pubkey: String,
    pub script_hash: String,
    pub has_staking_key: bool,
    pub staking_seed: Option<zeroize::Zeroizing<String>>,
    pub spending_key_file: Option<String>,
    pub staking_address: String,
    pub spending_address: String,
    pub locktime: u32,
    pub label: Option<String>,
    pub created_at: u64,
}

impl std::fmt::Debug for PqColdStakeKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PqColdStakeKeys")
            .field("script_pubkey", &self.script_pubkey)
            .field("script_hash", &self.script_hash)
            .field("has_staking_key", &self.has_staking_key)
            .field(
                "staking_seed",
                &self.staking_seed.as_ref().map(|_| "[REDACTED]"),
            )
            .field("spending_key_file", &self.spending_key_file)
            .field("staking_address", &self.staking_address)
            .field("spending_address", &self.spending_address)
            .field("locktime", &self.locktime)
            .field("label", &self.label)
            .field("created_at", &self.created_at)
            .finish()
    }
}

fn pq_cold_stake_dto(
    keys: &vtorrent_wallet::wallet::PqColdStakeKeys,
    spending_key_file: Option<String>,
    include_seed: bool,
) -> PqColdStakeKeys {
    PqColdStakeKeys {
        script_pubkey: hex::encode(&keys.script_pubkey),
        script_hash: hex::encode(vtorrent_core::crypto::hash160(&keys.script_pubkey)),
        has_staking_key: !keys.staking_seed.is_empty(),
        staking_seed: (include_seed && !keys.staking_seed.is_empty())
            .then(|| keys.staking_seed.clone()),
        spending_key_file,
        staking_address: keys.staking_address.clone(),
        spending_address: keys.spending_address.clone(),
        locktime: keys.locktime,
        label: keys.label.clone(),
        created_at: keys.created_at,
    }
}

/// Generate a P2CS key pair and export the spending key to an encrypted file.
#[tauri::command]
pub async fn create_cold_stake(
    state: State<'_, AppState>,
    locktime: u32,
    label: Option<String>,
    spending_key_passphrase: String,
    export_path: Option<String>,
) -> Result<ColdStakeKeys> {
    const MAX_LOCKTIME: u32 = 2_100_000_000;
    if locktime != 0 && locktime > MAX_LOCKTIME {
        return Err(TauriError::InvalidInput(format!(
            "locktime {locktime} exceeds maximum {MAX_LOCKTIME}"
        )));
    }
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    let keys = wallet
        .generate_cold_stake_keys(locktime, label.as_deref())
        .map_err(TauriError::from)?;
    let wallet_path = state.wallet_path.lock().unwrap().clone();
    let export_path = export_path
        .map(std::path::PathBuf::from)
        .or_else(|| {
            wallet_path
                .as_ref()
                .map(|path| path.with_extension(format!("{}.spending-key", keys.spending_address)))
        })
        .ok_or_else(|| {
            TauriError::InvalidInput(
                "An export path is required when no wallet file path is set".into(),
            )
        })?;
    vtorrent_wallet::cold_stake_export::export_spending_key(
        &export_path,
        keys.spending_wif.as_str(),
        &keys.spending_address,
        &keys.staking_address,
        keys.locktime,
        &spending_key_passphrase,
    )?;
    // The export is the only copy of the spending key. Verify it decrypts
    // before the wallet and registry advertise the script as fundable.
    let loaded = vtorrent_wallet::cold_stake_export::load_spending_key(
        &export_path,
        &spending_key_passphrase,
    )
    .map_err(|error| {
        let _ = std::fs::remove_file(&export_path);
        TauriError::from(error)
    })?;
    if loaded.wif.as_str() != keys.spending_wif.as_str()
        || loaded.spending_address != keys.spending_address
        || loaded.staking_address.as_deref() != Some(keys.staking_address.as_str())
        || loaded.locktime != Some(keys.locktime)
    {
        let _ = std::fs::remove_file(&export_path);
        return Err(TauriError::InvalidInput(
            "Spending-key export did not round-trip; no keys were recorded".into(),
        ));
    }
    let script_hash = hex::encode(vtorrent_core::crypto::hash160(&keys.script_pubkey));
    if let Some(wallet_path) = wallet_path {
        vtorrent_wallet::cold_stake_registry::add_script(&wallet_path, &keys.script_pubkey)
            .map_err(|e| TauriError::Io(format!("Could not persist cold-stake script: {e}")))?;
    }
    wallet.record_cold_stake(&keys);
    persist_wallet(&state, wallet)?;
    state
        .cold_stake_scripts
        .lock()
        .unwrap()
        .insert(keys.script_pubkey.clone());
    Ok(ColdStakeKeys {
        script_pubkey: hex::encode(&keys.script_pubkey),
        script_hash,
        staking_wif: keys.staking_wif,
        spending_key_file: export_path.display().to_string(),
        staking_address: keys.staking_address,
        spending_address: keys.spending_address,
        locktime: keys.locktime,
    })
}

/// Generate a P2PQCS key pair and export the spending seed to an encrypted file.
#[tauri::command]
pub async fn create_pq_cold_stake(
    state: State<'_, AppState>,
    locktime: u32,
    label: Option<String>,
    spending_key_passphrase: String,
    export_path: Option<String>,
) -> Result<PqColdStakeKeys> {
    const MAX_LOCKTIME: u32 = 2_100_000_000;
    if locktime != 0 && locktime > MAX_LOCKTIME {
        return Err(TauriError::InvalidInput(format!(
            "locktime {locktime} exceeds maximum {MAX_LOCKTIME}"
        )));
    }
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    let keys = wallet
        .generate_pq_cold_stake_keys(locktime, label.as_deref())
        .map_err(TauriError::from)?;
    let wallet_path = state.wallet_path.lock().unwrap().clone();
    let export_path = export_path
        .map(std::path::PathBuf::from)
        .or_else(|| {
            wallet_path.as_ref().map(|path| {
                path.with_extension(format!("{}.pq-spending-key", keys.spending_address))
            })
        })
        .ok_or_else(|| {
            TauriError::InvalidInput(
                "An export path is required when no wallet file path is set".into(),
            )
        })?;
    vtorrent_wallet::pq_cold_stake_export::export_pq_spending_key(
        &export_path,
        keys.spending_seed.as_str(),
        &keys.spending_address,
        &keys.staking_address,
        keys.locktime,
        &spending_key_passphrase,
    )?;
    let loaded = vtorrent_wallet::pq_cold_stake_export::load_pq_spending_key(
        &export_path,
        &spending_key_passphrase,
    )
    .map_err(|error| {
        let _ = std::fs::remove_file(&export_path);
        TauriError::from(error)
    })?;
    if loaded.seed.as_str() != keys.spending_seed.as_str()
        || loaded.spending_address != keys.spending_address
        || loaded.staking_address != keys.staking_address
        || loaded.locktime != keys.locktime
    {
        let _ = std::fs::remove_file(&export_path);
        return Err(TauriError::InvalidInput(
            "Spending-seed export did not round-trip; no keys were recorded".into(),
        ));
    }
    if let Some(wallet_path) = wallet_path {
        vtorrent_wallet::cold_stake_registry::add_script(&wallet_path, &keys.script_pubkey)
            .map_err(|error| {
                TauriError::Io(format!("Could not persist cold-stake script: {error}"))
            })?;
    }
    wallet.record_pq_cold_stake(&keys);
    persist_wallet(&state, wallet)?;
    state
        .cold_stake_scripts
        .lock()
        .unwrap()
        .insert(keys.script_pubkey.clone());
    Ok(pq_cold_stake_dto(
        &keys,
        Some(export_path.display().to_string()),
        true,
    ))
}

/// Restore a PQ cold-stake record from an exported spending-seed file.
#[tauri::command]
pub async fn import_pq_cold_stake(
    state: State<'_, AppState>,
    spending_key_path: String,
    spending_key_passphrase: String,
    label: Option<String>,
) -> Result<PqColdStakeKeys> {
    let passphrase = zeroize::Zeroizing::new(spending_key_passphrase);
    let path = std::path::PathBuf::from(spending_key_path);
    let export = vtorrent_wallet::pq_cold_stake_export::load_pq_spending_key(&path, &passphrase)
        .map_err(|error| TauriError::Wallet(error.to_string()))?;
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    wallet
        .restore_pq_cold_stake_from_export(&export, label.as_deref())
        .map_err(TauriError::from)?;
    let keys = wallet
        .pq_cold_stake_keys()
        .iter()
        .find(|keys| keys.spending_address == export.spending_address)
        .cloned()
        .ok_or_else(|| TauriError::Wallet("Restored PQ cold-stake record was not stored".into()))?;
    let wallet_path = state.wallet_path.lock().unwrap().clone();
    if let Some(wallet_path) = wallet_path {
        vtorrent_wallet::cold_stake_registry::add_script(&wallet_path, &keys.script_pubkey)
            .map_err(|error| {
                TauriError::Io(format!("Could not persist cold-stake script: {error}"))
            })?;
    }
    persist_wallet(&state, wallet)?;
    state
        .cold_stake_scripts
        .lock()
        .unwrap()
        .insert(keys.script_pubkey.clone());
    Ok(pq_cold_stake_dto(
        &keys,
        Some(path.display().to_string()),
        true,
    ))
}

/// List the wallet's PQ cold-stake records. The hot seed is omitted; use
/// `reveal_pq_cold_stake_package` for an explicit package reveal.
#[tauri::command]
pub async fn get_pq_cold_stake_contracts(
    state: State<'_, AppState>,
) -> Result<Vec<PqColdStakeKeys>> {
    let guard = state.wallet.lock().unwrap();
    let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
    Ok(wallet
        .pq_cold_stake_keys()
        .iter()
        .map(|keys| pq_cold_stake_dto(keys, None, false))
        .collect())
}

/// Reveal the hot staking package for one stored PQ cold-stake contract.
#[tauri::command]
pub async fn reveal_pq_cold_stake_package(
    state: State<'_, AppState>,
    script_pubkey: String,
) -> Result<PqColdStakeKeys> {
    let script = hex::decode(script_pubkey.trim())
        .map_err(|e| TauriError::InvalidInput(format!("script_pubkey is not valid hex: {e}")))?;
    let guard = state.wallet.lock().unwrap();
    let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
    let keys = wallet
        .pq_cold_stake_keys()
        .iter()
        .find(|keys| keys.script_pubkey == script)
        .ok_or_else(|| {
            TauriError::InvalidInput("PQ cold-stake script was not generated by this wallet".into())
        })?;
    if keys.staking_seed.is_empty() {
        return Err(TauriError::InvalidInput(
            "This PQ cold-stake record is spend-only; the hot seed is not in this wallet".into(),
        ));
    }
    Ok(pq_cold_stake_dto(keys, None, true))
}

/// Restore a cold-stake record from an exported spending-key file.
///
/// The file is decrypted with its own passphrase and the key must match the
/// record's spending address and P2CS script before anything is stored.
#[tauri::command]
pub fn import_cold_stake(
    state: State<'_, AppState>,
    spending_key_path: String,
    spending_key_passphrase: String,
    locktime: u32,
    label: Option<String>,
) -> Result<ColdStakeKeys> {
    let passphrase = zeroize::Zeroizing::new(spending_key_passphrase);
    let path = std::path::PathBuf::from(spending_key_path);
    let export = vtorrent_wallet::cold_stake_export::load_spending_key(&path, &passphrase)
        .map_err(|error| TauriError::Wallet(error.to_string()))?;
    let staking_address = export.staking_address.clone().ok_or_else(|| {
        TauriError::InvalidInput(
            "This spending-key file predates format 2 and does not record the staking address; regenerate it from the original wallet".into(),
        )
    })?;
    let recorded_locktime = export.locktime.ok_or_else(|| {
        TauriError::InvalidInput(
            "This spending-key file predates format 2 and does not record the locktime; regenerate it from the original wallet".into(),
        )
    })?;
    if recorded_locktime != locktime {
        return Err(TauriError::InvalidInput(format!(
            "Locktime mismatch: file records {recorded_locktime}, request has {locktime}"
        )));
    }
    // Rebuild the P2CS script from the recorded addresses; no synthetic
    // staking key is derived, so the imported record matches the original.
    let keys = vtorrent_wallet::wallet::ColdStakeKeys {
        staking_wif: zeroize::Zeroizing::new(String::new()),
        spending_wif: export.wif.clone(),
        staking_address,
        spending_address: export.spending_address.clone(),
        script_pubkey: Vec::new(),
        locktime,
        label,
        created_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0),
    };
    let mut keys = keys;
    keys.script_pubkey = vtorrent_script::standard::build_p2cs(
        &vtorrent_core::address::Address::parse(&keys.staking_address)
            .map_err(|error| TauriError::InvalidInput(error.to_string()))?
            .hash,
        &vtorrent_core::address::Address::parse(&keys.spending_address)
            .map_err(|error| TauriError::InvalidInput(error.to_string()))?
            .hash,
        keys.locktime,
    )
    .map_err(|error| TauriError::InvalidInput(format!("P2CS build failed: {error}")))?
    .as_bytes()
    .to_vec();
    let mut guard = state.wallet.lock().unwrap();
    let wallet = guard.as_mut().ok_or(TauriError::WalletNotInitialized)?;
    wallet
        .restore_cold_stake(keys.clone(), export.wif.as_str())
        .map_err(TauriError::from)?;
    let wallet_path = state.wallet_path.lock().unwrap().clone();
    if let Some(wallet_path) = wallet_path {
        vtorrent_wallet::cold_stake_registry::add_script(&wallet_path, &keys.script_pubkey)
            .map_err(|error| {
                TauriError::Io(format!("Could not persist cold-stake script: {error}"))
            })?;
    }
    persist_wallet(&state, wallet)?;
    state
        .cold_stake_scripts
        .lock()
        .unwrap()
        .insert(keys.script_pubkey.clone());
    Ok(ColdStakeKeys {
        script_pubkey: hex::encode(&keys.script_pubkey),
        script_hash: hex::encode(vtorrent_core::crypto::hash160(&keys.script_pubkey)),
        staking_wif: keys.staking_wif,
        spending_key_file: path.display().to_string(),
        staking_address: keys.staking_address,
        spending_address: keys.spending_address,
        locktime: keys.locktime,
    })
}

/// Fund a P2CS script generated by this session. The script is paid directly;
/// the P2SH label is not used.
#[tauri::command]
pub async fn fund_cold_stake(
    state: State<'_, AppState>,
    script_pubkey: String,
    amount_satoshis: u64,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<String> {
    if amount_satoshis == 0 {
        return Err(TauriError::InvalidInput("Amount must be non-zero".into()));
    }
    let script = hex::decode(script_pubkey.trim())
        .map_err(|e| TauriError::InvalidInput(format!("script_pubkey is not valid hex: {e}")))?;
    let parsed = vtorrent_script::Script::from_bytes(script.clone()).map_err(|e| {
        TauriError::InvalidInput(format!("script_pubkey is not a valid script: {e}"))
    })?;
    let vtorrent_script::ScriptType::P2CS { locktime, .. } =
        vtorrent_script::classify_script(&parsed)
    else {
        return Err(TauriError::InvalidInput(
            "script_pubkey is not a P2CS cold-stake script".into(),
        ));
    };
    if locktime > 2_100_000_000 {
        return Err(TauriError::InvalidInput(format!(
            "P2CS locktime {locktime} exceeds the maximum 2100000000"
        )));
    }
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let otp_code = otp_code.map(zeroize::Zeroizing::new);
    let wallet_path = state.wallet_path.lock().unwrap().clone();
    {
        let mut wallet_guard = state.wallet.lock().unwrap();
        let wallet = wallet_guard
            .as_mut()
            .ok_or(TauriError::WalletNotInitialized)?;
        if !wallet.verify_passphrase(&passphrase) {
            return Err(TauriError::Unauthorized(
                "Incorrect wallet passphrase".into(),
            ));
        }
        if wallet.has_2fa() {
            let code = otp_code.as_deref().ok_or(TauriError::TwoFAFailed)?;
            let path = wallet_path.as_ref().ok_or(TauriError::WalletLocked)?;
            if !wallet
                .verify_2fa_once(code, path)
                .map_err(|error| TauriError::Unauthorized(error.to_string()))?
            {
                return Err(TauriError::TwoFAFailed);
            }
        }
    }
    let script_hash = hex::encode(vtorrent_core::crypto::hash160(&script));
    let durable = state
        .wallet_path
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|wallet_path| {
            vtorrent_wallet::cold_stake_registry::contains(wallet_path, &script_hash)
        });
    let in_memory = state.cold_stake_scripts.lock().unwrap().contains(&script);
    let in_wallet = state
        .wallet
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|wallet| wallet.has_cold_stake_script(&script));
    if !durable && !in_memory && !in_wallet {
        return Err(TauriError::InvalidInput(
            "Cold-stake script was not generated by this wallet".into(),
        ));
    }
    let (wifs, addresses, from_address) = {
        let guard = state.wallet.lock().unwrap();
        let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
        let from = wallet
            .default_address()
            .ok_or(TauriError::WalletNotInitialized)?
            .to_string();
        let addresses: Vec<String> = wallet.addresses().iter().map(|a| a.to_string()).collect();
        let wifs: Vec<zeroize::Zeroizing<String>> = wallet
            .all_wifs()
            .into_iter()
            .map(|w| zeroize::Zeroizing::new(w.to_string()))
            .collect();
        (wifs, addresses, from)
    };

    fund_script(
        state.inner(),
        script,
        amount_satoshis,
        wifs,
        Vec::new(),
        addresses,
        Vec::new(),
        from_address,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn fund_script(
    state: &AppState,
    script: Vec<u8>,
    amount_satoshis: u64,
    wifs: Vec<zeroize::Zeroizing<String>>,
    pq_keys: Vec<vtorrent_pq::PqKeypair>,
    addresses: Vec<String>,
    pq_scripts: Vec<Vec<u8>>,
    change_address: String,
) -> Result<String> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;

    // The chain does not reflect mempool spends; without this filter a second
    // send before the first confirms re-selects the same outpoint and is
    // rejected as a conflict.
    let utxos = {
        let chain = handle.rpc_state.chain.lock().await;
        let mempool = handle.rpc_state.mempool.lock().await;
        let mut utxos = Vec::new();
        for address in &addresses {
            utxos.extend(
                chain
                    .get_utxos_for_address(address)
                    .into_iter()
                    .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout)),
            );
        }
        for script in &pq_scripts {
            utxos.extend(
                chain
                    .get_utxos_for_script(script)
                    .into_iter()
                    .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout))
                    .cloned(),
            );
        }
        utxos
    };
    let fee_rate = {
        let mempool = handle.rpc_state.mempool.lock().await;
        mempool.recommended_fee_rate().max(1)
    };
    let wif_refs: Vec<&str> = wifs.iter().map(|wif| wif.as_str()).collect();
    // Explicit restake: the user chose this amount for cold staking, so the
    // hot wallet's structural stake coin may be spent. Ordinary sends and
    // automatic incentive payments keep the reserve.
    let tx = vtorrent_wallet_service::build_payment_to_script_with_keys_and_pq(
        &utxos,
        script,
        &change_address,
        amount_satoshis,
        fee_rate,
        &wif_refs,
        pq_keys,
    )
    .map_err(|e| {
        let message = format!("Cold-stake funding build failed: {e}");
        crate::activity_journal::record_failed(state, &message);
        TauriError::NodeError(message)
    })?;
    let txid = hex::encode(tx.txid());
    {
        let chain = handle.rpc_state.chain.lock().await;
        let mut mempool = handle.rpc_state.mempool.lock().await;
        mempool
            .admit_with_chain_fee(&chain, tx.clone())
            .map_err(|e| {
                let message = format!("Mempool rejected tx: {e}");
                crate::activity_journal::record_failed(state, &message);
                TauriError::NodeError(message)
            })?;
    }
    if let Some(sender) = &handle.rpc_state.tx_submit {
        if sender.try_send(tx).is_err() {
            tracing::warn!(
                "tx_submit channel full; cold-stake funding {} remains in the local mempool",
                txid
            );
        }
    }
    crate::activity_journal::record_broadcast(state, &txid, "send", amount_satoshis);
    tracing::info!(
        "Funded cold-stake script with {} satoshis (txid: {})",
        amount_satoshis,
        txid
    );
    Ok(txid)
}

/// Fund a P2PQCS script generated by this session. The script is paid directly;
/// the P2SH label is not used.
#[tauri::command]
pub async fn fund_pq_cold_stake(
    state: State<'_, AppState>,
    script_pubkey: String,
    amount_satoshis: u64,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<String> {
    if amount_satoshis == 0 {
        return Err(TauriError::InvalidInput("Amount must be non-zero".into()));
    }
    let script = hex::decode(script_pubkey.trim())
        .map_err(|e| TauriError::InvalidInput(format!("script_pubkey is not valid hex: {e}")))?;
    let parsed = vtorrent_script::Script::from_bytes(script.clone()).map_err(|e| {
        TauriError::InvalidInput(format!("script_pubkey is not a valid script: {e}"))
    })?;
    let vtorrent_script::ScriptType::P2PQCS { locktime, .. } =
        vtorrent_script::classify_script(&parsed)
    else {
        return Err(TauriError::InvalidInput(
            "script_pubkey is not a P2PQCS cold-stake script".into(),
        ));
    };
    if locktime > 2_100_000_000 {
        return Err(TauriError::InvalidInput(format!(
            "P2PQCS locktime {locktime} exceeds the maximum 2100000000"
        )));
    }
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let otp_code = otp_code.map(zeroize::Zeroizing::new);
    let wallet_path = state.wallet_path.lock().unwrap().clone();
    {
        let mut wallet_guard = state.wallet.lock().unwrap();
        let wallet = wallet_guard
            .as_mut()
            .ok_or(TauriError::WalletNotInitialized)?;
        if !wallet.verify_passphrase(&passphrase) {
            return Err(TauriError::Unauthorized(
                "Incorrect wallet passphrase".into(),
            ));
        }
        if wallet.has_2fa() {
            let code = otp_code.as_deref().ok_or(TauriError::TwoFAFailed)?;
            let path = wallet_path.as_ref().ok_or(TauriError::WalletLocked)?;
            if !wallet
                .verify_2fa_once(code, path)
                .map_err(|error| TauriError::Unauthorized(error.to_string()))?
            {
                return Err(TauriError::TwoFAFailed);
            }
        }
    }
    let script_hash = hex::encode(vtorrent_core::crypto::hash160(&script));
    let durable = state
        .wallet_path
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|wallet_path| {
            vtorrent_wallet::cold_stake_registry::contains(wallet_path, &script_hash)
        });
    let in_memory = state.cold_stake_scripts.lock().unwrap().contains(&script);
    let in_wallet = state
        .wallet
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|wallet| wallet.has_pq_cold_stake_script(&script));
    if !durable && !in_memory && !in_wallet {
        return Err(TauriError::InvalidInput(
            "PQ cold-stake script was not generated by this wallet".into(),
        ));
    }
    let (wifs, addresses, pq_scripts, pq_keys, from_address) = {
        let guard = state.wallet.lock().unwrap();
        let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
        let from = wallet
            .default_address()
            .ok_or(TauriError::WalletNotInitialized)?
            .to_string();
        let addresses: Vec<String> = wallet.addresses().iter().map(|a| a.to_string()).collect();
        let pq_scripts: Vec<Vec<u8>> = wallet
            .pq_addresses()
            .iter()
            .filter_map(|address| wallet.pq_script_pubkey_for_address(address))
            .collect();
        let pq_keys = wallet.pq_keypairs();
        let wifs: Vec<zeroize::Zeroizing<String>> = wallet
            .all_wifs()
            .into_iter()
            .map(|w| zeroize::Zeroizing::new(w.to_string()))
            .collect();
        (wifs, addresses, pq_scripts, pq_keys, from)
    };

    fund_script(
        state.inner(),
        script,
        amount_satoshis,
        wifs,
        pq_keys,
        addresses,
        pq_scripts,
        from_address,
    )
    .await
}

// ─── Bitcoin wallet commands ─────────────────────────────────────────────────

#[tauri::command]
pub async fn get_btc_status(state: State<'_, AppState>) -> Result<BtcStatus> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let btc = handle.rpc_state.btc_wallet.read().await;
    match btc.as_ref() {
        None => Ok(BtcStatus {
            initialized: false,
            balance_satoshis: 0,
            address: None,
            best_height: 0,
            synced: false,
            balance_hidden: false,
        }),
        Some(wallet) => Ok(BtcStatus {
            initialized: true,
            balance_satoshis: wallet.balance(),
            address: wallet.current_address().ok(),
            best_height: wallet.best_height(),
            synced: wallet.synced(),
            balance_hidden: wallet.balance_hidden(),
        }),
    }
}

#[tauri::command]
pub async fn get_btc_address(state: State<'_, AppState>) -> Result<String> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let btc = handle.rpc_state.btc_wallet.read().await;
    match btc.as_ref() {
        None => Err(TauriError::NodeError("BTC wallet not initialized".into())),
        Some(wallet) => wallet
            .current_address()
            .map_err(|e| TauriError::NodeError(e.to_string())),
    }
}

async fn broadcast_btc_tx(
    rpc: &vtorrent_rpc::state::AppState,
    raw: &[u8],
) -> std::result::Result<(), String> {
    let network = *rpc.btc_network.read().await;
    let peer = rpc.btc_peer.read().await.clone();
    if let Some(host) = peer {
        let addr = tokio::net::lookup_host(&host)
            .await
            .ok()
            .and_then(|mut it| it.next())
            .ok_or_else(|| format!("BTC peer {} unresolved", host))?;
        vtorrent_btc::sync::broadcast_tx_to(raw, network, &[addr])
            .await
            .map(|_| ())
            .map_err(|e| format!("BTC broadcast to {} failed: {}", host, e))
    } else if network == bitcoin::Network::Bitcoin {
        vtorrent_btc::sync::broadcast_tx(raw)
            .await
            .map(|_| ())
            .map_err(|e| format!("BTC broadcast failed: {}", e))
    } else {
        Err("BTC peer required for non-mainnet broadcast".to_string())
    }
}

#[tauri::command]
pub async fn send_btc(
    state: State<'_, AppState>,
    to_address: String,
    amount_satoshis: u64,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<String> {
    if to_address.trim().is_empty() {
        return Err(TauriError::InvalidInput(
            "Recipient address is required".into(),
        ));
    }
    if amount_satoshis == 0 {
        return Err(TauriError::InvalidInput("Amount must be non-zero".into()));
    }

    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    state.sync_swap_wallet(&handle.rpc_state).await?;

    // Spending the node's BTC wallet requires an unlocked wallet, matching the
    // VTR path. The desktop command must enforce this too: it talks to the
    // wallet directly and would otherwise bypass the RPC handler's check.
    authorize_wallet(state.inner(), &passphrase, otp_code.as_deref())?;

    let (txid_hex, raw, _) = {
        let mut btc = handle.rpc_state.btc_wallet.write().await;
        let wallet = btc
            .as_mut()
            .ok_or_else(|| TauriError::NodeError("BTC wallet not initialized".into()))?;
        wallet
            .send_to(&to_address, amount_satoshis, 1_000)
            .map_err(|e| TauriError::NodeError(e.to_string()))?
    };

    if let Err(e) = broadcast_btc_tx(&handle.rpc_state, &raw).await {
        return Err(TauriError::NodeError(format!(
            "BTC broadcast status is uncertain for {txid_hex}: {e}. The signed transaction is retained and its inputs are unavailable; retry with the rebroadcast action."
        )));
    }

    tracing::info!("BTC tx broadcast: {}", txid_hex);
    Ok(txid_hex)
}

#[tauri::command]
pub async fn rebroadcast_btc(
    state: State<'_, AppState>,
    txid: String,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<String> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    authorize_wallet(state.inner(), &passphrase, otp_code.as_deref())?;
    let raw = {
        let btc = handle.rpc_state.btc_wallet.read().await;
        let wallet = btc
            .as_ref()
            .ok_or_else(|| TauriError::NodeError("BTC wallet not initialized".into()))?;
        wallet
            .pending_send_raw(&txid)
            .ok_or_else(|| TauriError::InvalidInput(format!("No retained BTC send {txid}")))?
    };
    broadcast_btc_tx(&handle.rpc_state, &raw)
        .await
        .map_err(TauriError::NodeError)?;
    Ok(txid)
}

#[tauri::command]
pub async fn list_btc_pending_sends(
    state: State<'_, AppState>,
) -> Result<Vec<vtorrent_rpc::models::BtcPendingSendResponse>> {
    let guard = state.node.lock().await;
    let Some(handle) = guard.as_ref() else {
        return Ok(Vec::new());
    };
    let btc = handle.rpc_state.btc_wallet.read().await;
    let Some(wallet) = btc.as_ref() else {
        return Ok(Vec::new());
    };
    Ok(wallet
        .pending_sends()
        .into_iter()
        .map(|send| vtorrent_rpc::models::BtcPendingSendResponse {
            txid: send.txid,
            has_raw_tx: send.raw.is_some(),
            inputs: send
                .inputs
                .into_iter()
                .map(|input| vtorrent_rpc::models::BtcPendingInput {
                    txid: input.txid,
                    vout: input.vout,
                    value_satoshis: input.value,
                })
                .collect(),
        })
        .collect())
}

// ─── Legacy claim commands ──────────────────────────────────────────────────

#[tauri::command]
pub async fn check_legacy_claim(
    state: State<'_, AppState>,
    legacy_address: String,
) -> Result<ClaimCheckResult> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let chain = handle.rpc_state.chain.lock().await;
    let claimable = vtorrent_node::genesis::get_legacy_balance(&legacy_address);
    let already_claimed = chain.is_claimed(&legacy_address);
    Ok(ClaimCheckResult {
        address: legacy_address,
        claimable_satoshis: claimable,
        display: format!("{:.6} VTR", claimable as f64 / 100_000_000.0),
        already_claimed,
    })
}

#[tauri::command]
pub async fn submit_legacy_claim(
    state: State<'_, AppState>,
    wif_private_key: String,
    recipient_address: String,
) -> Result<ClaimSubmitResult> {
    use vtorrent_core::keys::PrivateKey;
    use vtorrent_node::block::{Transaction, TxOutput, TxType};
    use vtorrent_node::genesis::get_legacy_balance;
    use vtorrent_wallet::tx_builder::{p2pkh_script_pubkey, pubkey_to_vtorrent_address};

    let wif_private_key = zeroize::Zeroizing::new(wif_private_key);
    if wif_private_key.is_empty() {
        return Err(TauriError::InvalidInput(
            "WIF private key is required".into(),
        ));
    }
    if recipient_address.is_empty() {
        return Err(TauriError::InvalidInput(
            "Recipient address is required".into(),
        ));
    }

    let key = PrivateKey::from_wif(wif_private_key.as_str())
        .map_err(|e| TauriError::InvalidInput(format!("Invalid WIF key: {}", e)))?;
    let secp = secp256k1::Secp256k1::new();
    let secret_key = secp256k1::SecretKey::from_slice(key.as_bytes())
        .map_err(|e| TauriError::InvalidInput(format!("Invalid key bytes: {}", e)))?;
    let pubkey = secp256k1::PublicKey::from_secret_key(&secp, &secret_key);
    let pubkey_bytes = vtorrent_core::keys::serialize_pubkey(&pubkey, key.is_compressed());
    let derived_address = pubkey_to_vtorrent_address(&pubkey_bytes)
        .map_err(|e| TauriError::NodeError(e.to_string()))?;

    let claimable = get_legacy_balance(&derived_address);
    if claimable == 0 {
        return Err(TauriError::InvalidInput(format!(
            "No claimable balance for address {}",
            derived_address
        )));
    }

    let txid;
    {
        let guard = state.node.lock().await;
        let handle = guard
            .as_ref()
            .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;

        {
            let chain = handle.rpc_state.chain.lock().await;
            if chain.is_claimed(&derived_address) {
                return Err(TauriError::InvalidInput(format!(
                    "Address {} has already been claimed",
                    derived_address
                )));
            }
        }

        let script_pubkey = p2pkh_script_pubkey(&recipient_address)
            .map_err(|e| TauriError::InvalidInput(format!("Invalid recipient address: {}", e)))?;

        // Build outputs first: the v2 signature commits to them, so a valid
        // signature cannot be replayed with a redirected recipient.
        let outputs = vec![TxOutput {
            value: claimable,
            script_pubkey,
        }];

        let msg_hash = vtorrent_node::consensus::claim_message_hash_v2(&derived_address, &outputs);
        let msg = secp256k1::Message::from_digest(msg_hash);
        let rec_sig = secp.sign_ecdsa_recoverable(&msg, &secret_key);
        let (rec_id, sig64) = rec_sig.serialize_compact();
        let compression_flag = if key.is_compressed() { 4 } else { 0 };
        let mut sig_bytes = vec![27 + rec_id.to_i32() as u8 + compression_flag];
        sig_bytes.extend_from_slice(&sig64);

        let tx = Transaction {
            version: 1,
            tx_type: TxType::LegacyClaim,
            inputs: vec![],
            outputs,
            lock_time: 0,
            claim_address: Some(derived_address.clone()),
            claim_signature: Some(sig_bytes),
            auth: Vec::new(),
        };

        txid = hex::encode(tx.txid());

        let real_fee = {
            let chain = handle.rpc_state.chain.lock().await;
            chain.compute_tx_fee(&tx)
        };
        let mut mempool = handle.rpc_state.mempool.lock().await;
        match real_fee {
            Some(fee) => mempool
                .add_transaction_with_fee(tx, fee)
                .map_err(|e| TauriError::NodeError(format!("Failed to submit claim: {}", e)))?,
            None => {
                return Err(TauriError::NodeError(
                    "Claim inputs not found in UTXO set".into(),
                ))
            }
        }
    }

    tracing::info!(
        "Legacy claim submitted: {} VTR from {} to {}",
        claimable as f64 / 100_000_000.0,
        derived_address,
        recipient_address
    );

    Ok(ClaimSubmitResult {
        txid,
        claimed_satoshis: claimable,
        recipient_address,
    })
}

mod cpfp;
pub use cpfp::*;

#[cfg(test)]
mod tests;
