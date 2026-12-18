use serde::{Deserialize, Serialize};

use crate::{
    error::{Result, TauriError},
    state::AppState,
};

#[derive(Debug, Serialize)]
pub struct DexOrderResult {
    pub id: String,
    pub maker_address: String,
    pub offer_amount_satoshis: u64,
    pub offer_asset: String,
    pub request_amount_satoshis: u64,
    pub request_asset: String,
    pub rate: f64,
    pub status: String,
    pub created_at: u32,
    pub expires_at: u32,
}

#[derive(Debug, Serialize)]
pub struct SwapActionResult {
    pub order_id: String,
    pub txid: String,
    pub status: String,
}

// ─── DEX order book commands ────────────────────────────────────────────────

#[tauri::command]
pub async fn get_dex_orders(state: tauri::State<'_, AppState>) -> Result<Vec<DexOrderResult>> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let order_book = handle.rpc_state.order_book.read().await;
    let swaps = handle.rpc_state.swaps.read().await;
    Ok(order_book
        .list_orders()
        .into_iter()
        .filter(|o| {
            o.status == vtorrent_node::atomic_swap::OrderStatus::Open
                || swaps.contains_key(&hex::encode(o.order_id))
        })
        .map(|o| DexOrderResult {
            id: hex::encode(o.order_id),
            maker_address: o.maker_address.clone(),
            offer_amount_satoshis: o.vtr_amount,
            offer_asset: "VTR".into(),
            request_amount_satoshis: o.target_amount,
            request_asset: o.target_asset.clone(),
            rate: if o.target_amount > 0 {
                o.vtr_amount as f64 / o.target_amount as f64
            } else {
                0.0
            },
            status: format!("{:?}", o.status),
            created_at: 0,
            expires_at: o.expiry,
        })
        .collect())
}

#[tauri::command]
pub async fn place_dex_order(
    state: tauri::State<'_, AppState>,
    maker_address: String,
    maker_btc_address: Option<String>,
    vtr_amount: u64,
    target_asset: String,
    target_amount: u64,
) -> Result<DexOrderResult> {
    use vtorrent_node::atomic_swap::{AtomicSwap, SwapOrder, MAX_HTLC_LOCKTIME, MIN_HTLC_LOCKTIME};

    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let rpc = &handle.rpc_state;
    let wallet_address = state
        .wallet
        .lock()
        .map_err(|_| TauriError::WalletLocked)?
        .as_ref()
        .and_then(|wallet| wallet.default_address().map(|address| address.to_string()))
        .ok_or(TauriError::WalletNotInitialized)?;
    if maker_address != wallet_address {
        return Err(TauriError::Unauthorized(
            "The maker address must belong to the open wallet".into(),
        ));
    }

    // Validation mirrors the RPC handler (previously the desktop app accepted
    // zero-amount orders, invalid maker addresses, and unbounded expiry —
    // producing orders that could never be funded or matched).
    if vtr_amount == 0 || target_amount == 0 {
        return Err(TauriError::InvalidInput(format!(
            "DEX order amounts must be greater than zero (offer: {} sats, request: {} sats)",
            vtr_amount, target_amount
        )));
    }
    if target_asset.trim().is_empty() {
        return Err(TauriError::InvalidInput(
            "Requested asset is required — specify the target asset (e.g. \"BTC\")".into(),
        ));
    }
    if target_asset.eq_ignore_ascii_case("BTC") {
        vtorrent_wallet_service::swap_policy::validate_swap_amounts(vtr_amount, target_amount)
            .map_err(TauriError::InvalidInput)?;
    } else {
        vtorrent_wallet_service::swap_policy::validate_vtr_amount(vtr_amount)
            .map_err(TauriError::InvalidInput)?;
    }
    if vtorrent_core::address::validate_p2pkh(&maker_address).is_err() {
        return Err(TauriError::InvalidInput(format!(
            "Invalid maker address: {}",
            maker_address
        )));
    }
    // A malformed BTC address is only rejected during btc_fund — after the
    // maker's VTR is already locked in the HTLC. Reject it up front.
    if let Some(btc_addr) = &maker_btc_address {
        if btc_addr
            .parse::<bitcoin::Address<bitcoin::address::NetworkUnchecked>>()
            .is_err()
        {
            return Err(TauriError::InvalidInput(format!(
                "Invalid maker BTC address: {}",
                btc_addr
            )));
        }
    }
    let locktime = 86400u32;
    if !(MIN_HTLC_LOCKTIME..=MAX_HTLC_LOCKTIME).contains(&locktime) {
        return Err(TauriError::InvalidInput(
            "DEX order expiry outside valid range".into(),
        ));
    }

    // Seed the order with a preimage/hash_lock so the HTLC legs can be built
    // (orders without a hash lock strand the VTR funding at btc_fund time).
    let swap = AtomicSwap::new();
    let mut order = SwapOrder::new(
        maker_address,
        vtr_amount,
        target_asset,
        target_amount,
        locktime,
    );
    order.hash_lock = Some(swap.hash_lock);
    order.preimage = Some(swap.preimage);
    order.maker_btc_address = maker_btc_address;
    let result = DexOrderResult {
        id: hex::encode(order.order_id),
        maker_address: order.maker_address.clone(),
        offer_amount_satoshis: order.vtr_amount,
        offer_asset: "VTR".into(),
        request_amount_satoshis: order.target_amount,
        request_asset: order.target_asset.clone(),
        rate: if order.target_amount > 0 {
            order.vtr_amount as f64 / order.target_amount as f64
        } else {
            0.0
        },
        status: format!("{:?}", order.status),
        created_at: 0,
        expires_at: order.expiry,
    };
    vtorrent_rpc::swap_recovery::persist(rpc, &order, None)
        .await
        .map_err(TauriError::from)?;
    rpc.order_book.write().await.add_order(order);
    Ok(result)
}

