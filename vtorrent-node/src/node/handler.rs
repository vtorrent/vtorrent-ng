// Lock order: chain → mempool — always acquire Chain before Mempool to avoid deadlock.
//! Extracted message handlers for the major P2P message types.
//!
//! Each function handles a single message command. They are kept as free
//! functions so they can be unit-tested independently and to keep
//! `handle_message` in `mod.rs` focused on the rate-limiting preamble
//! and small message arms.

use std::collections::HashMap;
use std::net::SocketAddr;

use vtorrent_p2p::{
    ban_manager::Misbehaviour,
    compact::{derive_siphash_keys, short_txid, CompactBlockDecodeError, CompactBlockDecoder},
    message::{
        decode_for_peer, encode_for_peer, BlockTxnMsg, CmpctBlockMsg, GetBlocksMsg, GetDataMsg,
        GetHeadersMsg, GetProofMsg, HeaderEntry, HeadersMsg, InvItem, InvMsg, InvType, NetMessage,
        OverlayAddrMsg, ProofMsg, MAX_PAYLOAD_SIZE, PROTOCOL_VERSION,
    },
};

use crate::{
    block::{Block, BlockHeader, Transaction},
    chain::BlockAcceptance,
    error::{NodeError, Result},
    events::NodeEvent,
};

use super::Node;

/// Maximum items per `getdata` request. Receivers reject anything larger as
/// misbehaviour, so requesters must chunk to this bound and responders must
/// never announce more than this per message.
pub(crate) const MAX_GETDATA_ITEMS: usize = 500;

/// Inclusive `(start, end)` height window holding at most `max_items` heights.
/// Responders must use this so bulk answers always fit the receiver caps.
pub(crate) fn capped_range(start_height: u32, tip_height: u32, max_items: u32) -> (u32, u32) {
    let end = tip_height.min(start_height.saturating_add(max_items).saturating_sub(1));
    (start_height, end)
}

/// Split inventory into `getdata`-sized chunks (`<= MAX_GETDATA_ITEMS` each)
///
/// so a large announcement (including from an unpatched peer) never trips
/// the receiver's oversize rejection.
pub(crate) fn chunk_getdata(items: Vec<InvItem>) -> Vec<Vec<InvItem>> {
    items
        .chunks(MAX_GETDATA_ITEMS)
        .map(|c| c.to_vec())
        .collect()
}

/// A syncing node must not announce every historical block it downloads.
/// The resulting `inv` burst reaches a peer's 500-message/10 s control budget
/// and gets the syncing node banned. Relay only near the network tip; the
/// 100-block lag still covers ordinary tip races and reorgs.
const RELAY_TIP_LAG: u32 = 100;

pub(crate) fn should_relay_block(block_height: u32, network_best_height: u32) -> bool {
    block_height.saturating_add(RELAY_TIP_LAG) >= network_best_height
}

/// Commands that may legitimately arrive in bulk. `getdata` is a sync request
/// whose responses are already bounded by the per-peer egress byte budget;
/// charging it to the small control budget bans honest catching-up peers.
pub(crate) fn is_bulk_data_command(command: &str) -> bool {
    matches!(command, "block" | "tx" | "notfound" | "getdata")
}

/// Whether a rate-limit breach should add ban points. Bootstrap seeds are
/// disconnected instead: a transient sync burst must not permanently isolate
/// the node from its only known entry points.
pub(crate) fn should_ban_rate_limit(addr: SocketAddr) -> bool {
    !vtorrent_p2p::peer_manager::is_bootstrap_seed(&addr.to_string(), addr.ip())
}

/// Whether a rate-limit window is over either its message or byte budget.
pub(crate) fn over_window_budget(count: u64, bytes: u64, max_count: u64, max_bytes: u64) -> bool {
    count > max_count || (max_bytes > 0 && bytes > max_bytes)
}

fn queue_orphan(
    node: &mut Node,
    block: Block,
    peer_addr: SocketAddr,
    peer_version: u32,
    size_bytes: usize,
) -> bool {
    let hash = block.hash();
    if node.orphan_blocks.contains_key(&hash) || size_bytes > super::MAX_ORPHAN_BYTES {
        return false;
    }

    while node.orphan_blocks.len() >= super::MAX_ORPHAN_BLOCKS
        || node.orphan_bytes.saturating_add(size_bytes) > super::MAX_ORPHAN_BYTES
    {
        let Some(oldest) = node.orphan_order.pop_front() else {
            break;
        };
        if let Some(removed) = node.orphan_blocks.remove(&oldest) {
            node.orphan_bytes = node.orphan_bytes.saturating_sub(removed.size_bytes);
            tracing::debug!(
                "Orphan pool full; evicting {} (remaining {})",
                hex::encode(oldest),
                node.orphan_blocks.len()
            );
        }
    }

    node.orphan_bytes = node.orphan_bytes.saturating_add(size_bytes);
    node.orphan_order.push_back(hash);
    node.orphan_blocks.insert(
        hash,
        super::OrphanBlock {
            block,
            peer_addr,
            peer_version,
            size_bytes,
        },
    );
    true
}

fn take_orphan_children(node: &mut Node, parent_hash: [u8; 32]) -> Vec<super::OrphanBlock> {
    let child_hashes: Vec<[u8; 32]> = node
        .orphan_blocks
        .iter()
        .filter_map(|(hash, orphan)| {
            (orphan.block.header.prev_block_hash == parent_hash).then_some(*hash)
        })
        .collect();
    if child_hashes.is_empty() {
        return Vec::new();
    }

    let child_set: std::collections::HashSet<[u8; 32]> = child_hashes.iter().copied().collect();
    node.orphan_order.retain(|hash| !child_set.contains(hash));
    child_hashes
        .into_iter()
        .filter_map(|hash| {
            let orphan = node.orphan_blocks.remove(&hash)?;
            node.orphan_bytes = node.orphan_bytes.saturating_sub(orphan.size_bytes);
            Some(orphan)
        })
        .collect()
}

async fn request_orphan_parent(
    node: &Node,
    peer_addr: SocketAddr,
    peer_version: u32,
    parent_hash: [u8; 32],
) {
    let payload = encode_for_peer(
        &GetDataMsg {
            items: vec![InvItem {
                inv_type: InvType::Block,
                hash: parent_hash,
            }],
        },
        peer_version,
    );
    node.peer_manager
        .send_to(peer_addr, NetMessage::new("getdata", payload))
        .await;
}

fn reconstruct_compact_block(compact: &CmpctBlockMsg, transactions: Vec<Transaction>) -> Block {
    Block {
        header: BlockHeader {
            version: compact.version,
            prev_block_hash: compact.prev_block_hash,
            merkle_root: compact.merkle_root,
            utxo_root: compact.utxo_root,
            timestamp: compact.timestamp,
            bits: compact.bits,
            nonce: compact.nonce,
            stake_modifier: compact.stake_modifier,
        },
        transactions,
    }
}

/// Handle an `inv` message — announce inventory to the peer manager.
pub(crate) async fn handle_inv(
    node: &mut Node,
    peer_addr: SocketAddr,
    msg: &NetMessage,
    peer_version: u32,
) -> Result<()> {
    if let Ok(inv) = decode_for_peer::<InvMsg>(&msg.payload, peer_version) {
        // Bound the inventory announcement: an unbounded list makes us issue
        // one getdata per unknown item, amplifying a peer's bandwidth into
        // full block/tx fetches (DoS vector).
        const MAX_INV_ITEMS: usize = 1_000;
        if inv.items.len() > MAX_INV_ITEMS {
            tracing::debug!(
                "inv from {} with {} items — rejecting (max {})",
                peer_addr,
                inv.items.len(),
                MAX_INV_ITEMS
            );
            node.peer_manager
                .record_misbehaviour(peer_addr, Misbehaviour::OversizedMessage)
                .await;
            return Ok(());
        }
        let mut want = Vec::new();
        // While initial sync is far behind the tip, the seed's new-block invs
        // point at the tip. Requesting them walks the parent chain backwards
        // one block at a time and starves the header sync; ignore block invs
        // until we are near the tip. Transactions still flow.
        let accept_block_invs = {
            let chain = node.chain.lock().await;
            should_relay_block(chain.best_height(), node.peer_manager.network_best_height())
        };
        for item in &inv.items {
            match item.inv_type {
                InvType::Block => {
                    if !accept_block_invs {
                        continue;
                    }
                    let chain = node.chain.lock().await;
                    if chain.get_header(&item.hash).is_none() {
                        want.push(item.clone());
                    }
                }
                InvType::Transaction => {
                    let mp = node.mempool.lock().await;
                    if mp.get_transaction(&item.hash).is_none() {
                        want.push(item.clone());
                    }
                }
                _ => {}
            }
        }
        if !want.is_empty() {
            for chunk in chunk_getdata(want) {
                let payload = encode_for_peer(
                    &vtorrent_p2p::message::GetDataMsg { items: chunk },
                    peer_version,
                );
                // Ask the announcer only. Broadcasting would let one oversized
                // or fake inventory make every connected peer send 500
                // not-found responses, tripping the control-message budget and
                // banning honest peers.
                node.peer_manager
                    .send_to(peer_addr, NetMessage::new("getdata", payload))
                    .await;
            }
        }
    }
    Ok(())
}

/// Handle a `block` message — validate, accept, and relay.
pub(crate) async fn handle_block(
    node: &mut Node,
    peer_addr: SocketAddr,
    msg: &NetMessage,
    peer_version: u32,
) -> Result<()> {
    match node.deserialize_block(&msg.payload) {
        Ok(block) => {
            let hash = block.hash();
            let parent_hash = block.header.prev_block_hash;
            let dependency_known = {
                let chain = node.chain.lock().await;
                // Headers are retained after a body is pruned. Treating a
                // pruned body as an unknown dependency causes an orphan/parent
                // request loop and eventually bans the honest serving peer.
                chain.get_header(&hash).is_some() || chain.get_header(&parent_hash).is_some()
            };
            if !dependency_known {
                let queued = queue_orphan(node, block, peer_addr, peer_version, msg.payload.len());
                tracing::info!(
                    hash = %hex::encode(hash),
                    parent = %hex::encode(parent_hash),
                    queued,
                    "Block parent unknown; requesting parent"
                );
                request_orphan_parent(node, peer_addr, peer_version, parent_hash).await;
                return Ok(());
            }
            let tx_count = block.transactions.len();
            let timestamp = block.header.timestamp;
            let size_bytes = serde_json::to_vec(&block).map(|v| v.len()).unwrap_or(0);
            let block_arc = std::sync::Arc::new(block);
            let mut chain = node.chain.lock().await;
            let acceptance = chain.add_block((*block_arc).clone());
            match &acceptance {
                Ok(BlockAcceptance::MainChain { utxos_removed, .. }) => {
                    let confirmed: Vec<_> =
                        block_arc.transactions.iter().map(|tx| tx.txid()).collect();
                    let syncing = chain.best_height() < node.peer_manager.network_best_height();
                    let mut pool = node.mempool.lock().await;
                    pool.observe_block(&block_arc, syncing, &confirmed);
                    pool.handle_confirmed_block(&confirmed, utxos_removed);
                }
                Ok(BlockAcceptance::Reorg {
                    rolled_back_txs, ..
                }) => {
                    node.mempool
                        .lock()
                        .await
                        .handle_reorg(&chain, rolled_back_txs);
                }
                _ => {}
            }
            drop(chain);
            match acceptance {
                Ok(acceptance) => {
                    let (should_relay, relay_height) = match acceptance {
                        BlockAcceptance::MainChain {
                            height,
                            utxos_added,
                            utxos_removed,
                            claimed_addresses,
                        } => {
                            node.peer_manager.note_peer_height(peer_addr, height);
                            tracing::info!(
                                "Accepted block {} at height {}",
                                hex::encode(hash),
                                height
                            );
                            node.emit(NodeEvent::NewBlock {
                                height,
                                hash,
                                tx_count,
                                timestamp,
                                size_bytes,
                                block: block_arc.clone(),
                                utxos_added,
                                utxos_removed,
                                claimed_addresses,
                            });
                            for tx in block_arc.transactions.iter() {
                                node.emit(NodeEvent::TxConfirmed {
                                    txid: tx.txid(),
                                    block_height: height,
                                    block_hash: hash,
                                });
                            }
                            if block_arc.header.is_pos()
                                && should_relay_block(
                                    height,
                                    node.peer_manager.network_best_height(),
                                )
                            {
                                node.request_stake_proof(hash, height, peer_addr, peer_version)
                                    .await;
                            }
                            (true, Some(height))
                        }
                        BlockAcceptance::Reorg {
                            old_tip,
                            new_tip,
                            depth,
                            rolled_back_txs: _,
                            rolled_back_blocks,
                            applied_fork_blocks,
                        } => {
                            tracing::warn!(
                                "Reorg depth {}: {} -> {}",
                                depth,
                                hex::encode(old_tip),
                                hex::encode(new_tip)
                            );
                            let network_height = node.peer_manager.network_best_height();
                            for fork in &applied_fork_blocks {
                                if fork.block.header.is_pos()
                                    && should_relay_block(fork.height, network_height)
                                {
                                    node.request_stake_proof(
                                        fork.block.hash(),
                                        fork.height,
                                        peer_addr,
                                        peer_version,
                                    )
                                    .await;
                                }
                            }
                            let applied_top = applied_fork_blocks.last().map(|fork| fork.height);
                            if let Some(top) = applied_top {
                                node.peer_manager.note_peer_height(peer_addr, top);
                            }
                            node.emit(NodeEvent::Reorg {
                                old_tip,
                                new_tip,
                                depth,
                                rolled_back_blocks,
                                applied_fork_blocks,
                            });
                            (true, applied_top)
                        }
                        BlockAcceptance::Fork { fork_tip } => {
                            tracing::debug!("Fork block {} stored", hex::encode(fork_tip));
                            // Fork storage performs only stateless validation.
                            // Relaying every stateless-valid fork would let one
                            // peer turn a cheap fork stream into an inv flood and
                            // get this node banned by its peers. Competing tips
                            // are discovered through equal-height getheaders.
                            (false, None)
                        }
                        BlockAcceptance::Duplicate => (false, None),
                    };
                    // Backpressure: do not accept the next block until the
                    // event bridge has persisted this height (or reorg top).
                    // Without this, a fast sync can outrun the store, prune the
                    // tail before reconciliation, and restart far behind.
                    if let (Some(barrier), Some(height)) =
                        (&node.config.persistence_barrier, relay_height)
                    {
                        if !barrier
                            .wait_for(height, std::time::Duration::from_secs(30))
                            .await
                        {
                            tracing::warn!(
                                "Block store persistence barrier timed out at height {}",
                                height
                            );
                        }
                    }
                    // A syncing node must not relay its historical downloads:
                    // the inv burst trips a peer's control-message budget and
                    // bans the syncing node. Keep relaying once near the tip.
                    let should_relay = should_relay
                        && relay_height.is_none_or(|height| {
                            should_relay_block(height, node.peer_manager.network_best_height())
                        });
                    if should_relay {
                        let inv_msg = InvMsg {
                            items: vec![InvItem {
                                inv_type: InvType::Block,
                                hash,
                            }],
                        };
                        let payload = encode_for_peer(&inv_msg, peer_version);
                        node.peer_manager
                            .broadcast_except(peer_addr, NetMessage::new("inv", payload))
                            .await;
                    }
                    for orphan in take_orphan_children(node, hash) {
                        let payload =
                            node.serialize_block_for_peer(&orphan.block, orphan.peer_version);
                        let child_msg = NetMessage::new("block", payload);
                        Box::pin(handle_block(
                            node,
                            orphan.peer_addr,
                            &child_msg,
                            orphan.peer_version,
                        ))
                        .await?;
                    }
                    if node.sync_window.is_some_and(|(end, _)| end == hash) {
                        node.sync_window = None;
                        node.request_next_window().await;
                    }
                }
                Err(e) => {
                    tracing::warn!("Rejected block from {}: {}", peer_addr, e);
                    if matches!(e, NodeError::BlockPolicyRejected(_)) {
                        // The block may be perfectly valid on another branch;
                        // it conflicts with our local checkpoint policy only.
                        return Ok(());
                    }
                    node.peer_manager
                        .ban_peer_with_duration(
                            peer_addr,
                            std::time::Duration::from_secs(3600),
                            format!("Invalid block: {}", e),
                        )
                        .await;
                }
            }
        }
        Err(e) => {
            tracing::warn!("Failed to deserialize block from {}: {}", peer_addr, e);
            node.peer_manager
                .record_misbehaviour(peer_addr, Misbehaviour::MalformedMessage)
                .await;
        }
    }
    Ok(())
}

