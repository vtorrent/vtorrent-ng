//! On-chain torrent catalog.
//!
//! Announcements are standard 1-sat OP_RETURN outputs with a compact payload:
//! `VTRT` magic, version, type, 20-byte info hash, 8-byte LE total size, category,
//! flags, name length, and up to 43 bytes of UTF-8 name. Blocks are scanned as they
//! arrive; the index is persisted beside the node data.

use axum::{
    extract::{Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use vtorrent_torrent::session::TorrentSession;
use zeroize::Zeroizing;

use crate::error::{RpcError, RpcResult};
use crate::models::CatalogPreview;
use crate::state::{AppState, CatalogAvailability, CatalogEntry, TorrentCatalog};

pub const MAGIC: [u8; 4] = *b"VTRT";
/// Version 1 is still used by tracker records and legacy announcements.
pub const VERSION: u8 = 1;
/// Torrent announcements use version 2 with a category byte. Version 1 records
/// remain readable.
const TORRENT_VERSION: u8 = 2;
pub const MAX_PAYLOAD: usize = 80;
const HEADER_V1: usize = 4 + 1 + 1 + 20 + 8 + 1;
const HEADER_V2: usize = 4 + 1 + 1 + 20 + 8 + 1 + 1 + 1;
const MAX_NAME_BYTES_V2: usize = MAX_PAYLOAD - HEADER_V2;
const TYPE_TORRENT: u8 = 1;
const TYPE_TRACKER: u8 = 2;

pub const CATEGORY_LABELS: [&str; 8] = [
    "other", "movies", "tv", "music", "games", "software", "books", "adult",
];

pub fn category_code(label: &str) -> u8 {
    match label.trim().to_ascii_lowercase().as_str() {
        "movies" => 1,
        "tv" => 2,
        "music" => 3,
        "games" => 4,
        "software" => 5,
        "books" => 6,
        "adult" => 7,
        _ => 0,
    }
}

pub fn category_label(code: u8) -> &'static str {
    CATEGORY_LABELS
        .get(code as usize)
        .copied()
        .unwrap_or("other")
}
/// Default fresh-scan window for a new catalog index (~35 days at 60s blocks).
pub const DEFAULT_CATCHUP_BLOCKS: u32 = 50_000;
/// Default persisted catalog archive size.
pub const DEFAULT_MAX_ENTRIES: usize = 50_000;
pub const MAX_CATCHUP_BLOCKS: u32 = 1_000_000;
pub const MAX_ENTRIES: usize = 1_000_000;
const ANNOUNCE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(300);
/// Cap on remembered catch-up heights, oldest dropped first.
const MAX_MISSING_HEIGHTS: usize = 4096;

/// Reserve the per-wallet catalog announcement cooldown. Failed admission
/// releases the reservation so only admitted listings consume the interval.
fn check_announce_cooldown(state: &AppState, address: &str) -> Result<std::time::Instant, String> {
    let now = std::time::Instant::now();
    let mut cooldowns = state
        .catalog_announce_cooldowns
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    cooldowns.retain(|_, last| now.duration_since(*last) < ANNOUNCE_COOLDOWN);
    if let Some(last) = cooldowns.get(address) {
        let remaining = ANNOUNCE_COOLDOWN.saturating_sub(now.duration_since(*last));
        return Err(format!(
            "Catalog announcement cooldown: wait {} more seconds",
            remaining.as_secs().max(1)
        ));
    }
    cooldowns.insert(address.to_string(), now);
    Ok(now)
}

fn release_announce_cooldown(state: &AppState, address: &str, reserved_at: std::time::Instant) {
    let mut cooldowns = state
        .catalog_announce_cooldowns
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if cooldowns.get(address) == Some(&reserved_at) {
        cooldowns.remove(address);
    }
}

fn catalog_name(name: &str) -> &str {
    let name = name.trim();
    &name[..name.floor_char_boundary(MAX_NAME_BYTES_V2)]
}

fn publishable_tracker(url: &str) -> bool {
    url.len() <= MAX_PAYLOAD - 6 && vtorrent_torrent::tracker::is_public_http_tracker_url(url)
}

fn catalog_session_eligible(session: &TorrentSession) -> bool {
    let meta = &session.metainfo;
    !meta.is_private && session.can_seed() && session.selected_bytes_total == meta.total_size
}

const TRACKER_VALIDATION_TTL_SECS: u64 = 60;
const PREVIEW_TRACKER_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(750);
const ANNOUNCE_TRACKER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

type TrackerValidator = Arc<
    dyn Fn(String) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>
        + Send
        + Sync,
>;

fn tracker_cache_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

async fn catalog_tracker_with_validator(
    cache: &tokio::sync::Mutex<std::collections::HashMap<String, (u64, bool)>>,
    session: &TorrentSession,
    fresh: bool,
    now: u64,
    timeout: std::time::Duration,
    validator: TrackerValidator,
) -> Option<String> {
    let urls: Vec<String> = session
        .metainfo
        .all_trackers()
        .into_iter()
        .take(vtorrent_torrent::tracker::SEED_TRACKER_ATTEMPTS)
        .filter(|url| publishable_tracker(url))
        .collect();
    if urls.is_empty() {
        return None;
    }
    let mut statuses = vec![None; urls.len()];
    {
        let mut guard = cache.lock().await;
        guard.retain(|_, (checked, _)| now.saturating_sub(*checked) < TRACKER_VALIDATION_TTL_SECS);
        if guard.len() > 4096 {
            guard.clear();
        }
        if !fresh {
            for (index, url) in urls.iter().enumerate() {
                if let Some((_, valid)) = guard.get(url) {
                    statuses[index] = Some(*valid);
                }
            }
            if let Some(index) = statuses.iter().position(|status| *status == Some(true)) {
                if statuses[..index].iter().all(Option::is_some) {
                    return Some(urls[index].clone());
                }
            }
        }
    }
    let pending: Vec<(usize, String)> = urls
        .iter()
        .enumerate()
        .filter(|(index, _)| statuses[*index].is_none())
        .map(|(index, url)| (index, url.clone()))
        .collect();
    if pending.is_empty() {
        return None;
    }
    let mut tasks = tokio::task::JoinSet::new();
    for (index, url) in pending.iter().cloned() {
        let validator = Arc::clone(&validator);
        tasks.spawn(async move {
            let valid = validator(url.clone()).await;
            (index, url, valid)
        });
    }
    let mut resolved = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match tokio::time::timeout_at(deadline, tasks.join_next()).await {
            Ok(Some(Ok(item))) => resolved.push(item),
            Ok(Some(Err(_))) => {}
            Ok(None) => break,
            Err(_) => {
                tasks.abort_all();
                break;
            }
        }
    }
    let mut guard = cache.lock().await;
    for (index, url, valid) in resolved {
        statuses[index] = Some(valid);
        guard.insert(url, (now, valid));
    }
    for (index, url) in pending {
        if statuses[index].is_none() {
            statuses[index] = Some(false);
            guard.insert(url, (now, false));
        }
    }
    urls.iter()
        .enumerate()
        .find_map(|(index, url)| (statuses[index] == Some(true)).then(|| url.clone()))
}

