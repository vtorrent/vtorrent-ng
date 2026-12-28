//! Explicit offline recovery. Never run the startup repair path here.
use super::*;
use bincode::Options;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
pub use vtorrent_node::chain::replay::ReplayMode;
use vtorrent_node::chain::{
    replay::{Replay, ReplayState},
    BlockAcceptance,
};

const SAVED: TableDefinition<u64, &[u8]> = TableDefinition::new("offline_checkpoint");
const CHUNK: usize = 1024 * 1024;
const FORMAT: &[u8] = b"vtorrent/offline-checkpoint/v1/replay-rules/1";

#[derive(Clone, Copy)]
pub enum Action {
    Create,
    Recover(u32),
}

pub struct Report {
    pub height: u32,
    pub hash: [u8; 32],
    pub replayed: u32,
}

#[derive(Default, PartialEq, Serialize, Deserialize)]
struct Rows {
    utxos: BTreeMap<String, Utxo>,
    claims: BTreeSet<String>,
}

impl Rows {
    fn replace(&self, tx: &redb::WriteTransaction) -> Result<()> {
        tx.delete_table(UTXOS)?;
        tx.delete_table(CLAIMED_ADDRS)?;
        let mut outputs = tx.open_table(UTXOS)?;
        let mut claims = tx.open_table(CLAIMED_ADDRS)?;
        for (key, u) in &self.utxos {
            outputs.insert(key.as_str(), serde_json::to_vec(u)?.as_slice())?;
        }
        for addr in &self.claims {
            claims.insert(addr.as_str(), 1)?;
        }
        if outputs.len()? != self.utxos.len() as u64 || claims.len()? != self.claims.len() as u64 {
            return Err(invalid("derived table length mismatch"));
        }
        for row in outputs.iter()? {
            let (key, val) = row?;
            let u: Utxo = serde_json::from_slice(val.value())?;
            if self.utxos.get(key.value()) != Some(&u) {
                return Err(invalid("UTXO readback mismatch"));
            }
        }
        for row in claims.iter()? {
            let (addr, val) = row?;
            if val.value() != 1 || !self.claims.contains(addr.value()) {
                return Err(invalid("claim readback mismatch"));
            }
        }
        Ok(())
    }

