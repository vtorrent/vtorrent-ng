use super::verify_wallet_credentials;
use crate::error::{Result, TauriError};
use crate::state::AppState;
use std::sync::Arc;
use tauri::State;
use vtorrent_core::time::now_secs;
use vtorrent_rpc::cpfp::{self, Confirmation, EligibleOutput, Quote, Receipt, Selection};
use zeroize::Zeroizing;

fn stopped() -> TauriError {
    TauriError::NodeError("Node not running".into())
}

fn stale() -> TauriError {
    TauriError::InvalidInput("Wallet or quote changed. Preview again.".into())
}

fn addresses(state: &AppState) -> Result<Vec<String>> {
    let guard = state.wallet.lock().map_err(|_| TauriError::WalletLocked)?;
    let wallet = guard.as_ref().ok_or(TauriError::WalletLocked)?;
    Ok(wallet
        .addresses()
        .into_iter()
        .filter(|a| wallet.wif_for_address(a).is_some())
        .map(str::to_owned)
        .collect())
}

#[tauri::command]
pub async fn cpfp_outputs(state: State<'_, AppState>, txid: String) -> Result<Vec<EligibleOutput>> {
    let node = state.node.lock().await;
    let rpc = &node.as_ref().ok_or_else(stopped)?.rpc_state;
    let chain = rpc.chain.lock().await;
    let pool = rpc.mempool.lock().await;
    let _selection = state.lock_wallet_selection()?;
    Ok(cpfp::eligible_outputs(
        &chain,
        &pool,
        &addresses(&state)?,
        &txid,
    ))
}

#[tauri::command]
pub async fn quote_cpfp(state: State<'_, AppState>, selection: Selection) -> Result<Quote> {
    let node = state.node.lock().await;
    let handle = node.as_ref().ok_or_else(stopped)?;
    let chain = handle.rpc_state.chain.lock().await;
    let pool = handle.rpc_state.mempool.lock().await;
    let _selection = state.lock_wallet_selection()?;
    let now = now_secs();
    let owners = addresses(&state)?;
    let output = cpfp::eligible_outputs(&chain, &pool, &owners, &selection.txid)
        .into_iter()
        .find(|output| output.vout == selection.vout)
        .ok_or_else(stale)?;
    if !(output.minimum_fee_sats..=output.maximum_fee_sats).contains(&selection.fee_sats) {
        return Err(TauriError::InvalidInput(
            "Fee outside the current safe range. Check the output again.".into(),
        ));
    }
    let quote = cpfp::preview(&chain, &pool, &owners, &selection, now)?;
    let mut store = state.cpfp.lock().map_err(|_| stale())?;
    if store.node != Some(handle.start_time) {
        store.quotes.clear();
        store.node = Some(handle.start_time);
    }
    store.quotes.retain(|_, q| q.expires_at > now);
    if store.quotes.len() >= cpfp::MAX_QUOTES {
        return Err(TauriError::InvalidInput(
            "Too many quotes. Retry after expiry.".into(),
        ));
    }
    store.quotes.insert(quote.quote_id.clone(), quote.clone());
    Ok(quote)
}

#[tauri::command]
pub async fn confirm_cpfp(state: State<'_, AppState>, request: Confirmation) -> Result<Receipt> {
    let node = state.node.lock().await;
    let handle = node.as_ref().ok_or_else(stopped)?;
    let (quote, generation) = {
        let _selection = state.lock_wallet_selection()?;
        let mut store = state.cpfp.lock().map_err(|_| stale())?;
        if store.node != Some(handle.start_time) {
            return Err(stale());
        }
        let quote = store.quotes.get(&request.quote_id).ok_or_else(stale)?;
        let owner = quote.owner(&request, now_secs())?;
        let path = state.wallet_path.lock().unwrap().clone();
        let mut guard = state.wallet.lock().unwrap();
        let wallet = guard.as_mut().ok_or(TauriError::WalletLocked)?;
        if wallet.wif_for_address(owner).is_none() {
            return Err(stale());
        }
        verify_wallet_credentials(
            wallet,
            path.as_deref(),
            &request.passphrase,
            request.otp_code.as_ref().map(|v| v.as_str()),
        )?;
        (
            store.quotes.remove(&request.quote_id).ok_or_else(stale)?,
            store.generation.clone(),
        )
    };
    let owner = quote.owner(&request, now_secs())?.to_owned();
    drop(request);
    let rpc = &handle.rpc_state;
    let chain = rpc.chain.lock().await;
    let mut pool = rpc.mempool.lock().await;
    let _selection = state.lock_wallet_selection()?;
    let _access = state.active_wallet_guard()?;
    if !Arc::ptr_eq(
        &generation,
        &state.cpfp.lock().map_err(|_| stale())?.generation,
    ) {
        return Err(stale());
    }
    let guard = state.wallet.lock().unwrap();
    let wallet = guard.as_ref().ok_or(TauriError::WalletLocked)?;
    let key = Zeroizing::new(wallet.wif_for_address(&owner).ok_or_else(stale)?.to_owned());
    Ok(cpfp::admit(
        &chain,
        &mut pool,
        &[owner],
        quote,
        &key,
        now_secs(),
        rpc.tx_submit.as_ref(),
    )?)
}