async fn catalog_tracker(
    state: &AppState,
    session: &TorrentSession,
    fresh: bool,
    timeout: std::time::Duration,
) -> Option<String> {
    let validator: TrackerValidator = Arc::new(|url| {
        Box::pin(async move {
            vtorrent_torrent::tracker::validate_public_http_tracker_url(&url)
                .await
                .is_ok()
        })
    });
    catalog_tracker_with_validator(
        &state.catalog_tracker_cache,
        session,
        fresh,
        tracker_cache_now(),
        timeout,
        validator,
    )
    .await
}

async fn catalog_preview_mode(
    state: &AppState,
    session: &TorrentSession,
    fresh: bool,
    timeout: std::time::Duration,
) -> Option<CatalogPreview> {
    if !catalog_session_eligible(session) {
        return None;
    }
    let ratio_target = *state.seed_ratio_target.read().await;
    if session.seed_ratio_reached(ratio_target) {
        return None;
    }
    let seeder = state.torrent_seeder.read().await.clone()?;
    let meta = &session.metainfo;
    if !seeder
        .is_registered_seed(
            &session.id,
            &meta.info_hash,
            &meta.name,
            meta.total_size,
            meta.piece_count,
            &meta.pieces,
        )
        .await
    {
        return None;
    }
    Some(CatalogPreview {
        name: catalog_name(&meta.name).to_owned(),
        tracker: catalog_tracker(state, session, fresh, timeout).await,
    })
}

pub(super) async fn catalog_preview(
    state: &AppState,
    session: &TorrentSession,
) -> Option<CatalogPreview> {
    catalog_preview_mode(state, session, false, PREVIEW_TRACKER_TIMEOUT).await
}

async fn catalog_preview_fresh(
    state: &AppState,
    session: &TorrentSession,
) -> Option<CatalogPreview> {
    catalog_preview_mode(state, session, true, ANNOUNCE_TRACKER_TIMEOUT).await
}

/// Encode a catalog announcement, truncating the name at a UTF-8 boundary.
pub fn encode_announcement(
    info_hash: &[u8; 20],
    name: &str,
    total_size: u64,
    category: u8,
) -> Result<Vec<u8>, String> {
    if total_size == 0 {
        return Err("total_size must be greater than zero".into());
    }
    let name_bytes = catalog_name(name).as_bytes();
    let mut out = Vec::with_capacity(HEADER_V2 + name_bytes.len());
    out.extend_from_slice(&MAGIC);
    out.push(TORRENT_VERSION);
    out.push(TYPE_TORRENT);
    out.extend_from_slice(info_hash);
    out.extend_from_slice(&total_size.to_le_bytes());
    out.push(category);
    out.push(0); // reserved flags
    out.push(name_bytes.len() as u8);
    out.extend_from_slice(name_bytes);
    Ok(out)
}

/// Decode a torrent announcement. Version 1 records carry no category and
/// decode as `other`; version 2 records carry a category byte and a reserved
/// flags byte before the name length.
pub fn decode_announcement(data: &[u8]) -> Option<([u8; 20], String, u64, u8)> {
    if data.len() < HEADER_V1 || data[..4] != MAGIC || data[5] != TYPE_TORRENT {
        return None;
    }
    let (header, category) = match data[4] {
        VERSION => (HEADER_V1, 0),
        TORRENT_VERSION => {
            if data.len() < HEADER_V2 {
                return None;
            }
            (HEADER_V2, data[34])
        }
        _ => return None,
    };
    let info_hash: [u8; 20] = data[6..26].try_into().ok()?;
    let total_size = u64::from_le_bytes(data[26..34].try_into().ok()?);
    if total_size == 0 {
        return None;
    }
    let name_len = data[header - 1] as usize;
    if data.len() != header + name_len {
        return None;
    }
    let name = std::str::from_utf8(&data[header..]).ok()?.to_string();
    Some((info_hash, name, total_size, category))
}

/// Encode a tracker URL as a second, type-tagged OP_RETURN payload.
pub fn encode_tracker(url: &str) -> Option<Vec<u8>> {
    if !publishable_tracker(url) {
        return None;
    }
    let mut out = Vec::with_capacity(6 + url.len());
    out.extend_from_slice(&MAGIC);
    out.push(VERSION);
    out.push(TYPE_TRACKER);
    out.extend_from_slice(url.as_bytes());
    Some(out)
}

/// Decode a tracker URL payload.
pub fn decode_tracker(data: &[u8]) -> Option<String> {
    if data.len() <= 6 || data[..4] != MAGIC || data[4] != VERSION || data[5] != TYPE_TRACKER {
        return None;
    }
    let url = std::str::from_utf8(&data[6..]).ok()?.to_string();
    (url.starts_with("http://") || url.starts_with("https://") || url.starts_with("udp://"))
        .then_some(url)
}

/// Extract the data push from an `OP_RETURN <data>` script.
pub fn op_return_payload(script: &[u8]) -> Option<&[u8]> {
    if script.first() != Some(&0x6a) {
        return None;
    }
    let rest = &script[1..];
    match *rest.first()? {
        0x00 => Some(&[]),
        1..=75 => {
            let len = rest[0] as usize;
            rest.get(1..1 + len)
        }
        0x4c => {
            let len = *rest.get(1)? as usize;
            rest.get(2..2 + len)
        }
        0x4d => {
            let len = u16::from_le_bytes([*rest.get(1)?, *rest.get(2)?]) as usize;
            rest.get(3..3 + len)
        }
        _ => None,
    }
}

fn announcement_script(
    info_hash: &[u8; 20],
    name: &str,
    total_size: u64,
    category: u8,
) -> Result<Vec<u8>, String> {
    let payload = encode_announcement(info_hash, name, total_size, category)?;
    vtorrent_script::build_op_return(&payload)
        .map(|script| script.as_bytes().to_vec())
        .map_err(|error| error.to_string())
}

fn tracker_script(url: &str) -> Option<Vec<u8>> {
    let payload = encode_tracker(url)?;
    vtorrent_script::build_op_return(&payload)
        .ok()
        .map(|script| script.as_bytes().to_vec())
}