#[tauri::command]
pub async fn cancel_dex_order(state: tauri::State<'_, AppState>, order_id: String) -> Result<bool> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let rpc = &handle.rpc_state;
    state.sync_swap_wallet(rpc).await?;

    // Ownership check (mirrors the RPC handler): without this, any code path
    // in the desktop app could cancel third-party orders.
    if !rpc.is_wallet_unlocked().await {
        return Err(TauriError::WalletLocked);
    }
    let wallet_address = rpc
        .wallet_change_address
        .read()
        .await
        .clone()
        .ok_or_else(|| TauriError::Internal("Change address not set".into()))?;
    let is_maker = {
        let order_book = rpc.order_book.read().await;
        order_book
            .get_order(&order_id)
            .map(|o| o.maker_address == wallet_address)
            .unwrap_or(false)
    };
    if !is_maker {
        return Err(TauriError::Unauthorized(
            "Only the maker may cancel this order".into(),
        ));
    }

    let mut order_book = rpc.order_book.write().await;
    if let Some(mut order) = order_book.get_order(&order_id).cloned() {
        if order.status == vtorrent_node::atomic_swap::OrderStatus::Open {
            order.status = vtorrent_node::atomic_swap::OrderStatus::Cancelled;
            vtorrent_rpc::swap_recovery::persist(rpc, &order, None)
                .await
                .map_err(TauriError::from)?;
        }
    }
    Ok(order_book.cancel_order(&order_id))
}

// ─── Swap lifecycle commands ─────────────────────────────────────────────────

