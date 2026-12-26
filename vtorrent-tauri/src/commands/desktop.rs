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
pub async fn get_stake_health(
    state: State<'_, AppState>,
    address: Option<String>,
) -> Result<vtorrent_rpc::models::StakeHealthResponse> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response = vtorrent_rpc::handlers::staking::get_stake_health(
        axum::extract::State(rpc),
        axum::extract::Query(vtorrent_rpc::models::StakeHealthQuery { address }),
    )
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
            address: None,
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
    use vtorrent_node::block::AuthWitness;
    use vtorrent_node::governance::{PqSignedVote, Vote, VoteChoice};
    use vtorrent_pq::PqKeypair;

    let id: [u8; 8] = hex::decode(&proposal_id)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| TauriError::InvalidInput("proposal_id must be 16 hex characters".into()))?;
    let vote_choice = match choice.to_ascii_lowercase().as_str() {
        "yes" => VoteChoice::Yes,
        "no" => VoteChoice::No,
        "abstain" => VoteChoice::Abstain,
        other => {
            return Err(TauriError::InvalidInput(format!(
                "choice must be yes, no, or abstain (got {other})"
            )))
        }
    };
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let wallet_path = state.wallet_path.lock().unwrap().clone();

    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;

    // Read only the public Q… scripts first; no passphrase or 2FA is consumed
    // unless a mature P2PQH stake actually exists.
    let pq_scripts: Vec<(String, Vec<u8>)> = {
        let wallet_guard = state.wallet.lock().map_err(|_| TauriError::WalletLocked)?;
        let wallet = wallet_guard
            .as_ref()
            .ok_or(TauriError::WalletNotInitialized)?;
        wallet
            .pq_addresses()
            .iter()
            .filter_map(|address| {
                wallet
                    .pq_script_pubkey_for_address(address)
                    .map(|script| (address.to_string(), script))
            })
            .collect()
    };

    let found: Option<(String, vtorrent_node::chain::Utxo, [u8; 32])> = {
        let chain = handle.rpc_state.chain.lock().await;
        let now = vtorrent_core::time::now_secs() as u32;
        let params = chain.params();
        let height = chain.best_height().saturating_add(1);
        let Some(record) = chain.governance.proposals.get(&id) else {
            return Err(TauriError::InvalidInput(
                "Unknown governance proposal".into(),
            ));
        };
        if height <= record.created_height || height >= record.proposal.voting_end {
            return Err(TauriError::InvalidInput(
                "Governance voting window is closed".into(),
            ));
        }
        let created_height = record.created_height;
        let mut found: Option<(String, vtorrent_node::chain::Utxo)> = None;
        for (address, script) in &pq_scripts {
            for utxo in chain.get_utxos_for_script(script) {
                let age = u64::from(now.saturating_sub(utxo.timestamp));
                if utxo.value < params.min_stake_amount
                    || age < params.min_stake_age
                    || age > params.max_stake_age
                    || utxo.height >= created_height
                {
                    continue;
                }
                if found
                    .as_ref()
                    .is_none_or(|(_, best)| utxo.value > best.value)
                {
                    found = Some((address.clone(), (*utxo).clone()));
                }
            }
        }
        found.map(|(address, utxo)| (address, utxo, chain.genesis_hash()))
    };

    let Some((q_address, voter_utxo, genesis)) = found else {
        // No PQ stake: keep the existing ECDSA hot-wallet vote path.
        let rpc = rpc_state(Some(handle))?;
        let response = vtorrent_rpc::handlers::governance::submit_vote(
            axum::extract::State(rpc),
            axum::Json(vtorrent_rpc::handlers::governance::SubmitVoteRequest {
                proposal_id,
                choice,
                passphrase,
                otp_code,
                address: None,
            }),
        )
        .await?;
        return Ok(response.0);
    };

    let (key, v_addresses, v_wifs, change_address) = {
        let mut wallet_guard = state.wallet.lock().map_err(|_| TauriError::WalletLocked)?;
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
            let valid = wallet
                .verify_2fa_once(code, path)
                .map_err(|error| TauriError::Unauthorized(error.to_string()))?;
            if !valid {
                return Err(TauriError::TwoFAFailed);
            }
        }
        let key: PqKeypair = wallet.pq_keypair_for_address(&q_address).ok_or_else(|| {
            TauriError::InvalidInput("PQ voting key is no longer in the wallet".into())
        })?;
        let v_addresses: Vec<String> = wallet.addresses().iter().map(|a| a.to_string()).collect();
        let v_wifs: Vec<zeroize::Zeroizing<String>> = wallet
            .all_wifs()
            .into_iter()
            .map(|wif| zeroize::Zeroizing::new(wif.to_string()))
            .collect();
        let change_address = wallet
            .default_address()
            .map(str::to_string)
            .ok_or(TauriError::WalletNotInitialized)?;
        (key, v_addresses, v_wifs, change_address)
    };

    let signed = PqSignedVote {
        vote: Vote {
            proposal_id: id,
            choice: vote_choice,
        },
        outpoint: (voter_utxo.txid, voter_utxo.vout),
        auth_index: 0,
    };
    let digest = signed.digest(genesis);
    let witness = AuthWitness {
        public_key: key.public_key_bytes(),
        signature: key.sign_digest(&digest),
    };
    let vote_script = signed
        .script()
        .map_err(|error| TauriError::NodeError(error.to_string()))?;

    let staking_address = handle.rpc_state.staking_address.read().await.clone();
    let now = vtorrent_core::time::now_secs().min(u64::from(u32::MAX)) as u32;
    let (payer_utxos, fee_rate, stakeable) = {
        let chain = handle.rpc_state.chain.lock().await;
        let mempool = handle.rpc_state.mempool.lock().await;
        let mut utxos = Vec::new();
        for address in &v_addresses {
            utxos.extend(
                chain
                    .get_utxos_for_address(address)
                    .into_iter()
                    .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout)),
            );
        }
        let stakeable =
            vtorrent_wallet_service::structural_stakeable(&chain, staking_address.as_deref(), now);
        (utxos, mempool.recommended_fee_rate().max(1), stakeable)
    };
    if payer_utxos.is_empty() {
        return Err(TauriError::InvalidInput(
            "No spendable P2PKH output is available to pay the vote transaction".into(),
        ));
    }
    let wif_refs: Vec<&str> = v_wifs.iter().map(|wif| wif.as_str()).collect();
    let tx = vtorrent_wallet_service::build_governance_payment_with_auth_with_reserve(
        &payer_utxos,
        &stakeable,
        vote_script,
        &change_address,
        1,
        fee_rate,
        &wif_refs,
        witness,
    )
    .map_err(|error| TauriError::NodeError(format!("PQ governance vote build failed: {error}")))?;
    let txid = hex::encode(tx.txid());
    {
        let chain = handle.rpc_state.chain.lock().await;
        let mut mempool = handle.rpc_state.mempool.lock().await;
        mempool
            .admit_with_chain_fee(&chain, tx.clone())
            .map_err(|error| {
                TauriError::NodeError(format!(
                    "Mempool rejected PQ governance vote {txid}: {error}"
                ))
            })?;
    }
    if let Some(sender) = &handle.rpc_state.tx_submit {
        let _ = sender.try_send(tx);
    }
    tracing::info!(
        proposal = %proposal_id,
        voter = %q_address,
        "PQ governance vote submitted"
    );
    Ok(vtorrent_rpc::handlers::governance::SubmitVoteResponse {
        txid,
        proposal_id,
        choice,
    })
}

