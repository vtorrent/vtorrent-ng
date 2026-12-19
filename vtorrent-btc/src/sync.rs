//! Live Bitcoin header sync and Bloom-filter UTXO scan.

use crate::error::{BtcError, Result};
use crate::filters::{
    FilterHeaderStore, CFHEADERS_RANGE_LIMIT, CFILTERS_RANGE_LIMIT, CHECKPOINT_INTERVAL,
};
use crate::headers::HeaderChain;
use crate::p2p::{BtcPeer, RESPONSE_TIMEOUT};
use crate::utxo::{PriorState, RemovedOutput, UndoEntry, Utxo, UtxoSet};
use bitcoin::consensus::encode::serialize;
use bitcoin::hashes::Hash;
use bitcoin::p2p::message::NetworkMessage;
use bitcoin::p2p::message_blockdata::{GetHeadersMessage, Inventory};
use bitcoin::p2p::message_filter::{GetCFCheckpt, GetCFHeaders, GetCFilters};
use parking_lot::Mutex;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;
use tokio::time::{timeout, timeout_at, Duration, Instant};

const SYNC_PASS_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Bitcoin DNS seeds (mainnet).
pub const DNS_SEEDS: &[&str] = &[
    "seed.bitcoin.sipa.be",
    "dnsseed.bluematt.me",
    "dnsseed.bitcoin.dashjr.org",
];

/// Required funding depth before revealing an atomic-swap secret.
pub const BTC_SWAP_CONFIRMATIONS: u32 = 6;
/// Minimum time before BTC refund eligibility when revealing the secret.
pub const MIN_BTC_CLAIM_WINDOW: u32 = 3600;
const SWAP_SCAN_BLOCKS: u32 = 1_008;
/// Shared regtest can mine more than 1,008 blocks before a refund becomes due.
const REGTEST_SETTLEMENT_SCAN_BLOCKS: u32 = 4_032;
const MAX_SWAP_TIP_AGE: u64 = 2 * 3600;

mod swap_observation;
pub use swap_observation::{SwapAnchor, SwapScan};

fn swap_scan_start(network: bitcoin::Network, tip_height: u32, require_claim_window: bool) -> u32 {
    let blocks = if network == bitcoin::Network::Regtest && !require_claim_window {
        REGTEST_SETTLEMENT_SCAN_BLOCKS
    } else {
        SWAP_SCAN_BLOCKS
    };
    tip_height.saturating_sub(blocks - 1).max(1)
}

/// Resolve DNS seeds to socket addresses.
pub async fn resolve_seeds() -> Result<Vec<SocketAddr>> {
    let mut addrs = Vec::new();
    for seed in DNS_SEEDS {
        match tokio::net::lookup_host((*seed, 8333)).await {
            Ok(iter) => addrs.extend(iter),
            Err(e) => tracing::warn!("DNS seed {} failed: {}", seed, e),
        }
    }
    if addrs.is_empty() {
        return Err(BtcError::Dns("no DNS seeds resolved".into()));
    }
    Ok(addrs)
}

/// Broadcast a raw transaction to the Bitcoin network via the first reachable
/// seed peer. Returns the txid on success.
pub async fn broadcast_tx(raw: &[u8]) -> Result<[u8; 32]> {
    broadcast_tx_to(raw, bitcoin::Network::Bitcoin, &resolve_seeds().await?).await
}

/// Broadcast a raw transaction to a specific peer on a specific network.
/// Returns the txid on success.
pub async fn broadcast_tx_to(
    raw: &[u8],
    network: bitcoin::Network,
    addrs: &[SocketAddr],
) -> Result<[u8; 32]> {
    let tx: bitcoin::Transaction = bitcoin::consensus::encode::deserialize(raw)
        .map_err(|e| BtcError::Bitcoin(e.to_string()))?;
    let txid = tx.compute_txid().to_byte_array();
    tracing::debug!(
        "BTC broadcast: tx {} ({} bytes, {} in, {} out) to {:?}",
        hex::encode(txid),
        raw.len(),
        tx.input.len(),
        tx.output.len(),
        addrs
    );

    // Fan out to up to 3 peers concurrently for reliability.
    let fan_out = addrs.len().min(3);
    let addrs_slice = &addrs[..fan_out];

    let handles: Vec<_> = addrs_slice
        .iter()
        .map(|addr| {
            let tx = tx.clone();
            let addr = *addr;
            tokio::spawn(async move {
                match crate::p2p::BtcPeer::connect_with_network(addr, network).await {
                    Ok(mut peer) => peer.broadcast_tx(&tx).await.map(|_| addr),
                    Err(e) => Err(e),
                }
            })
        })
        .collect();

    let mut last_err = None;
    for handle in handles {
        match handle.await {
            Ok(Ok(addr)) => {
                tracing::info!(
                    "BTC transaction submitted to peer {}; acceptance unconfirmed",
                    addr
                );
                return Ok(txid);
            }
            Ok(Err(e)) => last_err = Some(e),
            Err(e) => last_err = Some(BtcError::P2p(e.to_string())),
        }
    }
    Err(last_err.unwrap_or_else(|| BtcError::P2p("no reachable peers".into())))
}

/// An IP prefix used to keep compact-filter peers in separate network groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NetworkGroup(u8, u32);

/// The network group an address belongs to, for peer-diversity checks.
///
/// Two addresses in the same group are likely controlled by the same operator
/// (same hosting provider or allocation), so counting them as independent peers
/// would let a sybil satisfy the agreement requirement. Bitcoin Core buckets
/// IPv4 by /16 and IPv6 by /32 for the same reason.
pub fn network_group(ip: std::net::IpAddr) -> NetworkGroup {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            NetworkGroup(4, u32::from(u16::from_be_bytes([o[0], o[1]])))
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return network_group(std::net::IpAddr::V4(v4));
            }
            let s = v6.segments();
            NetworkGroup(6, (u32::from(s[0]) << 16) | u32::from(s[1]))
        }
    }
}

/// Count distinct network groups among `addrs`.
fn distinct_network_groups(addrs: &[SocketAddr]) -> usize {
    addrs
        .iter()
        .map(|addr| network_group(addr.ip()))
        .collect::<std::collections::HashSet<_>>()
        .len()
}

/// A Bitcoin SPV sync engine.
pub struct BtcSync {
    headers: Arc<Mutex<HeaderChain>>,
    utxos: Arc<Mutex<UtxoSet>>,
    filter_headers: Arc<Mutex<FilterHeaderStore>>,
    addresses: Vec<String>,
    network: bitcoin::Network,
    coinbase_txids: Mutex<std::collections::HashSet<String>>,
    swap_scan: Mutex<Option<swap_observation::SwapScanTracker>>,
}