#[tauri::command]
pub async fn get_swap_status(
    state: tauri::State<'_, AppState>,
    order_id: String,
) -> Result<vtorrent_rpc::swap_reconciliation::SwapStatusResponse> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let vtr = vtorrent_rpc::swap_reconciliation::status(&handle.rpc_state, &order_id)
        .await
        .map_err(TauriError::from)?;
    let (btc, btc_funding) = {
        let swaps = handle.rpc_state.swaps.read().await;
        let swap = swaps.get(&order_id);
        (
            swap.and_then(|swap| swap.btc_observation.clone()),
            swap.and_then(vtorrent_rpc::swap_reconciliation::btc_funding_info),
        )
    };
    Ok(vtorrent_rpc::swap_reconciliation::SwapStatusResponse {
        btc,
        btc_funding,
        order_id,
        vtr,
        btc_reconciled: false,
    })
}

#[tauri::command]
pub async fn reconcile_btc_swap(
    state: tauri::State<'_, AppState>,
    order_id: String,
) -> Result<vtorrent_node::atomic_swap::BtcSwapObservation> {
    let rpc = state
        .node
        .lock()
        .await
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?
        .rpc_state
        .clone();
    state.sync_swap_wallet(&rpc).await?;
    vtorrent_rpc::btc_reconciliation::reconcile(&rpc, &order_id)
        .await
        .map_err(TauriError::from)
}

#[tauri::command]
pub async fn get_vtr_refund_history(
    state: tauri::State<'_, AppState>,
    order_id: String,
) -> Result<vtorrent_rpc::models::VtrRefundHistoryResponse> {
    let rpc = state
        .node
        .lock()
        .await
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?
        .rpc_state
        .clone();
    vtorrent_rpc::refund_bump::history(&rpc, &order_id)
        .await
        .map_err(TauriError::from)
}

#[tauri::command]
pub async fn bump_vtr_refund(
    state: tauri::State<'_, AppState>,
    req: vtorrent_rpc::models::VtrRefundBumpRequest,
) -> Result<vtorrent_rpc::models::VtrRefundBumpResponse> {
    let rpc = state
        .node
        .lock()
        .await
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?
        .rpc_state
        .clone();
    let wif = crate::commands::wallet::authorize_wallet(
        state.inner(),
        &req.passphrase,
        req.otp_code.as_deref(),
    )?;
    state.sync_swap_wallet(&rpc).await?;
    vtorrent_rpc::refund_bump::bump_with_wif(&rpc, req, wif.as_str())
        .await
        .map_err(TauriError::from)
}

#[tauri::command]
pub async fn match_dex_order(
    state: tauri::State<'_, AppState>,
    order_id: String,
    taker_address: String,
    taker_pq_address: String,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<vtorrent_rpc::models::MatchOrderResponse> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let rpc = &handle.rpc_state;
    let wif =
        crate::commands::wallet::authorize_wallet(state.inner(), &passphrase, otp_code.as_deref())?;
    state.sync_swap_wallet(rpc).await?;
    vtorrent_rpc::handlers::match_dex_order_with_wif(
        rpc,
        vtorrent_rpc::models::MatchOrderRequest {
            order_id,
            taker_address,
            taker_pq_address,
            passphrase: passphrase.into(),
            otp_code,
        },
        wif.as_str(),
    )
    .await
    .map_err(TauriError::from)
}