    fn apply(&mut self, acceptance: BlockAcceptance) -> Result<()> {
        let BlockAcceptance::MainChain {
            utxos_added,
            utxos_removed,
            claimed_addresses,
            ..
        } = acceptance
        else {
            return Err(invalid("unexpected fork"));
        };
        for u in utxos_added {
            self.utxos
                .insert(format!("{}:{}", hex::encode(u.txid), u.vout), u);
        }
        for (id, vout) in utxos_removed {
            self.utxos.remove(&format!("{}:{}", hex::encode(id), vout));
        }
        self.claims.extend(claimed_addresses);
        Ok(())
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Image {
    state: ReplayState,
    rows: Rows,
}

fn invalid(message: impl std::fmt::Display) -> StoreError {
    StoreError::Corrupted(message.to_string())
}

fn feed(hash: &mut Sha256, data: &[u8]) {
    hash.update((data.len() as u64).to_le_bytes());
    hash.update(data);
}

fn checksum(prefix: &Sha256, bytes: &[u8]) -> [u8; 32] {
    let mut hash = prefix.clone();
    feed(&mut hash, bytes);
    hash.finalize().into()
}

fn load(table: &redb::Table<u64, &[u8]>, prefix: &Sha256) -> Result<Image> {
    let mut records = table.iter()?;
    let (key, header) = records
        .next()
        .transpose()?
        .ok_or_else(|| invalid("no offline checkpoint"))?;
    let expected = header
        .value()
        .strip_prefix(FORMAT)
        .filter(|s| key.value() == 0 && s.len() == 32)
        .ok_or_else(|| invalid("unknown checkpoint format or replay rules"))?;
    let mut bytes = Vec::new();
    for (i, record) in records.enumerate() {
        let (key, data) = record?;
        let chunk = data.value();
        if key.value() != i as u64 + 1
            || chunk.is_empty()
            || chunk.len() > CHUNK
            || !bytes.len().is_multiple_of(CHUNK)
        {
            return Err(invalid("invalid checkpoint chunk sequence"));
        }
        bytes.extend_from_slice(chunk);
    }
    if checksum(prefix, &bytes) != expected {
        return Err(invalid(
            "checkpoint checksum, mode, height or prefix mismatch",
        ));
    }
    let image: Image = bincode::DefaultOptions::new()
        .with_limit(bytes.len() as u64)
        .deserialize(&bytes)
        .map_err(invalid)?;
    if bincode::DefaultOptions::new()
        .serialize(&image)
        .map_err(invalid)?
        != bytes
    {
        return Err(invalid("noncanonical checkpoint records"));
    }
    Ok(image)
}

fn save(tx: &redb::WriteTransaction, prefix: &Sha256, image: &Image) -> Result<()> {
    tx.delete_table(SAVED)?;
    let mut table = tx.open_table(SAVED)?;
    let bytes = bincode::DefaultOptions::new()
        .serialize(image)
        .map_err(invalid)?;
    let header = [FORMAT, &checksum(prefix, &bytes)].concat();
    table.insert(0, header.as_slice())?;
    for (i, chunk) in bytes.chunks(CHUNK).enumerate() {
        table.insert(i as u64 + 1, chunk)?;
    }
    drop(bytes);
    if load(&table, prefix)? != *image {
        return Err(invalid("checkpoint readback failed"));
    }
    Ok(())
}

pub fn run(
    path: &Path,
    mode: ReplayMode,
    action: Action,
    progress: impl FnMut(&str, u32),
) -> Result<Report> {
    run_checked(path, mode, action, progress, |_| Ok(()))
}

pub(super) fn run_checked(
    path: &Path,
    mode: ReplayMode,
    action: Action,
    progress: impl FnMut(&str, u32),
    before_commit: impl FnOnce(&ReplayState) -> Result<()>,
) -> Result<Report> {
    MaintenanceStore::open(path, mode)?.execute(Some(action), progress, before_commit)
}

/// Owns the exclusive database lock without running startup repair.
pub struct MaintenanceStore {
    db: Database,
    mode: ReplayMode,
    tip: (u32, [u8; 32]),
}

impl MaintenanceStore {
    pub fn open(path: &Path, mode: ReplayMode) -> Result<Self> {
        let db = redb::Builder::new()
            .set_cache_size(DEFAULT_CACHE_SIZE_BYTES)
            .open(path)?;
        let read = db.begin_read()?;
        let meta = read.open_table(META)?;
        let index = read.open_table(HEIGHT_INDEX)?;
        read.open_table(BLOCKS)?;
        if meta.get("protocol_version")?.as_ref().map(|v| v.value()) != Some(STORE_PROTOCOL_VERSION)
        {
            return Err(invalid("wrong store protocol"));
        }
        let tip = meta
            .get("best_height")?
            .and_then(|v| v.value().parse::<u32>().ok())
            .ok_or_else(|| invalid("invalid tip height"))?;
        if index.len()? != u64::from(tip) + 1 {
            return Err(invalid(format!(
                "height index length disagrees with tip {tip}"
            )));
        }
        let hash = meta
            .get("best_hash")?
            .ok_or_else(|| invalid("missing tip hash"))?;
        let mut bytes = [0; 32];
        hex::decode_to_slice(hash.value(), &mut bytes).map_err(|_| invalid("invalid tip hash"))?;
        if index.get(tip)?.is_none_or(|v| v.value() != hash.value()) {
            return Err(invalid("tip index mismatch"));
        }
        Ok(Self {
            db,
            mode,
            tip: (tip, bytes),
        })
    }

    pub fn tip(&self) -> (u32, [u8; 32]) {
        self.tip
    }

    /// A missing height requests full validated replay, preserving the checkpoint.
    pub fn reindex(
        &self,
        from_height: Option<u32>,
        progress: impl FnMut(&str, u32),
    ) -> Result<Report> {
        self.execute(from_height.map(Action::Recover), progress, |_| Ok(()))
    }

    pub(super) fn execute(
        &self,
        action: Option<Action>,
        mut progress: impl FnMut(&str, u32),
        before_commit: impl FnOnce(&ReplayState) -> Result<()>,
    ) -> Result<Report> {
        let (tip, expected) = self.tip;
        let mode = self.mode;
        let db = &self.db;
        let read = db.begin_read()?;
        let index = read.open_table(HEIGHT_INDEX)?;
        let blocks = read.open_table(BLOCKS)?;
        let checkpoint = match action {
            None | Some(Action::Create) => None,
            Some(Action::Recover(h)) if h <= tip => Some(h),
            Some(Action::Recover(h)) => {
                return Err(invalid(format!("checkpoint height {h} exceeds tip {tip}")))
            }
        };
        let write = db.begin_write()?;
        let mut replay = Replay::new(mode).map_err(invalid)?;
        let mut rows = Rows::default();
        let mut prefix = Sha256::new();
        feed(&mut prefix, FORMAT);
        feed(&mut prefix, STORE_PROTOCOL_VERSION.as_bytes());
        feed(&mut prefix, &serde_json::to_vec(&mode)?);
        let mut previous = [0; 32];
        for h in 0..=tip {
            progress("verify", h);
            let key = index
                .get(h)?
                .ok_or_else(|| invalid(format!("missing index at height {h}")))?;
            let raw = blocks
                .get(key.value())?
                .ok_or_else(|| invalid(format!("missing block at height {h}")))?;
            let b: Block = serde_json::from_slice(raw.value())
                .map_err(|e| invalid(format!("block {h}: {e}")))?;
            let hash = b.hash();
            if key.value() != hex::encode(hash)
                || b.header.prev_block_hash != previous
                || b.height() != h
                || b.compute_merkle_root() != b.header.merkle_root
            {
                return Err(invalid(format!(
                    "invalid block, ancestry or Merkle root at height {h}"
                )));
            }
            previous = hash;
            if checkpoint.is_none_or(|height| h <= height) {
                feed(&mut prefix, &h.to_le_bytes());
                feed(&mut prefix, raw.value());
            }
            if h == 0 {
                if serde_json::to_vec(&b)?
                    != serde_json::to_vec(&vtorrent_node::genesis::create_genesis_block())?
                {
                    return Err(invalid("wrong genesis at height 0"));
                }
            } else if checkpoint.is_some_and(|height| h <= height) {
                replay
                    .index_prefix(b)
                    .map_err(|e| invalid(format!("prefix at height {h}: {e}")))?;
            } else {
                progress("replay", h);
                rows.apply(
                    replay
                        .extend(b)
                        .map_err(|e| invalid(format!("replay at height {h}: {e}")))?,
                )?;
            }
            if checkpoint == Some(h) {
                progress("restore", h);
                let image = load(&write.open_table(SAVED)?, &prefix)
                    .map_err(|e| invalid(format!("checkpoint at height {h}: {e}")))?;
                replay
                    .restore(image.state)
                    .map_err(|e| invalid(format!("restore at height {h}: {e}")))?;
                rows = image.rows;
            }
        }
        let state = replay.snapshot().map_err(invalid)?;
        if state.height != tip || state.hash != previous || previous != expected {
            return Err(invalid(format!("tip mismatch at height {tip}")));
        }
        progress("stage", tip);
        match action {
            Some(Action::Create) => {
                let image = Image { state, rows };
                save(&write, &prefix, &image)?;
                before_commit(&image.state)?;
            }
            None | Some(Action::Recover(_)) => {
                rows.replace(&write)?;
                before_commit(&state)?;
            }
        }
        write.commit()?;
        Ok(Report {
            height: tip,
            hash: previous,
            replayed: tip - checkpoint.unwrap_or(0),
        })
    }
}