impl BtcSync {
    pub(crate) async fn verify_swap_funding(
        &self,
        htlc: &crate::htlc::BtcHtlc,
        funding_txid: [u8; 32],
        addrs: &[SocketAddr],
        now: u64,
    ) -> Result<()> {
        self.scan_swap_contract(htlc, funding_txid, addrs, now, true)
            .await
            .map(|_| ())
    }

    pub(crate) async fn scan_swap_contract(
        &self,
        htlc: &crate::htlc::BtcHtlc,
        funding_txid: [u8; 32],
        addrs: &[SocketAddr],
        now: u64,
        require_claim_window: bool,
    ) -> Result<SwapScan> {
        let required = if self.network == bitcoin::Network::Regtest {
            1
        } else {
            2
        };
        // Require distinct *network groups*, not merely distinct IPs: two
        // addresses in the same /16 (or one hosting provider) can be the same
        // operator, so counting them as independent would let a sybil satisfy
        // the agreement requirement and eclipse the scan.
        if distinct_network_groups(addrs) < required {
            return Err(BtcError::Sync(format!(
                "BTC contract verification requires {required} distinct compact-filter network groups"
            )));
        }
        let mut peers = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for addr in addrs
            .iter()
            .filter(|addr| seen.insert(network_group(addr.ip())))
            .take(8)
        {
            let attempt = async {
                let mut peer = BtcPeer::connect_with_network(*addr, self.network).await?;
                if !peer.supports_compact_filters() {
                    return Err(BtcError::Sync("BTC peer lacks compact filters".into()));
                }
                self.sync_once(&mut peer).await?;
                Ok(peer)
            };
            if let Ok(Ok(peer)) =
                tokio::time::timeout(std::time::Duration::from_secs(15), attempt).await
            {
                peers.push(peer);
                if peers.len()
                    >= if self.network == bitcoin::Network::Regtest {
                        1
                    } else {
                        3
                    }
                {
                    break;
                }
            }
        }
        if peers.len() < required {
            return Err(BtcError::Sync(format!(
                "BTC contract verification requires {required} distinct compact-filter network groups"
            )));
        }
        let (tip_hash, tip_height) = {
            let chain = self.headers.lock();
            let hash = chain
                .best_hash()
                .ok_or_else(|| BtcError::Sync("Missing BTC tip".into()))?;
            let tip = chain
                .get(&hash)
                .ok_or_else(|| BtcError::Sync("Missing BTC header".into()))?;
            if now.abs_diff(u64::from(tip.header.time)) > MAX_SWAP_TIP_AGE {
                return Err(BtcError::Sync(
                    "BTC tip is stale or too far in the future".into(),
                ));
            }
            // Bound median-time-past conservatively, including a tip whose
            // timestamp went backwards relative to recent headers.
            let mut cursor = hash;
            let mut latest_time = now;
            for _ in 0..11 {
                let header = chain
                    .get(&cursor)
                    .ok_or_else(|| BtcError::Sync("Missing BTC time ancestor".into()))?;
                latest_time = latest_time.max(u64::from(header.header.time));
                if header.height == 0 {
                    break;
                }
                cursor = header.header.prev_blockhash.to_byte_array();
            }
            if require_claim_window
                && (htlc.expiry < 500_000_000
                    || latest_time.saturating_add(u64::from(MIN_BTC_CLAIM_WINDOW))
                        >= u64::from(htlc.expiry))
            {
                return Err(BtcError::Sync(
                    "BTC chain time is too close to refund eligibility".into(),
                ));
            }
            (hash, tip.height)
        };
        let start = swap_scan_start(self.network, tip_height, require_claim_window);
        let mut last_error = BtcError::Sync("BTC contract scan did not complete".into());
        for peer in &mut peers {
            *self.utxos.lock() = UtxoSet::new();
            *self.swap_scan.lock() =
                Some(swap_observation::SwapScanTracker::new(htlc, funding_txid)?);
            match self.scan_utxos_bip158(peer, start).await {
                Ok(scanned) => {
                    if require_claim_window {
                        self.verify_scanned_swap(htlc, funding_txid, start, tip_hash, scanned)?;
                    }
                    return self.finish_swap_scan(start, tip_hash, scanned);
                }
                Err(error) => last_error = error,
            }
        }
        Err(last_error)
    }

    fn verify_scanned_swap(
        &self,
        htlc: &crate::htlc::BtcHtlc,
        funding_txid: [u8; 32],
        start: u32,
        tip_hash: [u8; 32],
        scanned: usize,
    ) -> Result<()> {
        let chain = self.headers.lock();
        let tip = chain.best_height();
        let expected = tip.checked_sub(start).map(|n| u64::from(n) + 1);
        if chain.best_hash() != Some(tip_hash) || expected != Some(scanned as u64) {
            return Err(BtcError::Sync(
                "BTC contract scan is incomplete or its tip changed".into(),
            ));
        }
        let txid = bitcoin::Txid::from_byte_array(funding_txid).to_string();
        let address = htlc.address()?;
        let set = self.utxos.lock();
        let output = set
            .list()
            .iter()
            .find(|u| u.txid == txid && u.vout == 0)
            .ok_or_else(|| {
                BtcError::Sync(
                    "BTC funding output is missing, unconfirmed, spent, or outside the scan window"
                        .into(),
                )
            })?;
        if output.value != htlc.amount || output.address != address || output.height < start {
            return Err(BtcError::Sync(
                "BTC funding output does not match the swap contract".into(),
            ));
        }
        let confirmations = tip
            .checked_sub(output.height)
            .map(|n| u64::from(n) + 1)
            .unwrap_or(0);
        if confirmations < u64::from(BTC_SWAP_CONFIRMATIONS) {
            return Err(BtcError::Sync(format!("BTC funding requires {BTC_SWAP_CONFIRMATIONS} confirmations; found {confirmations}")));
        }
        if self.coinbase_txids.lock().contains(&txid) && confirmations < 100 {
            return Err(BtcError::Sync("BTC funding coinbase is immature".into()));
        }
        Ok(())
    }