fn last_script_push(script: &[u8]) -> Option<&[u8]> {
    let mut last = None;
    let mut index = 0;
    while index < script.len() {
        let opcode = script[index];
        index += 1;
        let len = match opcode {
            1..=75 => opcode as usize,
            0x4c => {
                let len = *script.get(index)? as usize;
                index += 1;
                len
            }
            0x4d => {
                let len =
                    u16::from_le_bytes([*script.get(index)?, *script.get(index + 1)?]) as usize;
                index += 2;
                len
            }
            _ => continue,
        };
        let end = index.checked_add(len)?;
        last = Some(script.get(index..end)?);
        index = end;
    }
    last
}

/// Derive the announcing wallet from the first non-coinbase input's public
/// key. P2PKH-style inputs are supported; a PQ input without an ECDSA key
/// leaves the publisher unknown.
fn publisher_from_tx(tx: &vtorrent_node::block::Transaction) -> Option<String> {
    for input in &tx.inputs {
        if input.prev_vout == u32::MAX {
            continue;
        }
        let Some(pubkey) = last_script_push(&input.script_sig) else {
            continue;
        };
        if pubkey.len() != 33 && pubkey.len() != 65 {
            continue;
        }
        let Ok(pubkey) = secp256k1::PublicKey::from_slice(pubkey) else {
            continue;
        };
        let compressed = pubkey.serialize().len() == 33;
        let address = vtorrent_core::address::Address::from_pubkey(
            &pubkey,
            compressed,
            vtorrent_core::network::mainnet::PUBKEY_ADDRESS_PREFIX,
        );
        return Some(address.to_string());
    }
    None
}

fn entries_for_block(
    height: u32,
    block_hash: &[u8; 32],
    timestamp: u32,
    transactions: &[vtorrent_node::block::Transaction],
) -> Vec<CatalogEntry> {
    let hash = hex::encode(block_hash);
    let mut entries = Vec::new();
    for tx in transactions {
        let txid = hex::encode(tx.txid());
        let publisher = publisher_from_tx(tx);
        let mut primary = Vec::new();
        let mut tracker = None;
        for output in &tx.outputs {
            let Some(payload) = op_return_payload(&output.script_pubkey) else {
                continue;
            };
            if let Some((info_hash, name, total_size, category)) = decode_announcement(payload) {
                primary.push((info_hash, name, total_size, category));
            } else if let Some(url) = decode_tracker(payload) {
                tracker = Some(url);
            }
        }
        for (info_hash, name, total_size, category) in primary {
            entries.push(CatalogEntry {
                info_hash: hex::encode(info_hash),
                name,
                total_size,
                category: category_label(category).to_string(),
                publisher: publisher.clone(),
                tracker: tracker.clone(),
                txid: txid.clone(),
                block_height: height,
                block_hash: hash.clone(),
                announced_at: timestamp,
            });
        }
    }
    entries
}

fn merge_entry(catalog: &mut TorrentCatalog, entry: CatalogEntry, max_entries: usize) {
    if catalog
        .entries
        .iter()
        .any(|existing| existing.txid == entry.txid)
    {
        return;
    }
    // Keep one row per torrent, preferring the most recent announcement.
    let height = entry.block_height;
    let displaced = if let Some(index) = catalog
        .entries
        .iter()
        .position(|existing| existing.info_hash == entry.info_hash)
    {
        if height < catalog.entries[index].block_height {
            return;
        }
        Some(catalog.entries.remove(index))
    } else if catalog.entries.len() >= max_entries {
        catalog.entries.pop()
    } else {
        None
    };
    if let Some(previous) = displaced {
        catalog.undo.push_back((height, previous));
        if catalog.undo.len() > max_entries {
            catalog.undo.pop_front();
        }
    }
    catalog.entries.insert(0, entry);
}

async fn save_catalog(state: &AppState) -> std::io::Result<()> {
    let Some(path) = state.torrent_catalog_path.as_ref() else {
        return Ok(());
    };
    let catalog = state.torrent_catalog.read().await.clone();
    let bytes = serde_json::to_vec_pretty(&catalog)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)
}

/// Load the persisted index and catch up to the current tip. A fresh index
/// scans the configured recent history rather than the whole chain.
pub async fn load_catalog(state: &AppState) -> std::io::Result<()> {
    let Some(path) = state.torrent_catalog_path.as_ref() else {
        return Ok(());
    };
    let mut catalog = match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<TorrentCatalog>(&bytes)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => TorrentCatalog::default(),
        Err(error) => return Err(error),
    };

    let (tip, tip_hash, cursor_valid) = {
        let chain = state.chain.lock().await;
        let tip = chain.best_height();
        let hash = chain
            .block_hash_at_height(tip)
            .map(hex::encode)
            .unwrap_or_default();
        let valid = catalog.last_height <= tip
            && chain
                .block_hash_at_height(catalog.last_height)
                .is_some_and(|h| hex::encode(h) == catalog.last_hash);
        (tip, hash, valid)
    };
    if !cursor_valid {
        catalog = TorrentCatalog::default();
    }
    catalog.missing.retain(|height| *height <= tip);
    catalog.entries.truncate(state.catalog_max_entries);
    while catalog.undo.len() > state.catalog_max_entries {
        catalog.undo.pop_front();
    }
    let mut recovered = 0u32;
    let queued: Vec<u32> = catalog.missing.iter().copied().collect();
    for height in queued {
        let block = {
            let chain = state.chain.lock().await;
            chain.get_block_at_height_owned(height)
        };
        let Some(block) = block else {
            continue;
        };
        let hash = block.header.hash();
        for entry in entries_for_block(height, &hash, block.header.timestamp, &block.transactions) {
            merge_entry(&mut catalog, entry, state.catalog_max_entries);
        }
        catalog.missing.remove(&height);
        recovered = recovered.saturating_add(1);
    }
    let start = catalog.last_height.saturating_add(1).max(
        tip.saturating_sub(state.catalog_catchup_blocks)
            .saturating_add(1),
    );
    let mut skipped = 0u32;
    if start <= tip {
        for height in start..=tip {
            let block = {
                let chain = state.chain.lock().await;
                chain.get_block_at_height_owned(height)
            };
            let Some(block) = block else {
                // A pruned body without a store copy cannot be indexed now.
                // Keep the rest of the range and retry this height on the next
                // load instead of advancing past it for good.
                catalog.missing.insert(height);
                skipped = skipped.saturating_add(1);
                continue;
            };
            let hash = block.header.hash();
            for entry in
                entries_for_block(height, &hash, block.header.timestamp, &block.transactions)
            {
                merge_entry(&mut catalog, entry, state.catalog_max_entries);
            }
        }
    }
    while catalog.missing.len() > MAX_MISSING_HEIGHTS {
        catalog.missing.pop_first();
    }
    catalog.last_height = tip;
    catalog.last_hash = tip_hash;
    if recovered > 0 {
        tracing::info!("Torrent catalog recovered {recovered} previously unavailable block(s)");
    }
    if skipped > 0 {
        tracing::warn!(
            "Torrent catalog catch-up skipped {skipped} block(s) with unavailable bodies; \
             {} height(s) queued for retry",
            catalog.missing.len()
        );
    }
    #[cfg(feature = "discovery-lab")]
    state.discovery.invalidate();
    *state.torrent_catalog.write().await = catalog;
    save_catalog(state).await
}

