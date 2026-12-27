//! Local `.vtr` name registry: OP_RETURN convention, deterministic resolver,
//! and registration/update transaction builders. No consensus changes.

use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use vtorrent_core::address::validate_p2pkh;
use vtorrent_node::block::Transaction;
use vtorrent_node::chain::Chain;

use crate::error::{RpcError, RpcResult};
use crate::state::AppState;

pub const NAME_SUFFIX: &str = ".vtr";
pub const FRESH_NAME_BLOCKS: u32 = 144;
const PREFIX: &[u8] = b"VTRN1";

const RESERVED: &[&str] = &[
    "vtr", "www", "admin", "support", "root", "seed", "seed1", "seed2", "seed3", "faucet",
    "explorer", "official",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NameRecord {
    pub name: String,
    pub address: String,
    pub owner: String,
    pub registered_height: u32,
    pub updated_height: u32,
    pub registration_txid: String,
    pub fresh: bool,
}

#[derive(Debug, Clone, Default)]
pub struct NameRegistry {
    pub tip: Option<[u8; 32]>,
    pub height: u32,
    pub entries: BTreeMap<String, NameRecord>,
}

pub fn normalize_name(raw: &str) -> RpcResult<String> {
    let trimmed = raw.trim();
    let mut lowered = trimmed.to_ascii_lowercase();
    if let Some(stripped) = lowered.strip_suffix(NAME_SUFFIX) {
        lowered = stripped.to_string();
    }
    if !(3..=32).contains(&lowered.len()) {
        return Err(RpcError::BadRequest(
            "name must be 3-32 characters (excluding .vtr)".into(),
        ));
    }
    let bytes = lowered.as_bytes();
    if !bytes
        .iter()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
    {
        return Err(RpcError::BadRequest(
            "name must use lowercase ASCII letters, digits, or hyphens".into(),
        ));
    }
    if bytes.first() == Some(&b'-') || bytes.last() == Some(&b'-') || lowered.contains("--") {
        return Err(RpcError::BadRequest(
            "name cannot start/end with a hyphen or contain '--'".into(),
        ));
    }
    if RESERVED.contains(&lowered.as_str()) {
        return Err(RpcError::BadRequest("name is reserved".into()));
    }
    Ok(lowered)
}

fn op_return_payload(script: &[u8]) -> Option<&[u8]> {
    if script.first() != Some(&0x6a) {
        return None;
    }
    let rest = &script[1..];
    let (len, header) = match *rest.first()? {
        0x00 => return (rest.len() == 1).then_some(&[]),
        1..=75 => (*rest.first()? as usize, 1),
        0x4c => (*rest.get(1)? as usize, 2),
        0x4d => (
            u16::from_le_bytes([*rest.get(1)?, *rest.get(2)?]) as usize,
            3,
        ),
        _ => return None,
    };
    if rest.len() != header + len {
        return None;
    }
    rest.get(header..header + len)
}

pub fn encode_registration(name: &str, address: &str) -> RpcResult<Vec<u8>> {
    let name = normalize_name(name)?;
    let address = validate_p2pkh(address)
        .map_err(|error| RpcError::BadRequest(format!("invalid address: {error}")))?;
    let mut payload = Vec::with_capacity(PREFIX.len() + 1 + name.len() + 21 + 1);
    payload.extend_from_slice(PREFIX);
    payload.push(name.len() as u8);
    payload.extend_from_slice(name.as_bytes());
    payload.push(address.version);
    payload.extend_from_slice(&address.hash);
    payload.push(0);
    Ok(payload)
}

fn decode_registration(payload: &[u8]) -> Option<(String, String)> {
    if !payload.starts_with(PREFIX) {
        return None;
    }
    let rest = &payload[PREFIX.len()..];
    let name_len = *rest.first()? as usize;
    if rest.len() != 1 + name_len + 21 + 1 {
        return None;
    }
    let name_bytes = rest.get(1..1 + name_len)?;
    let name = std::str::from_utf8(name_bytes).ok()?;
    if normalize_name(name).ok().as_deref() != Some(name) {
        return None;
    }
    let address_bytes = rest.get(1 + name_len..1 + name_len + 21)?;
    if *rest.get(1 + name_len + 21)? != 0 {
        return None;
    }
    let hash: [u8; 20] = address_bytes[1..21].try_into().ok()?;
    let address = vtorrent_core::address::Address {
        hash,
        version: address_bytes[0],
    };
    if address.version != vtorrent_core::network::legacy::PUBKEY_ADDRESS_PREFIX {
        return None;
    }
    Some((name.to_string(), address.to_string()))
}

fn tx_spends_from(chain: &Chain, tx: &Transaction, address: &str) -> RpcResult<bool> {
    if tx.tx_type == vtorrent_node::block::TxType::Coinbase {
        return Ok(false);
    }
    let Ok(address) = validate_p2pkh(address) else {
        return Ok(false);
    };
    let script = address.p2pkh_script_pubkey();
    let mut spends = false;
    for input in &tx.inputs {
        if input.prev_vout == u32::MAX {
            continue;
        }
        let (previous, _, _) = chain
            .get_transaction_owned(&input.prev_txid)
            .ok_or_else(|| {
                RpcError::Internal(
                    "name registry input history is unavailable; refusing partial resolution"
                        .into(),
                )
            })?;
        if !matches!(
            previous.outputs.get(input.prev_vout as usize),
            Some(output) if output.script_pubkey == script
        ) {
            continue;
        }
        spends = true;
    }
    Ok(spends)
}

pub fn build_registry(chain: &Chain) -> RpcResult<NameRegistry> {
    build_registry_from(chain, None)
}

fn build_registry_from(chain: &Chain, cached: Option<&NameRegistry>) -> RpcResult<NameRegistry> {
    let height = chain.best_height();
    let tip = chain.best_hash();
    let (start_height, mut entries) = match cached {
        Some(cached)
            if cached.height <= height
                && cached.tip.is_some_and(|cached_tip| {
                    chain.block_hash_at_height(cached.height) == Some(cached_tip)
                }) =>
        {
            (cached.height.saturating_add(1), cached.entries.clone())
        }
        _ => (0, BTreeMap::new()),
    };
    for block_height in start_height..=height {
        let block = chain
            .get_block_at_height_owned(block_height)
            .ok_or_else(|| {
                RpcError::Internal(format!(
                    "name registry block history is unavailable at height {block_height}"
                ))
            })?;
        for tx in &block.transactions {
            let txid = hex::encode(tx.txid());
            for output in &tx.outputs {
                let Some(payload) = op_return_payload(&output.script_pubkey) else {
                    continue;
                };
                let Some((name, address)) = decode_registration(payload) else {
                    continue;
                };
                match entries.get(&name) {
                    Some(existing) => {
                        if tx_spends_from(chain, tx, &existing.address)? {
                            let updated = NameRecord {
                                name: name.clone(),
                                address: address.clone(),
                                owner: address,
                                registered_height: existing.registered_height,
                                updated_height: block_height,
                                registration_txid: existing.registration_txid.clone(),
                                fresh: true,
                            };
                            entries.insert(name, updated);
                        }
                    }
                    None => {
                        if tx_spends_from(chain, tx, &address)? {
                            entries.insert(
                                name.clone(),
                                NameRecord {
                                    name,
                                    address: address.clone(),
                                    owner: address,
                                    registered_height: block_height,
                                    updated_height: block_height,
                                    registration_txid: txid.clone(),
                                    fresh: true,
                                },
                            );
                        }
                    }
                }
            }
        }
    }
    for record in entries.values_mut() {
        record.fresh = height.saturating_sub(record.updated_height) < FRESH_NAME_BLOCKS;
    }
    Ok(NameRegistry {
        tip,
        height,
        entries,
    })
}

pub async fn registry_for_state(state: &AppState) -> RpcResult<NameRegistry> {
    let chain = state.chain.lock().await;
    let cached = state.name_registry.read().await.clone();
    if cached.tip == chain.best_hash() && cached.height == chain.best_height() {
        return Ok(cached);
    }
    let registry = build_registry_from(&chain, Some(&cached))?;
    drop(chain);
    *state.name_registry.write().await = registry.clone();
    Ok(registry)
}

pub async fn resolve_name(state: &AppState, raw: &str) -> RpcResult<NameRecord> {
    let name = normalize_name(raw)?;
    registry_for_state(state)
        .await?
        .entries
        .get(&name)
        .cloned()
        .ok_or_else(|| RpcError::NotFound(format!("name {name}.vtr is not registered")))
}

/// GET /api/v1/names
pub async fn list_names(State(state): State<Arc<AppState>>) -> RpcResult<Json<Vec<NameRecord>>> {
    Ok(Json(
        registry_for_state(&state)
            .await?
            .entries
            .into_values()
            .collect(),
    ))
}

/// GET /api/v1/names/resolve/:name
pub async fn resolve_name_endpoint(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> RpcResult<Json<NameRecord>> {
    Ok(Json(resolve_name(&state, &name).await?))
}

#[derive(Debug, Deserialize)]
pub struct NameSubmissionRequest {
    pub name: String,
    #[serde(default)]
    pub address: Option<String>,
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct NameSubmissionResponse {
    pub txid: String,
    pub accepted: bool,
    pub relayed: bool,
    pub name: String,
    pub address: String,
}

async fn submit_name_tx(
    state: &AppState,
    req: NameSubmissionRequest,
    update: bool,
) -> RpcResult<Json<NameSubmissionResponse>> {
    crate::handlers::authorize_wallet_operation(state, &req.passphrase, req.otp_code.as_deref())
        .await?;
    let name = normalize_name(&req.name)?;
    let registry = registry_for_state(state).await?;
    let existing = registry.entries.get(&name);
    let default_primary = state.wallet_change_address.read().await.clone();
    let (spend_address, target_address) = if update {
        let existing = existing
            .ok_or_else(|| RpcError::BadRequest(format!("name {name}.vtr is not registered")))?;
        let target = match req
            .address
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
        {
            Some(address) => address.to_string(),
            None => existing.address.clone(),
        };
        validate_p2pkh(&target)
            .map_err(|error| RpcError::BadRequest(format!("invalid address: {error}")))?;
        (existing.address.clone(), target)
    } else {
        if existing.is_some() {
            return Err(RpcError::BadRequest(format!(
                "name {name}.vtr is already registered; use update"
            )));
        }
        let target = match req
            .address
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
        {
            Some(address) => address.to_string(),
            None => default_primary.ok_or_else(|| {
                RpcError::BadRequest(
                    "address is required when no primary wallet address exists".into(),
                )
            })?,
        };
        validate_p2pkh(&target)
            .map_err(|error| RpcError::BadRequest(format!("invalid address: {error}")))?;
        (target.clone(), target)
    };
    let key = crate::handlers::wallet::wallet_signing_key_for_v_address(state, &spend_address)
        .await
        .ok_or_else(|| {
            RpcError::Unauthorized(
                "The unlocked wallet does not control the name owner/target address".into(),
            )
        })?;
    let payload = encode_registration(&name, &target_address)?;
    let script = vtorrent_script::build_op_return(&payload)
        .map_err(|error| RpcError::BadRequest(error.to_string()))?
        .as_bytes()
        .to_vec();
    let (spendable, stakeable) =
        crate::handlers::spendable_and_stakeable(state, &spend_address).await;
    let fee_rate = state.mempool.lock().await.recommended_fee_rate().max(1);
    let tx = vtorrent_wallet_service::build_governance_payments_with_reserve(
        &spendable,
        &stakeable,
        &[(script, 1)],
        &spend_address,
        fee_rate,
        &[key.wif.as_str()],
    )
    .map_err(|error| RpcError::BadRequest(error.to_string()))?;
    let submitted = crate::handlers::blockchain::admit_and_relay(state, tx).await?;
    Ok(Json(NameSubmissionResponse {
        txid: submitted.txid,
        accepted: submitted.accepted,
        relayed: submitted.relayed,
        name,
        address: target_address,
    }))
}

/// POST /api/v1/names/register
pub async fn register_name(
    State(state): State<Arc<AppState>>,
    Json(req): Json<NameSubmissionRequest>,
) -> RpcResult<Json<NameSubmissionResponse>> {
    submit_name_tx(&state, req, false).await
}

/// POST /api/v1/names/update
pub async fn update_name(
    State(state): State<Arc<AppState>>,
    Json(req): Json<NameSubmissionRequest>,
) -> RpcResult<Json<NameSubmissionResponse>> {
    submit_name_tx(&state, req, true).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use vtorrent_core::keys::PrivateKey;

    fn identity(byte: u8) -> (String, String) {
        let key = PrivateKey::from_bytes([byte; 32], true).unwrap();
        let wif = key.to_wif(198);
        let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(
            &key.public_key().unwrap().serialize(),
        )
        .unwrap();
        (wif, address)
    }

    #[test]
    fn normalization_and_payload_roundtrip() {
        assert_eq!(normalize_name("Alice.VTR").unwrap(), "alice");
        assert!(normalize_name("alice--bob").is_err());
        assert!(normalize_name("-alice").is_err());
        assert!(normalize_name("al").is_err());
        assert!(normalize_name("admin").is_err());
        assert!(normalize_name("álice").is_err());
        let payload = encode_registration("alice", "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k").unwrap();
        assert_eq!(
            decode_registration(&payload).unwrap(),
            (
                "alice".to_string(),
                "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".to_string()
            )
        );
        let mut trailing = payload.clone();
        trailing.push(0);
        assert!(decode_registration(&trailing).is_none());
    }

    async fn mine_pending(state: &AppState, txid: [u8; 32]) {
        let tx = state
            .mempool
            .lock()
            .await
            .get_transaction(&txid)
            .unwrap()
            .clone();
        let mut chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        chain.mint_to_address(&identity(90).1, 1).unwrap();
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut mempool, &[0x51], 1).unwrap();
        mempool.remove_transaction(&txid);
        drop(mempool);
        drop(chain);
        assert_eq!(tx.txid(), txid);
    }

    #[tokio::test]
    async fn rpc_register_resolve_update_and_contact_name_roundtrip() {
        let (wif_a, address_a) = identity(51);
        let (_, address_b) = identity(52);
        let state = Arc::new(AppState::new());
        {
            let mut chain = state.chain.lock().await;
            *chain = Chain::new_regtest().unwrap();
            chain.mint_to_address(&address_a, 200_000_000).unwrap();
        }
        *state.wallet_wif.write().await = Some(zeroize::Zeroizing::new(wif_a));
        *state.wallet_change_address.write().await = Some(address_a.clone());
        *state.wallet_unlock_expiry.write().await = Some(0);
        let registered = register_name(
            State(state.clone()),
            Json(NameSubmissionRequest {
                name: "Alice.VTR".into(),
                address: None,
                passphrase: Default::default(),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(registered.name, "alice");
        let txid: [u8; 32] = hex::decode(&registered.txid).unwrap().try_into().unwrap();
        mine_pending(&state, txid).await;
        let resolved = resolve_name(&state, "alice.vtr").await.unwrap();
        assert_eq!(resolved.address, address_a);
        assert!(resolved.fresh);

        let updated = update_name(
            State(state.clone()),
            Json(NameSubmissionRequest {
                name: "alice".into(),
                address: Some(address_b.clone()),
                passphrase: Default::default(),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        let txid: [u8; 32] = hex::decode(&updated.txid).unwrap().try_into().unwrap();
        mine_pending(&state, txid).await;
        assert_eq!(
            resolve_name(&state, "alice.vtr").await.unwrap().address,
            address_b
        );

        let dir = tempfile::tempdir().unwrap();
        let mut contact_state = AppState::new();
        contact_state.wallet_path = Some(dir.path().join("wallet.json"));
        let contact = crate::handlers::wallet_meta::add_contact(
            State(Arc::new(contact_state)),
            Json(crate::handlers::wallet_meta::AddContactRequest {
                name: "Alice".into(),
                address: "Alice.VTR".into(),
                note: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(contact.address, "alice.vtr");
    }

    #[test]
    fn registry_resolves_registers_and_enforces_owner_updates() {
        let (wif_a, address_a) = identity(41);
        let (wif_b, address_b) = identity(42);
        let mut chain = Chain::new_regtest().unwrap();
        let minted = chain.mint_to_address(&address_a, 200_000_000).unwrap();
        let spendable = chain.get_utxos_for_address(&address_a);
        let payload = encode_registration("alice.vtr", &address_a).unwrap();
        let script = vtorrent_script::build_op_return(&payload)
            .unwrap()
            .as_bytes()
            .to_vec();
        let tx = vtorrent_wallet_service::build_governance_payments_with_reserve(
            &spendable,
            &Default::default(),
            &[(script, 1)],
            &address_a,
            1,
            &[wif_a.as_str()],
        )
        .unwrap();
        assert!(tx.inputs.iter().any(|i| i.prev_txid == minted));
        chain.mint_to_address(&identity(90).1, 1).unwrap();
        let mut mempool = vtorrent_node::mempool::Mempool::new(100);
        mempool.admit_with_chain_fee(&chain, tx.clone()).unwrap();
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut mempool, &[0x51], 1).unwrap();
        mempool.remove_transaction(&tx.txid());
        let registry = build_registry(&chain).unwrap();
        let record = registry.entries.get("alice").unwrap();
        assert_eq!(record.address, address_a);
        assert!(record.fresh);

        // Non-owner update is ignored by the resolver.
        chain.mint_to_address(&address_b, 200_000_000).unwrap();
        let b_utxos = chain.get_utxos_for_address(&address_b);
        if !b_utxos.is_empty() {
            let payload_b = encode_registration("alice", &address_b).unwrap();
            let script_b = vtorrent_script::build_op_return(&payload_b)
                .unwrap()
                .as_bytes()
                .to_vec();
            let bad = vtorrent_wallet_service::build_governance_payments_with_reserve(
                &b_utxos,
                &Default::default(),
                &[(script_b, 1)],
                &address_b,
                1,
                &[wif_b.as_str()],
            )
            .unwrap();
            chain.mint_to_address(&identity(90).1, 1).unwrap();
            mempool.admit_with_chain_fee(&chain, bad.clone()).unwrap();
            vtorrent_node::testnet::build_testnet_block(&mut chain, &mut mempool, &[0x51], 1)
                .unwrap();
            mempool.remove_transaction(&bad.txid());
            assert_eq!(
                build_registry(&chain)
                    .unwrap()
                    .entries
                    .get("alice")
                    .unwrap()
                    .address,
                address_a
            );
        }

        // Owner update succeeds.
        let utxos = chain.get_utxos_for_address(&address_a);
        let payload_up = encode_registration("alice", &address_b).unwrap();
        let script_up = vtorrent_script::build_op_return(&payload_up)
            .unwrap()
            .as_bytes()
            .to_vec();
        let update = vtorrent_wallet_service::build_governance_payments_with_reserve(
            &utxos,
            &Default::default(),
            &[(script_up, 1)],
            &address_a,
            1,
            &[wif_a.as_str()],
        )
        .unwrap();
        chain.mint_to_address(&identity(90).1, 1).unwrap();
        mempool
            .admit_with_chain_fee(&chain, update.clone())
            .unwrap();
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut mempool, &[0x51], 1).unwrap();
        mempool.remove_transaction(&update.txid());
        let updated = build_registry(&chain)
            .unwrap()
            .entries
            .remove("alice")
            .unwrap();
        assert_eq!(updated.address, address_b);
        assert!(updated.updated_height > updated.registered_height);
    }
}