    pub fn new(
        headers: Arc<Mutex<HeaderChain>>,
        utxos: Arc<Mutex<UtxoSet>>,
        addresses: Vec<String>,
        network: bitcoin::Network,
    ) -> Self {
        Self {
            headers,
            utxos,
            filter_headers: Arc::new(Mutex::new(FilterHeaderStore::default())),
            addresses,
            network,
            coinbase_txids: Mutex::new(std::collections::HashSet::new()),
            swap_scan: Mutex::new(None),
        }
    }

    pub(crate) fn new_with_filter_headers(
        headers: Arc<Mutex<HeaderChain>>,
        utxos: Arc<Mutex<UtxoSet>>,
        filter_headers: Arc<Mutex<FilterHeaderStore>>,
        addresses: Vec<String>,
        network: bitcoin::Network,
    ) -> Self {
        Self {
            headers,
            utxos,
            filter_headers,
            addresses,
            network,
            coinbase_txids: Mutex::new(std::collections::HashSet::new()),
            swap_scan: Mutex::new(None),
        }
    }

    /// Build a `getheaders` message from the current tip.
    pub fn build_getheaders(&self) -> GetHeadersMessage {
        let headers = self.headers.lock();
        let locator = headers.block_locator();
        GetHeadersMessage {
            version: 70016,
            locator_hashes: locator,
            stop_hash: bitcoin::BlockHash::all_zeros(),
        }
    }

    /// Run one sync pass against a single peer.
    ///
    /// Header sync does not send a `filterload`: modern Bitcoin Core nodes
    /// disable BIP-37 bloom filters by default and disconnect peers that send
    /// one. The filter is only used by the UTXO scan.
    pub async fn sync_once(&self, peer: &mut BtcPeer) -> Result<usize> {
        timeout(SYNC_PASS_TIMEOUT, self.sync_headers(peer))
            .await
            .map_err(|_| BtcError::Sync("BTC header sync timed out".into()))?
    }

    async fn sync_headers(&self, peer: &mut BtcPeer) -> Result<usize> {
        let mut deadline = Instant::now() + RESPONSE_TIMEOUT;
        peer.send_until(
            NetworkMessage::GetHeaders(self.build_getheaders()),
            deadline,
        )
        .await?;

        let mut added = 0usize;
        loop {
            let msg = peer.recv_until(deadline).await?;
            tracing::debug!("BTC sync: received {:?}", msg);
            match msg {
                NetworkMessage::Headers(hdrs) => {
                    let batch_len = hdrs.len();
                    let last_hash = hdrs.last().map(|header| header.block_hash());
                    let mut batch_added = 0;
                    for h in hdrs {
                        if self
                            .headers
                            .lock()
                            .get(&h.block_hash().to_byte_array())
                            .is_some()
                        {
                            continue;
                        }
                        let raw = serialize(&h);
                        let height = {
                            let chain = self.headers.lock();
                            chain
                                .get(&h.prev_blockhash.to_byte_array())
                                .and_then(|parent| parent.height.checked_add(1))
                                .ok_or_else(|| BtcError::Sync("Missing BTC header parent".into()))?
                        };
                        self.headers.lock().add_header(&raw, height)?;
                        added += 1;
                        batch_added += 1;
                    }
                    // Bitcoin Core caps each `headers` message at 2000 entries.
                    // Keep requesting until the peer sends a short batch (or
                    // none), so a single sync pass advances the full chain.
                    if batch_len < 2000 {
                        break;
                    }
                    if batch_added == 0 {
                        return Err(BtcError::Sync("BTC header peer made no progress".into()));
                    }
                    let mut request = self.build_getheaders();
                    if let Some(hash) = last_hash {
                        request.locator_hashes.insert(0, hash);
                    }
                    deadline = Instant::now() + RESPONSE_TIMEOUT;
                    peer.send_until(NetworkMessage::GetHeaders(request), deadline)
                        .await?;
                }
                NetworkMessage::Ping(nonce) => {
                    peer.send_until(NetworkMessage::Pong(nonce), deadline)
                        .await?;
                }
                NetworkMessage::Verack | NetworkMessage::Version(_) => continue,
                _ => continue,
            }
        }
        Ok(added)
    }

    /// Record a confirmed output into the UTXO set.
    ///
    /// Test-only: the scan path journals its changes through
    /// [`Self::record_matching_outputs`], and an unjournalled insert here would
    /// let a caller diverge the set from the rollback record.
    #[cfg(test)]
    pub fn record_utxo(&self, txid: &str, vout: u32, value: u64, address: &str, height: u32) {
        self.utxos.lock().add(Utxo {
            txid: txid.to_string(),
            vout,
            value,
            address: address.to_string(),
            height,
        });
    }

    /// Record every output of `tx` that pays one of the wallet's addresses, and
    /// remove any previously-recorded output that this tx spends.
    ///
    /// Both effects are journalled under `height`, so a reorg can replay them
    /// backwards. Only outputs `add` actually inserted are journalled as
    /// created: replaying that entry must not remove a record the wallet held
    /// before this block.
    ///
    /// A spend the wallet itself sent has already left the set, so its record
    /// comes from the pending removal the send left behind. Retiring it here
    /// puts the removal in the confirming height's entry, which keeps the fold
    /// complete and lets the journal replay it.
    pub(crate) fn record_matching_outputs(&self, tx: &bitcoin::Transaction, height: u32) {
        let txid = tx.compute_txid().to_string();

        // Resolve which outputs belong to the wallet before touching the set, so
        // address parsing never runs under the UTXO lock.
        let mut matched = Vec::new();
        for (vout, out) in tx.output.iter().enumerate() {
            let script = out.script_pubkey.to_bytes();
            for addr in &self.addresses {
                let Ok(a) = bitcoin::Address::from_str(addr) else {
                    continue;
                };
                let Ok(a) = a.require_network(self.network) else {
                    continue;
                };
                if a.script_pubkey().to_bytes() == script {
                    matched.push((vout as u32, out.value.to_sat(), addr.clone()));
                }
            }
        }
        if tx.is_coinbase() && !matched.is_empty() {
            self.coinbase_txids.lock().insert(txid.clone());
        }

        let mut created = Vec::new();
        let mut removed = Vec::new();
        let mut utxos = self.utxos.lock();

        // Remove spent outputs: any input that references a UTXO we already
        // recorded is now spent and must be dropped from the set.
        for input in &tx.input {
            let prev_txid = input.previous_output.txid.to_string();
            let prev_vout = input.previous_output.vout;
            let removal =
                if let Some(pending) = utxos.take_pending_removal(&txid, &prev_txid, prev_vout) {
                    Some(pending)
                } else {
                    let prior = if let Some(reserved) = utxos.reserved_utxo(&prev_txid, prev_vout) {
                        PriorState::Reserved(reserved.clone())
                    } else if utxos.was_reserved_spent(&prev_txid, prev_vout) {
                        PriorState::SpentReserved
                    } else {
                        PriorState::Free
                    };
                    utxos
                        .outpoint(&prev_txid, prev_vout)
                        .map(|utxo| RemovedOutput { utxo, prior })
                };
            utxos.note_spend(&prev_txid, prev_vout);
            utxos.remove(&prev_txid, prev_vout);
            if let Some(removal) = removal {
                removed.push(removal);
            }
        }

        for (vout, value, addr) in matched {
            let utxo = Utxo {
                txid: txid.clone(),
                vout,
                value,
                address: addr,
                height,
            };
            if utxos.add(utxo.clone()) {
                created.push(utxo);
            }
        }

        if !created.is_empty() || !removed.is_empty() {
            utxos.push_undo(UndoEntry {
                height,
                created,
                removed,
            });
        }
    }