#[cfg(feature = "discovery-lab")]
pub async fn reconcile_discovery_catalog(state: &AppState) {
    if !state.discovery.attached() {
        return;
    }
    state.discovery.suspend();
    let chain = state.chain.lock().await;
    let tip = chain.best_height();
    if tip > state.catalog_catchup_blocks {
        return;
    }
    let mut catalog = TorrentCatalog::default();
    for height in 1..=tip {
        let Some(block) = chain.get_block_at_height(height) else {
            return;
        };
        for entry in entries_for_block(
            height,
            &block.hash(),
            block.header.timestamp,
            &block.transactions,
        ) {
            merge_entry(&mut catalog, entry, state.catalog_max_entries);
        }
    }
    catalog.last_height = tip;
    catalog.last_hash = chain.best_hash().map(hex::encode).unwrap_or_default();
    *state.torrent_catalog.write().await = catalog;
    state.discovery.reconciled();
}

/// Index one accepted block. Called from the node event bridge.
pub async fn index_catalog_block(
    state: &AppState,
    height: u32,
    block_hash: &[u8; 32],
    timestamp: u32,
    transactions: &[vtorrent_node::block::Transaction],
) {
    let entries = entries_for_block(height, block_hash, timestamp, transactions);
    let changed = !entries.is_empty();
    {
        let mut catalog = state.torrent_catalog.write().await;
        #[cfg(feature = "discovery-lab")]
        if state.discovery.attached() && height != catalog.last_height.saturating_add(1) {
            state.discovery.suspend();
            drop(catalog);
            reconcile_discovery_catalog(state).await;
            return;
        }
        for entry in entries {
            merge_entry(&mut catalog, entry, state.catalog_max_entries);
        }
        catalog.last_height = height;
        catalog.last_hash = hex::encode(block_hash);
        #[cfg(feature = "discovery-lab")]
        if changed && state.discovery.attached() {
            state.discovery.catalog_changed(&catalog.entries);
        }
        let cleared = catalog.missing.remove(&height);
        // Writes happen when an announcement was found or a queued height is
        // finally available; the in-memory cursor advances on every block, and
        // a restart safely rescans the (bounded) gap.
        if !changed && !cleared {
            return;
        }
    }
    if let Err(error) = save_catalog(state).await {
        tracing::warn!("Could not persist the torrent catalog: {error}");
    }
}

/// Remove entries from rolled-back blocks after a reorg, then index the fork.
pub async fn rollback_catalog(state: &AppState, height: u32) {
    let parent = height.saturating_sub(1);
    let parent_hash = state
        .chain
        .lock()
        .await
        .block_hash_at_height(parent)
        .map(hex::encode)
        .unwrap_or_default();
    {
        let mut catalog = state.torrent_catalog.write().await;
        #[cfg(feature = "discovery-lab")]
        state.discovery.invalidate();
        catalog.entries.retain(|entry| entry.block_height < height);
        while catalog.undo.back().is_some_and(|(at, _)| *at >= height) {
            let (_, previous) = catalog.undo.pop_back().unwrap();
            if previous.block_height < height {
                catalog.entries.push(previous);
            }
        }
        catalog
            .entries
            .sort_by_key(|e| std::cmp::Reverse(e.block_height));
        catalog.entries.truncate(state.catalog_max_entries);
        catalog
            .missing
            .retain(|missing_height| *missing_height < height);
        catalog.last_height = parent;
        catalog.last_hash = parent_hash;
    }
    if let Err(error) = save_catalog(state).await {
        tracing::warn!("Could not persist the rolled-back torrent catalog: {error}");
    }
}

pub async fn list_catalog(State(state): State<Arc<AppState>>) -> Json<Vec<CatalogEntry>> {
    Json(state.torrent_catalog.read().await.entries.clone())
}

#[derive(Debug, Deserialize)]
pub struct AvailabilityQuery {
    pub info_hash: String,
    pub tracker: String,
}

const AVAILABILITY_TTL_SECS: u64 = 60;

pub async fn catalog_availability(
    State(state): State<Arc<AppState>>,
    Query(query): Query<AvailabilityQuery>,
) -> RpcResult<Json<CatalogAvailability>> {
    Ok(Json(
        catalog_availability_inner(&state, &query.info_hash, &query.tracker).await?,
    ))
}

/// Best-effort tracker scrape for one listing. HTTP(S) trackers are queried;
/// UDP trackers and failures return an unknown result with a reason. Results
/// are cached for one minute so a busy Discover page does not hammer trackers.
pub async fn catalog_availability_inner(
    state: &AppState,
    info_hash: &str,
    tracker: &str,
) -> Result<CatalogAvailability, RpcError> {
    let hash: [u8; 20] = hex::decode(info_hash.trim())
        .map_err(|_| RpcError::BadRequest("info_hash must be 40 hex characters".into()))?
        .try_into()
        .map_err(|_| RpcError::BadRequest("info_hash must be 40 hex characters".into()))?;
    let tracker = tracker.trim();
    if tracker.is_empty() {
        return Err(RpcError::BadRequest("tracker is required".into()));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let key = format!("{}@{}", hex::encode(hash), tracker);
    {
        let cache = state.catalog_availability_cache.lock().await;
        if let Some((checked_at, value)) = cache.get(&key) {
            if now.saturating_sub(*checked_at) < AVAILABILITY_TTL_SECS {
                return Ok(value.clone());
            }
        }
    }

    let value = if tracker.starts_with("http://") || tracker.starts_with("https://") {
        match vtorrent_torrent::tracker::HttpTracker::new() {
            Ok(client) => match client.scrape(tracker, &hash).await {
                Ok((seeders, leechers)) => CatalogAvailability {
                    seeders: Some(seeders),
                    leechers: Some(leechers),
                    checked_at: now,
                    error: None,
                },
                Err(error) => CatalogAvailability {
                    seeders: None,
                    leechers: None,
                    checked_at: now,
                    error: Some(error.to_string()),
                },
            },
            Err(error) => CatalogAvailability {
                seeders: None,
                leechers: None,
                checked_at: now,
                error: Some(error.to_string()),
            },
        }
    } else {
        CatalogAvailability {
            seeders: None,
            leechers: None,
            checked_at: now,
            error: Some("Only HTTP(S) trackers support scrape".into()),
        }
    };
    state
        .catalog_availability_cache
        .lock()
        .await
        .insert(key, (now, value.clone()));
    Ok(value)
}

#[derive(Debug, Deserialize)]
pub struct AnnounceCatalogRequest {
    pub info_hash: String,
    pub name: String,
    pub total_size: u64,
    #[serde(default)]
    pub category: Option<String>,
    pub passphrase: Zeroizing<String>,
    pub otp_code: Option<String>,
    pub selection: Option<CatalogSelection>,
}

#[derive(Debug, Serialize)]
pub struct AnnounceCatalogResponse {
    pub txid: String,
    pub info_hash: String,
    pub total_size: u64,
    pub name: String,
    pub tracker: Option<String>,
    pub fee_satoshis: u64,
    pub relayed: bool,
}

/// Bind confirmation to the local session and its displayed tracker.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSelection {
    #[serde(alias = "session_id")]
    pub session_id: String,
    pub tracker: Option<String>,
}