#[tauri::command]
pub async fn btc_fund(
    state: tauri::State<'_, AppState>,
    order_id: String,
    btc_refund_address: String,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<SwapActionResult> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    crate::commands::wallet::authorize_wallet(state.inner(), &passphrase, otp_code.as_deref())?;
    state.sync_swap_wallet(&handle.rpc_state).await?;
    let result = vtorrent_rpc::handlers::btc_fund_authorized(
        &handle.rpc_state,
        vtorrent_rpc::models::BtcFundRequest {
            order_id,
            btc_refund_address,
            passphrase: passphrase.into(),
            otp_code,
        },
    )
    .await
    .map_err(TauriError::from)?;
    Ok(SwapActionResult {
        order_id: result.order_id,
        txid: result.btc_funding_txid,
        status: result.status,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSwapMatchArgs {
    pub order_id: String,
    pub maker_address: String,
    pub taker_address: String,
    pub maker_pq_address: String,
    pub taker_pq_address: String,
    pub vtr_amount: u64,
    pub target_asset: String,
    pub target_amount: u64,
    pub hash_lock: String,
    pub expiry: u32,
    pub funding_txid: String,
    pub maker_btc_address: Option<String>,
    pub passphrase: String,
    pub otp_code: Option<String>,
}

/// Import the maker's match response on the taker's own desktop node.
#[tauri::command]
pub async fn import_swap_match(
    state: tauri::State<'_, AppState>,
    args: ImportSwapMatchArgs,
) -> Result<vtorrent_rpc::models::MatchOrderResponse> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    crate::commands::wallet::authorize_wallet(
        state.inner(),
        &args.passphrase,
        args.otp_code.as_deref(),
    )?;
    state.sync_swap_wallet(&handle.rpc_state).await?;
    let wif = handle
        .rpc_state
        .wallet_wif
        .read()
        .await
        .clone()
        .ok_or(TauriError::WalletLocked)?;
    vtorrent_rpc::handlers::swap::import_match_with_wif(
        &handle.rpc_state,
        vtorrent_rpc::models::ImportMatchRequest {
            order_id: args.order_id,
            maker_address: args.maker_address,
            taker_address: args.taker_address,
            maker_pq_address: args.maker_pq_address,
            taker_pq_address: args.taker_pq_address,
            vtr_amount: args.vtr_amount,
            target_asset: args.target_asset,
            target_amount: args.target_amount,
            hash_lock: args.hash_lock,
            expiry: args.expiry,
            funding_txid: args.funding_txid,
            maker_btc_address: args.maker_btc_address,
            passphrase: args.passphrase.into(),
            otp_code: args.otp_code,
        },
        &wif,
    )
    .await
    .map_err(TauriError::from)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSwapBtcFundingArgs {
    pub order_id: String,
    pub btc_funding_txid: String,
    pub btc_refund_address: String,
    pub btc_expiry: u32,
    pub passphrase: String,
    pub otp_code: Option<String>,
}

/// Import the taker's confirmed BTC funding terms on the maker's own desktop node.
#[tauri::command]
pub async fn import_swap_btc_funding(
    state: tauri::State<'_, AppState>,
    args: ImportSwapBtcFundingArgs,
) -> Result<vtorrent_rpc::models::ImportBtcFundingResponse> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    crate::commands::wallet::authorize_wallet(
        state.inner(),
        &args.passphrase,
        args.otp_code.as_deref(),
    )?;
    state.sync_swap_wallet(&handle.rpc_state).await?;
    let wif = handle
        .rpc_state
        .wallet_wif
        .read()
        .await
        .clone()
        .ok_or(TauriError::WalletLocked)?;
    vtorrent_rpc::handlers::swap::import_btc_funding_with_wif(
        &handle.rpc_state,
        vtorrent_rpc::models::ImportBtcFundingRequest {
            order_id: args.order_id,
            btc_funding_txid: args.btc_funding_txid,
            btc_refund_address: args.btc_refund_address,
            btc_expiry: args.btc_expiry,
            passphrase: args.passphrase.into(),
            otp_code: args.otp_code,
        },
        &wif,
    )
    .await
    .map_err(TauriError::from)
}

#[tauri::command]
pub async fn vtr_claim(
    state: tauri::State<'_, AppState>,
    order_id: String,
    preimage: String,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<SwapActionResult> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let taker_wif =
        crate::commands::wallet::authorize_wallet(state.inner(), &passphrase, otp_code.as_deref())?;
    state.sync_swap_wallet(&handle.rpc_state).await?;
    let result = vtorrent_rpc::handlers::vtr_claim_with_state(
        &handle.rpc_state,
        vtorrent_rpc::models::VtrClaimRequest {
            order_id,
            preimage,
            passphrase: passphrase.into(),
            otp_code,
            taker_wif,
        },
    )
    .await
    .map_err(TauriError::from)?;
    crate::activity_journal::record_broadcast(state.inner(), &result.txid, "swap", 0);
    Ok(SwapActionResult {
        order_id: result.order_id,
        txid: result.txid,
        status: result.status,
    })
}

#[tauri::command]
pub async fn btc_claim(
    state: tauri::State<'_, AppState>,
    order_id: String,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<SwapActionResult> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    crate::commands::wallet::authorize_wallet(state.inner(), &passphrase, otp_code.as_deref())?;
    state.sync_swap_wallet(&handle.rpc_state).await?;
    let result = vtorrent_rpc::handlers::btc_claim_authorized(
        &handle.rpc_state,
        vtorrent_rpc::models::BtcClaimRequest {
            order_id,
            passphrase: passphrase.into(),
            otp_code,
        },
    )
    .await
    .map_err(TauriError::from)?;
    Ok(SwapActionResult {
        order_id: result.order_id,
        txid: result.txid,
        status: result.status,
    })
}

#[tauri::command]
pub async fn swap_refund(
    state: tauri::State<'_, AppState>,
    order_id: String,
    leg: Option<vtorrent_rpc::models::SwapLeg>,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<SwapActionResult> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    crate::commands::wallet::authorize_wallet(state.inner(), &passphrase, otp_code.as_deref())?;
    state.sync_swap_wallet(&handle.rpc_state).await?;
    let result = vtorrent_rpc::handlers::swap_refund_authorized(
        &handle.rpc_state,
        vtorrent_rpc::models::SwapRefundRequest {
            order_id,
            leg,
            passphrase: passphrase.into(),
            otp_code,
        },
    )
    .await
    .map_err(TauriError::from)?;
    crate::activity_journal::record_broadcast(state.inner(), &result.txid, "refund", 0);
    Ok(SwapActionResult {
        order_id: result.order_id,
        txid: result.txid,
        status: result.status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::Manager;

    fn funding_args(passphrase: &str) -> ImportSwapBtcFundingArgs {
        ImportSwapBtcFundingArgs {
            order_id: "00".repeat(32),
            btc_funding_txid: "11".repeat(32),
            btc_refund_address: vtorrent_btc::keys::derive_address(
                &[9u8; 64],
                0,
                bitcoin::Network::Bitcoin,
            )
            .unwrap(),
            btc_expiry: 1_800_000_000,
            passphrase: passphrase.to_string(),
            otp_code: None,
        }
    }

    #[tokio::test]
    async fn import_swap_btc_funding_requires_a_running_node() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let error = import_swap_btc_funding(state, funding_args("test-pass"))
            .await
            .expect_err("offline import must fail");
        assert!(
            error.to_string().contains("Node not running"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn import_swap_btc_funding_authorizes_and_maps_handler_errors() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let dir = tempfile::tempdir().unwrap();
        state.set_app_data_dir(dir.path().to_path_buf());
        let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
        let wallet_path = dir.path().join("wallet.json");
        wallet.save(&wallet_path).unwrap();
        *state.wallet.lock().unwrap() = Some(wallet);
        *state.wallet_path.lock().unwrap() = Some(wallet_path);
        let rpc = vtorrent_rpc::state::AppState::new();
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-mainnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            incentive_shutdown: None,
        });

        let error = import_swap_btc_funding(state.clone(), funding_args("wrong-pass"))
            .await
            .expect_err("wrong passphrase must be rejected");
        assert!(
            error.to_string().contains("Incorrect wallet passphrase"),
            "unexpected error: {error}"
        );

        let error = import_swap_btc_funding(state, funding_args("test-pass"))
            .await
            .expect_err("unknown order must reach the handler and fail");
        assert!(
            error.to_string().contains("not found") || error.to_string().contains("Order"),
            "unexpected error: {error}"
        );
    }
}
