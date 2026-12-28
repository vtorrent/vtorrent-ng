use super::*;
use crate::{chain::Chain, consensus::MAX_SUPPLY};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};

const MAX_BYTES: u64 = 4 * 1024 * 1024;
type Batch = Vec<(u64, Counts)>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistorySnapshot {
    version: u8,
    profile: String,
    tip: Option<(u32, Id)>,
    pending: Vec<(Id, Observation)>,
    completed: Vec<(u32, Batch)>,
    checksum: String,
}

impl HistorySnapshot {
    pub fn save(mut self, path: &Path, profile: &str) -> io::Result<()> {
        self.profile = profile.to_owned();
        self.checksum = hex::encode(Sha256::digest(serde_json::to_vec(&self)?));
        let bytes = serde_json::to_vec(&self)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        Ok(())
    }

    fn load(path: &Path, profile: &str, tip: (u32, Id), pool: &Mempool) -> Option<History> {
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > MAX_BYTES {
            return None;
        }
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        let mut saved: Self = serde_json::from_slice(&bytes).ok()?;
        if saved.version != 1
            || saved.profile != profile
            || saved.tip != Some(tip)
            || saved.pending.len() > LIMIT * 6
            || saved.completed.len() > WINDOW as usize
        {
            return None;
        }
        let checksum = std::mem::take(&mut saved.checksum);
        if checksum != hex::encode(Sha256::digest(serde_json::to_vec(&saved).ok()?)) {
            return None;
        }
        let mut history = History {
            tip: Some(tip),
            ..Default::default()
        };
        let mut sizes = [0usize; 6];
        for (id, o) in saved.pending {
            let age = tip.0.checked_sub(o.height)? as usize;
            let size = sizes.get_mut(age)?;
            *size += 1;
            if *size > LIMIT
                || !(1..=MAX_SUPPLY).contains(&o.rate)
                || history.pending.insert(id, o.clone()).is_some()
            {
                return None;
            }
            if let Outcome::Confirmed(n) = o.outcome {
                if n == 0 || usize::from(n) > age {
                    return None;
                }
            }
        }
        history.pending.retain(|id, o| match o.outcome {
            Outcome::Waiting => pool.entries.get(id).is_some_and(|e| {
                e.tx.tx_type == TxType::Standard
                    && e.fee_rate() == o.rate
                    && !e
                        .tx
                        .inputs
                        .iter()
                        .any(|i| pool.entries.contains_key(&i.prev_txid))
                    && !(0..e.tx.outputs.len() as u32).any(|i| pool.is_outpoint_spent(id, i))
            }),
            Outcome::Confirmed(_) => !pool.entries.contains_key(id),
            Outcome::Miss | Outcome::Excluded => true,
        });
        for (height, rows) in saved.completed {
            if height < 6
                || tip.0.checked_sub(height)? >= WINDOW
                || rows.is_empty()
                || rows.len() > LIMIT
            {
                return None;
            }
            let mut total = 0u32;
            let mut batch = BTreeMap::new();
            for (rate, counts) in rows {
                let count = counts.iter().copied().map(u32::from).sum::<u32>();
                total += count;
                if count == 0
                    || total > LIMIT as u32
                    || !(1..=MAX_SUPPLY).contains(&rate)
                    || batch.insert(rate, counts).is_some()
                {
                    return None;
                }
            }
            if history.completed.insert(height, batch).is_some() {
                return None;
            }
        }
        history.refresh();
        Some(history)
    }
}

impl Mempool {
    pub fn history_snapshot(&self) -> HistorySnapshot {
        let h = &self.history;
        HistorySnapshot {
            version: 1,
            profile: String::new(),
            tip: h.tip,
            pending: h.pending.iter().map(|(&id, o)| (id, o.clone())).collect(),
            completed: h
                .completed
                .iter()
                .map(|(&height, b)| {
                    (
                        height,
                        b.iter().map(|(&rate, &counts)| (rate, counts)).collect(),
                    )
                })
                .collect(),
            checksum: String::new(),
        }
    }

    /// Restore after saved transactions have been checked against this chain.
    pub fn restore_history(&mut self, path: &Path, profile: &str, chain: &Chain) {
        let tip = chain.best_hash().map(|hash| (chain.best_height(), hash));
        self.history = tip
            .and_then(|t| HistorySnapshot::load(path, profile, t, self))
            .unwrap_or_else(|| History {
                tip,
                ..Default::default()
            });
    }
}