    async fn authenticate_filter_headers(
        &self,
        peer: &mut BtcPeer,
        start_height: u32,
    ) -> Result<usize> {
        use bitcoin::bip158::FilterHeader;

        if !peer.supports_compact_filters() {
            return Err(BtcError::Sync(format!(
                "peer {} does not advertise compact-filter support",
                peer.addr()
            )));
        }
        let (tip_height, tip_hash) = {
            let chain = self.headers.lock();
            let hash = chain
                .best_hash()
                .ok_or_else(|| BtcError::Sync("Bitcoin header chain is empty".into()))?;
            (
                chain.best_height(),
                bitcoin::BlockHash::from_byte_array(hash),
            )
        };

        const FILTER_TYPE_BASIC: u8 = 0;
        let deadline = Instant::now() + RESPONSE_TIMEOUT;
        peer.send_until(
            NetworkMessage::GetCFCheckpt(GetCFCheckpt {
                filter_type: FILTER_TYPE_BASIC,
                stop_hash: tip_hash,
            }),
            deadline,
        )
        .await?;
        let checkpoints = loop {
            match timeout_at(deadline, peer.recv()).await {
                Err(_) => return Err(BtcError::Sync("compact-filter checkpoint timeout".into())),
                Ok(Err(error)) => return Err(error),
                Ok(Ok(NetworkMessage::CFCheckpt(checkpoints))) => break checkpoints,
                Ok(Ok(NetworkMessage::Ping(nonce))) => {
                    peer.send_until(NetworkMessage::Pong(nonce), deadline)
                        .await?;
                }
                Ok(Ok(_)) => continue,
            }
        };
        if checkpoints.filter_type != FILTER_TYPE_BASIC || checkpoints.stop_hash != tip_hash {
            return Err(BtcError::Sync(
                "compact-filter checkpoint response does not match request".into(),
            ));
        }
        let retained_floor = self.headers.lock().retained_floor();
        let mut candidate = FilterHeaderStore::default();
        candidate.retain_checkpoints(retained_floor, tip_height);
        candidate.reconcile_checkpoints(
            tip_hash.to_byte_array(),
            tip_height,
            &checkpoints.filter_headers,
        )?;

        // Prefer the filter header already stored for the block before the
        // scan start. A fresh scan at the retained floor has no such record;
        // the first checkpoint in the range then authenticates the chain.
        let previous_header = if start_height == 0 {
            Some(FilterHeader::all_zeros())
        } else if start_height > retained_floor {
            let prev_hash = self
                .headers
                .lock()
                .hashes_from(start_height - 1)
                .first()
                .copied();
            prev_hash.and_then(|hash| self.filter_headers.lock().header_for(&hash))
        } else {
            None
        };
        let next_checkpoint = start_height
            .div_ceil(CHECKPOINT_INTERVAL)
            .saturating_mul(CHECKPOINT_INTERVAL);
        let (request_start, mut previous_header) = if let Some(previous) = previous_header {
            (start_height, Some(previous))
        } else if next_checkpoint <= tip_height {
            (start_height, None)
        } else {
            // No stored previous header and no checkpoint in the scan range:
            // authenticate from the last checkpoint below the start. The scan
            // still starts at `start_height`; the wider authenticated range
            // covers its filter headers.
            let checkpoint_height = start_height
                .saturating_sub(1)
                .checked_div(CHECKPOINT_INTERVAL)
                .unwrap_or(0)
                * CHECKPOINT_INTERVAL;
            if checkpoint_height > 0 {
                let header = candidate.checkpoint(checkpoint_height).ok_or_else(|| {
                    BtcError::Sync("missing compact-filter checkpoint anchor".into())
                })?;
                (checkpoint_height + 1, Some(header))
            } else {
                (0, Some(FilterHeader::all_zeros()))
            }
        };
        let block_hashes = self.headers.lock().hashes_from(request_start);
        if block_hashes.len() != tip_height.saturating_sub(request_start) as usize + 1 {
            return Err(BtcError::Sync(
                "Bitcoin main-chain header range is not contiguous".into(),
            ));
        }

        for (chunk_index, chunk) in block_hashes.chunks(CFHEADERS_RANGE_LIMIT).enumerate() {
            let chunk_start = request_start + (chunk_index * CFHEADERS_RANGE_LIMIT) as u32;
            let stop_hash = bitcoin::BlockHash::from_byte_array(*chunk.last().unwrap());
            let deadline = Instant::now() + RESPONSE_TIMEOUT;
            peer.send_until(
                NetworkMessage::GetCFHeaders(GetCFHeaders {
                    filter_type: FILTER_TYPE_BASIC,
                    start_height: chunk_start,
                    stop_hash,
                }),
                deadline,
            )
            .await?;
            let response = loop {
                match timeout_at(deadline, peer.recv()).await {
                    Err(_) => return Err(BtcError::Sync("compact-filter header timeout".into())),
                    Ok(Err(error)) => return Err(error),
                    Ok(Ok(NetworkMessage::CFHeaders(headers))) => break headers,
                    Ok(Ok(NetworkMessage::Ping(nonce))) => {
                        peer.send_until(NetworkMessage::Pong(nonce), deadline)
                            .await?;
                    }
                    Ok(Ok(_)) => continue,
                }
            };
            if response.filter_type != FILTER_TYPE_BASIC
                || response.stop_hash != stop_hash
                || response.filter_hashes.len() != chunk.len()
            {
                return Err(BtcError::Sync(format!(
                    "invalid compact-filter header response for heights {}..{}",
                    chunk_start,
                    chunk_start + chunk.len() as u32 - 1
                )));
            }
            if let Some(expected) = previous_header {
                if response.previous_filter_header != expected {
                    return Err(BtcError::Sync(format!(
                        "compact-filter previous header mismatch for heights {}..{}",
                        chunk_start,
                        chunk_start + chunk.len() as u32 - 1
                    )));
                }
            }
            previous_header = Some(candidate.apply_range(
                chunk_start,
                chunk,
                &response.filter_hashes,
                response.previous_filter_header,
            )?);
        }

        let required = if self.network == bitcoin::Network::Regtest {
            1
        } else {
            2
        };
        let agreement =
            self.filter_headers
                .lock()
                .observe_candidate(peer.addr(), candidate, required)?;
        if agreement >= required {
            peer.mark_filters_validated();
        }
        Ok(agreement)
    }