/// Handle a `tx` message — validate fee and add to mempool.
pub(crate) async fn handle_tx(
    node: &mut Node,
    peer_addr: SocketAddr,
    msg: &NetMessage,
    peer_version: u32,
) -> Result<()> {
    match node.deserialize_tx(&msg.payload) {
        Ok(tx) => {
            let chain = node.chain.lock().await;
            let mut mp = node.mempool.lock().await;
            let result = mp.admit_with_chain_fee(&chain, tx.clone());
            drop(mp);
            drop(chain);
            match result {
                Ok(fee) => {
                    let txid = tx.txid();
                    let size_bytes = tx.serialized_size();
                    tracing::debug!("Accepted tx {}", hex::encode(txid));
                    node.emit(NodeEvent::TxUnconfirmed {
                        txid,
                        fee_sats: fee,
                        size_bytes,
                    });
                    let inv_msg = InvMsg {
                        items: vec![InvItem {
                            inv_type: InvType::Transaction,
                            hash: txid,
                        }],
                    };
                    let payload = encode_for_peer(&inv_msg, peer_version);
                    node.peer_manager
                        .broadcast_except(peer_addr, NetMessage::new("inv", payload))
                        .await;
                }
                Err(NodeError::PolicyRejected(_)) => {
                    tracing::debug!("Rejected tx by policy");
                }
                Err(e) => {
                    tracing::debug!("Rejected tx: {}", e);
                    node.peer_manager
                        .record_misbehaviour(peer_addr, Misbehaviour::InvalidTransaction)
                        .await;
                }
            }
        }
        Err(e) => {
            tracing::warn!("Failed to deserialize tx from {}: {}", peer_addr, e);
            node.peer_manager
                .record_misbehaviour(peer_addr, Misbehaviour::MalformedMessage)
                .await;
        }
    }
    Ok(())
}

/// Handle a `getblocks` message — respond with inventory hashes.
pub(crate) async fn handle_getblocks(
    node: &mut Node,
    peer_addr: SocketAddr,
    msg: &NetMessage,
    peer_version: u32,
) -> Result<()> {
    if let Ok(req) = decode_for_peer::<GetBlocksMsg>(&msg.payload, peer_version) {
        const MAX_LOCATOR_HASHES: usize = 64;
        if req.block_locator_hashes.len() > MAX_LOCATOR_HASHES {
            tracing::debug!(
                "getblocks from {} with {} locator hashes — rejecting",
                peer_addr,
                req.block_locator_hashes.len()
            );
            node.peer_manager
                .record_misbehaviour(peer_addr, Misbehaviour::MalformedMessage)
                .await;
        } else {
            let chain = node.chain.lock().await;
            let our_height = chain.best_height();

            let locator: std::collections::HashSet<[u8; 32]> =
                req.block_locator_hashes.iter().copied().collect();
            let mut start_height = 1u32;
            let scan_floor = our_height.saturating_sub(10_000).max(1);
            for h in (scan_floor..=our_height).rev() {
                if let Some(b) = chain.get_block_at_height(h) {
                    if locator.contains(&b.hash()) {
                        start_height = h + 1;
                        break;
                    }
                }
            }

            let mut items = Vec::new();
            let (from, to) = capped_range(start_height, our_height, MAX_GETDATA_ITEMS as u32);
            for h in from..=to {
                if let Some(block) = chain.get_block_at_height(h) {
                    items.push(InvItem {
                        inv_type: InvType::Block,
                        hash: block.hash(),
                    });
                }
            }

            if !items.is_empty() {
                let inv_msg = InvMsg { items };
                let payload = encode_for_peer(&inv_msg, peer_version);
                drop(chain);
                node.peer_manager
                    .send_to(peer_addr, NetMessage::new("inv", payload))
                    .await;
            }
        }
    }
    Ok(())
}

/// Handle a `cmpctblock` message — reconstruct full block from compact representation.
pub(crate) async fn handle_cmpctblock(
    node: &mut Node,
    peer_addr: SocketAddr,
    msg: &NetMessage,
) -> Result<()> {
    if let Ok(cmpct) = serde_json::from_slice::<CmpctBlockMsg>(&msg.payload) {
        let mut header_bytes = Vec::with_capacity(120);
        header_bytes.extend_from_slice(&cmpct.version.to_le_bytes());
        header_bytes.extend_from_slice(&cmpct.prev_block_hash);
        header_bytes.extend_from_slice(&cmpct.merkle_root);
        header_bytes.extend_from_slice(&cmpct.utxo_root);
        header_bytes.extend_from_slice(&cmpct.timestamp.to_le_bytes());
        header_bytes.extend_from_slice(&cmpct.bits.to_le_bytes());
        header_bytes.extend_from_slice(&cmpct.nonce.to_le_bytes());
        header_bytes.extend_from_slice(&cmpct.stake_modifier.to_le_bytes());
        let (k0, k1) = derive_siphash_keys(&header_bytes, cmpct.siphash_nonce);

        let mempool_map = {
            let mp = node.mempool.lock().await;
            let entries = mp.get_entries();
            let mut map = std::collections::HashMap::new();
            for entry in entries {
                let txid = entry.tx.txid();
                let sid = short_txid(&txid, k0, k1);
                if let Ok(bytes) = serde_json::to_vec(&entry.tx) {
                    map.insert(sid, bytes);
                }
            }
            map
        };

        match CompactBlockDecoder::decode(&cmpct, &mempool_map) {
            Ok(tx_bytes_list) => {
                let mut txs: Vec<Transaction> = Vec::new();
                let mut all_ok = true;
                for bytes in &tx_bytes_list {
                    match serde_json::from_slice::<Transaction>(bytes) {
                        Ok(tx) => txs.push(tx),
                        Err(e) => {
                            tracing::warn!(
                                "cmpctblock: failed to decode tx from {}: {}",
                                peer_addr,
                                e
                            );
                            all_ok = false;
                            break;
                        }
                    }
                }
                if all_ok {
                    let block = reconstruct_compact_block(&cmpct, txs);
                    let peer_version = node
                        .peer_versions
                        .get(&peer_addr)
                        .copied()
                        .unwrap_or(PROTOCOL_VERSION);
                    let payload = node.serialize_block_for_peer(&block, peer_version);
                    handle_block(
                        node,
                        peer_addr,
                        &NetMessage::new("block", payload),
                        peer_version,
                    )
                    .await?;
                }
            }
            Err(CompactBlockDecodeError::MissingTransactions(missing_indexes)) => {
                tracing::debug!(
                    "cmpctblock: {} missing txs from {}, requesting the full block",
                    missing_indexes.len(),
                    peer_addr
                );
                let block_hash = { reconstruct_compact_block(&cmpct, Vec::new()).hash() };
                let peer_version = node
                    .peer_versions
                    .get(&peer_addr)
                    .copied()
                    .unwrap_or(PROTOCOL_VERSION);
                let req = InvMsg {
                    items: vec![InvItem {
                        inv_type: InvType::Block,
                        hash: block_hash,
                    }],
                };
                let payload = encode_for_peer(&req, peer_version);
                node.peer_manager
                    .send_to(peer_addr, NetMessage::new("getdata", payload))
                    .await;
                // Full-block relay is the supported path. Do not retain a
                // pending compact block waiting for a blocktxn that may not fit
                // the wire limit for a 2 MB PQ block.
            }
            Err(CompactBlockDecodeError::TooManyTransactions) => {
                tracing::warn!(
                    "cmpctblock: rejecting block with too many transactions from {}",
                    peer_addr
                );
            }
            Err(CompactBlockDecodeError::DuplicateShortId) => {
                tracing::warn!(
                    "cmpctblock: duplicate short IDs from {} — protocol violation",
                    peer_addr
                );
                node.peer_manager
                    .record_misbehaviour(peer_addr, Misbehaviour::MalformedMessage)
                    .await;
            }
            Err(CompactBlockDecodeError::InvalidPrefilledIndex) => {
                tracing::warn!("cmpctblock: invalid prefilled index from {}", peer_addr);
                let _ = node
                    .peer_manager
                    .record_misbehaviour(
                        peer_addr,
                        vtorrent_p2p::ban_manager::Misbehaviour::MalformedMessage,
                    )
                    .await;
            }
        }
    }
    Ok(())
}

/// Maximum transaction indexes served from one `getblocktxn` request.
const MAX_BLOCKTXN_INDEXES: usize = 500;
/// Maximum serialized transaction bytes in one `blocktxn` response.
const MAX_BLOCKTXN_BYTES: usize = 4 * 1024 * 1024;

/// Select and serialize requested block transactions with a hard cap.
///
/// Duplicate and out-of-range indexes are ignored. The caller must not hold
/// the chain lock while this runs.
fn select_blocktxn_transactions(block: &Block, indexes: &[u16]) -> Vec<Vec<u8>> {
    let mut seen = std::collections::HashSet::new();
    let mut total = 0usize;
    let mut txs = Vec::new();
    for &idx in indexes.iter().take(MAX_BLOCKTXN_INDEXES) {
        let idx = idx as usize;
        if idx >= block.transactions.len() || !seen.insert(idx) {
            continue;
        }
        let Ok(bytes) = serde_json::to_vec(&block.transactions[idx]) else {
            continue;
        };
        if total.saturating_add(bytes.len()) > MAX_BLOCKTXN_BYTES {
            break;
        }
        total += bytes.len();
        txs.push(bytes);
    }
    txs
}

/// Serialize a `blocktxn` response only when the final wire payload fits.
///
/// The inner transaction budget is not enough: JSON encodes each transaction
/// byte as a decimal number, so the outer message can exceed the P2P frame
/// limit even when the sum of inner JSON lengths is below it.
fn blocktxn_payload(block: &Block, hash: [u8; 32], indexes: &[u16]) -> Option<Vec<u8>> {
    let txs = select_blocktxn_transactions(block, indexes);
    let payload = serde_json::to_vec(&BlockTxnMsg {
        block_hash: hash,
        transactions: txs,
    })
    .ok()?;
    (payload.len() <= MAX_PAYLOAD_SIZE as usize).then_some(payload)
}

/// Handle a `getblocktxn` message — serve requested transactions from a block.
pub(crate) async fn handle_getblocktxn(
    node: &mut Node,
    peer_addr: SocketAddr,
    msg: &NetMessage,
    peer_version: u32,
) -> Result<()> {
    if let Ok(req) = serde_json::from_slice::<BlockTxnReq>(&msg.payload) {
        // Clone the block under the lock, then serialize outside it. A peer
        // can request hundreds of duplicate indexes; holding the chain lock
        // through serialization would stall block processing.
        let block = {
            let chain = node.chain.lock().await;
            chain.get_block_owned(&req.block_hash)
        };
        if let Some(block) = block {
            if let Some(payload) = blocktxn_payload(&block, req.block_hash, &req.indexes) {
                node.peer_manager
                    .send_to(peer_addr, NetMessage::new("blocktxn", payload))
                    .await;
            } else {
                // The response cannot fit the wire limit. Tell the requester
                // the compact-block transaction set is unavailable so it can
                // fall back to a full block instead of waiting for a frame
                // that would be rejected by the receiver.
                let nf = encode_for_peer(
                    &InvMsg {
                        items: vec![InvItem {
                            inv_type: InvType::Block,
                            hash: req.block_hash,
                        }],
                    },
                    peer_version,
                );
                node.peer_manager
                    .send_to(peer_addr, NetMessage::new("notfound", nf))
                    .await;
            }
        }
    }
    Ok(())
}

/// Handle a `blocktxn` message — complete a pending compact block reconstruction.
pub(crate) async fn handle_blocktxn(
    node: &mut Node,
    peer_addr: SocketAddr,
    msg: &NetMessage,
) -> Result<()> {
    if let Ok(resp) = serde_json::from_slice::<BlockTxnMsg>(&msg.payload) {
        let Some(pending) = node.pending_compact_blocks.remove(&resp.block_hash) else {
            tracing::debug!(
                "blocktxn: no pending compact block for {} from {}",
                hex::encode(resp.block_hash),
                peer_addr
            );
            return Ok(());
        };
        tracing::debug!(
            "blocktxn: received {} txs for block {} from {}, completing reconstruction",
            resp.transactions.len(),
            hex::encode(resp.block_hash),
            peer_addr
        );

        let mut header_bytes = Vec::with_capacity(120);
        header_bytes.extend_from_slice(&pending.version.to_le_bytes());
        header_bytes.extend_from_slice(&pending.prev_block_hash);
        header_bytes.extend_from_slice(&pending.merkle_root);
        header_bytes.extend_from_slice(&pending.utxo_root);
        header_bytes.extend_from_slice(&pending.timestamp.to_le_bytes());
        header_bytes.extend_from_slice(&pending.bits.to_le_bytes());
        header_bytes.extend_from_slice(&pending.nonce.to_le_bytes());
        header_bytes.extend_from_slice(&pending.stake_modifier.to_le_bytes());
        let (k0, k1) = derive_siphash_keys(&header_bytes, pending.siphash_nonce);

        let mempool_map = {
            let mp = node.mempool.lock().await;
            let entries = mp.get_entries();
            let mut map = std::collections::HashMap::new();
            for entry in entries {
                let txid = entry.tx.txid();
                let sid = short_txid(&txid, k0, k1);
                if let Ok(bytes) = serde_json::to_vec(&entry.tx) {
                    map.insert(sid, bytes);
                }
            }
            map
        };
        // The blocktxn response lists transactions positionally in the order
        // they were requested. Recompute the requested (absolute) indexes the
        // same way the getblocktxn request was built, then map positions to
        // absolute indexes — decode_with_received looks up by absolute index.
        let requested_indexes: Vec<usize> = {
            match CompactBlockDecoder::decode_with_received(&pending, &mempool_map, &HashMap::new())
            {
                Err(CompactBlockDecodeError::MissingTransactions(indexes)) => {
                    indexes.into_iter().map(|i| i as usize).collect()
                }
                _ => {
                    tracing::debug!(
                        "blocktxn: pending block {} no longer missing txs",
                        hex::encode(resp.block_hash)
                    );
                    return Ok(());
                }
            }
        };
        let mut received_map = std::collections::HashMap::new();
        for (pos, tx_bytes) in resp.transactions.iter().enumerate() {
            if let Some(&abs_index) = requested_indexes.get(pos) {
                received_map.insert(abs_index, tx_bytes.clone());
            }
        }

        match CompactBlockDecoder::decode_with_received(&pending, &mempool_map, &received_map) {
            Ok(tx_bytes_list) => {
                let mut txs: Vec<Transaction> = Vec::new();
                let mut all_ok = true;
                for bytes in &tx_bytes_list {
                    match serde_json::from_slice::<Transaction>(bytes) {
                        Ok(tx) => txs.push(tx),
                        Err(e) => {
                            tracing::warn!(
                                "blocktxn: failed to decode tx from {}: {}",
                                peer_addr,
                                e
                            );
                            all_ok = false;
                            break;
                        }
                    }
                }
                if all_ok {
                    let block = reconstruct_compact_block(&pending, txs);
                    let peer_version = node
                        .peer_versions
                        .get(&peer_addr)
                        .copied()
                        .unwrap_or(PROTOCOL_VERSION);
                    let payload = node.serialize_block_for_peer(&block, peer_version);
                    handle_block(
                        node,
                        peer_addr,
                        &NetMessage::new("block", payload),
                        peer_version,
                    )
                    .await?;
                }
            }
            Err(e) => {
                tracing::warn!(
                    "blocktxn: failed to complete block from {}: {:?}",
                    peer_addr,
                    e
                );
            }
        }
    }
    Ok(())
}

