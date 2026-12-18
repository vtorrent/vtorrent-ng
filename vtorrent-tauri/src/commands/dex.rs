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
    pub created_at: u64,
    pub maker_pq_address: Option<String>,
    pub match_details: Option<vtorrent_rpc::models::MatchOrderResponse>,
    pub btc_claim_recorded: bool,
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
            rate: o.rate(),
            status: format!("{:?}", o.status).to_ascii_lowercase(),
            created_at: o.created_at,
            maker_pq_address: o.maker_pq_address.clone(),
            btc_claim_recorded: swaps
                .get(&hex::encode(o.order_id))
                .is_some_and(|swap| swap.btc_claim_txid.is_some()),
            match_details: (o.funding_txid.is_some()
                && o.hash_lock.is_some()
                && o.preimage.is_some()
                && swaps.contains_key(&hex::encode(o.order_id)))
            .then(|| vtorrent_rpc::handlers::match_response(o)),
            expires_at: o.expiry,
        })
        .collect())
}

#[tauri::command]
pub async fn place_dex_order(
    state: tauri::State<'_, AppState>,
    args: vtorrent_rpc::models::PlaceOrderRequest,
) -> Result<vtorrent_rpc::models::PlaceOrderResponse> {
    let guard = state.node.lock().await;
    let rpc = &guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?
        .rpc_state;
    crate::commands::wallet::authorize_wallet(
        state.inner(),
        &args.passphrase,
        args.otp_code.as_deref(),
    )?;
    state.sync_swap_wallet(rpc).await?;
    vtorrent_rpc::handlers::place_dex_order_with_state(rpc, args)
        .await
        .map_err(TauriError::from)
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

    #[tokio::test]
    async fn funded_order_exports_public_match_only() {
        use vtorrent_node::atomic_swap::{AtomicSwap, OrderStatus, SwapOrder};
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let rpc = vtorrent_rpc::state::AppState::new();
        let mut order = SwapOrder::new("VMaker".into(), 100_000_000, "BTC".into(), 50_000, 86400);
        let swap = AtomicSwap::new();
        order.status = OrderStatus::Matched;
        order.hash_lock = Some(swap.hash_lock);
        order.preimage = Some(swap.preimage);
        order.funding_txid = Some([7; 32]);
        order.maker_pq_address = Some("QMaker".into());
        order.taker_pq_address = Some("QTaker".into());
        order.taker_address = Some("VTaker".into());
        let mut restored =
            vtorrent_node::atomic_swap::SwapState::new(order.order_id, swap.hash_lock);
        restored.btc_claim_txid = Some([8; 32]);
        rpc.swaps
            .write()
            .await
            .insert(hex::encode(order.order_id), restored);
        rpc.order_book.write().await.add_order(order);
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-regtest".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            incentive_shutdown: None,
        });
        let rows = serde_json::to_value(get_dex_orders(state).await.unwrap()).unwrap();
        let details = &rows[0]["match_details"];
        assert_eq!(details["funding_txid"], "07".repeat(32));
        assert_eq!(details["taker_address"], "VTaker");
        assert_eq!(details["maker_pq_address"], "QMaker");
        assert_eq!(details["taker_pq_address"], "QTaker");
        assert!(details.get("preimage").is_none());
        assert_eq!(rows[0]["status"], "matched");
        assert_eq!(rows[0]["rate"], 0.0005);
        assert_eq!(rows[0]["btc_claim_recorded"], true);
    }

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