    async fn authenticate_filter_headers_multi(
        &self,
        peers: &mut [BtcPeer],
        start_height: u32,
    ) -> Result<Vec<usize>> {
        let mut last_error = None;
        let mut responsive = Vec::new();
        let mut agreement = 0;
        for (index, peer) in peers.iter_mut().enumerate() {
            match self.authenticate_filter_headers(peer, start_height).await {
                Ok(count) => {
                    responsive.push(index);
                    agreement = agreement.max(count);
                }
                Err(error) => {
                    tracing::warn!("BTC filter-header peer {} failed: {}", peer.addr(), error);
                    last_error = Some(error);
                }
            }
        }
        let required = if self.network == bitcoin::Network::Regtest {
            1
        } else {
            2
        };
        if agreement >= required {
            return Ok(responsive);
        }
        if !responsive.is_empty() {
            return Err(BtcError::Sync(format!(
                "compact-filter headers require agreement from {} network groups (have {})",
                required, agreement
            )));
        }
        Err(last_error
            .unwrap_or_else(|| BtcError::Sync("no compact-filter peers available".into())))
    }

    /// Scan with multiple peers so a fresh mainnet filter-header chain can
    /// satisfy the independent-peer agreement requirement. Failed downloads
    /// resume at the first unprocessed block using another responsive peer.
    pub async fn scan_utxos_bip158_multi(
        &self,
        peers: &mut [BtcPeer],
        start_height: u32,
    ) -> Result<usize> {
        timeout(
            SYNC_PASS_TIMEOUT,
            self.scan_utxos_bip158_multi_pass(peers, start_height),
        )
        .await
        .map_err(|_| BtcError::Sync("BTC wallet scan timed out".into()))?
    }