pub async fn announce_catalog(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AnnounceCatalogRequest>,
) -> RpcResult<Json<AnnounceCatalogResponse>> {
    Ok(Json(announce_catalog_inner(&state, req).await?))
}

pub async fn announce_catalog_inner(
    state: &AppState,
    req: AnnounceCatalogRequest,
) -> RpcResult<AnnounceCatalogResponse> {
    crate::handlers::authorize_wallet_operation(
        state,
        req.passphrase.as_str(),
        req.otp_code.as_deref(),
    )
    .await?;
    let wif = state
        .wallet_wif
        .read()
        .await
        .clone()
        .ok_or(RpcError::WalletLocked)?;
    announce_catalog_with_wif(
        state,
        &req.info_hash,
        req.name,
        req.total_size,
        req.category.as_deref(),
        req.selection.as_ref(),
        &wif,
    )
    .await
}

/// Publish with the key authorized by the calling wallet's credential verifier.
pub async fn announce_catalog_with_wif(
    state: &AppState,
    info_hash: &str,
    name: String,
    total_size: u64,
    category: Option<&str>,
    selection: Option<&CatalogSelection>,
    wif: &str,
) -> RpcResult<AnnounceCatalogResponse> {
    let hash_bytes = hex::decode(info_hash.trim())
        .map_err(|_| RpcError::BadRequest("info_hash must be 40 hex characters".into()))?;
    let info_hash: [u8; 20] = hash_bytes
        .try_into()
        .map_err(|_| RpcError::BadRequest("info_hash must be 40 hex characters".into()))?;
    if total_size == 0 {
        return Err(RpcError::BadRequest(
            "total_size must be greater than zero".into(),
        ));
    }
    let category = category_code(category.unwrap_or("other"));
    let selected = selection.ok_or_else(|| {
        RpcError::BadRequest(
            "Review a matching complete public torrent and tracker selection before announcing"
                .into(),
        )
    })?;
    let candidate = {
        let sessions = state.torrent_sessions.read().await;
        sessions
            .get_session(&selected.session_id)
            .ok()
            .filter(|s| {
                s.metainfo.info_hash == info_hash
                    && s.metainfo.name == name
                    && s.metainfo.total_size == total_size
            })
            .cloned()
    }
    .ok_or_else(|| {
        RpcError::BadRequest(
            "Choose a matching complete public torrent in Seeding state and review its announcement again"
                .into(),
        )
    })?;
    let preview = catalog_preview_fresh(state, &candidate)
        .await
        .filter(|p| selected.tracker == p.tracker)
        .ok_or_else(|| {
            RpcError::BadRequest(
                "Choose a matching complete public torrent in Seeding state and review its announcement again".into(),
            )
        })?;
    let current = {
        let sessions = state.torrent_sessions.read().await;
        sessions.get_session(&selected.session_id).ok().cloned()
    }
    .filter(|s| {
        s.metainfo.info_hash == info_hash
            && s.metainfo.name == name
            && s.metainfo.total_size == total_size
    })
    .ok_or_else(|| {
        RpcError::BadRequest("The selected torrent changed; review the announcement again".into())
    })?;
    let rechecked = catalog_preview(state, &current)
        .await
        .filter(|p| selected.tracker == p.tracker && p.name == preview.name)
        .ok_or_else(|| {
            RpcError::BadRequest(
                "The selected torrent is no longer an active complete public seed; review the announcement again"
                    .into(),
            )
        })?;
    let requested_publisher = current.wallet_address.trim();
    let publisher_address = if requested_publisher.is_empty() {
        state
            .wallet_change_address
            .read()
            .await
            .clone()
            .ok_or(RpcError::WalletLocked)?
    } else if crate::handlers::wallet::wallet_signing_key_for_v_address(state, requested_publisher)
        .await
        .is_some()
    {
        requested_publisher.to_string()
    } else {
        return Err(RpcError::BadRequest(
            "The selected torrent wallet address is not owned by the unlocked wallet".into(),
        ));
    };
    let publisher_wif = if requested_publisher.is_empty() {
        zeroize::Zeroizing::new(wif.to_string())
    } else {
        crate::handlers::wallet::wallet_wif_for_address(state, &publisher_address)
            .await
            .ok_or_else(|| {
                RpcError::BadRequest(
                    "The selected torrent wallet address is not owned by the unlocked wallet"
                        .into(),
                )
            })?
    };
    let (spendable, stakeable) = super::spendable_and_stakeable(state, &publisher_address).await;
    let script = announcement_script(&info_hash, &name, total_size, category)
        .map_err(RpcError::BadRequest)?;
    let mut scripts = vec![(script, 1u64)];
    if let Some(url) = rechecked.tracker.as_deref() {
        let script = tracker_script(url)
            .ok_or_else(|| RpcError::BadRequest("Cannot encode catalog tracker".into()))?;
        scripts.push((script, 1u64));
    }
    let tx = vtorrent_wallet_service::build_governance_payments_with_reserve(
        &spendable,
        &stakeable,
        &scripts,
        &publisher_address,
        vtorrent_wallet::tx_builder::DEFAULT_FEE_RATE,
        &[publisher_wif.as_str()],
    )
    .map_err(|error| RpcError::BadRequest(error.to_string()))?;
    let reserved_at =
        check_announce_cooldown(state, &publisher_address).map_err(RpcError::BadRequest)?;
    let fee_satoshis: u64 = tx
        .inputs
        .iter()
        .filter_map(|input| {
            spendable
                .iter()
                .find(|utxo| utxo.txid == input.prev_txid && utxo.vout == input.prev_vout)
                .map(|utxo| utxo.value)
        })
        .sum::<u64>()
        .saturating_sub(tx.outputs.iter().map(|output| output.value).sum::<u64>());
    let submitted = match super::blockchain::admit_and_relay(state, tx).await {
        Ok(submitted) => submitted,
        Err(error) => {
            release_announce_cooldown(state, &publisher_address, reserved_at);
            return Err(error);
        }
    };
    Ok(AnnounceCatalogResponse {
        txid: submitted.txid,
        info_hash: hex::encode(info_hash),
        total_size,
        name: rechecked.name,
        tracker: rechecked.tracker,
        fee_satoshis,
        relayed: submitted.relayed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::chain::{BlockBodySource, Chain};
    use vtorrent_node::consensus::compute_stake_modifier;
    use vtorrent_node::genesis::GENESIS_BITS;

    struct HeightBodySource {
        blocks: StdMutex<HashMap<u32, Block>>,
    }

    impl BlockBodySource for HeightBodySource {
        fn block_body(&self, _hash: &[u8; 32]) -> Option<Block> {
            None
        }

        fn block_body_at_height(&self, height: u32) -> Option<Block> {
            self.blocks.lock().unwrap().get(&height).cloned()
        }
    }

    fn coinbase_block(prev_hash: [u8; 32], prev_stake_modifier: u64, height: u32) -> Block {
        let transactions = vec![Transaction {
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
        }];
        let mut block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: prev_hash,
                merkle_root: [0u8; 32],
                utxo_root: [0u8; 32],
                timestamp: 1_700_000_000 + height,
                bits: GENESIS_BITS,
                nonce: height,
                stake_modifier: compute_stake_modifier(prev_stake_modifier, &prev_hash),
            },
            transactions,
        };
        block.header.merkle_root = block.compute_merkle_root();
        block
    }

    fn test_tx(info_hash: [u8; 20], name: &str, size: u64) -> Transaction {
        Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: Vec::new(),
            outputs: vec![TxOutput {
                value: 1,
                script_pubkey: announcement_script(&info_hash, name, size, 0).unwrap(),
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }
    }

    #[tokio::test]
    async fn catalog_reorg_restores_replaced_announcement() {
        let state = AppState::new();
        for (height, name) in [(7, "original"), (10, "replacement"), (11, "latest")] {
            index_catalog_block(
                &state,
                height,
                &[height as u8; 32],
                1,
                &[test_tx([42; 20], name, 123)],
            )
            .await;
        }
        rollback_catalog(&state, 10).await;
        index_catalog_block(&state, 10, &[55; 32], 2, &[]).await;
        let catalog = state.torrent_catalog.read().await;
        assert_eq!(
            catalog.entries.first().map(|e| e.name.as_str()),
            Some("original")
        );
    }

    #[tokio::test]
    async fn catalog_undo_survives_disk_roundtrip_and_restores_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::new();
        state.catalog_max_entries = 1;
        let path = dir.path().join("catalog.json");
        state.torrent_catalog_path = Some(path.clone());
        for h in [1, 2] {
            index_catalog_block(
                &state,
                h,
                &[h as u8; 32],
                1,
                &[test_tx([h as u8; 20], "test", 123)],
            )
            .await;
        }
        *state.torrent_catalog.write().await =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        rollback_catalog(&state, 2).await;
        assert_eq!(
            state.torrent_catalog.read().await.entries[0].block_height,
            1
        );
    }

    #[tokio::test]
    async fn catalog_startup_rejects_stale_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::new();
        state.torrent_catalog_path = Some(dir.path().join("catalog.json"));
        index_catalog_block(&state, 0, &[77; 32], 1, &[test_tx([42; 20], "orphan", 123)]).await;
        load_catalog(&state).await.unwrap();
        assert!(state.torrent_catalog.read().await.entries.is_empty());
    }

    #[tokio::test]
    async fn catalog_retries_a_body_that_was_unavailable_during_catch_up() {
        let mut chain = Chain::new_regtest().unwrap();
        chain.set_max_reorg_depth(4);
        chain.set_block_body_cache(8);
        let announced = [0x5a; 20];
        let mut prev = chain.best_hash().unwrap();
        let mut prev_modifier = chain.get_header(&prev).unwrap().stake_modifier;
        let mut bodies = HashMap::new();
        for height in 1..=30u32 {
            let mut block = coinbase_block(prev, prev_modifier, height);
            if height == 5 {
                block.transactions[0].outputs.push(TxOutput {
                    value: 1,
                    script_pubkey: announcement_script(&announced, "recovered", 123, 0).unwrap(),
                });
                block.header.merkle_root = block.compute_merkle_root();
            }
            prev = block.hash();
            prev_modifier = block.header.stake_modifier;
            bodies.insert(height, block.clone());
            chain.add_block(block).unwrap();
        }
        assert!(
            chain.get_block_at_height(5).is_none(),
            "height 5 must be pruned for this test"
        );

        let source = Arc::new(HeightBodySource {
            blocks: StdMutex::new(HashMap::new()),
        });
        chain.set_body_source(source.clone());

        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::new();
        state.torrent_catalog_path = Some(dir.path().join("catalog.json"));
        state.catalog_catchup_blocks = 100;
        *state.chain.lock().await = chain;

        load_catalog(&state).await.unwrap();
        {
            let catalog = state.torrent_catalog.read().await;
            assert_eq!(catalog.last_height, 30);
            assert!(catalog.entries.is_empty());
            assert!(catalog.missing.contains(&5));
        }

        source.blocks.lock().unwrap().insert(5, bodies[&5].clone());
        load_catalog(&state).await.unwrap();
        let catalog = state.torrent_catalog.read().await;
        assert!(!catalog.missing.contains(&5));
        assert!(catalog.missing.contains(&6));
        assert_eq!(catalog.entries.len(), 1);
        assert_eq!(catalog.entries[0].name, "recovered");
        assert_eq!(catalog.entries[0].block_height, 5);
    }

    #[tokio::test]
    async fn catalog_rollback_drops_missing_heights_above_the_fork() {
        let state = AppState::new();
        state
            .torrent_catalog
            .write()
            .await
            .missing
            .extend([5, 10, 12]);
        rollback_catalog(&state, 10).await;
        let catalog = state.torrent_catalog.read().await;
        assert_eq!(catalog.missing.iter().copied().collect::<Vec<_>>(), vec![5]);
    }

    #[tokio::test]
    async fn catalog_indexing_a_queued_height_clears_it() {
        let state = AppState::new();
        state.torrent_catalog.write().await.missing.insert(7);
        index_catalog_block(&state, 7, &[0x22; 32], 1, &[]).await;
        let catalog = state.torrent_catalog.read().await;
        assert!(!catalog.missing.contains(&7));
    }

    #[tokio::test]
    async fn catalog_indexes_and_rolls_back_announcements() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::new();
        state.torrent_catalog_path = Some(dir.path().join("catalog.json"));
        let hash = [0x42u8; 20];
        let tx = test_tx(hash, "catalog-test", 4_194_304);
        let block_hash = [0x11u8; 32];

        index_catalog_block(&state, 10, &block_hash, 1_700_000_000, &[tx]).await;
        {
            let catalog = state.torrent_catalog.read().await;
            assert_eq!(catalog.entries.len(), 1);
            assert_eq!(catalog.entries[0].info_hash, hex::encode(hash));
            assert_eq!(catalog.entries[0].name, "catalog-test");
            assert_eq!(catalog.entries[0].total_size, 4_194_304);
            assert_eq!(catalog.entries[0].block_height, 10);
            assert_eq!(catalog.last_height, 10);
        }

        rollback_catalog(&state, 10).await;
        assert!(state.torrent_catalog.read().await.entries.is_empty());
        assert_eq!(state.torrent_catalog.read().await.last_height, 9);
    }

    #[test]
    fn catalog_omits_oversized_trackers_but_reads_existing_records() {
        let limit = format!("https://{}.test/announce", "a".repeat(52));
        assert_eq!(limit.len(), 74);
        assert!(encode_tracker(&limit).is_some());
        assert!(encode_tracker(&limit.replacen(".test", "b.test", 1)).is_none());
        let legacy = b"VTRT\x01\x02https://tracker.example/custom/announce?old=1";
        assert_eq!(
            decode_tracker(legacy).as_deref(),
            Some("https://tracker.example/custom/announce?old=1")
        );
    }

    #[test]
    fn announcement_round_trips_and_truncates_utf8() {
        let hash = [0x7Fu8; 20];
        let payload = encode_announcement(&hash, &"é".repeat(40), 123, 1).unwrap();
        assert!(payload.len() <= MAX_PAYLOAD);
        let (decoded, name, size, category) = decode_announcement(&payload).unwrap();
        assert_eq!(decoded, hash);
        assert_eq!(size, 123);
        assert_eq!(category, 1);
        assert!(name.chars().all(|ch| ch == 'é'));
        assert!(name.len() <= MAX_PAYLOAD - HEADER_V2);
    }

    #[test]
    fn version_one_announcements_remain_readable() {
        let hash = [0x11u8; 20];
        let name = b"legacy";
        let mut payload = MAGIC.to_vec();
        payload.push(VERSION);
        payload.push(TYPE_TORRENT);
        payload.extend_from_slice(&hash);
        payload.extend_from_slice(&123u64.to_le_bytes());
        payload.push(name.len() as u8);
        payload.extend_from_slice(name);

        let (decoded, decoded_name, size, category) = decode_announcement(&payload).unwrap();
        assert_eq!(decoded, hash);
        assert_eq!(decoded_name, "legacy");
        assert_eq!(size, 123);
        assert_eq!(category, 0, "legacy records have no category");
    }

    #[test]
    fn publisher_is_derived_from_the_first_input_pubkey() {
        let secp = secp256k1::Secp256k1::new();
        let key = secp256k1::SecretKey::from_slice(&[7u8; 32]).unwrap();
        let pubkey = secp256k1::PublicKey::from_secret_key(&secp, &key);
        let mut script_sig = vec![0x01, 0xAA];
        let bytes = pubkey.serialize();
        script_sig.push(bytes.len() as u8);
        script_sig.extend_from_slice(&bytes);
        let tx = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![vtorrent_node::block::TxInput {
                prev_txid: [1u8; 32],
                prev_vout: 0,
                script_sig,
                sequence: 0,
            }],
            outputs: Vec::new(),
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let expected = vtorrent_core::address::Address::from_pubkey(
            &pubkey,
            true,
            vtorrent_core::network::mainnet::PUBKEY_ADDRESS_PREFIX,
        )
        .to_string();
        assert_eq!(publisher_from_tx(&tx), Some(expected));
    }

    #[test]
    fn catalog_announcement_cooldown_is_per_address() {
        let state = AppState::new();
        let reserved = check_announce_cooldown(&state, "Vaddress").unwrap();
        let error = check_announce_cooldown(&state, "Vaddress").unwrap_err();
        assert!(error.contains("cooldown"), "{error}");
        assert!(check_announce_cooldown(&state, "Vother").is_ok());
        release_announce_cooldown(&state, "Vaddress", reserved);
        assert!(check_announce_cooldown(&state, "Vaddress").is_ok());
    }

    #[test]
    fn catalog_tracker_encoder_only_accepts_plain_endpoints() {
        for url in [
            "http://tracker.example/announce",
            "https://tracker.example:443/announce",
            "https://tracker.example/",
        ] {
            assert_eq!(
                decode_tracker(&encode_tracker(url).unwrap()).as_deref(),
                Some(url)
            );
        }
        for url in [
            "https://user@tracker.example/announce",
            "http://user:pass@example.com/announce",
            "https://example.com/announce?token=x",
            "https://example.com/announce#token",
            "https://example.com/token/announce",
            "https://example.com/announce/token",
            "https://example.com/token/../announce",
            "https://example.com/%2e/announce",
            "https://example.com/a\\..\\announce",
            "http://example.com/an\nnounce",
            "udp://example.com:80/announce",
            "udp://example.com:80",
            "http://127.0.0.1/announce",
            "http://localhost/announce",
            "http://router/announce",
            "https://seed.localhost/announce",
            "https://tracker.local/announce",
            "https://tracker.internal/announce",
            "https://example.com:99999/announce",
            "http:///announce",
            "file:///announce",
            "https://%65xample.com/announce",
        ] {
            assert!(encode_tracker(url).is_none(), "{url}");
        }
    }

    #[tokio::test]
    async fn catalog_indexes_the_tracker_output() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::new();
        state.torrent_catalog_path = Some(dir.path().join("catalog.json"));
        let hash = [0x44u8; 20];
        let primary = announcement_script(&hash, "with-tracker", 1024, 0).unwrap();
        let tracker = tracker_script("http://tracker.example/announce").unwrap();
        let tx = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: Vec::new(),
            outputs: vec![
                TxOutput {
                    value: 1,
                    script_pubkey: primary,
                },
                TxOutput {
                    value: 1,
                    script_pubkey: tracker,
                },
            ],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        index_catalog_block(&state, 7, &[0x22; 32], 1_700_000_000, &[tx]).await;
        let catalog = state.torrent_catalog.read().await;
        assert_eq!(catalog.entries.len(), 1);
        assert_eq!(
            catalog.entries[0].tracker.as_deref(),
            Some("http://tracker.example/announce")
        );
    }

    #[test]
    fn non_catalog_op_return_is_ignored() {
        let script = vtorrent_script::build_op_return(b"not-a-catalog")
            .unwrap()
            .as_bytes()
            .to_vec();
        assert!(decode_announcement(op_return_payload(&script).unwrap()).is_none());
    }

    #[test]
    fn catalog_retention_cap_is_bounded() {
        let mut catalog = TorrentCatalog::default();
        let cap = 10;
        for index in 0..cap + 5 {
            merge_entry(
                &mut catalog,
                CatalogEntry {
                    info_hash: format!("{index:040x}"),
                    name: "payload.bin".into(),
                    total_size: 1,
                    category: "other".into(),
                    publisher: None,
                    tracker: None,
                    txid: format!("{index:064x}"),
                    block_height: index as u32,
                    block_hash: format!("{:064x}", index),
                    announced_at: index as u32,
                },
                cap,
            );
        }
        assert_eq!(catalog.entries.len(), cap);
    }

    #[test]
    fn catalog_retains_entries_beyond_the_old_ten_thousand_window() {
        let mut catalog = TorrentCatalog::default();
        let cap = 20_000;
        for index in 0..10_005 {
            merge_entry(
                &mut catalog,
                CatalogEntry {
                    info_hash: format!("{index:040x}"),
                    name: "payload.bin".into(),
                    total_size: 1,
                    category: "other".into(),
                    publisher: None,
                    tracker: None,
                    txid: format!("{index:064x}"),
                    block_height: index as u32,
                    block_hash: format!("{:064x}", index),
                    announced_at: index as u32,
                },
                cap,
            );
        }
        assert_eq!(catalog.entries.len(), 10_005);
    }

    fn tracker_session_with(urls: &[String]) -> TorrentSession {
        use vtorrent_torrent::metainfo::Metainfo;
        let announce_list = urls.iter().skip(1).map(|url| vec![url.clone()]).collect();
        TorrentSession::new(
            Metainfo {
                info_hash: [0x5A; 20],
                name: "cache-test".into(),
                total_size: 1,
                piece_length: 1,
                piece_count: 1,
                pieces: Vec::new(),
                announce: urls.first().cloned(),
                announce_list,
                files: Vec::new(),
                created_at: None,
                comment: None,
                single_file: true,
                is_private: false,
            },
            "VWallet".into(),
        )
    }

    #[tokio::test]
    async fn catalog_tracker_validation_is_bounded_cached_and_fresh_on_announcement() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = tokio::sync::Mutex::new(std::collections::HashMap::new());
        let urls: Vec<String> = (0..8)
            .map(|index| format!("https://tracker{index}.example/announce"))
            .collect();
        let session = tracker_session_with(&urls);
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let validator: TrackerValidator = Arc::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { std::future::pending::<bool>().await })
        });
        let start = std::time::Instant::now();
        let result = catalog_tracker_with_validator(
            &cache,
            &session,
            false,
            100,
            std::time::Duration::from_millis(50),
            Arc::clone(&validator),
        )
        .await;
        assert!(result.is_none());
        assert!(
            start.elapsed() < std::time::Duration::from_millis(300),
            "eight slow trackers must share one bounded lookup window"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 8);
        assert_eq!(cache.lock().await.len(), 8);
        let start = std::time::Instant::now();
        let result = catalog_tracker_with_validator(
            &cache,
            &session,
            false,
            101,
            std::time::Duration::from_millis(50),
            Arc::clone(&validator),
        )
        .await;
        assert!(result.is_none());
        assert!(start.elapsed() < std::time::Duration::from_millis(100));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            8,
            "cached validation must not resolve again on every poll"
        );
        let result = catalog_tracker_with_validator(
            &cache,
            &session,
            true,
            101,
            std::time::Duration::from_millis(50),
            validator,
        )
        .await;
        assert!(result.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 16);
    }

    #[tokio::test]
    async fn catalog_preview_listing_bounds_unresolvable_hostname_and_uses_cache() {
        use vtorrent_torrent::metainfo::Metainfo;
        use vtorrent_torrent::session::{SessionState, TorrentSession};
        let state = AppState::new();
        let tracker = "http://unresolvable-preview.invalid/announce";
        let meta = Metainfo {
            info_hash: [0x5B; 20],
            name: "slow-preview.bin".into(),
            total_size: 4096,
            piece_length: 4096,
            piece_count: 1,
            pieces: vec![[0x11; 20]],
            announce: Some(tracker.into()),
            announce_list: Vec::new(),
            files: Vec::new(),
            created_at: None,
            comment: None,
            single_file: true,
            is_private: false,
        };
        let mut session = TorrentSession::new(meta.clone(), "VWallet".into());
        session.state = SessionState::Seeding;
        session.selected_bytes_done = 4096;
        session.bytes_downloaded = 4096;
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        let registry = Arc::new(vtorrent_torrent::seed::SeederRegistry::new());
        *state.torrent_seeder.write().await = Some(registry.clone());
        registry
            .register(id, meta, std::path::PathBuf::new(), None)
            .await;
        let start = std::time::Instant::now();
        let rows = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            crate::handlers::torrent::list_torrent_sessions_data(&state),
        )
        .await
        .expect("session listing must not wait for DNS")
        .unwrap();
        assert!(start.elapsed() < std::time::Duration::from_millis(1500));
        assert_eq!(rows.len(), 1);
        let preview = rows[0].catalog_preview.as_ref().unwrap();
        assert_eq!(preview.name, "slow-preview.bin");
        assert_eq!(preview.tracker, None);
        assert!(state
            .catalog_tracker_cache
            .lock()
            .await
            .get(tracker)
            .is_some_and(|(_, valid)| !*valid));
        let start = std::time::Instant::now();
        let rows = crate::handlers::torrent::list_torrent_sessions_data(&state)
            .await
            .unwrap();
        assert!(start.elapsed() < std::time::Duration::from_millis(500));
        assert_eq!(rows[0].catalog_preview.as_ref().unwrap().tracker, None);
    }

    #[tokio::test]
    async fn cached_tracker_does_not_skip_validation_of_an_earlier_tracker() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = tokio::sync::Mutex::new(std::collections::HashMap::new());
        let urls = vec![
            "https://first-tracker.example/announce".to_string(),
            "https://second-tracker.example/announce".to_string(),
        ];
        let session = tracker_session_with(&urls);
        cache.lock().await.insert(urls[1].clone(), (100, true));
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let known = urls.clone();
        let validator: TrackerValidator = Arc::new(move |url| {
            counter.fetch_add(1, Ordering::SeqCst);
            let known = known.clone();
            Box::pin(async move { known.iter().any(|candidate| candidate == &url) })
        });
        let result = catalog_tracker_with_validator(
            &cache,
            &session,
            false,
            101,
            std::time::Duration::from_millis(50),
            validator,
        )
        .await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the missing earlier tracker must be validated before using a cached later tracker"
        );
        assert_eq!(result.as_deref(), Some(urls[0].as_str()));
    }
}
