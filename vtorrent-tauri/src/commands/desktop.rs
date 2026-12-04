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
pub async fn get_governance_params(
    state: State<'_, AppState>,
) -> Result<vtorrent_rpc::handlers::governance::ParamsResponse> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response = vtorrent_rpc::handlers::governance::get_governance_params(axum::extract::State(
        rpc.clone(),
    ))
    .await?;
    Ok(response.0)
}

#[tauri::command]
pub async fn get_governance_proposals(
    state: State<'_, AppState>,
) -> Result<vtorrent_rpc::handlers::governance::ProposalsResponse> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response =
        vtorrent_rpc::handlers::governance::get_governance_proposals(axum::extract::State(rpc))
            .await?;
    Ok(response.0)
}

#[tauri::command]
pub async fn get_wallet_utxos(
    state: State<'_, AppState>,
) -> Result<vtorrent_rpc::models::WalletUtxosResponse> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response = vtorrent_rpc::handlers::wallet::get_wallet_utxos(
        axum::extract::State(rpc),
        axum::extract::Query(vtorrent_rpc::models::WalletUtxosQuery { address: None }),
    )
    .await?;
    Ok(response.0)
}

#[tauri::command]
pub async fn submit_governance_proposal(
    state: State<'_, AppState>,
    param: String,
    new_value: u64,
    voting_blocks: u32,
    activation_delay_blocks: u32,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<vtorrent_rpc::handlers::governance::SubmitProposalResponse> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response = vtorrent_rpc::handlers::governance::submit_proposal(
        axum::extract::State(rpc),
        axum::Json(vtorrent_rpc::handlers::governance::SubmitProposalRequest {
            param,
            new_value,
            voting_blocks,
            activation_delay_blocks,
            passphrase: zeroize::Zeroizing::new(passphrase),
            otp_code,
        }),
    )
    .await?;
    Ok(response.0)
}

#[tauri::command]
pub async fn submit_governance_vote(
    state: State<'_, AppState>,
    proposal_id: String,
    choice: String,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<vtorrent_rpc::handlers::governance::SubmitVoteResponse> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response = vtorrent_rpc::handlers::governance::submit_vote(
        axum::extract::State(rpc),
        axum::Json(vtorrent_rpc::handlers::governance::SubmitVoteRequest {
            proposal_id,
            choice,
            passphrase: zeroize::Zeroizing::new(passphrase),
            otp_code,
        }),
    )
    .await?;
    Ok(response.0)
}

#[tauri::command]
pub async fn get_earnings_summary(
    state: State<'_, AppState>,
    window: String,
) -> Result<vtorrent_rpc::handlers::earnings::EarningsSummary> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response = vtorrent_rpc::handlers::earnings::get_earnings_summary(
        axum::extract::State(rpc),
        axum::extract::Query(vtorrent_rpc::handlers::earnings::EarningsQuery {
            window: Some(window),
        }),
    )
    .await?;
    Ok(response.0)
}

#[tauri::command]
pub async fn create_payment_request(
    state: State<'_, AppState>,
    amount_sats: Option<u64>,
    label: Option<String>,
    message: Option<String>,
    address: Option<String>,
) -> Result<vtorrent_rpc::handlers::wallet::PaymentRequestResp> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let request = vtorrent_rpc::handlers::wallet::PaymentRequestReq {
        address,
        amount_sats,
        label,
        message,
        req: None,
    };
    let response = vtorrent_rpc::handlers::wallet::create_payment_request(
        axum::extract::State(rpc),
        axum::Json(request),
    )
    .await?;
    Ok(response.0)
}

#[tauri::command]
pub async fn get_swap_deadlines(
    state: State<'_, AppState>,
) -> Result<Vec<vtorrent_rpc::swap_reconciliation::SwapDeadline>> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response =
        vtorrent_rpc::swap_reconciliation::get_swap_deadlines(axum::extract::State(rpc)).await?;
    Ok(response.0.deadlines)
}