/// Per-peer `getdata` egress budget for one window.
///
/// A 500-item request is tiny on the wire but can ask for hundreds of blocks.
/// Loopback peers are budgeted per connection so a local regtest fleet is not
/// throttled as one IP; public peers are budgeted per IP so reconnect churn
/// cannot mint a fresh budget.
pub(crate) const GETDATA_BYTE_BUDGET: u64 = 256 * 1024 * 1024;
const GETDATA_BUDGET_WINDOW: std::time::Duration = std::time::Duration::from_secs(3600);

pub(crate) fn egress_budget_key(peer_addr: SocketAddr) -> SocketAddr {
    if peer_addr.ip().is_loopback() {
        peer_addr
    } else {
        SocketAddr::new(peer_addr.ip(), 0)
    }
}

/// Handle a `getdata` message — serve blocks and transactions to requesting peers.
pub(crate) async fn handle_getdata(
    node: &mut Node,
    peer_addr: SocketAddr,
    msg: &NetMessage,
    peer_version: u32,
) -> Result<()> {
    if let Ok(req) = decode_for_peer::<GetDataMsg>(&msg.payload, peer_version) {
        // Bound the request: each item can trigger a full block (up to 2 MB)
        // or transaction response, so a large list is a bandwidth DoS vector.
        if req.items.len() > MAX_GETDATA_ITEMS {
            tracing::debug!(
                "getdata from {} with {} items — rejecting (max {})",
                peer_addr,
                req.items.len(),
                MAX_GETDATA_ITEMS
            );
            node.peer_manager
                .record_misbehaviour(peer_addr, Misbehaviour::OversizedMessage)
                .await;
            return Ok(());
        }
        // Per-peer egress budget: a 500-item getdata is ~16 KB in but can
        // request ~1 GB out at 2 MB blocks, so the message-count limiter alone
        // does not bound amplification. Reset the window hourly.
        let budget_now = std::time::Instant::now();
        let budget_key = egress_budget_key(peer_addr);
        let (served, budget_start) = node
            .peer_served_bytes
            .get(&budget_key)
            .copied()
            .unwrap_or((0, budget_now));
        let (served, budget_start) =
            if budget_now.duration_since(budget_start) >= GETDATA_BUDGET_WINDOW {
                (0, budget_now)
            } else {
                (served, budget_start)
            };
        if served >= GETDATA_BYTE_BUDGET {
            tracing::debug!(
                "getdata from {} rejected: peer exceeded its {} byte/hour egress budget",
                peer_addr,
                GETDATA_BYTE_BUDGET
            );
            node.peer_served_bytes
                .insert(budget_key, (served, budget_start));
            return Ok(());
        }
        let mut served = served;
        let mut seen = std::collections::HashSet::new();
        for item in &req.items {
            if !seen.insert((item.inv_type as u8, item.hash)) {
                continue;
            }
            // Enforce the egress budget *inside* the loop. Checking only before
            // it let a single 500-item request return ~500 MB before the budget
            // was ever consulted again.
            if served >= GETDATA_BYTE_BUDGET {
                tracing::debug!(
                    "getdata from {}: egress budget exhausted mid-request; stopping",
                    peer_addr
                );
                break;
            }
            match item.inv_type {
                InvType::Block => {
                    let maybe_block = {
                        let chain = node.chain.lock().await;
                        if chain
                            .get_block_at_height(0)
                            .is_some_and(|genesis| genesis.hash() == item.hash)
                        {
                            None
                        } else {
                            chain.get_block_owned(&item.hash)
                        }
                    };
                    if let Some(block) = maybe_block {
                        let payload = node.serialize_block_for_peer(&block, peer_version);
                        if !payload.is_empty() {
                            let sent = node
                                .peer_manager
                                .send_bulk_to(peer_addr, NetMessage::new("block", payload.clone()))
                                .await;
                            if !sent {
                                break;
                            }
                            served = served.saturating_add(payload.len() as u64);
                            tracing::debug!(
                                "getdata: served block {} to {} (v2={})",
                                hex::encode(item.hash),
                                peer_addr,
                                crate::node::p2p::is_v2_peer_version(peer_version)
                            );
                        }
                    } else {
                        let nf = encode_for_peer(
                            &InvMsg {
                                items: vec![item.clone()],
                            },
                            peer_version,
                        );
                        node.peer_manager
                            .send_to(peer_addr, NetMessage::new("notfound", nf))
                            .await;
                    }
                }
                InvType::Transaction => {
                    let maybe_tx = {
                        let mp = node.mempool.lock().await;
                        mp.get_transaction(&item.hash).cloned()
                    };
                    if let Some(tx) = maybe_tx {
                        let payload = node.serialize_tx_for_peer(&tx, peer_version);
                        if !payload.is_empty() {
                            let sent = node
                                .peer_manager
                                .send_bulk_to(peer_addr, NetMessage::new("tx", payload.clone()))
                                .await;
                            if !sent {
                                break;
                            }
                            served = served.saturating_add(payload.len() as u64);
                            tracing::debug!(
                                "getdata: served tx {} to {} (v2={})",
                                hex::encode(item.hash),
                                peer_addr,
                                crate::node::p2p::is_v2_peer_version(peer_version)
                            );
                        }
                    } else {
                        let nf = encode_for_peer(
                            &InvMsg {
                                items: vec![item.clone()],
                            },
                            peer_version,
                        );
                        node.peer_manager
                            .send_to(peer_addr, NetMessage::new("notfound", nf))
                            .await;
                    }
                }
                _ => {}
            }
        }
        // Record the bytes served this request against the peer's budget.
        node.peer_served_bytes
            .insert(budget_key, (served, budget_start));
        // Bound the map: entries are only pruned on use, so many distinct
        // source addresses would otherwise grow it without limit. Evict by
        // *count* — the previous `retain(age < WINDOW)` kept the freshest
        // entries, which is exactly what a flood produces, so it never shrank.
        if node.peer_served_bytes.len() > 10_000 {
            let mut entries: Vec<(std::net::SocketAddr, std::time::Instant)> = node
                .peer_served_bytes
                .iter()
                .map(|(addr, (_, start))| (*addr, *start))
                .collect();
            entries.sort_by_key(|(_, start)| *start);
            let excess = entries.len() - 7_500;
            for (addr, _) in entries.into_iter().take(excess) {
                node.peer_served_bytes.remove(&addr);
            }
        }
    }
    Ok(())
}

/// Handle a `getheaders` message — serve block headers.
pub(crate) async fn handle_getheaders(
    node: &mut Node,
    peer_addr: SocketAddr,
    msg: &NetMessage,
    peer_version: u32,
) -> Result<()> {
    if let Ok(req) = decode_for_peer::<GetHeadersMsg>(&msg.payload, peer_version) {
        const MAX_LOCATOR_HASHES: usize = 64;
        if req.block_locator_hashes.len() > MAX_LOCATOR_HASHES {
            tracing::debug!(
                "getheaders from {} with {} locator hashes — rejecting",
                peer_addr,
                req.block_locator_hashes.len()
            );
            node.peer_manager
                .record_misbehaviour(peer_addr, Misbehaviour::MalformedMessage)
                .await;
        } else {
            let chain = node.chain.lock().await;
            let our_height = chain.best_height();

            let locator: std::collections::HashSet<[u8; 32]> =
                req.block_locator_hashes.iter().copied().collect();
            let mut start_height = 1u32;
            for h in (1..=our_height).rev() {
                if let Some(hash) = chain.block_hash_at_height(h) {
                    if locator.contains(&hash) {
                        start_height = h + 1;
                        break;
                    }
                }
            }

            let mut headers: Vec<HeaderEntry> = Vec::new();
            // Eight protocol-5 entries plus both envelopes fit a 1,200-byte datagram.
            let limit = if node.overlay_peers.contains_key(&peer_addr) {
                8
            } else {
                super::HEADERS_PER_BATCH as u32
            };
            let (from, to) = capped_range(start_height, our_height, limit);
            for h in from..=to {
                if let Some(header) = chain.get_header_at_height(h) {
                    let hash = header.hash();
                    if req.hash_stop != [0u8; 32] && hash == req.hash_stop {
                        let header_bytes = bincode::serialize(header).unwrap_or_default();
                        headers.push(HeaderEntry {
                            header: header_bytes,
                            tx_count: 0,
                        });
                        break;
                    }
                    let header_bytes = bincode::serialize(header).unwrap_or_default();
                    headers.push(HeaderEntry {
                        header: header_bytes,
                        tx_count: 0,
                    });
                }
            }

            if !headers.is_empty() {
                let headers_msg = HeadersMsg { headers };
                let payload = encode_for_peer(&headers_msg, peer_version);
                drop(chain);
                node.peer_manager
                    .send_to(peer_addr, NetMessage::new("headers", payload))
                    .await;
            }
        }
    }
    Ok(())
}

/// Handle a `headers` message — process received headers and request missing blocks.
pub(crate) async fn handle_headers(
    node: &mut Node,
    peer_addr: SocketAddr,
    msg: &NetMessage,
    peer_version: u32,
) -> Result<()> {
    if let Ok(resp) = decode_for_peer::<HeadersMsg>(&msg.payload, peer_version) {
        let count = resp.headers.len();
        if count == 0 {
            return Ok(());
        }
        // Bound the batch: each header triggers a getdata item (full block
        // fetch), so an oversized announcement is a bandwidth DoS vector.
        if count > super::HEADERS_PER_BATCH {
            tracing::debug!(
                "headers from {} with {} entries — rejecting (max {})",
                peer_addr,
                count,
                super::HEADERS_PER_BATCH
            );
            node.peer_manager
                .record_misbehaviour(peer_addr, Misbehaviour::OversizedMessage)
                .await;
            return Ok(());
        }
        tracing::debug!("headers: received {} headers from {}", count, peer_addr);

        // One body window at a time. Three seeds answer the same getheaders
        // broadcast; reject duplicates before decoding the whole batch.
        if let Some((_, started)) = node.sync_window {
            if started.elapsed() < super::SYNC_WINDOW_TIMEOUT {
                tracing::debug!("headers: sync window in flight; ignoring extra batch");
                return Ok(());
            }
            node.sync_window = None;
        }

        if let (Some(first), Some(last)) = (resp.headers.first(), resp.headers.last()) {
            let first_hdr = bincode::deserialize::<BlockHeader>(&first.header).ok();
            let last_hdr = bincode::deserialize::<BlockHeader>(&last.header).ok();
            tracing::debug!(
                first = ?first_hdr.as_ref().map(|h| hex::encode(h.hash())),
                first_prev = ?first_hdr.as_ref().map(|h| hex::encode(h.prev_block_hash)),
                last = ?last_hdr.as_ref().map(|h| hex::encode(h.hash())),
                "headers: batch bounds"
            );
        }

        let decoded: Vec<BlockHeader> = resp
            .headers
            .iter()
            .filter_map(|h| bincode::deserialize::<BlockHeader>(&h.header).ok())
            .collect();

        // The batch is a contiguous extension of the first header's parent.
        // Ratchet the sender's known height forward; the handshake value goes
        // stale during a long sync and otherwise suppresses tip polling.
        if let Some(first) = decoded.first() {
            let parent_height = {
                let chain = node.chain.lock().await;
                chain.block_height(&first.prev_block_hash)
            };
            if let Some(parent_height) = parent_height {
                node.peer_manager.note_peer_height(
                    peer_addr,
                    parent_height.saturating_add(decoded.len() as u32),
                );
            }
        }

        // Collect every unknown, contiguous header from this batch. Bodies
        // are consumed 64 at a time from this queue; a slow link must not
        // re-fetch 2,000 headers for every 64-block window.
        let pending: Vec<[u8; 32]> = {
            let chain = node.chain.lock().await;
            let mut pending = Vec::new();
            let mut expected_prev: Option<[u8; 32]> = None;
            for hdr in &decoded {
                let hash = hdr.hash();
                let parent_known = chain.get_header(&hdr.prev_block_hash).is_some();
                if expected_prev.is_none() {
                    // Start only where the header connects to our chain; a
                    // detached batch is left for the next getheaders round.
                    if !parent_known || chain.is_on_main_chain(&hash) {
                        continue;
                    }
                } else if Some(hdr.prev_block_hash) != expected_prev {
                    break;
                }
                if !chain.is_on_main_chain(&hash) && chain.get_block(&hash).is_none() {
                    pending.push(hash);
                }
                expected_prev = Some(hash);
            }
            pending
        };

        if !pending.is_empty() {
            node.pending_headers = pending.into();
            node.pending_peer = Some(peer_addr);
            node.request_next_window().await;
        }
    }
    Ok(())
}

/// Handle a `getblocktxn` request — a thin wrapper around the inner struct.
#[derive(serde::Deserialize)]
pub(crate) struct BlockTxnReq {
    pub block_hash: [u8; 32],
    pub indexes: Vec<u16>,
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::block::{BlockHeader, TxInput, TxOutput, TxType};
    use crate::consensus::compute_stake_modifier;
    use crate::node::NodeConfig;
    use vtorrent_p2p::message::PROTOCOL_VERSION;

    fn test_node() -> Node {
        let config = NodeConfig {
            isolated: true,
            use_dht: false,
            use_overlay: false,
            ..NodeConfig::default()
        };
        Node::new(config).expect("test node creation failed")
    }