fn pending_governance_vote_targets(
    mempool: &vtorrent_node::mempool::Mempool,
    governance: &vtorrent_node::governance::GovernanceState,
    target_origin: vtorrent_node::governance::OutPoint,
) -> bool {
    use vtorrent_script::script::ScriptItem;
    for tx in mempool.get_transactions() {
        for output in &tx.outputs {
            let Ok(script) = vtorrent_script::Script::from_bytes(output.script_pubkey.clone())
            else {
                continue;
            };
            for item in script.iter() {
                let ScriptItem::PushData(data) = item else {
                    continue;
                };
                let outpoint =
                    if let Some(vote) = vtorrent_node::governance::PqSignedVote::decode(data) {
                        Some(vote.outpoint)
                    } else if let Some(vote) = vtorrent_node::governance::SignedVote::decode(data) {
                        Some(vote.outpoint)
                    } else {
                        None
                    };
                if let Some(outpoint) = outpoint {
                    let origin = governance
                        .locked_utxos
                        .get(&outpoint)
                        .map(|lock| lock.voting_origin)
                        .unwrap_or(outpoint);
                    if origin == target_origin {
                        return true;
                    }
                }
            }
        }
    }
    false
}

#[tauri::command]
pub async fn submit_pqcs_governance_vote(
    state: State<'_, AppState>,
    proposal_id: String,
    choice: String,
    passphrase: String,
    otp_code: Option<String>,
    spending_key_path: String,
    spending_key_passphrase: String,
) -> Result<vtorrent_rpc::handlers::governance::SubmitVoteResponse> {
    use vtorrent_node::block::AuthWitness;
    use vtorrent_node::governance::{select_pqcs_vote_utxo, PqSignedVote, Vote, VoteChoice};
    use vtorrent_pq::{PqAddress, PqKeypair};

    let id: [u8; 8] = hex::decode(&proposal_id)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| TauriError::InvalidInput("proposal_id must be 16 hex characters".into()))?;
    let vote_choice = match choice.to_ascii_lowercase().as_str() {
        "yes" => VoteChoice::Yes,
        "no" => VoteChoice::No,
        "abstain" => VoteChoice::Abstain,
        other => {
            return Err(TauriError::InvalidInput(format!(
                "choice must be yes, no, or abstain (got {other})"
            )))
        }
    };
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let file_passphrase = zeroize::Zeroizing::new(spending_key_passphrase);
    let path = std::path::PathBuf::from(spending_key_path);
    let export =
        vtorrent_wallet::pq_cold_stake_export::load_pq_spending_key(&path, &file_passphrase)
            .map_err(|error| TauriError::Wallet(error.to_string()))?;
    let seed_bytes: [u8; 32] = zeroize::Zeroizing::new(
        hex::decode(export.seed.as_str())
            .map_err(|_| TauriError::InvalidInput("spending seed is not valid hex".into()))?,
    )
    .as_slice()
    .try_into()
    .map_err(|_| TauriError::InvalidInput("spending seed must be 32 bytes".into()))?;
    let spending = PqKeypair::from_seed(seed_bytes);
    let spending_hash = vtorrent_core::crypto::hash160(&spending.public_key_bytes());
    let spending_address = PqAddress::parse(&export.spending_address)
        .map_err(|error| TauriError::InvalidInput(error.to_string()))?;
    if spending_address.hash != spending_hash {
        return Err(TauriError::InvalidInput(
            "spending seed does not match the spending address".into(),
        ));
    }
    let staking = PqAddress::parse(&export.staking_address)
        .map_err(|error| TauriError::InvalidInput(error.to_string()))?;
    let script =
        vtorrent_script::standard::build_p2pqcs(&staking.hash, &spending_hash, export.locktime)
            .map_err(|error| TauriError::InvalidInput(format!("P2PQCS build failed: {error}")))?
            .as_bytes()
            .to_vec();

    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;

    let now = vtorrent_core::time::now_secs() as u32;
    let (selected, genesis) = {
        let chain = handle.rpc_state.chain.lock().await;
        let record = chain
            .governance
            .proposals
            .get(&id)
            .ok_or_else(|| TauriError::InvalidInput("Unknown governance proposal".into()))?;
        let height = chain.best_height().saturating_add(1);
        if height <= record.created_height || height >= record.proposal.voting_end || record.decided
        {
            return Err(TauriError::InvalidInput(
                "Governance voting window is closed".into(),
            ));
        }
        let params = chain.params();
        let utxos: Vec<vtorrent_node::chain::Utxo> = chain
            .get_utxos_for_script(&script)
            .into_iter()
            .cloned()
            .collect();
        let selected = select_pqcs_vote_utxo(
            &utxos,
            &chain.governance,
            id,
            height,
            params.min_stake_amount,
            params.min_stake_age,
            now,
        )
        .map_err(|error| TauriError::InvalidInput(error.to_string()))?;
        (selected, chain.genesis_hash())
    };

    {
        let chain = handle.rpc_state.chain.lock().await;
        let mempool = handle.rpc_state.mempool.lock().await;
        if pending_governance_vote_targets(&mempool, &chain.governance, selected.voting_origin) {
            return Err(TauriError::InvalidInput(
                "voting outpoint already voted in the mempool".into(),
            ));
        }
    }

    let (v_addresses, v_wifs, change_address) = {
        let mut wallet_guard = state.wallet.lock().map_err(|_| TauriError::WalletLocked)?;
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
            let wallet_path = state.wallet_path.lock().unwrap().clone();
            let path = wallet_path.as_ref().ok_or(TauriError::WalletLocked)?;
            let valid = wallet
                .verify_2fa_once(code, path)
                .map_err(|error| TauriError::Unauthorized(error.to_string()))?;
            if !valid {
                return Err(TauriError::TwoFAFailed);
            }
        }
        let addresses: Vec<String> = wallet.addresses().iter().map(|a| a.to_string()).collect();
        let wifs: Vec<zeroize::Zeroizing<String>> = wallet
            .all_wifs()
            .into_iter()
            .map(|wif| zeroize::Zeroizing::new(wif.to_string()))
            .collect();
        let change_address = wallet
            .default_address()
            .map(str::to_string)
            .ok_or(TauriError::WalletNotInitialized)?;
        (addresses, wifs, change_address)
    };

    let signed = PqSignedVote {
        vote: Vote {
            proposal_id: id,
            choice: vote_choice,
        },
        outpoint: (selected.utxo.txid, selected.utxo.vout),
        auth_index: 0,
    };
    let witness = AuthWitness {
        public_key: spending.public_key_bytes(),
        signature: spending.sign_digest(&signed.digest(genesis)),
    };
    let vote_script = signed
        .script()
        .map_err(|error| TauriError::NodeError(error.to_string()))?;

    let staking_address = handle.rpc_state.staking_address.read().await.clone();
    let now = vtorrent_core::time::now_secs().min(u64::from(u32::MAX)) as u32;
    let (payer_utxos, fee_rate, stakeable) = {
        let chain = handle.rpc_state.chain.lock().await;
        let mempool = handle.rpc_state.mempool.lock().await;
        let mut utxos = Vec::new();
        for address in &v_addresses {
            utxos.extend(
                chain
                    .get_utxos_for_address(address)
                    .into_iter()
                    .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout)),
            );
        }
        let stakeable =
            vtorrent_wallet_service::structural_stakeable(&chain, staking_address.as_deref(), now);
        (utxos, mempool.recommended_fee_rate().max(1), stakeable)
    };
    if payer_utxos.is_empty() {
        return Err(TauriError::InvalidInput(
            "No spendable P2PKH output is available to pay the vote transaction".into(),
        ));
    }
    let wif_refs: Vec<&str> = v_wifs.iter().map(|wif| wif.as_str()).collect();
    let tx = vtorrent_wallet_service::build_governance_payment_with_auth_with_reserve(
        &payer_utxos,
        &stakeable,
        vote_script,
        &change_address,
        1,
        fee_rate,
        &wif_refs,
        witness,
    )
    .map_err(|error| {
        TauriError::NodeError(format!("P2PQCS governance vote build failed: {error}"))
    })?;
    let txid = hex::encode(tx.txid());
    {
        let chain = handle.rpc_state.chain.lock().await;
        let mut mempool = handle.rpc_state.mempool.lock().await;
        mempool
            .admit_with_chain_fee(&chain, tx.clone())
            .map_err(|error| {
                TauriError::NodeError(format!(
                    "Mempool rejected P2PQCS governance vote {txid}: {error}"
                ))
            })?;
    }
    if let Some(sender) = &handle.rpc_state.tx_submit {
        let _ = sender.try_send(tx);
    }
    crate::activity_journal::record_broadcast(state.inner(), &txid, "governance-vote", 0);
    tracing::info!(
        proposal = %proposal_id,
        voter = %spending_address.encode(),
        "P2PQCS cold-key governance vote submitted"
    );
    Ok(vtorrent_rpc::handlers::governance::SubmitVoteResponse {
        txid,
        proposal_id,
        choice,
    })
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
        expires_in_secs: None,
    };
    let response = vtorrent_rpc::handlers::wallet::create_payment_request(
        axum::extract::State(rpc),
        axum::Json(request),
    )
    .await?;
    Ok(response.0)
}