    async fn scan_utxos_bip158_multi_pass(
        &self,
        peers: &mut [BtcPeer],
        start_height: u32,
    ) -> Result<usize> {
        {
            let chain = self.headers.lock();
            self.filter_headers.lock().prune(&chain);
        }
        let start_height = start_height.max(self.headers.lock().retained_floor());
        let expected = self.headers.lock().hashes_from(start_height).len();
        if expected == 0 {
            return Ok(0);
        }
        let responsive = self
            .authenticate_filter_headers_multi(peers, start_height)
            .await?;
        let mut scanned = 0;
        let mut last_error = None;
        let deadline = tokio::time::Instant::now() + SYNC_PASS_TIMEOUT;
        for index in responsive {
            let peer = &mut peers[index];
            let resume = start_height.saturating_add(scanned as u32);
            match self
                .scan_utxos_bip158_inner(peer, resume, &mut scanned, Some(deadline))
                .await
            {
                Ok(()) if scanned == expected => return Ok(scanned),
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!("BTC filter-download peer {} failed: {}", peer.addr(), error);
                    last_error = Some(error);
                }
            }
        }
        if scanned > 0 || last_error.is_none() {
            return Ok(scanned);
        }
        Err(last_error.unwrap())
    }

    /// Scan blocks from `start_height` to the tip using BIP-158 compact block
    /// filters (the modern, privacy-preserving alternative to BIP-37).
    ///
    /// For each block, download its `cfilter` and test whether any watched
    /// scriptPubKey matches. Only matching blocks are downloaded in full, so
    /// the full node never learns which addresses the client is watching.
    /// Returns the number of blocks scanned.
    ///
    /// Filter-header authentication uses the stored header for the block
    /// before `start_height`, or the next checkpoint in range. A start near
    /// the tip with no checkpoint in range and no stored header falls back to
    /// the last checkpoint below the start; if that checkpoint is below the
    /// retained floor the scan fails closed. Raise `--btc-header-retention` or
    /// rescan from an earlier height in that case.
    pub async fn scan_utxos_bip158(&self, peer: &mut BtcPeer, start_height: u32) -> Result<usize> {
        timeout(SYNC_PASS_TIMEOUT, async {
            {
                let chain = self.headers.lock();
                self.filter_headers.lock().prune(&chain);
            }
            let start_height = start_height.max(self.headers.lock().retained_floor());
            let agreement = self.authenticate_filter_headers(peer, start_height).await?;
            let required = if self.network == bitcoin::Network::Regtest {
                1
            } else {
                2
            };
            if agreement < required {
                return Err(BtcError::Sync(format!(
                    "compact-filter headers require agreement from {} network groups (have {})",
                    required, agreement
                )));
            }
            let mut scanned = 0;
            self.scan_utxos_bip158_inner(peer, start_height, &mut scanned, None)
                .await?;
            Ok(scanned)
        })
        .await
        .map_err(|_| BtcError::Sync("BTC wallet scan timed out".into()))?
    }

    async fn scan_utxos_bip158_inner(
        &self,
        peer: &mut BtcPeer,
        start_height: u32,
        scanned: &mut usize,
        pass_deadline: Option<tokio::time::Instant>,
    ) -> Result<()> {
        use bitcoin::bip158::BlockFilter;

        let retained_floor = self.headers.lock().retained_floor();
        let start_height = start_height.max(retained_floor);
        let hashes: Vec<[u8; 32]> = self.headers.lock().hashes_from(start_height);
        if hashes.is_empty() {
            return Ok(());
        }

        // The watched scriptPubKeys (BIP-158 matches against the full script).
        let watched: Vec<Vec<u8>> = self
            .addresses
            .iter()
            .filter_map(|addr| {
                bitcoin::Address::from_str(addr)
                    .ok()?
                    .require_network(self.network)
                    .ok()
                    .map(|a| a.script_pubkey().to_bytes())
            })
            .collect();
        if watched.is_empty() {
            return Ok(());
        }

        // BIP-158 basic filter type is 0x00.
        const FILTER_TYPE_BASIC: u8 = 0x00;

        let mut queued_filters: std::collections::VecDeque<bitcoin::p2p::message_filter::CFilter> =
            std::collections::VecDeque::new();
        let mut queued_filter_bytes = 0usize;
        const MAX_QUEUED_FILTER_BYTES: usize = 64 * 1024 * 1024;
        for (chunk_index, chunk) in hashes.chunks(CFILTERS_RANGE_LIMIT).enumerate() {
            let chunk_start = start_height + (chunk_index * CFILTERS_RANGE_LIMIT) as u32;
            let stop_hash = bitcoin::BlockHash::from_byte_array(*chunk.last().unwrap());
            peer.send(NetworkMessage::GetCFilters(GetCFilters {
                filter_type: FILTER_TYPE_BASIC,
                start_height: chunk_start,
                stop_hash,
            }))
            .await?;

            for hash in chunk {
                let expected_block_hash = bitcoin::BlockHash::from_byte_array(*hash);
                // Read the next cfilter response (in order). The peer's blockfilter
                // index can lag behind the tip, so it may send fewer filters than
                // requested; time out rather than block forever.
                let deadline = Instant::now() + RESPONSE_TIMEOUT;
                let filter = loop {
                    if let Some(filter) = queued_filters.pop_front() {
                        queued_filter_bytes =
                            queued_filter_bytes.saturating_sub(filter.filter.len());
                        break filter;
                    }
                    match timeout_at(deadline, peer.recv()).await {
                        Err(_) => {
                            return Err(BtcError::Sync("compact-filter download timeout".into()))
                        }
                        Ok(Err(e)) => return Err(e),
                        Ok(Ok(NetworkMessage::CFilter(cf))) => break cf,
                        Ok(Ok(NetworkMessage::Ping(nonce))) => {
                            peer.send_until(NetworkMessage::Pong(nonce), deadline)
                                .await?;
                        }
                        Ok(Ok(_)) => continue,
                    }
                };

                if filter.filter_type != FILTER_TYPE_BASIC
                    || filter.block_hash != expected_block_hash
                {
                    return Err(BtcError::Sync(format!(
                        "compact filter type/hash {} does not match requested {}",
                        filter.block_hash, expected_block_hash
                    )));
                }
                self.filter_headers
                    .lock()
                    .verify_filter(hash, &filter.filter)?;
                peer.mark_filters_validated();

                // The cfilter response carries the authoritative block hash, which
                // is the SipHash key for the filter. Use it (not our header-chain
                // hash) so the match is keyed correctly.
                let block_hash = filter.block_hash;
                let bf = BlockFilter::new(&filter.filter);
                let matched = bf
                    .match_any(&block_hash, watched.iter().map(|s| s.as_slice()))
                    .map_err(|e| BtcError::Sync(e.to_string()))?;
                tracing::debug!(
                    "BTC BIP-158: block {} (cfilter hash {}) filter {} bytes, matched={}",
                    hex::encode(hash),
                    hex::encode(filter.block_hash.to_byte_array()),
                    filter.filter.len(),
                    matched
                );

                if matched {
                    // Download the full block and record matching outputs.
                    let deadline = Instant::now() + RESPONSE_TIMEOUT;
                    peer.send_until(
                        NetworkMessage::GetData(vec![Inventory::WitnessBlock(block_hash)]),
                        deadline,
                    )
                    .await?;
                    let block = loop {
                        match timeout_at(deadline, peer.recv())
                            .await
                            .map_err(|_| BtcError::Sync("BTC block download timeout".into()))??
                        {
                            NetworkMessage::Block(b) => break b,
                            NetworkMessage::CFilter(filter) => {
                                queued_filter_bytes =
                                    queued_filter_bytes.saturating_add(filter.filter.len());
                                if queued_filter_bytes > MAX_QUEUED_FILTER_BYTES {
                                    return Err(BtcError::Sync(
                                        "Queued compact filters exceed the memory cap".into(),
                                    ));
                                }
                                if queued_filters.len() >= CFILTERS_RANGE_LIMIT {
                                    return Err(BtcError::Sync(
                                        "Too many queued compact filters".into(),
                                    ));
                                }
                                queued_filters.push_back(filter);
                            }
                            NetworkMessage::Ping(nonce) => {
                                peer.send_until(NetworkMessage::Pong(nonce), deadline)
                                    .await?;
                            }
                            _ => continue,
                        }
                    };
                    if block.block_hash() != block_hash {
                        return Err(BtcError::Sync(format!(
                            "received block {} while requesting {}",
                            block.block_hash(),
                            block_hash
                        )));
                    }
                    if !block.check_merkle_root() || !block.check_witness_commitment() {
                        return Err(BtcError::Sync(format!(
                            "block {} has an invalid transaction commitment",
                            block_hash
                        )));
                    }
                    let height = {
                        let chain = self.headers.lock();
                        // Look up the height by the block hash we actually
                        // downloaded (the cfilter's authoritative hash), not the
                        // header-chain hash, so outputs are attributed to the
                        // correct height even if the chains diverge.
                        let h: [u8; 32] = block_hash.to_byte_array();
                        chain.get(&h).map(|h| h.height)
                    };
                    if let Some(height) = height {
                        for tx in &block.txdata {
                            if let Some(scan) = self.swap_scan.lock().as_mut() {
                                scan.record(tx, height, block_hash.to_byte_array());
                            }
                            self.record_matching_outputs(tx, height);
                        }
                    }
                }
                *scanned += 1;
                if pass_deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
                    // Return at a block boundary so the caller can persist the
                    // progress instead of restarting the whole pass.
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "sync/swap_tests.rs"]
mod swap_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_getheaders_empty_locator() {
        let sync = BtcSync::new(
            Arc::new(Mutex::new(HeaderChain::unanchored_for_tests())),
            Arc::new(Mutex::new(UtxoSet::new())),
            vec![],
            bitcoin::Network::Bitcoin,
        );
        let msg = sync.build_getheaders();
        // A fresh chain sends a single all-zeros locator (not empty) so peers
        // respond from genesis.
        assert_eq!(msg.locator_hashes.len(), 1);
        assert_eq!(msg.locator_hashes[0], bitcoin::BlockHash::all_zeros());
    }

    #[test]
    fn test_record_utxo() {
        let utxos = Arc::new(Mutex::new(UtxoSet::new()));
        let sync = BtcSync::new(
            Arc::new(Mutex::new(HeaderChain::unanchored_for_tests())),
            utxos.clone(),
            vec![],
            bitcoin::Network::Bitcoin,
        );
        sync.record_utxo(
            "11".repeat(32).as_str(),
            0,
            5000,
            "bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh",
            100,
        );
        assert_eq!(utxos.lock().total(), 5000);
    }

    #[test]
    fn test_record_matching_outputs() {
        let addr = "bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh";
        let utxos = Arc::new(Mutex::new(UtxoSet::new()));
        let sync = BtcSync::new(
            Arc::new(Mutex::new(HeaderChain::unanchored_for_tests())),
            utxos.clone(),
            vec![addr.to_string()],
            bitcoin::Network::Bitcoin,
        );

        // Build a tx with one output paying our address and one paying a
        // different address.
        let our_script = bitcoin::Address::from_str(addr)
            .unwrap()
            .require_network(bitcoin::Network::Bitcoin)
            .unwrap()
            .script_pubkey();
        let other_addr =
            crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Bitcoin).unwrap();
        let other_script = bitcoin::Address::from_str(&other_addr)
            .unwrap()
            .require_network(bitcoin::Network::Bitcoin)
            .unwrap()
            .script_pubkey();
        let tx = bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![],
            output: vec![
                bitcoin::TxOut {
                    value: bitcoin::Amount::from_sat(1234),
                    script_pubkey: our_script,
                },
                bitcoin::TxOut {
                    value: bitcoin::Amount::from_sat(9999),
                    script_pubkey: other_script,
                },
            ],
        };

        sync.record_matching_outputs(&tx, 42);
        let set = utxos.lock();
        assert_eq!(set.list().len(), 1);
        assert_eq!(set.list()[0].value, 1234);
        assert_eq!(set.list()[0].height, 42);
    }

    #[test]
    fn test_same_height_matches_merge_into_one_undo_entry() {
        let addr = "bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh";
        let utxos = Arc::new(Mutex::new(UtxoSet::new()));
        let sync = BtcSync::new(
            Arc::new(Mutex::new(HeaderChain::unanchored_for_tests())),
            utxos.clone(),
            vec![addr.to_string()],
            bitcoin::Network::Bitcoin,
        );
        let script = bitcoin::Address::from_str(addr)
            .unwrap()
            .require_network(bitcoin::Network::Bitcoin)
            .unwrap()
            .script_pubkey();
        for value in [1_000, 2_000] {
            let tx = bitcoin::Transaction {
                version: bitcoin::transaction::Version::TWO,
                lock_time: bitcoin::absolute::LockTime::ZERO,
                input: vec![],
                output: vec![bitcoin::TxOut {
                    value: bitcoin::Amount::from_sat(value),
                    script_pubkey: script.clone(),
                }],
            };
            sync.record_matching_outputs(&tx, 7);
        }

        let set = utxos.lock();
        assert_eq!(set.undo_entries().len(), 1, "one block touches one height");
        assert_eq!(set.undo_entries()[0].height, 7);
        assert_eq!(set.undo_entries()[0].created.len(), 2);
    }

    #[test]
    fn test_known_outputs_are_not_rejournalled_as_created() {
        let addr = "bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh";
        let utxos = Arc::new(Mutex::new(UtxoSet::new()));
        let sync = BtcSync::new(
            Arc::new(Mutex::new(HeaderChain::unanchored_for_tests())),
            utxos.clone(),
            vec![addr.to_string()],
            bitcoin::Network::Bitcoin,
        );
        let script = bitcoin::Address::from_str(addr)
            .unwrap()
            .require_network(bitcoin::Network::Bitcoin)
            .unwrap()
            .script_pubkey();
        let tx = bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![],
            output: vec![bitcoin::TxOut {
                value: bitcoin::Amount::from_sat(1_000),
                script_pubkey: script,
            }],
        };
        sync.record_matching_outputs(&tx, 7);
        sync.record_matching_outputs(&tx, 7);

        let set = utxos.lock();
        assert_eq!(set.undo_entries().len(), 1);
        assert_eq!(
            set.undo_entries()[0].created.len(),
            1,
            "an output the set already held is not journalled again"
        );
    }

    #[test]
    fn test_bip158_filter_matches_watched_script() {
        use bitcoin::bip158::BlockFilter;

        // Build a block whose coinbase pays our watched address.
        let addr = "bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh";
        let script = bitcoin::Address::from_str(addr)
            .unwrap()
            .require_network(bitcoin::Network::Bitcoin)
            .unwrap()
            .script_pubkey();
        let tx = bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![],
            output: vec![bitcoin::TxOut {
                value: bitcoin::Amount::from_sat(50_000_000),
                script_pubkey: script.clone(),
            }],
        };
        let block = bitcoin::Block {
            header: bitcoin::block::Header {
                version: bitcoin::block::Version::TWO,
                prev_blockhash: bitcoin::BlockHash::all_zeros(),
                merkle_root: bitcoin::TxMerkleNode::all_zeros(),
                time: 1_700_000_000,
                bits: bitcoin::CompactTarget::from_consensus(0x1d00ffff),
                nonce: 0,
            },
            txdata: vec![tx],
        };
        let block_hash = block.block_hash();

        // Build the filter the way a full node would.
        let mut out = Vec::new();
        {
            let mut writer = bitcoin::bip158::BlockFilterWriter::new(&mut out, &block);
            writer.add_output_scripts();
            writer.finish().unwrap();
        }
        let bf = BlockFilter::new(&out);

        // The watched script must match (this is the keying fix: the filter is
        // keyed by the block hash, not the header-chain hash).
        let matched = bf
            .match_any(&block_hash, std::iter::once(script.as_bytes()))
            .unwrap();
        assert!(matched, "watched script should match its own block filter");
    }

    async fn read_mock_message(
        stream: &mut tokio::net::TcpStream,
    ) -> bitcoin::p2p::message::NetworkMessage {
        use tokio::io::AsyncReadExt;
        let mut header = [0u8; 24];
        stream.read_exact(&mut header).await.unwrap();
        let len = u32::from_le_bytes([header[16], header[17], header[18], header[19]]) as usize;
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).await.unwrap();
        let mut full = header.to_vec();
        full.extend_from_slice(&payload);
        let raw: bitcoin::p2p::message::RawNetworkMessage =
            bitcoin::consensus::encode::deserialize(&full).unwrap();
        raw.payload().clone()
    }

    #[tokio::test]
    async fn a_peer_that_receives_a_transaction_then_disconnects_reports_an_error() {
        use bitcoin::p2p::message::RawNetworkMessage;
        use bitcoin::p2p::message_network::VersionMessage;
        use bitcoin::p2p::Address as BtcAddress;
        use bitcoin::p2p::ServiceFlags;
        use tokio::io::AsyncWriteExt;

        let network = bitcoin::Network::Regtest;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert!(matches!(
                read_mock_message(&mut stream).await,
                NetworkMessage::Version(_)
            ));
            let version = VersionMessage {
                version: 70016,
                services: ServiceFlags::NONE,
                timestamp: 0,
                receiver: BtcAddress::new(&addr, ServiceFlags::NONE),
                sender: BtcAddress::new(&addr, ServiceFlags::NONE),
                nonce: 0,
                user_agent: "/mock:1.0/".to_string(),
                start_height: 0,
                relay: true,
            };
            stream
                .write_all(&serialize(&RawNetworkMessage::new(
                    network.magic(),
                    NetworkMessage::Version(version),
                )))
                .await
                .unwrap();
            stream
                .write_all(&serialize(&RawNetworkMessage::new(
                    network.magic(),
                    NetworkMessage::Verack,
                )))
                .await
                .unwrap();
            loop {
                if let NetworkMessage::Tx(tx) = read_mock_message(&mut stream).await {
                    seen_tx.send(tx.compute_txid()).unwrap();
                    break;
                }
            }
            drop(stream);
        });

        let tx = bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![],
            output: vec![bitcoin::TxOut {
                value: bitcoin::Amount::from_sat(1_000),
                script_pubkey: bitcoin::ScriptBuf::new(),
            }],
        };
        let raw = serialize(&tx);
        let result = broadcast_tx_to(&raw, network, &[addr]).await;

        assert!(
            result.is_err(),
            "a disconnect without a reject must be reported as an error"
        );
        server.await.unwrap();
        assert_eq!(
            seen_rx.await.unwrap(),
            tx.compute_txid(),
            "the peer received the transaction before the error"
        );
    }

    #[tokio::test]
    async fn an_explicit_reject_reports_the_peer_reason() {
        use bitcoin::p2p::message::RawNetworkMessage;
        use bitcoin::p2p::message_network::{Reject, RejectReason, VersionMessage};
        use bitcoin::p2p::Address as BtcAddress;
        use bitcoin::p2p::ServiceFlags;
        use tokio::io::AsyncWriteExt;

        let network = bitcoin::Network::Regtest;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert!(matches!(
                read_mock_message(&mut stream).await,
                NetworkMessage::Version(_)
            ));
            let version = VersionMessage {
                version: 70016,
                services: ServiceFlags::NONE,
                timestamp: 0,
                receiver: BtcAddress::new(&addr, ServiceFlags::NONE),
                sender: BtcAddress::new(&addr, ServiceFlags::NONE),
                nonce: 0,
                user_agent: "/mock:1.0/".to_string(),
                start_height: 0,
                relay: true,
            };
            stream
                .write_all(&serialize(&RawNetworkMessage::new(
                    network.magic(),
                    NetworkMessage::Version(version),
                )))
                .await
                .unwrap();
            stream
                .write_all(&serialize(&RawNetworkMessage::new(
                    network.magic(),
                    NetworkMessage::Verack,
                )))
                .await
                .unwrap();
            loop {
                if let NetworkMessage::Tx(tx) = read_mock_message(&mut stream).await {
                    stream
                        .write_all(&serialize(&RawNetworkMessage::new(
                            network.magic(),
                            NetworkMessage::Reject(Reject {
                                message: "tx".into(),
                                ccode: RejectReason::Fee,
                                reason: "min relay fee not met".into(),
                                hash: tx.compute_txid().into(),
                            }),
                        )))
                        .await
                        .unwrap();
                    break;
                }
            }
            drop(stream);
        });

        let tx = bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![],
            output: vec![bitcoin::TxOut {
                value: bitcoin::Amount::from_sat(1_000),
                script_pubkey: bitcoin::ScriptBuf::new(),
            }],
        };
        let result = broadcast_tx_to(&serialize(&tx), network, &[addr]).await;

        let error = result.expect_err("an explicit reject must be reported as an error");
        assert!(
            error.to_string().contains("min relay fee not met"),
            "the error must carry the peer reason, got: {error}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_silent_peer_reports_submission_not_acceptance() {
        use bitcoin::p2p::message::RawNetworkMessage;
        use bitcoin::p2p::message_network::VersionMessage;
        use bitcoin::p2p::Address as BtcAddress;
        use bitcoin::p2p::ServiceFlags;
        use tokio::io::AsyncWriteExt;

        let network = bitcoin::Network::Regtest;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert!(matches!(
                read_mock_message(&mut stream).await,
                NetworkMessage::Version(_)
            ));
            let version = VersionMessage {
                version: 70016,
                services: ServiceFlags::NONE,
                timestamp: 0,
                receiver: BtcAddress::new(&addr, ServiceFlags::NONE),
                sender: BtcAddress::new(&addr, ServiceFlags::NONE),
                nonce: 0,
                user_agent: "/mock:1.0/".to_string(),
                start_height: 0,
                relay: true,
            };
            stream
                .write_all(&serialize(&RawNetworkMessage::new(
                    network.magic(),
                    NetworkMessage::Version(version),
                )))
                .await
                .unwrap();
            stream
                .write_all(&serialize(&RawNetworkMessage::new(
                    network.magic(),
                    NetworkMessage::Verack,
                )))
                .await
                .unwrap();
            loop {
                if let NetworkMessage::Tx(_) = read_mock_message(&mut stream).await {
                    // Hold the connection open and send nothing. Bitcoin Core
                    // does not acknowledge a transaction to the peer that
                    // submitted it, so silence is the normal case.
                    tokio::time::sleep(crate::p2p::RESPONSE_TIMEOUT * 2).await;
                    break;
                }
            }
        });

        let tx = bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![],
            output: vec![bitcoin::TxOut {
                value: bitcoin::Amount::from_sat(1_000),
                script_pubkey: bitcoin::ScriptBuf::new(),
            }],
        };
        let result = broadcast_tx_to(&serialize(&tx), network, &[addr]).await;

        assert!(
            result.is_ok(),
            "silence without a reject is a submission, not a failure"
        );
        server.abort();
    }
}