    pub(in crate::node) fn coinbase_block(
        prev_hash: [u8; 32],
        prev_modifier: u64,
        height: u32,
    ) -> Block {
        let tx = Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0u8; 32],
                prev_vout: 0xffffffff,
                script_sig: vec![height as u8],
                sequence: 0xffffffff,
            }],
            outputs: vec![TxOutput {
                value: 1_000_000,
                script_pubkey: vec![
                    0x76, 0xa9, 0x14, 0xab, 0xcd, 0xef, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                    0, 0, 0, 0, 0x88, 0xac,
                ],
            }],
            lock_time: height,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let mut block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: prev_hash,
                merkle_root: [0u8; 32],
                utxo_root: [0u8; 32],
                timestamp: 1_700_000_000 + height,
                bits: crate::genesis::GENESIS_BITS,
                nonce: height,
                stake_modifier: compute_stake_modifier(prev_modifier, &prev_hash),
            },
            transactions: vec![tx],
        };
        block.header.merkle_root = block.compute_merkle_root();
        block
    }

    #[test]
    fn blocktxn_selection_caps_and_deduplicates() {
        let mut block = coinbase_block([0u8; 32], 0, 1);
        let mut second = block.transactions[0].clone();
        second.inputs[0].script_sig = vec![1];
        let mut third = block.transactions[0].clone();
        third.inputs[0].script_sig = vec![2];
        block.transactions.push(second);
        block.transactions.push(third);

        let txs = select_blocktxn_transactions(&block, &[0, 0, 1, 99, 2]);
        assert_eq!(txs.len(), 3);
        let many = vec![0u16; MAX_BLOCKTXN_INDEXES + 100];
        assert_eq!(select_blocktxn_transactions(&block, &many).len(), 1);
    }

    #[test]
    fn blocktxn_payload_rejects_oversized_final_message() {
        let mut block = coinbase_block([0u8; 32], 0, 1);
        let large = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![TxInput {
                prev_txid: [0x42; 32],
                prev_vout: 0,
                script_sig: vec![],
                sequence: u32::MAX,
            }],
            outputs: (0..1_000)
                .map(|_| TxOutput {
                    value: 1,
                    script_pubkey: vec![0x51; 520],
                })
                .collect(),
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        block.transactions.push(large);
        assert!(
            blocktxn_payload(&block, [0u8; 32], &[0, 1]).is_none(),
            "an inner-budget-compliant response must still be rejected when the final wire payload exceeds MAX_PAYLOAD_SIZE"
        );
    }

    fn v2_msg<T: serde::Serialize>(command: &str, body: &T) -> NetMessage {
        NetMessage::new(command, vtorrent_p2p::message::encode_v2(body).unwrap())
    }

    fn peer(port: u16) -> SocketAddr {
        format!("127.0.0.1:{}", port).parse().unwrap()
    }

    #[test]
    fn compact_reconstruction_preserves_committed_header() {
        let compact = CmpctBlockMsg {
            version: 3,
            prev_block_hash: [1; 32],
            merkle_root: [2; 32],
            utxo_root: [3; 32],
            timestamp: 1_700_000_000,
            bits: crate::genesis::GENESIS_BITS,
            nonce: 0,
            stake_modifier: 42,
            siphash_nonce: 7,
            short_ids: Vec::new(),
            prefilled_txs: Vec::new(),
        };
        let block = reconstruct_compact_block(&compact, Vec::new());
        assert_eq!(block.header.utxo_root, compact.utxo_root);
        assert_eq!(block.header.stake_modifier, compact.stake_modifier);
    }

    #[tokio::test]
    async fn handle_block_accepts_valid_block_and_updates_chain() {
        let mut node = test_node();
        let genesis_hash = {
            let chain = node.chain.lock().await;
            chain.best_hash().unwrap()
        };
        let block = coinbase_block(genesis_hash, 0, 1);
        let payload = node.serialize_block_for_peer(&block, PROTOCOL_VERSION);
        let msg = NetMessage::new("block", payload);

        handle_block(&mut node, peer(1), &msg, PROTOCOL_VERSION)
            .await
            .unwrap();

        let chain = node.chain.lock().await;
        assert_eq!(chain.best_height(), 1);
        let stored = chain.get_block_at_height(1).unwrap();
        assert_eq!(chain.best_hash().unwrap(), stored.hash());
    }

    #[tokio::test]
    async fn handle_block_rejects_invalid_block_and_bans_peer() {
        let mut node = test_node();
        let genesis_hash = {
            let chain = node.chain.lock().await;
            chain.best_hash().unwrap()
        };
        let mut block = coinbase_block(genesis_hash, 0, 1);
        block.header.merkle_root = [0xaa; 32];
        let payload = node.serialize_block_for_peer(&block, PROTOCOL_VERSION);
        let msg = NetMessage::new("block", payload);
        let addr = peer(2);

        handle_block(&mut node, addr, &msg, PROTOCOL_VERSION)
            .await
            .unwrap();

        assert!(
            node.peer_manager.is_banned(addr).await,
            "peer sending an invalid block must be banned"
        );
        let chain = node.chain.lock().await;
        assert_eq!(chain.best_height(), 0);
    }

    #[tokio::test]
    async fn handle_block_rejected_by_local_checkpoint_does_not_ban_peer() {
        let mut node = test_node();
        let genesis_hash = {
            let chain = node.chain.lock().await;
            chain.best_hash().unwrap()
        };
        let block1 = coinbase_block(genesis_hash, 0, 1);
        let block1_hash = block1.hash();
        let modifier = block1.header.stake_modifier;
        let payload = node.serialize_block_for_peer(&block1, PROTOCOL_VERSION);
        handle_block(
            &mut node,
            peer(1),
            &NetMessage::new("block", payload),
            PROTOCOL_VERSION,
        )
        .await
        .unwrap();
        {
            let mut chain = node.chain.lock().await;
            chain.set_checkpoint(2, [0xaa; 32]).unwrap();
        }

        let block2 = coinbase_block(block1_hash, modifier, 2);
        let payload = node.serialize_block_for_peer(&block2, PROTOCOL_VERSION);
        let addr = peer(3);
        handle_block(
            &mut node,
            addr,
            &NetMessage::new("block", payload),
            PROTOCOL_VERSION,
        )
        .await
        .unwrap();

        assert!(
            !node.peer_manager.is_banned(addr).await,
            "a locally pinned checkpoint must not penalize the relaying peer"
        );
        assert_eq!(node.chain.lock().await.best_height(), 1);
    }

    #[tokio::test]
    async fn invalid_block_at_checkpoint_height_is_still_banned() {
        let mut node = test_node();
        let genesis_hash = {
            let chain = node.chain.lock().await;
            chain.best_hash().unwrap()
        };
        let block1 = coinbase_block(genesis_hash, 0, 1);
        let block1_hash = block1.hash();
        let modifier = block1.header.stake_modifier;
        let payload = node.serialize_block_for_peer(&block1, PROTOCOL_VERSION);
        handle_block(
            &mut node,
            peer(1),
            &NetMessage::new("block", payload),
            PROTOCOL_VERSION,
        )
        .await
        .unwrap();
        {
            let mut chain = node.chain.lock().await;
            chain.set_checkpoint(2, [0xaa; 32]).unwrap();
        }

        let mut block2 = coinbase_block(block1_hash, modifier, 2);
        block2.header.merkle_root = [0xbb; 32];
        let payload = node.serialize_block_for_peer(&block2, PROTOCOL_VERSION);
        let addr = peer(4);
        handle_block(
            &mut node,
            addr,
            &NetMessage::new("block", payload),
            PROTOCOL_VERSION,
        )
        .await
        .unwrap();

        assert!(
            node.peer_manager.is_banned(addr).await,
            "validation must run before the local-policy no-ban exemption"
        );
    }

    #[tokio::test]
    async fn handle_block_queues_unknown_parent_without_banning_peer() {
        let mut node = test_node();
        let parent_hash = [0xaa; 32];
        let block = coinbase_block(parent_hash, 0, 1);
        let block_hash = block.hash();
        let payload = node.serialize_block_for_peer(&block, PROTOCOL_VERSION);
        let msg = NetMessage::new("block", payload);
        let addr = peer(20);
        let (command_tx, mut command_rx) = tokio::sync::mpsc::channel(4);
        node.peer_manager
            .register_virtual_peer(addr, "/vTorrent:test/".into(), command_tx)
            .unwrap();

        handle_block(&mut node, addr, &msg, PROTOCOL_VERSION)
            .await
            .unwrap();

        let command = command_rx.recv().await.expect("parent request");
        let vtorrent_p2p::peer::PeerCommand::Send(request) = command else {
            panic!("expected parent getdata request");
        };
        assert_eq!(request.command_str(), "getdata");
        let request: GetDataMsg = decode_for_peer(&request.payload, PROTOCOL_VERSION).unwrap();
        assert_eq!(
            request.items,
            vec![InvItem {
                inv_type: InvType::Block,
                hash: parent_hash,
            }]
        );
        assert!(!node.peer_manager.is_banned(addr).await);
        assert!(node.orphan_blocks.contains_key(&block_hash));
        let chain = node.chain.lock().await;
        assert_eq!(chain.best_height(), 0);
    }

    #[tokio::test]
    async fn handle_block_accepts_orphan_chain_after_parent_arrives() {
        let mut node = test_node();
        let genesis_hash = {
            let chain = node.chain.lock().await;
            chain.best_hash().unwrap()
        };
        let parent = coinbase_block(genesis_hash, 0, 1);
        let child = coinbase_block(parent.hash(), parent.header.stake_modifier, 2);
        let addr = peer(21);

        let child_msg = NetMessage::new(
            "block",
            node.serialize_block_for_peer(&child, PROTOCOL_VERSION),
        );
        handle_block(&mut node, addr, &child_msg, PROTOCOL_VERSION)
            .await
            .unwrap();
        assert_eq!(node.orphan_blocks.len(), 1);

        let parent_msg = NetMessage::new(
            "block",
            node.serialize_block_for_peer(&parent, PROTOCOL_VERSION),
        );
        handle_block(&mut node, addr, &parent_msg, PROTOCOL_VERSION)
            .await
            .unwrap();

        assert!(!node.peer_manager.is_banned(addr).await);
        assert!(node.orphan_blocks.is_empty());
        assert_eq!(node.orphan_bytes, 0);
        let chain = node.chain.lock().await;
        assert_eq!(chain.best_height(), 2);
        assert_eq!(chain.best_hash(), Some(child.hash()));
    }

    #[test]
    fn orphan_pool_is_bounded_by_count_and_bytes() {
        let mut node = test_node();
        let addr = peer(22);
        for height in 1..=(super::super::MAX_ORPHAN_BLOCKS as u32 + 5) {
            let block = coinbase_block([height as u8; 32], 0, height);
            assert!(queue_orphan(&mut node, block, addr, PROTOCOL_VERSION, 1,));
        }
        assert_eq!(node.orphan_blocks.len(), super::super::MAX_ORPHAN_BLOCKS);
        assert_eq!(node.orphan_order.len(), super::super::MAX_ORPHAN_BLOCKS);
        assert_eq!(node.orphan_bytes, super::super::MAX_ORPHAN_BLOCKS);

        let oversized = coinbase_block([0xff; 32], 0, 100);
        assert!(!queue_orphan(
            &mut node,
            oversized,
            addr,
            PROTOCOL_VERSION,
            super::super::MAX_ORPHAN_BYTES + 1,
        ));
        assert_eq!(node.orphan_blocks.len(), super::super::MAX_ORPHAN_BLOCKS);
    }

    async fn compact_reorg_reconciles_mempool(missing_transaction: bool) {
        let mut node = test_node();
        let (sender, mut events) = crate::events::channel(16);
        node.set_event_sender(sender);
        let (command_tx, mut command_rx) = tokio::sync::mpsc::channel(4);
        node.peer_manager
            .register_virtual_peer(peer(25), "/vTorrent:test/".into(), command_tx)
            .unwrap();
        let genesis = node.chain.lock().await.best_hash().unwrap();
        let mut common = coinbase_block(genesis, 0, 1);
        common.transactions[0].outputs = vec![
            TxOutput {
                value: 400_000,
                script_pubkey: vec![0x51]
            };
            2
        ];
        common.header.merkle_root = common.compute_merkle_root();
        let spend = |txid, vout, value| Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![TxInput {
                prev_txid: txid,
                prev_vout: vout,
                script_sig: Vec::new(),
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value,
                script_pubkey: vec![0x51],
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let survivor = spend(common.transactions[0].txid(), 0, 390_000);
        let restored = spend(common.transactions[0].txid(), 1, 390_000);
        let mut old = coinbase_block(common.hash(), common.header.stake_modifier, 2);
        old.transactions[0].outputs[0].script_pubkey = vec![0x51];
        old.transactions.push(restored.clone());
        old.header.merkle_root = old.compute_merkle_root();
        let stale = spend(old.transactions[0].txid(), 0, 990_000);
        let mut fork = coinbase_block(common.hash(), common.header.stake_modifier, 2);
        fork.transactions[0].outputs[0].value = 900_000;
        fork.transactions[0].outputs[0].script_pubkey = vec![0x51];
        fork.header.merkle_root = fork.compute_merkle_root();
        let mut winner = coinbase_block(fork.hash(), fork.header.stake_modifier, 3);
        let winning_tx = spend(fork.transactions[0].txid(), 0, 890_000);
        winner.transactions.push(winning_tx.clone());
        winner.header.merkle_root = winner.compute_merkle_root();
        let received_at = {
            let mut chain = node.chain.lock().await;
            chain.add_block(common).unwrap();
            chain.add_block(old).unwrap();
            assert!(matches!(
                chain.add_block(fork).unwrap(),
                BlockAcceptance::Fork { .. }
            ));
            let mut mp = node.mempool.lock().await;
            mp.admit_with_chain_fee(&chain, survivor.clone()).unwrap();
            mp.admit_with_chain_fee(&chain, stale.clone()).unwrap();
            if !missing_transaction {
                mp.add_transaction_with_fee(winning_tx.clone(), 10_000)
                    .unwrap();
            }
            mp.get_entries()
                .into_iter()
                .find(|e| e.tx.txid() == survivor.txid())
                .unwrap()
                .received_at
        };
        let header = &winner.header;
        let compact = vtorrent_p2p::compact::CompactBlockEncoder::encode(
            header.version,
            header.prev_block_hash,
            header.merkle_root,
            header.utxo_root,
            header.timestamp,
            header.bits,
            header.nonce,
            header.stake_modifier,
            &winner
                .transactions
                .iter()
                .map(Transaction::txid)
                .collect::<Vec<_>>(),
            serde_json::to_vec(&winner.transactions[0]).unwrap(),
        )
        .unwrap();
        handle_cmpctblock(
            &mut node,
            peer(25),
            &NetMessage::new("cmpctblock", serde_json::to_vec(&compact).unwrap()),
        )
        .await
        .unwrap();
        if missing_transaction {
            assert!(!node.pending_compact_blocks.contains_key(&winner.hash()));
            let command = command_rx.recv().await.expect("full block request");
            let vtorrent_p2p::peer::PeerCommand::Send(request) = command else {
                panic!("expected parent getdata request");
            };
            assert_eq!(request.command_str(), "getdata");
            let request: GetDataMsg = decode_for_peer(&request.payload, PROTOCOL_VERSION).unwrap();
            assert_eq!(
                request.items,
                vec![InvItem {
                    inv_type: InvType::Block,
                    hash: winner.hash(),
                }]
            );
            let payload = node.serialize_block_for_peer(&winner, PROTOCOL_VERSION);
            handle_block(
                &mut node,
                peer(25),
                &NetMessage::new("block", payload),
                PROTOCOL_VERSION,
            )
            .await
            .unwrap();
        }
        assert_eq!(node.chain.lock().await.best_hash(), Some(winner.hash()));
        assert!(matches!(
            &*events.try_recv().unwrap(),
            NodeEvent::Reorg { depth: 1, .. }
        ));
        let mp = node.mempool.lock().await;
        assert!(mp.get_transaction(&stale.txid()).is_none());
        assert!(mp.get_transaction(&winning_tx.txid()).is_none());
        assert!(mp.get_transaction(&restored.txid()).is_some());
        let entry = mp
            .get_entries()
            .into_iter()
            .find(|e| e.tx.txid() == survivor.txid())
            .unwrap();
        assert_eq!(entry.received_at, received_at);
        assert_eq!(entry.fee_sats, 10_000);
        assert_eq!(mp.size(), 2);
    }

    #[tokio::test]
    async fn compact_reorg_reconciles_with_mempool_transactions() {
        compact_reorg_reconciles_mempool(false).await;
    }

    #[tokio::test]
    async fn compact_reorg_reconciles_with_requested_transactions() {
        compact_reorg_reconciles_mempool(true).await;
    }

    #[tokio::test]
    async fn relays_and_reorgs_a_block_larger_than_one_megabyte() {
        let mut receiver = test_node();
        let genesis = receiver.chain.lock().await.best_hash().unwrap();

        let mut large = coinbase_block(genesis, 0, 1);
        large.transactions[0].outputs = (0..150)
            .map(|_| TxOutput {
                value: 1,
                script_pubkey: vec![0x51; vtorrent_script::script::MAX_SCRIPT_SIZE],
            })
            .collect();
        large.header.merkle_root = large.compute_merkle_root();
        let large_size = bincode::serialized_size(&large).unwrap() as usize;
        assert!(large_size > 1_000_000, "fixture must exceed the old limit");
        assert!(
            large_size <= crate::consensus::MAX_BLOCK_SIZE,
            "fixture must fit the new limit"
        );

        let payload = receiver.serialize_block_for_peer(&large, PROTOCOL_VERSION);
        handle_block(
            &mut receiver,
            peer(40),
            &NetMessage::new("block", payload),
            PROTOCOL_VERSION,
        )
        .await
        .unwrap();
        assert_eq!(receiver.chain.lock().await.best_hash(), Some(large.hash()));

        let mut fork1 = coinbase_block(genesis, 0, 1);
        fork1.header.nonce = 777;
        fork1.header.merkle_root = fork1.compute_merkle_root();
        let fork1_payload = receiver.serialize_block_for_peer(&fork1, PROTOCOL_VERSION);
        handle_block(
            &mut receiver,
            peer(41),
            &NetMessage::new("block", fork1_payload),
            PROTOCOL_VERSION,
        )
        .await
        .unwrap();

        let fork2 = coinbase_block(fork1.hash(), fork1.header.stake_modifier, 2);
        let fork2_payload = receiver.serialize_block_for_peer(&fork2, PROTOCOL_VERSION);
        handle_block(
            &mut receiver,
            peer(41),
            &NetMessage::new("block", fork2_payload),
            PROTOCOL_VERSION,
        )
        .await
        .unwrap();
        assert_eq!(receiver.chain.lock().await.best_hash(), Some(fork2.hash()));
    }

    #[tokio::test]
    async fn handle_block_malformed_payload_records_misbehaviour() {
        let mut node = test_node();
        let addr = peer(3);
        let msg = NetMessage::new("block", vec![0xde, 0xad, 0xbe, 0xef]);

        handle_block(&mut node, addr, &msg, PROTOCOL_VERSION)
            .await
            .unwrap();

        let chain = node.chain.lock().await;
        assert_eq!(chain.best_height(), 0);
        assert!(!node.peer_manager.is_banned(addr).await);
    }

    #[tokio::test]
    async fn handle_tx_rejects_unsigned_transaction() {
        let mut node = test_node();
        // Fund an address via a coinbase block, then send a transfer spending it.
        let genesis_hash = {
            let chain = node.chain.lock().await;
            chain.best_hash().unwrap()
        };
        let block = coinbase_block(genesis_hash, 0, 1);
        {
            let mut chain = node.chain.lock().await;
            chain.add_block(block).unwrap();
        }
        let (coinbase_txid, utxo) = {
            let chain = node.chain.lock().await;
            let cb = chain.get_block_at_height(1).unwrap().transactions[0].clone();
            let txid = cb.txid();
            let utxo = chain.get_utxo(&txid, 0).unwrap().clone();
            (txid, utxo)
        };

        let tx = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![TxInput {
                prev_txid: coinbase_txid,
                prev_vout: 0,
                script_sig: Vec::new(),
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: utxo.value - 1_000,
                script_pubkey: utxo.script_pubkey.clone(),
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let payload = bincode::serialize(&tx).unwrap();
        let msg = NetMessage::new("tx", payload);

        handle_tx(&mut node, peer(3), &msg, PROTOCOL_VERSION)
            .await
            .unwrap();

        let mp = node.mempool.lock().await;
        assert!(mp.get_transaction(&tx.txid()).is_none());
    }

    #[tokio::test]
    async fn handle_tx_rejects_unknown_input_and_records_misbehaviour() {
        let mut node = test_node();
        let addr = peer(4);
        let tx = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![TxInput {
                prev_txid: [0x99; 32],
                prev_vout: 0,
                script_sig: Vec::new(),
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: 1_000,
                script_pubkey: vec![0x51],
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let payload = bincode::serialize(&tx).unwrap();
        let msg = NetMessage::new("tx", payload);

        handle_tx(&mut node, addr, &msg, PROTOCOL_VERSION)
            .await
            .unwrap();

        let mp = node.mempool.lock().await;
        assert!(mp.get_transaction(&tx.txid()).is_none());
    }

    #[tokio::test]
    async fn handle_inv_requests_unknown_blocks_and_txs() {
        let mut node = test_node();
        // Parent must exist: build block 1 on genesis first.
        let genesis_hash = {
            let chain = node.chain.lock().await;
            chain.best_hash().unwrap()
        };
        let block = coinbase_block(genesis_hash, 0, 1);
        {
            let mut chain = node.chain.lock().await;
            chain.add_block(block).unwrap();
        }
        let known_block_hash = {
            let chain = node.chain.lock().await;
            chain.get_block_at_height(1).unwrap().hash()
        };
        let unknown_block: [u8; 32] = [0x11; 32];
        let unknown_tx: [u8; 32] = [0x22; 32];

        let inv = InvMsg {
            items: vec![
                InvItem {
                    inv_type: InvType::Block,
                    hash: known_block_hash,
                },
                InvItem {
                    inv_type: InvType::Block,
                    hash: unknown_block,
                },
                InvItem {
                    inv_type: InvType::Transaction,
                    hash: unknown_tx,
                },
            ],
        };
        let msg = v2_msg("inv", &inv);

        handle_inv(&mut node, peer(5), &msg, PROTOCOL_VERSION)
            .await
            .unwrap();
        // No panic and no misbehaviour: the handler filters known items internally.
        let score = node
            .peer_manager
            .ban_manager
            .read()
            .await
            .score(peer(5).ip());
        assert_eq!(score, 0);
        assert!(!node.peer_manager.is_banned(peer(5)).await);
    }

    #[tokio::test]
    async fn handle_inv_oversized_inventory_is_penalized() {
        let mut node = test_node();
        let addr = peer(6);
        let items: Vec<InvItem> = (0u32..1_001)
            .map(|i| InvItem {
                inv_type: InvType::Transaction,
                hash: [i as u8; 32],
            })
            .collect();
        let msg = v2_msg("inv", &InvMsg { items });

        handle_inv(&mut node, addr, &msg, PROTOCOL_VERSION)
            .await
            .unwrap();

        // A single oversized inv scores 20 points (ban threshold is 100), so
        // the peer is not banned outright but the misbehaviour is recorded.
        let score = node.peer_manager.ban_manager.read().await.score(addr.ip());
        assert_eq!(score, 20, "oversized inv must record misbehaviour");
    }

    #[tokio::test]
    async fn handle_getheaders_returns_headers() {
        let mut node = test_node();
        let genesis_hash = {
            let chain = node.chain.lock().await;
            chain.best_hash().unwrap()
        };
        let block = coinbase_block(genesis_hash, 0, 1);
        {
            let mut chain = node.chain.lock().await;
            chain.add_block(block).unwrap();
        }

        let msg = v2_msg(
            "getheaders",
            &GetHeadersMsg {
                version: PROTOCOL_VERSION,
                block_locator_hashes: vec![genesis_hash],
                hash_stop: [0u8; 32],
            },
        );
        handle_getheaders(&mut node, peer(7), &msg, PROTOCOL_VERSION)
            .await
            .unwrap();
        // No panic and no ban: response goes through the peer manager.
        assert!(!node.peer_manager.is_banned(peer(7)).await);
    }

    #[tokio::test]
    async fn handle_getdata_unknown_item_is_tolerated() {
        let mut node = test_node();
        let msg = v2_msg(
            "getdata",
            &GetDataMsg {
                items: vec![InvItem {
                    inv_type: InvType::Block,
                    hash: [0x33; 32],
                }],
            },
        );
        handle_getdata(&mut node, peer(8), &msg, PROTOCOL_VERSION)
            .await
            .unwrap();
        assert!(!node.peer_manager.is_banned(peer(8)).await);
    }

    #[tokio::test]
    async fn getdata_drains_a_bulk_response_through_a_full_writer_queue() {
        let mut node = test_node();
        let mut hashes = Vec::new();
        {
            let mut chain = node.chain.lock().await;
            let mut prev = chain.best_hash().unwrap();
            let mut modifier = chain.get_header(&prev).unwrap().stake_modifier;
            for height in 1..=3 {
                let block = coinbase_block(prev, modifier, height);
                prev = block.hash();
                modifier = block.header.stake_modifier;
                chain.add_block(block).unwrap();
                hashes.push(prev);
            }
        }

        let addr = peer(35);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        node.peer_manager
            .register_virtual_peer(addr, "/vTorrent:test/".into(), tx)
            .unwrap();
        let consumer = tokio::spawn(async move {
            let mut commands = Vec::new();
            while let Ok(Some(vtorrent_p2p::peer::PeerCommand::Send(msg))) =
                tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await
            {
                commands.push(msg.command_str().to_string());
                if commands.len() == 3 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            commands
        });

        let msg = v2_msg(
            "getdata",
            &GetDataMsg {
                items: hashes
                    .into_iter()
                    .map(|hash| InvItem {
                        inv_type: InvType::Block,
                        hash,
                    })
                    .collect(),
            },
        );
        handle_getdata(&mut node, addr, &msg, PROTOCOL_VERSION)
            .await
            .unwrap();
        let commands = consumer.await.unwrap();
        assert_eq!(
            commands,
            vec!["block", "block", "block"],
            "a full writer queue must apply backpressure, not truncate the batch"
        );
    }

    fn headers_msg(headers: &[BlockHeader]) -> NetMessage {
        let entries = headers
            .iter()
            .map(|header| HeaderEntry {
                header: bincode::serialize(header).unwrap(),
                tx_count: 0,
            })
            .collect();
        v2_msg("headers", &HeadersMsg { headers: entries })
    }

    #[tokio::test]
    async fn headers_request_only_a_bounded_contiguous_window() {
        let mut node = test_node();
        let mut headers = Vec::new();
        {
            let mut chain = node.chain.lock().await;
            let mut prev = chain.best_hash().unwrap();
            let mut modifier = chain.get_header(&prev).unwrap().stake_modifier;
            for height in 1..=3 {
                let block = coinbase_block(prev, modifier, height);
                prev = block.hash();
                modifier = block.header.stake_modifier;
                chain.add_block(block).unwrap();
            }
            for height in 4..=203 {
                let block = coinbase_block(prev, modifier, height);
                prev = block.hash();
                modifier = block.header.stake_modifier;
                headers.push(block.header);
            }
        }

        let addr = peer(36);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        node.peer_manager
            .register_virtual_peer(addr, "/vTorrent:test/".into(), tx)
            .unwrap();
        handle_headers(&mut node, addr, &headers_msg(&headers), PROTOCOL_VERSION)
            .await
            .unwrap();
        assert_eq!(
            node.peer_manager.network_best_height(),
            203,
            "a 200-header batch after block 3 raises the peer height to 203"
        );

        let vtorrent_p2p::peer::PeerCommand::Send(sent) = rx.try_recv().expect("getdata") else {
            panic!("expected a getdata request");
        };
        assert_eq!(sent.command_str(), "getdata");
        let req: GetDataMsg = decode_for_peer(&sent.payload, PROTOCOL_VERSION).unwrap();
        assert_eq!(
            req.items.len(),
            64,
            "only one bounded window may be in flight"
        );
        assert_eq!(req.items[0].hash, headers[0].hash());
        assert_eq!(req.items[63].hash, headers[63].hash());
        assert!(
            rx.try_recv().is_err(),
            "the remaining headers wait for the next sync round"
        );

        // A second seed answers the same broadcast; its batch must not start a
        // duplicate download while this window is in flight.
        handle_headers(&mut node, addr, &headers_msg(&headers), PROTOCOL_VERSION)
            .await
            .unwrap();
        assert!(
            rx.try_recv().is_err(),
            "a second header batch must not duplicate the in-flight window"
        );

        // The rest of the batch is queued: completing the window asks for the
        // next 64 bodies without another getheaders round.
        node.sync_window = None;
        node.request_next_window().await;
        let vtorrent_p2p::peer::PeerCommand::Send(next) = rx.try_recv().expect("next body window")
        else {
            panic!("expected the next getdata request");
        };
        let next_req: GetDataMsg = decode_for_peer(&next.payload, PROTOCOL_VERSION).unwrap();
        assert_eq!(next_req.items.len(), 64);
        assert_eq!(next_req.items[0].hash, headers[64].hash());
        assert_eq!(next_req.items[63].hash, headers[127].hash());
    }

    #[tokio::test]
    async fn tip_polling_ignores_a_stale_network_height() {
        let mut node = test_node();
        let genesis = {
            let chain = node.chain.lock().await;
            chain.best_hash().unwrap()
        };
        {
            let mut chain = node.chain.lock().await;
            chain.add_block(coinbase_block(genesis, 0, 1)).unwrap();
        }
        let addr = peer(39);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        node.peer_manager
            .register_virtual_peer(addr, "/vTorrent:test/".into(), tx)
            .unwrap();
        assert_eq!(node.peer_manager.network_best_height(), 0);
        node.request_blocks_from_peers().await;
        let vtorrent_p2p::peer::PeerCommand::Send(sent) =
            rx.try_recv().expect("getheaders at the tip")
        else {
            panic!("expected a getheaders broadcast");
        };
        assert_eq!(sent.command_str(), "getheaders");
    }

    #[tokio::test]
    async fn sync_window_skips_fresh_broadcasts_and_retries_stale() {
        let mut node = test_node();
        let addr = peer(38);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        node.peer_manager
            .register_virtual_peer(addr, "/vTorrent:test/".into(), tx)
            .unwrap();

        node.sync_window = Some(([0x11; 32], std::time::Instant::now()));
        node.request_blocks_from_peers().await;
        assert!(
            rx.try_recv().is_err(),
            "a fresh window must suppress additional getheaders broadcasts"
        );

        node.sync_window = Some((
            [0x11; 32],
            std::time::Instant::now() - std::time::Duration::from_secs(31),
        ));
        node.request_blocks_from_peers().await;
        let vtorrent_p2p::peer::PeerCommand::Send(sent) =
            rx.try_recv().expect("getheaders after timeout")
        else {
            panic!("expected a getheaders broadcast");
        };
        assert_eq!(sent.command_str(), "getheaders");
        assert!(
            node.sync_window.is_none(),
            "a stale window must be cleared before the retry"
        );
    }

    #[tokio::test]
    async fn headers_do_not_request_a_detached_batch() {
        let mut node = test_node();
        let mut headers = Vec::new();
        let mut prev = [0x42; 32];
        let mut modifier = 0;
        for height in 100..=299 {
            let block = coinbase_block(prev, modifier, height);
            prev = block.hash();
            modifier = block.header.stake_modifier;
            headers.push(block.header);
        }

        let addr = peer(37);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        node.peer_manager
            .register_virtual_peer(addr, "/vTorrent:test/".into(), tx)
            .unwrap();
        handle_headers(&mut node, addr, &headers_msg(&headers), PROTOCOL_VERSION)
            .await
            .unwrap();

        assert!(
            rx.try_recv().is_err(),
            "a batch that does not connect to the local chain must not fetch bodies"
        );
    }

    struct MapBodySource {
        blocks: HashMap<[u8; 32], Block>,
    }

    impl crate::chain::BlockBodySource for MapBodySource {
        fn block_body(&self, hash: &[u8; 32]) -> Option<Block> {
            self.blocks.get(hash).cloned()
        }
        fn block_body_at_height(&self, _height: u32) -> Option<Block> {
            None
        }
    }

    #[tokio::test]
    async fn getdata_serves_a_pruned_main_chain_body_from_the_store() {
        let mut node = test_node();
        let mut blocks = HashMap::new();
        let pruned_hash;
        {
            let mut chain = node.chain.lock().await;
            chain.set_max_reorg_depth(2);
            chain.set_block_body_cache(4);
            let mut prev = chain.best_hash().unwrap();
            let mut modifier = chain.get_header(&prev).unwrap().stake_modifier;
            let mut hashes = vec![prev];
            for height in 1..=10 {
                let block = coinbase_block(prev, modifier, height);
                prev = block.hash();
                modifier = block.header.stake_modifier;
                hashes.push(prev);
                blocks.insert(prev, block.clone());
                chain.add_block(block).unwrap();
            }
            pruned_hash = hashes[5];
            assert!(
                chain.get_block(&pruned_hash).is_none(),
                "the old body must be pruned from memory"
            );
            assert!(
                chain.get_header(&pruned_hash).is_some(),
                "the header must be retained"
            );
            chain.set_body_source(std::sync::Arc::new(MapBodySource { blocks }));
        }

        let addr = peer(34);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        node.peer_manager
            .register_virtual_peer(addr, "/vTorrent:test/".into(), tx)
            .unwrap();
        let msg = v2_msg(
            "getdata",
            &GetDataMsg {
                items: vec![InvItem {
                    inv_type: InvType::Block,
                    hash: pruned_hash,
                }],
            },
        );
        handle_getdata(&mut node, addr, &msg, PROTOCOL_VERSION)
            .await
            .unwrap();

        let command = rx.try_recv().expect("a response message");
        let vtorrent_p2p::peer::PeerCommand::Send(sent) = command else {
            panic!("expected the served block to be sent");
        };
        assert_eq!(
            sent.command_str(),
            "block",
            "a pruned body must be served from the store, not answered with notfound"
        );
    }

    #[tokio::test]
    async fn getdata_budget_is_tracked_per_peer_connection() {
        let mut node = test_node();
        let hash = node.chain.lock().await.best_hash().unwrap();
        let msg = v2_msg(
            "getdata",
            &GetDataMsg {
                items: vec![InvItem {
                    inv_type: InvType::Block,
                    hash,
                }],
            },
        );
        let (tx30, _rx30) = tokio::sync::mpsc::channel(4);
        let (tx31, _rx31) = tokio::sync::mpsc::channel(4);
        node.peer_manager
            .register_virtual_peer(peer(30), "/vTorrent:test/".into(), tx30)
            .unwrap();
        node.peer_manager
            .register_virtual_peer(peer(31), "/vTorrent:test/".into(), tx31)
            .unwrap();
        handle_getdata(&mut node, peer(30), &msg, PROTOCOL_VERSION)
            .await
            .unwrap();
        handle_getdata(&mut node, peer(31), &msg, PROTOCOL_VERSION)
            .await
            .unwrap();
        assert!(node.peer_served_bytes.contains_key(&peer(30)));
        assert!(node.peer_served_bytes.contains_key(&peer(31)));
        assert_eq!(node.peer_served_bytes.len(), 2);
        assert!(
            GETDATA_BYTE_BUDGET >= 2 * crate::consensus::MAX_BLOCK_SIZE as u64 * 60,
            "the hourly budget must cover a full 2 MB-block chain"
        );
    }

    #[tokio::test]
    async fn getdata_budget_is_shared_by_public_peers_on_one_ip() {
        let mut node = test_node();
        let hash = node.chain.lock().await.best_hash().unwrap();
        let msg = v2_msg(
            "getdata",
            &GetDataMsg {
                items: vec![InvItem {
                    inv_type: InvType::Block,
                    hash,
                }],
            },
        );
        let first: SocketAddr = ([203, 0, 113, 10], 1000).into();
        let second: SocketAddr = ([203, 0, 113, 10], 1001).into();
        let (tx1, _rx1) = tokio::sync::mpsc::channel(4);
        let (tx2, _rx2) = tokio::sync::mpsc::channel(4);
        node.peer_manager
            .register_virtual_peer(first, "/vTorrent:test/".into(), tx1)
            .unwrap();
        node.peer_manager
            .register_virtual_peer(second, "/vTorrent:test/".into(), tx2)
            .unwrap();
        handle_getdata(&mut node, first, &msg, PROTOCOL_VERSION)
            .await
            .unwrap();
        handle_getdata(&mut node, second, &msg, PROTOCOL_VERSION)
            .await
            .unwrap();
        assert_eq!(node.peer_served_bytes.len(), 1);
        assert!(node
            .peer_served_bytes
            .contains_key(&SocketAddr::from(([203, 0, 113, 10], 0))));
    }

    #[tokio::test]
    async fn getdata_does_not_charge_a_dropped_send() {
        let mut node = test_node();
        let hash = node.chain.lock().await.best_hash().unwrap();
        let msg = v2_msg(
            "getdata",
            &GetDataMsg {
                items: vec![InvItem {
                    inv_type: InvType::Block,
                    hash,
                }],
            },
        );
        let addr = peer(32);
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        tx.try_send(vtorrent_p2p::peer::PeerCommand::Send(NetMessage::new(
            "ping",
            Vec::new(),
        )))
        .unwrap();
        node.peer_manager
            .register_virtual_peer(addr, "/vTorrent:test/".into(), tx)
            .unwrap();
        handle_getdata(&mut node, addr, &msg, PROTOCOL_VERSION)
            .await
            .unwrap();
        let (served, _) = node
            .peer_served_bytes
            .get(&addr)
            .copied()
            .unwrap_or((0, std::time::Instant::now()));
        assert_eq!(served, 0, "a dropped send must not consume budget");
    }

    #[tokio::test]
    async fn overlayaddr_enqueues_remote_candidates() {
        let mut node = test_node();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        node.overlay_candidate_tx = Some(tx);
        let peer_id = "a".repeat(64);
        let endpoint = format!("{peer_id}@198.51.100.10:22526");
        let message = v2_msg(
            "overlayaddr",
            &vtorrent_p2p::message::OverlayAddrMsg {
                endpoints: vec![endpoint],
            },
        );
        let addr = peer(50);
        node.peer_versions.insert(addr, PROTOCOL_VERSION);
        dispatch_message(&mut node, addr, message).await.unwrap();
        let candidate = rx.try_recv().expect("candidate must be queued");
        assert_eq!(candidate.endpoint.unwrap().node_id, peer_id);
    }

    #[test]
    fn overlay_addr_policy_rejects_self_and_private_and_clears_foreign_lan() {
        let id = "a".repeat(64);
        let endpoint =
            vtorrent_overlay::Endpoint::new(id.clone(), "10.1.2.3:22526".parse().unwrap())
                .with_lan("10.0.0.5:22526".parse().unwrap());
        assert!(
            accept_overlay_addr(endpoint.clone(), Some(&id), peer(1), false).is_none(),
            "a peer must never be told to punch ourselves"
        );
        assert!(
            accept_overlay_addr(endpoint.clone(), None, peer(1), false).is_none(),
            "private external endpoints are rejected on mainnet"
        );
        assert!(
            accept_overlay_addr(endpoint, None, peer(1), true).is_some(),
            "testnet allows private endpoint discovery"
        );

        let other =
            vtorrent_overlay::Endpoint::new("b".repeat(64), "198.51.100.10:22526".parse().unwrap())
                .with_lan("10.0.0.5:22526".parse().unwrap());
        let foreign = accept_overlay_addr(
            other.clone(),
            None,
            "203.0.113.9:22526".parse().unwrap(),
            false,
        )
        .unwrap();
        assert!(
            foreign.lan_addr.is_none(),
            "a foreign LAN hint must be dropped"
        );
        let same =
            accept_overlay_addr(other, None, "10.0.0.9:22526".parse().unwrap(), false).unwrap();
        assert!(same.lan_addr.is_some(), "same-subnet LAN hints are kept");
    }

    #[tokio::test]
    async fn overlayaddr_quota_drops_excess_messages_without_banning() {
        let mut node = test_node();
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        node.overlay_candidate_tx = Some(tx);
        let addr = peer(51);
        node.peer_versions.insert(addr, PROTOCOL_VERSION);
        for i in 0..8u16 {
            let message = v2_msg(
                "overlayaddr",
                &vtorrent_p2p::message::OverlayAddrMsg {
                    endpoints: vec![format!("{}@198.51.100.{}:22526", "c".repeat(64), i + 1)],
                },
            );
            dispatch_message(&mut node, addr, message).await.unwrap();
            assert!(rx.try_recv().is_ok(), "message {i} should be accepted");
        }
        let excess = v2_msg(
            "overlayaddr",
            &vtorrent_p2p::message::OverlayAddrMsg {
                endpoints: vec![format!("{}@198.51.100.99:22526", "c".repeat(64))],
            },
        );
        dispatch_message(&mut node, addr, excess).await.unwrap();
        assert!(rx.try_recv().is_err(), "the ninth message must be dropped");
        assert!(
            !node.peer_manager.is_banned(addr).await,
            "quota enforcement is a drop, not a ban"
        );
    }

    #[tokio::test]
    async fn handle_blocktxn_without_pending_compact_block_is_tolerated() {
        let mut node = test_node();
        let msg = NetMessage::new(
            "blocktxn",
            serde_json::to_vec(&BlockTxnMsg {
                block_hash: [0x44; 32],
                transactions: vec![],
            })
            .unwrap(),
        );
        handle_blocktxn(&mut node, peer(9), &msg).await.unwrap();
        assert!(!node.peer_manager.is_banned(peer(9)).await);
    }
}

/// Apply the PEX admission policy to one advertised endpoint.
fn accept_overlay_addr(
    endpoint: vtorrent_overlay::Endpoint,
    self_id: Option<&str>,
    peer_addr: SocketAddr,
    allow_private: bool,
) -> Option<vtorrent_overlay::Endpoint> {
    if self_id == Some(endpoint.node_id.as_str()) {
        return None;
    }
    if !vtorrent_overlay::endpoint::is_candidate_addr(endpoint.addr, allow_private) {
        return None;
    }
    let mut endpoint = endpoint;
    if let Some(lan) = endpoint.lan_addr {
        if !same_subnet(peer_addr.ip(), lan.ip()) {
            endpoint.lan_addr = None;
        }
    }
    Some(endpoint)
}

fn same_subnet(a: std::net::IpAddr, b: std::net::IpAddr) -> bool {
    match (a, b) {
        (std::net::IpAddr::V4(a), std::net::IpAddr::V4(b)) => a.octets()[..3] == b.octets()[..3],
        (std::net::IpAddr::V6(a), std::net::IpAddr::V6(b)) => {
            a.segments()[..4] == b.segments()[..4]
        }
        _ => false,
    }
}

/// Validate an unauthenticated DEX order announcement before it reaches the
/// order book. Bounds the fields that gossip can otherwise grow without limit.
fn valid_dex_announcement(ann: &crate::atomic_swap::OrderAnnouncement, now: u32) -> bool {
    use crate::atomic_swap::{MAX_HTLC_LOCKTIME, MIN_HTLC_LOCKTIME};

    let maker_ok = vtorrent_core::address::validate_p2pkh(&ann.maker_address).is_ok()
        && ann.maker_address.len() <= 128;
    let btc_ok = match &ann.maker_btc_address {
        None => true,
        Some(address) => {
            address.len() <= 100
                && address
                    .parse::<bitcoin::Address<bitcoin::address::NetworkUnchecked>>()
                    .is_ok()
        }
    };
    let pq_ok = ann.maker_pq_address.as_deref().is_none_or(|address| {
        address.len() <= 64 && vtorrent_pq::PqAddress::parse(address).is_ok()
    });
    let expiry_ok = ann.expiry >= now.saturating_add(MIN_HTLC_LOCKTIME)
        && ann.expiry <= now.saturating_add(MAX_HTLC_LOCKTIME);
    maker_ok
        && btc_ok
        && pq_ok
        && expiry_ok
        && ann.target_asset.len() <= 64
        && ann.vtr_amount > 0
        && ann.target_amount > 0
        && ann.vtr_amount <= crate::consensus::MAX_MONEY
        && ann.target_amount <= crate::consensus::MAX_MONEY
}

/// Rate-limit and dispatch an inbound P2P message.
///
/// Extracted from `Node::handle_message` so the routing table is testable
/// independently of the connection loop. `MAX_MSGS_PER_WINDOW` and
/// `MSG_WINDOW_SECS` are re-exported from `super`.
pub(crate) async fn dispatch_message(
    node: &mut Node,
    peer_addr: SocketAddr,
    msg: NetMessage,
) -> Result<()> {
    use super::MSG_WINDOW_SECS;
    use crate::atomic_swap::OrderAnnouncement;
    use vtorrent_p2p::ban_manager::Misbehaviour;
    use vtorrent_p2p::message::{AddrMsg, FeeFilterMsg, PingMsg, SendCmpctMsg};

    // V2 wire sniffing: bincode for V2 peers (>=2, not legacy 70001), JSON fallback.
    // Unknown commands are ignored (not banned) to allow rolling upgrades.
    let peer_version = node
        .peer_versions
        .get(&peer_addr)
        .copied()
        .unwrap_or(vtorrent_p2p::message::LEGACY_PROTOCOL_VERSION);

    // Unknown commands are ignored before rate limiting so
    // forward-compatible chatter can never trip the flood budget.
    // Keep in sync with the match arms below.
    const KNOWN_COMMANDS: &[&str] = &[
        "addr",
        "overlayaddr",
        "getaddr",
        "inv",
        "block",
        "tx",
        "getblocks",
        "sendcmpct",
        "cmpctblock",
        "getblocktxn",
        "blocktxn",
        "ping",
        "pong",
        "feefilter",
        "notfound",
        "getdata",
        "getheaders",
        "headers",
        "getproof",
        "proof",
        "dexorder",
    ];
    if !KNOWN_COMMANDS.contains(&msg.command_str()) {
        tracing::trace!(
            "Unknown command '{}' from {} — ignored",
            msg.command_str(),
            peer_addr
        );
        return Ok(());
    }

    // Per-peer flood rate limiting: a peer that exceeds the message budget
    // within a window is banned and disconnected. Bulk-data payloads
    // (`block`/`tx`) draw from a 10x budget — sync bursts legitimately
    // exceed the control budget, while each payload stays size-capped and
    // fully validated with violations banned as usual.
    let now = super::now_secs();
    // `notfound` is a protocol-generated response to a getdata batch and can
    // legitimately arrive hundreds at a time; count it against the larger
    // data budget rather than the control budget. `getdata` is the sync
    // request that produces the bulk payloads; a catching-up peer legitimately
    // sends hundreds of small requests per window, and the egress byte budget
    // still bounds the response.
    let is_bulk_data = is_bulk_data_command(msg.command_str());
    let payload_bytes = msg.payload.len() as u64;
    let (over_messages, over_bytes, msg_budget, byte_budget) = {
        let (msg_budget, byte_budget, counts, bytes) = if is_bulk_data {
            (
                super::MAX_DATA_MSGS_PER_WINDOW,
                super::MAX_DATA_BYTES_PER_WINDOW,
                &mut node.peer_data_msg_counts,
                Some(&mut node.peer_data_bytes),
            )
        } else {
            (
                super::MAX_MSGS_PER_WINDOW,
                0,
                &mut node.peer_msg_counts,
                None,
            )
        };
        let (count, window_start) = counts.entry(peer_addr).or_insert((0, now));
        if now.saturating_sub(*window_start) >= MSG_WINDOW_SECS {
            *count = 0;
            *window_start = now;
        }
        *count += 1;
        let over_bytes = if let Some(bytes) = bytes {
            let (served, byte_start) = bytes.entry(peer_addr).or_insert((0, now));
            if now.saturating_sub(*byte_start) >= MSG_WINDOW_SECS {
                *served = 0;
                *byte_start = now;
            }
            *served = served.saturating_add(payload_bytes);
            byte_budget > 0 && *served > byte_budget
        } else {
            false
        };
        (
            over_window_budget(*count, 0, msg_budget, 0),
            over_bytes,
            msg_budget,
            byte_budget,
        )
    };
    if over_messages || over_bytes {
        let reason = if over_messages {
            format!("{msg_budget} messages/{MSG_WINDOW_SECS}s")
        } else {
            format!("{byte_budget} bytes/{MSG_WINDOW_SECS}s")
        };
        if should_ban_rate_limit(peer_addr) {
            tracing::warn!("Peer {} exceeded {}; banning", peer_addr, reason);
            node.peer_manager
                .record_misbehaviour(peer_addr, Misbehaviour::Custom(100))
                .await;
        } else {
            tracing::warn!(
                "Bootstrap seed {} exceeded {}; disconnecting without ban",
                peer_addr,
                reason
            );
            node.peer_manager.disconnect(peer_addr).await;
        }
        return Ok(());
    }

    // Any message that passes flood control proves the peer is alive:
    // clear a pending ping so bulk transfers (hundreds of back-to-back
    // blocks) can never trigger a false "no pong" disconnect. Malformed
    // content still scores misbehaviour below and bans within a few hits.
    node.peer_ping_nonces.remove(&peer_addr);

    match msg.command_str() {
        // ── PEX: Peer Exchange ────────────────────────────────────────────
        "overlayaddr" => {
            // 16 endpoints * ~180 bytes of wire text + framing. Anything
            // larger is malformed, and rejecting before decode avoids a
            // bincode length-prefix allocation from an untrusted peer.
            const MAX_OVERLAY_ADDR_PAYLOAD: usize = 4096;
            const OVERLAY_ADDR_BUDGET: u64 = 8;
            const OVERLAY_ADDR_WINDOW_SECS: u64 = 60;
            if msg.payload.len() > MAX_OVERLAY_ADDR_PAYLOAD {
                node.peer_manager
                    .record_misbehaviour(peer_addr, Misbehaviour::OversizedMessage)
                    .await;
                return Ok(());
            }
            let now = super::now_secs();
            let (count, window_start) = node
                .peer_overlay_addr_counts
                .entry(peer_addr)
                .or_insert((0, now));
            if now.saturating_sub(*window_start) >= OVERLAY_ADDR_WINDOW_SECS {
                *count = 0;
                *window_start = now;
            }
            *count += 1;
            if *count > OVERLAY_ADDR_BUDGET {
                tracing::debug!(peer = %peer_addr, "overlayaddr quota exceeded; dropping");
                return Ok(());
            }
            if let Ok(overlay_msg) = decode_for_peer::<OverlayAddrMsg>(&msg.payload, peer_version) {
                let self_id = node
                    .overlay
                    .as_ref()
                    .map(|overlay| overlay.keypair.node_id());
                let mut accepted = 0usize;
                for wire in overlay_msg
                    .endpoints
                    .into_iter()
                    .take(OverlayAddrMsg::MAX_ENDPOINTS)
                {
                    let Some(endpoint) = vtorrent_overlay::Endpoint::from_wire(&wire) else {
                        continue;
                    };
                    let Some(endpoint) = accept_overlay_addr(
                        endpoint,
                        self_id.as_deref(),
                        peer_addr,
                        node.config.testnet,
                    ) else {
                        continue;
                    };
                    if let Some(tx) = node.overlay_candidate_tx.as_ref() {
                        let candidate = crate::node::overlay_discovery::OverlayCandidate {
                            endpoint: Some(endpoint.clone()),
                            addr: endpoint.addr,
                            source: crate::node::overlay_discovery::OverlayCandidateSource::Pex,
                        };
                        if tx.try_send(candidate).is_err() {
                            break;
                        }
                        accepted += 1;
                    }
                }
                tracing::debug!(peer = %peer_addr, accepted, "Received overlayaddr");
            } else {
                node.peer_manager
                    .record_misbehaviour(peer_addr, Misbehaviour::MalformedMessage)
                    .await;
            }
        }

        "addr" => {
            if let Ok(mut addr_msg) = serde_json::from_slice::<AddrMsg>(&msg.payload) {
                // Truncate oversized announcements: the address book caps
                // at 10k entries anyway, so anything beyond MAX_ADDR_PER_MSG
                // per message is wasted parse work from an untrusted peer.
                if addr_msg.addrs.len() > vtorrent_p2p::pex::MAX_ADDR_PER_MSG {
                    tracing::debug!(
                        "addr from {} with {} entries — truncating to {}",
                        peer_addr,
                        addr_msg.addrs.len(),
                        vtorrent_p2p::pex::MAX_ADDR_PER_MSG
                    );
                    addr_msg.addrs.truncate(vtorrent_p2p::pex::MAX_ADDR_PER_MSG);
                }
                // Per-peer quota: without it one peer can fill the whole
                // address book and evict legitimate entries (single-peer
                // eclipse). The window resets hourly.
                const PEX_PER_PEER_QUOTA: u32 = 2_000;
                const PEX_QUOTA_WINDOW: std::time::Duration = std::time::Duration::from_secs(3600);
                let now = std::time::Instant::now();
                let pex_key = peer_addr.ip().to_canonical();
                let (used, window_start) = node
                    .pex_contributions
                    .get(&pex_key)
                    .copied()
                    .unwrap_or((0, now));
                let (used, window_start) = if now.duration_since(window_start) >= PEX_QUOTA_WINDOW {
                    (0, now)
                } else {
                    (used, window_start)
                };
                if used >= PEX_PER_PEER_QUOTA {
                    tracing::debug!(
                        "PEX: {} exceeded its address quota ({}); ignoring",
                        peer_addr,
                        PEX_PER_PEER_QUOTA
                    );
                    node.pex_contributions.insert(pex_key, (used, window_start));
                    return Ok(());
                }
                let allowed = (PEX_PER_PEER_QUOTA - used) as usize;
                if addr_msg.addrs.len() > allowed {
                    addr_msg.addrs.truncate(allowed);
                }
                node.pex_contributions
                    .insert(pex_key, (used + addr_msg.addrs.len() as u32, window_start));
                // Bound the map itself: entries are only pruned on use, so a
                // flood of distinct source addresses would grow it. Evict by
                // count — `retain(age < WINDOW)` kept the freshest entries,
                // which is what a flood produces, so it never shrank.
                if node.pex_contributions.len() > 10_000 {
                    let mut entries: Vec<(std::net::IpAddr, std::time::Instant)> = node
                        .pex_contributions
                        .iter()
                        .map(|(addr, (_, start))| (*addr, *start))
                        .collect();
                    entries.sort_by_key(|(_, start)| *start);
                    let excess = entries.len() - 7_500;
                    for (addr, _) in entries.into_iter().take(excess) {
                        node.pex_contributions.remove(&addr);
                    }
                }
                let count = addr_msg.addrs.len();
                node.peer_manager.handle_addr_msg(&addr_msg);
                tracing::debug!("PEX: Received {} addresses from {}", count, peer_addr);
            } else {
                node.peer_manager
                    .record_misbehaviour(peer_addr, Misbehaviour::MalformedMessage)
                    .await;
            }
        }

        "getaddr" => {
            // `addr` responses are up to ~1000 entries and are not covered by
            // the getdata byte budget, so allow only a small number per hour
            // per source. A node that legitimately needs peers reconnects.
            const ADDR_RESPONSES_PER_HOUR: u32 = 4;
            const ADDR_WINDOW: std::time::Duration = std::time::Duration::from_secs(3600);
            let now = std::time::Instant::now();
            let key = peer_addr.ip().to_canonical();
            let (count, window_start) =
                node.peer_addr_served.get(&key).copied().unwrap_or((0, now));
            let (count, window_start) = if now.duration_since(window_start) >= ADDR_WINDOW {
                (0, now)
            } else {
                (count, window_start)
            };
            if count >= ADDR_RESPONSES_PER_HOUR {
                node.peer_addr_served.insert(key, (count, window_start));
                tracing::debug!("PEX: addr request from {} rate-limited", peer_addr);
                return Ok(());
            }
            let response = node.peer_manager.build_addr_response();
            node.peer_manager.send_to(peer_addr, response).await;
            node.peer_addr_served
                .insert(key, (count.saturating_add(1), window_start));
            if node.peer_addr_served.len() > 10_000 {
                let mut entries: Vec<(std::net::IpAddr, std::time::Instant)> = node
                    .peer_addr_served
                    .iter()
                    .map(|(addr, (_, start))| (*addr, *start))
                    .collect();
                entries.sort_by_key(|(_, start)| *start);
                let excess = entries.len() - 7_500;
                for (addr, _) in entries.into_iter().take(excess) {
                    node.peer_addr_served.remove(&addr);
                }
            }
            tracing::debug!("PEX: Sent addr response to {}", peer_addr);
        }

        // ── Inventory (V2 bincode with JSON fallback) ─────────────────────
        "inv" => {
            handle_inv(node, peer_addr, &msg, peer_version).await?;
        }

        "block" => {
            handle_block(node, peer_addr, &msg, peer_version).await?;
        }

        "tx" => {
            handle_tx(node, peer_addr, &msg, peer_version).await?;
        }

        "getblocks" => {
            handle_getblocks(node, peer_addr, &msg, peer_version).await?;
        }

        // ── Compact Block Relay (BIP-152) ─────────────────────────────────
        "sendcmpct" => {
            if let Ok(msg_data) = serde_json::from_slice::<SendCmpctMsg>(&msg.payload) {
                let state = node.compact_peers.entry(peer_addr).or_default();
                state.enabled = true;
                state.high_bandwidth = msg_data.high_bandwidth;
                state.version = msg_data.version;
                tracing::debug!(
                    "Peer {} supports compact blocks (high_bw={}, v={})",
                    peer_addr,
                    msg_data.high_bandwidth,
                    msg_data.version
                );
            }
        }

        "cmpctblock" => {
            handle_cmpctblock(node, peer_addr, &msg).await?;
        }

        "getblocktxn" => {
            handle_getblocktxn(node, peer_addr, &msg, peer_version).await?;
        }

        "blocktxn" => {
            handle_blocktxn(node, peer_addr, &msg).await?;
        }

        // ── Keepalive ─────────────────────────────────────────────────────
        "ping" => {
            // peer.rs already handles inbound ping→pong at the peer level;
            // this arm handles any ping that bubbles up (e.g. from test harness).
            if let Ok(ping) = decode_for_peer::<PingMsg>(&msg.payload, peer_version) {
                let payload = encode_for_peer(&PingMsg { nonce: ping.nonce }, peer_version);
                node.peer_manager
                    .send_to(peer_addr, NetMessage::new("pong", payload))
                    .await;
            }
        }

        "pong" => {
            // Validate the nonce matches what we sent
            if let Ok(pong) = decode_for_peer::<PingMsg>(&msg.payload, peer_version) {
                if let Some(&expected) = node.peer_ping_nonces.get(&peer_addr) {
                    if pong.nonce == expected {
                        node.peer_ping_nonces.remove(&peer_addr);
                        tracing::trace!("Pong from {} confirmed (nonce={})", peer_addr, pong.nonce);
                    } else {
                        tracing::warn!(
                            "Pong nonce mismatch from {}: expected {} got {}",
                            peer_addr,
                            expected,
                            pong.nonce
                        );
                    }
                }
            }
        }

        // ── Fee filter ────────────────────────────────────────────────────
        "feefilter" => {
            if let Ok(ff) = serde_json::from_slice::<FeeFilterMsg>(&msg.payload) {
                node.peer_fee_filters.insert(peer_addr, ff.feerate);
                tracing::debug!(
                    "feefilter: peer {} min fee rate = {} sat/kB",
                    peer_addr,
                    ff.feerate
                );
            }
        }

        // ── Not-found ─────────────────────────────────────────────────────
        "notfound" => {
            if let Ok(nf) = decode_for_peer::<InvMsg>(&msg.payload, peer_version) {
                for item in &nf.items {
                    // A compact-block transaction set that cannot fit the wire
                    // limit is reported as notfound. Fall back to the full
                    // block instead of leaving the pending reconstruction to
                    // expire.
                    if item.inv_type == InvType::Block
                        && node.pending_compact_blocks.remove(&item.hash).is_some()
                    {
                        let request = encode_for_peer(
                            &GetDataMsg {
                                items: vec![item.clone()],
                            },
                            peer_version,
                        );
                        node.peer_manager
                            .send_to(peer_addr, NetMessage::new("getdata", request))
                            .await;
                    }
                    tracing::debug!(
                        "notfound: peer {} does not have {:?} {}",
                        peer_addr,
                        item.inv_type,
                        hex::encode(item.hash)
                    );
                }
            }
        }

        // ── getdata: serve blocks and transactions to requesting peers ──────
        "getdata" => {
            handle_getdata(node, peer_addr, &msg, peer_version).await?;
        }

        // ── Header sync (getheaders / headers) ────────────────────────────
        "getheaders" => {
            handle_getheaders(node, peer_addr, &msg, peer_version).await?;
        }

        "headers" => {
            handle_headers(node, peer_addr, &msg, peer_version).await?;
        }

        "getproof" => {
            if let Ok(req) = decode_for_peer::<GetProofMsg>(&msg.payload, peer_version) {
                let proof = node.get_stake_proof(peer_addr, req.block_hash).await;
                let proof = proof.and_then(|proof| bincode::serialize(&proof).ok());
                let payload = encode_for_peer(
                    &ProofMsg {
                        block_hash: req.block_hash,
                        proof,
                    },
                    peer_version,
                );
                node.peer_manager
                    .send_to(peer_addr, NetMessage::new("proof", payload))
                    .await;
            } else {
                node.peer_manager
                    .record_misbehaviour(peer_addr, Misbehaviour::MalformedMessage)
                    .await;
            }
        }

        "proof" => {
            if let Ok(resp) = decode_for_peer::<ProofMsg>(&msg.payload, peer_version) {
                if let Some(bytes) = resp.proof {
                    if crate::node::chain::ensure_decode_len(
                        &bytes,
                        crate::consensus::MAX_BLOCK_SIZE,
                    )
                    .is_err()
                    {
                        return Ok(());
                    }
                    use bincode::Options as _;
                    let decoded = bincode::options()
                        .with_fixint_encoding()
                        .with_limit(crate::consensus::MAX_BLOCK_SIZE as u64)
                        .deserialize::<vtorrent_spv::stake::StakeProof>(&bytes);
                    if let Ok(proof) = decoded {
                        if node
                            .cache_canonical_stake_proof(resp.block_hash, proof)
                            .await
                            .is_some()
                        {
                            node.proof_retries.complete(&resp.block_hash);
                        }
                    }
                }
            } else {
                node.peer_manager
                    .record_misbehaviour(peer_addr, Misbehaviour::MalformedMessage)
                    .await;
            }
        }

        // ── DEX order gossip ─────────────────────────────────────────────
        "dexorder" => {
            if let Ok(ann) = serde_json::from_slice::<OrderAnnouncement>(&msg.payload) {
                // Validate gossiped fields before they reach the order book or
                // any error-message formatting: orders arrive unauthenticated,
                // and an unvalidated `maker_address` was previously echoed
                // through a byte-slice truncation (panic) on cancel.
                if !valid_dex_announcement(&ann, now as u32) || !ann.verify() {
                    node.peer_manager
                        .record_misbehaviour(peer_addr, Misbehaviour::MalformedMessage)
                        .await;
                    return Ok(());
                }
                let order_id = ann.order_id;
                if node.seen_orders.insert(order_id) {
                    // Bound the dedup set: it is never otherwise pruned, so a
                    // peer sending random order ids grows it without limit.
                    const MAX_SEEN_ORDERS: usize = 100_000;
                    if node.seen_orders.len() > MAX_SEEN_ORDERS {
                        node.seen_orders.clear();
                        node.seen_orders.insert(order_id);
                    }
                    if let Some(book) = &node.order_book {
                        book.write().await.add_order(ann.to_order());
                    }
                    // Re-broadcast to all peers except the sender.
                    let payload = serde_json::to_vec(&ann).unwrap_or_default();
                    for peer in node.peer_manager.connected_peers() {
                        if peer != peer_addr {
                            node.peer_manager
                                .send_to(peer, NetMessage::new("dexorder", payload.clone()))
                                .await;
                        }
                    }
                    tracing::debug!("DEX gossip: received order {}", hex::encode(order_id));
                }
            } else {
                node.peer_manager
                    .record_misbehaviour(peer_addr, Misbehaviour::MalformedMessage)
                    .await;
            }
        }

        cmd => {
            // Unknown commands are ignored for forward-compatible command additions.
            tracing::trace!("Unknown command '{}' from {} — ignored", cmd, peer_addr);
        }
    }
    Ok(())
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;
    use crate::node::{NodeConfig, MAX_MSGS_PER_WINDOW};
    use vtorrent_p2p::message::{FeeFilterMsg, PingMsg};

    fn test_node() -> Node {
        let config = NodeConfig {
            isolated: true,
            use_dht: false,
            use_overlay: false,
            ..NodeConfig::default()
        };
        Node::new(config).expect("test node creation failed")
    }

    fn peer(port: u16) -> SocketAddr {
        format!("127.0.0.1:{}", port).parse().unwrap()
    }

    #[tokio::test]
    async fn dispatch_unknown_command_is_ignored_not_banned() {
        let mut node = test_node();
        let addr = peer(20);
        let msg = NetMessage::new("totallyunknowncmd", vec![]);
        dispatch_message(&mut node, addr, msg).await.unwrap();
        let score = node
            .peer_manager
            .ban_manager
            .read()
            .await
            .score(peer(20).ip());
        assert_eq!(
            score, 0,
            "unknown commands must be ignored (rolling upgrades)"
        );
    }

    #[tokio::test]
    async fn dispatch_unknown_commands_skip_flood_budget() {
        use crate::node::MAX_MSGS_PER_WINDOW;
        let mut node = test_node();
        let addr = peer(25);
        let msg = NetMessage::new("futurecmd99", vec![]);
        for _ in 0..MAX_MSGS_PER_WINDOW + 1 {
            dispatch_message(&mut node, addr, msg.clone())
                .await
                .unwrap();
        }
        assert!(
            !node.peer_manager.is_banned(addr).await,
            "upgrade chatter must never trip the flood budget"
        );
    }

    #[tokio::test]
    async fn dispatch_notfound_uses_the_data_budget() {
        let mut node = test_node();
        let addr = peer(26);
        let msg = NetMessage::new(
            "notfound",
            bincode::serialize(&InvMsg { items: Vec::new() }).unwrap(),
        );
        for _ in 0..MAX_MSGS_PER_WINDOW + 1 {
            dispatch_message(&mut node, addr, msg.clone())
                .await
                .unwrap();
        }
        assert!(
            !node.peer_manager.is_banned(addr).await,
            "protocol-generated not-found responses must not trip the control budget"
        );
    }

    #[tokio::test]
    async fn dispatch_rate_limits_flooding_peers() {
        let mut node = test_node();
        let addr = peer(21);
        let msg = NetMessage::new("ping", serde_json::to_vec(&PingMsg { nonce: 1 }).unwrap());

        // MAX_MSGS_PER_WINDOW = 500; send 501 messages from the same peer.
        for _ in 0..MAX_MSGS_PER_WINDOW {
            dispatch_message(&mut node, addr, msg.clone())
                .await
                .unwrap();
        }
        // The next message trips the budget and bans the peer.
        dispatch_message(&mut node, addr, msg).await.unwrap();
        assert!(
            node.peer_manager.is_banned(addr).await,
            "peer exceeding the message budget must be banned"
        );
    }

    #[tokio::test]
    async fn dispatch_bulk_data_allows_control_budget_bursts() {
        let mut node = test_node();
        let addr = peer(24);
        // Small block with an unknown parent: lands in the orphan path
        // (deduped, unscored), isolating the rate limiter under test.
        let block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: [0x99u8; 32],
                merkle_root: [0u8; 32],
                utxo_root: [0u8; 32],
                timestamp: 1_700_000_000,
                bits: crate::genesis::GENESIS_BITS,
                nonce: 9999,
                stake_modifier: 0,
            },
            transactions: vec![],
        };
        let payload = bincode::serialize(&block).unwrap();
        let msg = NetMessage::new("block", payload);
        for _ in 0..MAX_MSGS_PER_WINDOW + 1 {
            dispatch_message(&mut node, addr, msg.clone())
                .await
                .unwrap();
        }
        assert!(
            !node.peer_manager.is_banned(addr).await,
            "a sync burst above the control budget must not ban"
        );
    }

    #[test]
    fn rate_limit_helpers_use_both_budgets() {
        assert!(!over_window_budget(50_000, 0, 50_000, 0));
        assert!(over_window_budget(50_001, 0, 50_000, 0));
        assert!(!over_window_budget(
            1,
            crate::node::MAX_DATA_BYTES_PER_WINDOW,
            50_000,
            crate::node::MAX_DATA_BYTES_PER_WINDOW
        ));
        assert!(over_window_budget(
            1,
            crate::node::MAX_DATA_BYTES_PER_WINDOW + 1,
            50_000,
            crate::node::MAX_DATA_BYTES_PER_WINDOW
        ));
    }

    #[test]
    fn bootstrap_seeds_are_disconnected_not_banned() {
        let seed: SocketAddr = "5.161.90.55:23526".parse().unwrap();
        assert!(
            !should_ban_rate_limit(seed),
            "a bootstrap seed must be disconnected, not banned"
        );
        assert!(should_ban_rate_limit(peer(23)));
    }

    #[tokio::test]
    async fn dispatch_malformed_addr_scores_misbehaviour() {
        let mut node = test_node();
        let addr = peer(22);
        let msg = NetMessage::new("addr", vec![0xff; 64]);
        dispatch_message(&mut node, addr, msg).await.unwrap();
        let score = node.peer_manager.ban_manager.read().await.score(addr.ip());
        assert_eq!(score, 20, "malformed addr must score MalformedMessage (20)");
    }

    #[tokio::test]
    async fn dispatch_getaddr_is_tolerated() {
        let mut node = test_node();
        let msg = NetMessage::new("getaddr", vec![]);
        dispatch_message(&mut node, peer(22), msg).await.unwrap();
        assert!(!node.peer_manager.is_banned(peer(22)).await);
    }

    #[tokio::test]
    async fn dispatch_feefilter_records_peer_minimum() {
        let mut node = test_node();
        let addr = peer(23);
        let msg = NetMessage::new(
            "feefilter",
            serde_json::to_vec(&FeeFilterMsg { feerate: 250 }).unwrap(),
        );
        dispatch_message(&mut node, addr, msg).await.unwrap();
        assert_eq!(node.peer_fee_filters.get(&addr), Some(&250));
    }

    #[tokio::test]
    async fn dispatch_pong_with_matching_nonce_clears_pending_ping() {
        let mut node = test_node();
        let addr = peer(23);
        node.peer_versions.insert(addr, PROTOCOL_VERSION);
        node.peer_ping_nonces.insert(addr, 4242);
        let msg = NetMessage::new(
            "pong",
            encode_for_peer(&PingMsg { nonce: 4242 }, PROTOCOL_VERSION),
        );
        dispatch_message(&mut node, addr, msg).await.unwrap();
        assert!(
            !node.peer_ping_nonces.contains_key(&addr),
            "matching pong must clear the pending ping nonce"
        );
    }

    #[tokio::test]
    async fn dispatch_unknown_command_is_ignored() {
        let mut node = test_node();
        let msg = NetMessage::new("somefuturecmd", vec![0x01]);
        dispatch_message(&mut node, peer(22), msg).await.unwrap();
        let score = node
            .peer_manager
            .ban_manager
            .read()
            .await
            .score(peer(22).ip());
        assert_eq!(score, 0);
    }
}

#[cfg(test)]
mod deserialize_limit_tests {
    use super::*;
    use crate::node::NodeConfig;

    fn test_node() -> Node {
        let config = NodeConfig {
            isolated: true,
            use_dht: false,
            use_overlay: false,
            ..NodeConfig::default()
        };
        Node::new(config).expect("test node creation failed")
    }

    /// A bincode block payload declaring a huge Vec length must fail the size
    /// limit instead of attempting the allocation (memory-amplification DoS).
    #[tokio::test]
    async fn test_deserialize_block_rejects_oversized_declared_length() {
        let node = test_node();
        // Hand-craft a bincode body declaring u64::MAX elements.
        let mut crafted = Vec::new();
        crafted.extend_from_slice(&u64::MAX.to_le_bytes());
        crafted.extend_from_slice(&[0u8; 16]);

        assert!(node.deserialize_block(&crafted).is_err());
        assert!(node.deserialize_tx(&crafted).is_err());
    }

    #[tokio::test]
    async fn test_deserialize_block_roundtrip_still_works() {
        let node = test_node();
        let mut chain = crate::chain::Chain::new_regtest().unwrap();
        chain
            .mint_to_address("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k", 1)
            .unwrap();
        let block = chain.get_block_at_height(1).unwrap().clone();
        let bytes = bincode::serialize(&block).unwrap();
        let decoded = node
            .deserialize_block(&bytes)
            .expect("valid block must decode");
        assert_eq!(decoded.hash(), block.hash());
    }

    #[test]
    fn test_capped_range_never_exceeds_max() {
        // Bulk sync responses must fit the receiver caps (500 blocks,
        // 2000 headers) or every round scores misbehaviour and the
        // syncing peer ends up banned.
        assert_eq!(capped_range(1, 4016, 500), (1, 500));
        assert_eq!(capped_range(3500, 4016, 500), (3500, 3999));
        assert_eq!(capped_range(4016, 4016, 500), (4016, 4016));
        assert_eq!(capped_range(1, 4016, 2000), (1, 2000));
    }

    #[test]
    fn test_chunk_getdata_items() {
        fn items(n: usize) -> Vec<InvItem> {
            (0..n)
                .map(|i| InvItem {
                    inv_type: InvType::Block,
                    hash: [i as u8; 32],
                })
                .collect()
        }
        // 501 items (what an unpatched peer announces) must go out as
        // 500 + 1 so no single getdata trips the receiver's 500 cap.
        let chunks = chunk_getdata(items(501));
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), 500);
        assert_eq!(chunks[1].len(), 1);
        assert_eq!(chunk_getdata(items(500)).len(), 1);
        assert!(chunk_getdata(items(0)).is_empty());
    }

    #[test]
    fn only_blocks_near_the_network_tip_are_relayed() {
        // Initial sync: historical block far behind the peer tip.
        assert!(!should_relay_block(100, 1_600));
        assert!(!should_relay_block(1_499, 1_600));
        // Near-tip and tip blocks still relay.
        assert!(should_relay_block(1_500, 1_600));
        assert!(should_relay_block(1_600, 1_600));
        // No peers / equal height.
        assert!(should_relay_block(0, 0));
    }

    #[test]
    fn getdata_uses_the_data_budget_not_the_control_budget() {
        for command in ["block", "tx", "notfound", "getdata"] {
            assert!(is_bulk_data_command(command), "{command}");
        }
        for command in [
            "version",
            "verack",
            "inv",
            "getheaders",
            "getblocks",
            "ping",
        ] {
            assert!(!is_bulk_data_command(command), "{command}");
        }
    }
}

#[cfg(test)]
mod ping_liveness_tests {
    use super::*;
    use crate::node::NodeConfig;
    use vtorrent_p2p::message::InvMsg;

    fn test_node() -> Node {
        let config = NodeConfig {
            isolated: true,
            use_dht: false,
            use_overlay: false,
            ..NodeConfig::default()
        };
        Node::new(config).expect("test node creation failed")
    }

    fn peer(port: u16) -> SocketAddr {
        format!("127.0.0.1:{}", port).parse().unwrap()
    }

    #[tokio::test]
    async fn dispatch_data_clears_pending_ping() {
        let mut node = test_node();
        let addr = peer(27);
        node.peer_ping_nonces.insert(addr, 999);
        let msg = NetMessage::new(
            "inv",
            serde_json::to_vec(&InvMsg { items: vec![] }).unwrap(),
        );
        dispatch_message(&mut node, addr, msg).await.unwrap();
        assert!(
            !node.peer_ping_nonces.contains_key(&addr),
            "protocol data from a peer must reset ping liveness"
        );
    }

    fn announcement(now: u32) -> crate::atomic_swap::OrderAnnouncement {
        crate::atomic_swap::OrderAnnouncement {
            order_id: [7; 32],
            signature: None,
            maker_address: "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
            maker_pq_address: None,
            maker_btc_address: Some("bcrt1q50rtrmj2f8vl9tem8qpfw36ylw5jg9j2dkku3w".into()),
            vtr_amount: 1_000_000,
            target_asset: "BTC".into(),
            target_amount: 100_000,
            hash_lock: Some([1; 32]),
            expiry: now + 3600,
        }
    }

    #[test]
    fn dex_announcement_validation_bounds_untrusted_fields() {
        let now = 1_800_000_000u32;
        assert!(super::valid_dex_announcement(&announcement(now), now));
        let mut oversized = announcement(now);
        oversized.maker_btc_address = Some("b".repeat(101));
        assert!(!super::valid_dex_announcement(&oversized, now));
        let mut invalid = announcement(now);
        invalid.maker_btc_address = Some("not-a-bitcoin-address".into());
        assert!(!super::valid_dex_announcement(&invalid, now));
        let mut too_soon = announcement(now);
        too_soon.expiry = now + 60;
        assert!(!super::valid_dex_announcement(&too_soon, now));
        let mut too_far = announcement(now);
        too_far.expiry = now + 8 * 24 * 3600;
        assert!(!super::valid_dex_announcement(&too_far, now));
        let mut with_pq = announcement(now);
        with_pq.maker_pq_address = Some(
            vtorrent_pq::PqKeypair::from_seed([9u8; 32])
                .address()
                .encode(),
        );
        assert!(super::valid_dex_announcement(&with_pq, now));
        let mut oversized_pq = announcement(now);
        oversized_pq.maker_pq_address = Some("Q".repeat(65));
        assert!(!super::valid_dex_announcement(&oversized_pq, now));
        let mut invalid_pq = announcement(now);
        invalid_pq.maker_pq_address = Some("Qnot-a-pq-address".into());
        assert!(!super::valid_dex_announcement(&invalid_pq, now));
    }

    #[test]
    fn dex_announcements_require_a_matching_maker_signature() {
        let now = 1_800_000_000u32;
        let key = vtorrent_core::keys::PrivateKey::from_bytes([0x42; 32], true).unwrap();
        let address = vtorrent_core::address::Address::from_pubkey(
            &key.public_key().unwrap(),
            true,
            vtorrent_core::network::mainnet::PUBKEY_ADDRESS_PREFIX,
        );
        let mut ann = announcement(now);
        ann.maker_address = address.to_string();
        ann.order_id = ann.compute_order_id();
        assert!(!ann.verify(), "an unsigned announcement must not verify");
        ann.sign(&key).unwrap();
        assert!(ann.verify(), "the maker's own signature must verify");

        let mut tampered = ann.clone();
        tampered.vtr_amount += 1;
        assert!(!tampered.verify(), "changing the terms must invalidate it");
        let mut wrong_id = ann.clone();
        wrong_id.order_id[0] ^= 0xff;
        assert!(!wrong_id.verify(), "a mismatched order id must fail");
    }
}