#[tauri::command]
pub fn parse_payment_uri(
    uri: String,
) -> Result<vtorrent_rpc::payment_requests::ParsePaymentUriResp> {
    let parsed = vtorrent_core::payment_uri::PaymentUri::parse(uri.trim())
        .map_err(|error| TauriError::InvalidInput(format!("invalid payment URI: {error}")))?;
    Ok(vtorrent_rpc::payment_requests::ParsePaymentUriResp {
        address: parsed.address,
        amount_sats: parsed.amount_sats,
        label: parsed.label,
        message: parsed.message,
        req: parsed.req,
    })
}

#[tauri::command]
pub async fn list_payment_requests(
    state: State<'_, AppState>,
) -> Result<Vec<vtorrent_rpc::payment_requests::StoredPaymentRequest>> {
    let guard = state.node.lock().await;
    let rpc = rpc_state(guard.as_ref())?;
    let response =
        vtorrent_rpc::payment_requests::list_payment_requests(axum::extract::State(rpc)).await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tauri::Manager;
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::chain::Chain;
    use vtorrent_node::consensus::{compute_stake_modifier, COIN};
    use vtorrent_node::genesis::GENESIS_BITS;
    use vtorrent_node::governance::{ParamId, PqSignedVote, Proposal, ProposalRecord, VoteLock};
    use vtorrent_node::mempool::Mempool;
    use vtorrent_rpc::state::AppState as RpcAppState;
    use vtorrent_wallet::wallet::Wallet;

    fn wallet_dir(tag: &str) -> std::path::PathBuf {
        tempfile::TempDir::new()
            .unwrap()
            .keep()
            .join(format!("vtr-tauri-{tag}"))
    }

    fn coinbase(script_pubkey: Vec<u8>, value: u64, height: u32) -> Transaction {
        Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0; 32],
                prev_vout: u32::MAX,
                script_sig: vec![height as u8],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value,
                script_pubkey,
            }],
            lock_time: height,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }
    }

    fn block(
        prev_hash: [u8; 32],
        prev_modifier: u64,
        _height: u32,
        timestamp: u32,
        nonce: u32,
        transactions: Vec<Transaction>,
    ) -> Block {
        let mut block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: prev_hash,
                merkle_root: [0; 32],
                utxo_root: [0; 32],
                timestamp,
                bits: GENESIS_BITS,
                nonce,
                stake_modifier: compute_stake_modifier(prev_modifier, &prev_hash),
            },
            transactions,
        };
        block.header.merkle_root = block.compute_merkle_root();
        block
    }

    fn proposal_record(created_height: u32, voting_end: u32) -> ProposalRecord {
        ProposalRecord {
            proposal: Proposal {
                param: ParamId::TargetBlockTime,
                new_value: 30,
                activation_height: 100,
                voting_end,
                deposit: 100 * COIN,
            },
            created_height,
            yes: 0,
            no: 0,
            abstain: 0,
            decided: false,
            passed: false,
            applied: false,
            activation_failed: false,
            quorum_supply: 2_000 * COIN,
            voted_outpoints: std::collections::BTreeSet::new(),
        }
    }

    async fn pqcs_vote_setup(
        state: &AppState,
    ) -> (
        String,
        String,
        [u8; 8],
        vtorrent_pq::PqKeypair,
        vtorrent_node::chain::Utxo,
        vtorrent_node::governance::OutPoint,
    ) {
        let dir = wallet_dir("pqcs-vote");
        std::fs::create_dir_all(&dir).unwrap();
        *state.wallet_path.lock().unwrap() = Some(dir.join("wallet.vtr"));
        let wallet = Wallet::create("pw").unwrap();
        let default_address = wallet.default_address().unwrap().to_string();
        *state.wallet.lock().unwrap() = Some(wallet);

        let cold = vtorrent_wallet::wallet::generate_pq_cold_stake_keys(0, None).unwrap();
        let path = dir.join("spending-key");
        vtorrent_wallet::pq_cold_stake_export::export_pq_spending_key(
            &path,
            cold.spending_seed.as_str(),
            &cold.spending_address,
            &cold.staking_address,
            0,
            "file-pass",
        )
        .unwrap();
        let spending_address = vtorrent_pq::PqAddress::parse(&cold.spending_address).unwrap();

        let now = vtorrent_core::time::now_secs() as u32;
        let timestamp = now - 100_000;
        let mut chain = Chain::new_regtest().unwrap();
        let genesis = chain.best_hash().unwrap();
        let v_script = vtorrent_wallet::tx_builder::p2pkh_script_pubkey(&default_address).unwrap();
        // A second contract with the same cold key but a different hot key and
        // a larger value. The command must vote with the export's contract, not
        // the largest contract sharing the spending key.
        let other_hot = vtorrent_pq::PqKeypair::from_seed([0x55u8; 32]);
        let other_script = vtorrent_script::standard::build_p2pqcs(
            &other_hot.address().hash,
            &spending_address.hash,
            0,
        )
        .unwrap()
        .as_bytes()
        .to_vec();
        let funding = block(
            genesis,
            0,
            1,
            timestamp,
            1,
            vec![Transaction {
                version: 1,
                tx_type: TxType::Coinbase,
                inputs: vec![TxInput {
                    prev_txid: [0; 32],
                    prev_vout: u32::MAX,
                    script_sig: vec![1],
                    sequence: u32::MAX,
                }],
                outputs: vec![
                    TxOutput {
                        value: 3_000 * COIN,
                        script_pubkey: other_script,
                    },
                    TxOutput {
                        value: 10 * COIN,
                        script_pubkey: v_script.clone(),
                    },
                ],
                lock_time: 1,
                claim_address: None,
                claim_signature: None,
                auth: Vec::new(),
            }],
        );
        chain.add_block(funding).unwrap();
        let pid = [0x33u8; 8];
        let mut prev_hash = chain.best_hash().unwrap();
        let mut prev_modifier = chain.get_block(&prev_hash).unwrap().header.stake_modifier;
        for height in 2..=120 {
            let next = block(
                prev_hash,
                prev_modifier,
                height,
                timestamp + height,
                height,
                vec![coinbase(v_script.clone(), 1_000_000, height)],
            );
            chain.add_block(next).unwrap();
            prev_hash = chain.best_hash().unwrap();
            prev_modifier = chain.get_block(&prev_hash).unwrap().header.stake_modifier;
        }
        chain
            .governance
            .proposals
            .insert(pid, proposal_record(120, 200));
        let locked_origin: vtorrent_node::governance::OutPoint = ([0x77u8; 32], 7);
        let next_hash = chain.best_hash().unwrap();
        let next_modifier = chain.get_block(&next_hash).unwrap().header.stake_modifier;
        let successor_block = block(
            next_hash,
            next_modifier,
            121,
            timestamp + 121,
            121,
            vec![coinbase(cold.script_pubkey.clone(), 2_000 * COIN, 121)],
        );
        chain.add_block(successor_block).unwrap();
        let pqcs_utxo = chain
            .get_utxos_for_script(&cold.script_pubkey)
            .into_iter()
            .find(|utxo| utxo.height == 121)
            .cloned()
            .expect("locked successor");
        chain.governance.locked_utxos.insert(
            (pqcs_utxo.txid, pqcs_utxo.vout),
            VoteLock {
                txid: pqcs_utxo.txid,
                vout: pqcs_utxo.vout,
                unlock_height: 200,
                voter: spending_address.encode(),
                proposal_id: pid,
                voting_origin: locked_origin,
                voting_value: pqcs_utxo.value,
                voting_origin_height: 1,
            },
        );

        let chain = Arc::new(tokio::sync::Mutex::new(chain));
        let mempool = Arc::new(tokio::sync::Mutex::new(Mempool::new(10_000)));
        let mut rpc = RpcAppState::new_with_shared(chain, mempool);
        let (sender, _submitted) = tokio::sync::mpsc::channel(4);
        rpc.tx_submit = Some(sender);
        *rpc.wallet_unlock_expiry.write().await = Some(0);
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-regtest".to_string(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });

        let spending_seed = cold.spending_seed.to_string();
        (
            path.display().to_string(),
            spending_seed.clone(),
            pid,
            vtorrent_pq::PqKeypair::from_seed(
                hex::decode(&spending_seed).unwrap().try_into().unwrap(),
            ),
            pqcs_utxo,
            locked_origin,
        )
    }

    fn mock_app() -> tauri::App<tauri::test::MockRuntime> {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        app
    }

    #[tokio::test]
    async fn desktop_payment_requests_persist_beside_wallet_path() {
        let app = mock_app();
        let state = app.state::<AppState>();
        let dir = wallet_dir("payment-requests");
        std::fs::create_dir_all(&dir).unwrap();
        let wallet_path = dir.join("wallet.json");
        let address = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";

        let mut rpc = RpcAppState::new();
        rpc.wallet_path = Some(wallet_path.clone());
        *rpc.wallet_change_address.write().await = Some(address.to_string());
        let (stop, _stop_rx) = tokio::sync::watch::channel(false);
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-regtest".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop,
            tasks: Default::default(),
        });

        let created = create_payment_request(
            state.clone(),
            Some(5_000_000),
            Some("Rent".into()),
            None,
            None,
        )
        .await
        .unwrap();
        let request_id = created.request.id.clone();
        let file = wallet_path.with_file_name("payment_requests.json");
        assert!(file.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // A fresh RPC state pointing at the same wallet path reloads the sidecar.
        let mut restarted = RpcAppState::new();
        restarted.wallet_path = Some(wallet_path.clone());
        *restarted.wallet_change_address.write().await = Some(address.to_string());
        let (stop2, _stop_rx2) = tokio::sync::watch::channel(false);
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: restarted,
            network: "vtorrent-regtest".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: stop2,
            tasks: Default::default(),
        });
        let listed = list_payment_requests(state.clone()).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, request_id);
    }

    #[tokio::test]
    async fn submit_pqcs_governance_vote_builds_a_cold_key_vote() {
        let app = mock_app();
        let state = app.state::<AppState>();
        let (path, _seed, pid, cold, pqcs_utxo, locked_origin) =
            pqcs_vote_setup(state.inner()).await;
        let response = submit_pqcs_governance_vote(
            state.clone(),
            hex::encode(pid),
            "yes".into(),
            "pw".into(),
            None,
            path.clone(),
            "file-pass".into(),
        )
        .await
        .unwrap();
        assert_eq!(response.proposal_id, hex::encode(pid));
        assert_eq!(response.choice, "yes");

        let node = state.node.lock().await;
        let handle = node.as_ref().unwrap();
        let mempool = handle.rpc_state.mempool.lock().await;
        let txid: [u8; 32] = hex::decode(&response.txid).unwrap().try_into().unwrap();
        let tx = mempool.get_transaction(&txid).unwrap().clone();
        assert!(tx
            .auth
            .iter()
            .any(|witness| witness.public_key == cold.public_key_bytes()));
        assert!(tx
            .inputs
            .iter()
            .all(|input| (input.prev_txid, input.prev_vout) != (pqcs_utxo.txid, pqcs_utxo.vout)));
        let signed = tx
            .outputs
            .iter()
            .find_map(|output| {
                (output.script_pubkey.len() > 2 && output.script_pubkey[0] == 0x6a)
                    .then(|| PqSignedVote::decode(&output.script_pubkey[2..]))
                    .flatten()
            })
            .expect("vote OP_RETURN");
        assert_eq!(signed.outpoint, (pqcs_utxo.txid, pqcs_utxo.vout));
        drop(mempool);
        drop(node);

        let pending = submit_pqcs_governance_vote(
            state.clone(),
            hex::encode(pid),
            "yes".into(),
            "pw".into(),
            None,
            path.clone(),
            "file-pass".into(),
        )
        .await
        .unwrap_err();
        assert!(
            pending.to_string().contains("mempool"),
            "pending duplicate: {pending}"
        );

        let node = state.node.lock().await;
        let handle = node.as_ref().unwrap();
        let mut chain = handle.rpc_state.chain.lock().await;
        let previous = chain.best_hash().unwrap();
        let modifier = chain.get_block(&previous).unwrap().header.stake_modifier;
        let vote_height = chain.best_height() + 1;
        let vote_block = block(
            previous,
            modifier,
            vote_height,
            vtorrent_core::time::now_secs() as u32,
            vote_height,
            vec![
                coinbase(
                    vtorrent_wallet::tx_builder::p2pkh_script_pubkey(
                        "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh",
                    )
                    .unwrap(),
                    1,
                    vote_height,
                ),
                tx,
            ],
        );
        chain.add_block(vote_block).unwrap();
        assert_eq!(chain.governance.proposals[&pid].yes, pqcs_utxo.value);
        let lock = &chain.governance.locked_utxos[&(pqcs_utxo.txid, pqcs_utxo.vout)];
        assert_eq!(lock.voter, cold.address().encode());
        assert_eq!(lock.voting_origin, locked_origin);
        assert_eq!(lock.voting_origin_height, 1);
        drop(chain);
        drop(node);

        let error = submit_pqcs_governance_vote(
            state.clone(),
            hex::encode(pid),
            "yes".into(),
            "pw".into(),
            None,
            path,
            "file-pass".into(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("already voted"), "{error}");
    }

    #[tokio::test]
    async fn submit_pqcs_governance_vote_rejects_wrong_passphrases_and_closed_window() {
        let app = mock_app();
        let state = app.state::<AppState>();
        let (path, _seed, pid, _, _, _) = pqcs_vote_setup(state.inner()).await;
        assert!(
            std::path::Path::new(&path).exists(),
            "spending-key file missing at {path}"
        );
        let wrong_file = submit_pqcs_governance_vote(
            state.clone(),
            hex::encode(pid),
            "yes".into(),
            "pw".into(),
            None,
            path.clone(),
            "wrong-file".into(),
        )
        .await
        .unwrap_err();
        assert!(matches!(wrong_file, TauriError::Wallet(_)));
        let wrong_wallet = submit_pqcs_governance_vote(
            state.clone(),
            hex::encode(pid),
            "yes".into(),
            "wrong-wallet".into(),
            None,
            path.clone(),
            "file-pass".into(),
        )
        .await
        .unwrap_err();
        assert!(matches!(wrong_wallet, TauriError::Unauthorized(_)));

        let closed_pid = [0x44u8; 8];
        {
            let node = state.node.lock().await;
            let handle = node.as_ref().unwrap();
            let mut chain = handle.rpc_state.chain.lock().await;
            chain
                .governance
                .proposals
                .insert(closed_pid, proposal_record(2, 3));
        }
        let closed = submit_pqcs_governance_vote(
            state.clone(),
            hex::encode(closed_pid),
            "yes".into(),
            "pw".into(),
            None,
            path,
            "file-pass".into(),
        )
        .await
        .unwrap_err();
        assert!(closed.to_string().contains("closed"), "{closed}");
    }

    #[tokio::test]
    async fn submit_pqcs_governance_vote_requires_and_rejects_replayed_2fa() {
        let app = mock_app();
        let state = app.state::<AppState>();
        let (path, _seed, pid, _, _, _) = pqcs_vote_setup(state.inner()).await;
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

        let missing = submit_pqcs_governance_vote(
            state.clone(),
            hex::encode(pid),
            "yes".into(),
            "pw".into(),
            None,
            path.clone(),
            "file-pass".into(),
        )
        .await
        .unwrap_err();
        assert!(matches!(missing, TauriError::TwoFAFailed));

        let first = submit_pqcs_governance_vote(
            state.clone(),
            hex::encode(pid),
            "yes".into(),
            "pw".into(),
            Some(otp.clone()),
            path.clone(),
            "file-pass".into(),
        )
        .await
        .unwrap();
        let txid: [u8; 32] = hex::decode(&first.txid).unwrap().try_into().unwrap();
        {
            let node = state.node.lock().await;
            let handle = node.as_ref().unwrap();
            let mut mempool = handle.rpc_state.mempool.lock().await;
            mempool.remove_transaction(&txid);
        }
        let replay = submit_pqcs_governance_vote(
            state.clone(),
            hex::encode(pid),
            "yes".into(),
            "pw".into(),
            Some(otp),
            path,
            "file-pass".into(),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            replay,
            TauriError::TwoFAFailed | TauriError::Unauthorized(_)
        ));
    }
}
