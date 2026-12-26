//! Governance: read-only proposals, votes, and current parameters.
//!
//! Reports the authoritative state maintained by consensus block application.

use axum::{extract::State, Json};
use serde::Serialize;
use std::sync::Arc;

use crate::error::{RpcError, RpcResult};
use crate::state::AppState;

#[derive(Debug, Serialize)]
pub struct ParamsResponse {
    pub pos_annual_rate_bps: u32,
    pub reward_age_cap: u64,
    pub max_stake_age: u64,
    pub min_stake_age: u64,
    pub min_stake_amount: u64,
    pub target_block_time: u64,
}

#[derive(Debug, Serialize)]
pub struct ProposalView {
    pub id: String,
    pub param: String,
    pub new_value: u64,
    pub activation_height: u32,
    pub voting_end: u32,
    pub created_height: u32,
    pub yes: u64,
    pub no: u64,
    pub abstain: u64,
    pub decided: bool,
    pub passed: bool,
    pub applied: bool,
    pub activation_failed: bool,
    pub quorum_supply: u64,
}

#[derive(Debug, Serialize)]
pub struct ProposalsResponse {
    pub tip_height: u64,
    pub proposals: Vec<ProposalView>,
}

/// GET /api/v1/governance/params
pub async fn get_governance_params(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<ParamsResponse>> {
    let p = state.chain.lock().await.params();
    Ok(Json(ParamsResponse {
        pos_annual_rate_bps: p.pos_annual_rate_bps,
        reward_age_cap: p.reward_age_cap,
        max_stake_age: p.max_stake_age,
        min_stake_age: p.min_stake_age,
        min_stake_amount: p.min_stake_amount,
        target_block_time: p.target_block_time,
    }))
}

/// GET /api/v1/governance/proposals
///
/// Returns accepted proposals and their authoritative vote tallies.
pub async fn get_governance_proposals(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<ProposalsResponse>> {
    let chain = state.chain.lock().await;
    let tip = chain.best_height();
    let mut proposals: Vec<ProposalView> = chain
        .governance
        .proposals
        .iter()
        .map(|(id, rec)| ProposalView {
            id: hex::encode(id),
            param: format!("{:?}", rec.proposal.param),
            new_value: rec.proposal.new_value,
            activation_height: rec.proposal.activation_height,
            voting_end: rec.proposal.voting_end,
            created_height: rec.created_height,
            yes: rec.yes,
            no: rec.no,
            abstain: rec.abstain,
            decided: rec.decided,
            passed: rec.passed,
            applied: rec.applied,
            activation_failed: rec.activation_failed,
            quorum_supply: rec.quorum_supply,
        })
        .collect();
    proposals.sort_by_key(|p| p.created_height);

    Ok(Json(ProposalsResponse {
        tip_height: tip as u64,
        proposals,
    }))
}

#[derive(Debug, Serialize)]
pub struct VoteLockView {
    pub txid: String,
    pub vout: u32,
    pub unlock_height: u32,
    pub voter: String,
    pub proposal_id: String,
    pub remaining_blocks: u32,
}

#[derive(Debug, Serialize)]
pub struct LocksResponse {
    pub tip_height: u64,
    pub locks: Vec<VoteLockView>,
}

/// GET /api/v1/governance/locks
///
/// Returns UTXOs currently locked by governance votes.
pub async fn get_governance_locks(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<LocksResponse>> {
    let chain = state.chain.lock().await;
    let tip = chain.best_height();
    let gov = &chain.governance;

    let locks: Vec<VoteLockView> = gov
        .locked_utxos
        .values()
        .filter(|l| tip < l.unlock_height)
        .map(|l| VoteLockView {
            txid: hex::encode(l.txid),
            vout: l.vout,
            unlock_height: l.unlock_height,
            voter: l.voter.clone(),
            proposal_id: hex::encode(l.proposal_id),
            remaining_blocks: l.unlock_height.saturating_sub(tip),
        })
        .collect();

    Ok(Json(LocksResponse {
        tip_height: tip as u64,
        locks,
    }))
}

#[derive(Debug, serde::Deserialize)]
pub struct SubmitProposalRequest {
    /// Parameter name, as returned by the proposals view: e.g. `TargetBlockTime`.
    pub param: String,
    pub new_value: u64,
    /// Voting window length in blocks.
    pub voting_blocks: u32,
    /// Delay between voting end and activation, in blocks.
    pub activation_delay_blocks: u32,
    pub passphrase: zeroize::Zeroizing<String>,
    pub otp_code: Option<String>,
    /// Optional owned V address selecting a primary or additional wallet key.
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SubmitProposalResponse {
    pub txid: String,
    pub proposal_id: String,
    pub voting_end: u32,
    pub activation_height: u32,
    pub deposit_satoshis: u64,
}

fn param_from_name(name: &str) -> Option<vtorrent_node::governance::ParamId> {
    use vtorrent_node::governance::ParamId;
    Some(match name {
        "PosAnnualRateBps" => ParamId::PosAnnualRateBps,
        "RewardAgeCap" => ParamId::RewardAgeCap,
        "MinStakeAge" => ParamId::MinStakeAge,
        "MaxStakeAge" => ParamId::MaxStakeAge,
        "MinStakeAmount" => ParamId::MinStakeAmount,
        "TargetBlockTime" => ParamId::TargetBlockTime,
        "StateRentExpiryBlocks" => ParamId::StateRentExpiryBlocks,
        _ => return None,
    })
}

/// POST /api/v1/governance/propose
///
/// Builds and submits a proposal transaction. The deposit is burned in the
/// OP_RETURN, so the caller must approve the spend with the wallet passphrase.
pub async fn submit_proposal(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SubmitProposalRequest>,
) -> RpcResult<Json<SubmitProposalResponse>> {
    use vtorrent_node::governance::{
        proposal_id_of, Proposal, MAX_ACTIVATION_DELAY, MAX_VOTING_BLOCKS, MIN_ACTIVATION_DELAY,
        MIN_PROPOSAL_DEPOSIT, MIN_VOTING_BLOCKS,
    };

    crate::handlers::authorize_wallet_operation(
        &state,
        req.passphrase.as_str(),
        req.otp_code.as_deref(),
    )
    .await?;
    let param = param_from_name(&req.param)
        .ok_or_else(|| RpcError::BadRequest(format!("Unknown parameter {}", req.param)))?;
    if !(MIN_VOTING_BLOCKS..=MAX_VOTING_BLOCKS).contains(&req.voting_blocks) {
        return Err(RpcError::BadRequest(format!(
            "voting_blocks must be within [{MIN_VOTING_BLOCKS}, {MAX_VOTING_BLOCKS}]"
        )));
    }
    if !(MIN_ACTIVATION_DELAY..=MAX_ACTIVATION_DELAY).contains(&req.activation_delay_blocks) {
        return Err(RpcError::BadRequest(format!(
            "activation_delay_blocks must be within [{MIN_ACTIVATION_DELAY}, {MAX_ACTIVATION_DELAY}]"
        )));
    }

    let height = {
        let chain = state.chain.lock().await;
        chain.best_height().saturating_add(1)
    };
    let requested_address = req
        .address
        .as_deref()
        .map(str::trim)
        .filter(|address| !address.is_empty());
    let (change_address, wif) = if let Some(address) = requested_address {
        let wif = crate::handlers::wallet::wallet_wif_for_address(&state, address)
            .await
            .ok_or_else(|| {
                RpcError::BadRequest("address is not owned by the unlocked wallet".into())
            })?;
        (address.to_string(), wif)
    } else {
        let change_address = state
            .wallet_change_address
            .read()
            .await
            .clone()
            .ok_or(RpcError::WalletLocked)?;
        let wif = state
            .wallet_wif
            .read()
            .await
            .clone()
            .ok_or(RpcError::WalletLocked)?;
        (change_address, wif)
    };
    let proposal = Proposal {
        param,
        new_value: req.new_value,
        voting_end: height.saturating_add(req.voting_blocks),
        activation_height: height
            .saturating_add(req.voting_blocks)
            .saturating_add(req.activation_delay_blocks),
        deposit: MIN_PROPOSAL_DEPOSIT,
    };
    let mut script = vtorrent_script::Script::new();
    script.push_opcode(0x6a);
    script
        .push_data(&proposal.encode())
        .map_err(|error| RpcError::BadRequest(error.to_string()))?;

    let (spendable, stakeable) =
        super::spendable_and_stakeable(state.as_ref(), &change_address).await;
    let tx = vtorrent_wallet_service::build_governance_payments_with_reserve(
        &spendable,
        &stakeable,
        &[(script.as_bytes().to_vec(), MIN_PROPOSAL_DEPOSIT)],
        &change_address,
        vtorrent_wallet::tx_builder::DEFAULT_FEE_RATE,
        &[wif.as_str()],
    )
    .map_err(|error| RpcError::BadRequest(error.to_string()))?;
    let txid = tx.txid();
    crate::swap_recovery::submit_vtr(&state, &tx).await?;
    let proposal_id = proposal_id_of(&proposal, height);
    Ok(Json(SubmitProposalResponse {
        txid: hex::encode(txid),
        proposal_id: hex::encode(proposal_id),
        voting_end: proposal.voting_end,
        activation_height: proposal.activation_height,
        deposit_satoshis: proposal.deposit,
    }))
}

#[derive(Debug, serde::Deserialize)]
pub struct SubmitVoteRequest {
    /// Proposal id as returned by the proposals view (16 hex characters).
    pub proposal_id: String,
    /// `yes`, `no`, or `abstain`.
    pub choice: String,
    pub passphrase: zeroize::Zeroizing<String>,
    pub otp_code: Option<String>,
    /// Optional owned V address selecting a primary or additional wallet key.
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SubmitVoteResponse {
    pub txid: String,
    pub proposal_id: String,
    pub choice: String,
}

/// POST /api/v1/governance/vote
pub async fn submit_vote(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SubmitVoteRequest>,
) -> RpcResult<Json<SubmitVoteResponse>> {
    use vtorrent_node::governance::{SignedVote, Vote, VoteChoice};

    crate::handlers::authorize_wallet_operation(
        &state,
        req.passphrase.as_str(),
        req.otp_code.as_deref(),
    )
    .await?;
    let id: [u8; 8] = hex::decode(&req.proposal_id)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| RpcError::BadRequest("proposal_id must be 16 hex characters".into()))?;
    let choice = match req.choice.to_ascii_lowercase().as_str() {
        "yes" => VoteChoice::Yes,
        "no" => VoteChoice::No,
        "abstain" => VoteChoice::Abstain,
        other => {
            return Err(RpcError::BadRequest(format!(
                "choice must be yes, no, or abstain (got {other})"
            )))
        }
    };
    let requested_address = req
        .address
        .as_deref()
        .map(str::trim)
        .filter(|address| !address.is_empty());
    let wif = if let Some(address) = requested_address {
        crate::handlers::wallet::wallet_wif_for_address(&state, address)
            .await
            .ok_or_else(|| {
                RpcError::BadRequest("address is not owned by the unlocked wallet".into())
            })?
    } else {
        state
            .wallet_wif
            .read()
            .await
            .clone()
            .ok_or(RpcError::WalletLocked)?
    };
    let key = vtorrent_core::keys::PrivateKey::from_wif(&wif)
        .map_err(|error| RpcError::BadRequest(error.to_string()))?;
    let (height, genesis, voter_utxos) = {
        let chain = state.chain.lock().await;
        let voter = key
            .public_key()
            .ok()
            .map(|pubkey| {
                vtorrent_core::address::Address::from_pubkey(
                    &pubkey,
                    key.is_compressed(),
                    vtorrent_core::network::mainnet::PUBKEY_ADDRESS_PREFIX,
                )
                .to_string()
            })
            .unwrap_or_default();
        (
            chain.best_height().saturating_add(1),
            chain.genesis_hash(),
            chain.get_utxos_for_address(&voter),
        )
    };
    let voter_utxo = voter_utxos
        .iter()
        .max_by_key(|utxo| utxo.value)
        .ok_or_else(|| RpcError::BadRequest("No spendable output for the voting key".into()))?;
    let secret = secp256k1::SecretKey::from_slice(key.as_bytes())
        .map_err(|_| RpcError::BadRequest("invalid voting key".into()))?;
    let vote = SignedVote::sign(
        Vote {
            proposal_id: id,
            choice,
        },
        (voter_utxo.txid, voter_utxo.vout),
        genesis,
        &secret,
    );
    let script = vote
        .script()
        .map_err(|error| RpcError::BadRequest(error.to_string()))?;
    let change_address = if let Some(address) = requested_address {
        address.to_string()
    } else {
        state
            .wallet_change_address
            .read()
            .await
            .clone()
            .ok_or(RpcError::WalletLocked)?
    };
    let (spendable, stakeable) =
        super::spendable_and_stakeable(state.as_ref(), &change_address).await;
    let tx = vtorrent_wallet_service::build_governance_payments_with_reserve(
        &spendable,
        &stakeable,
        &[(script.clone(), 1)],
        &change_address,
        vtorrent_wallet::tx_builder::DEFAULT_FEE_RATE,
        &[wif.as_str()],
    )
    .map_err(|error| RpcError::BadRequest(error.to_string()))?;
    let txid = tx.txid();
    crate::swap_recovery::submit_vtr(&state, &tx).await?;
    tracing::info!(height, proposal = %req.proposal_id, "Governance vote submitted");
    Ok(Json(SubmitVoteResponse {
        txid: hex::encode(txid),
        proposal_id: req.proposal_id,
        choice: req.choice,
    }))
}

#[cfg(test)]
mod tests {
    use vtorrent_node::governance::{Proposal, Vote};

    #[test]
    fn proposal_and_vote_decode_via_handler_types() {
        // Sanity: the handler's types round-trip through the node encoders.
        let p = Proposal {
            param: vtorrent_node::governance::ParamId::TargetBlockTime,
            new_value: 30,
            activation_height: 100,
            voting_end: 50,
            deposit: 0,
        };
        assert_eq!(Proposal::decode(&p.encode()), Some(p));
        let v = Vote {
            proposal_id: [1u8; 8],
            choice: vtorrent_node::governance::VoteChoice::Yes,
        };
        assert_eq!(Vote::decode(&v.encode()), Some(v));
    }
}
