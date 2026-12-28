use super::Mempool;
mod snapshot;
use crate::block::{Block, TxType};
use serde::{Deserialize, Serialize};
pub use snapshot::HistorySnapshot;
use std::collections::{BTreeMap, HashMap, HashSet};

const WINDOW: u32 = 144;
const LIMIT: usize = 256;
const TARGETS: [usize; 4] = [1, 2, 3, 6];
type Id = [u8; 32];
type Counts = [u16; 7];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Confidence {
    pub samples: u32,
    pub met_target: u32,
    pub distinct_heights: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FeeEstimate {
    pub target_blocks: u32,
    pub sat_per_byte: u64,
    pub source: &'static str,
    pub confidence: Option<Confidence>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Outcome {
    Waiting,
    Confirmed(u8),
    Miss,
    Excluded,
}

#[derive(Clone, Serialize, Deserialize)]
struct Observation {
    height: u32,
    rate: u64,
    outcome: Outcome,
}

#[derive(Clone, Default)]
pub(super) struct History {
    tip: Option<(u32, Id)>,
    pending: HashMap<Id, Observation>,
    completed: BTreeMap<u32, BTreeMap<u64, Counts>>,
    winners: [Option<(u64, Confidence)>; 4],
    syncing: bool,
}

impl History {
    fn anchor(&mut self, height: u32, hash: Id) {
        if self.tip != Some((height, hash)) {
            *self = Self {
                tip: Some((height, hash)),
                ..Self::default()
            };
        }
    }

    fn record(&mut self, id: Id, rate: u64) {
        let Some((height, _)) = self.tip else { return };
        if !self.syncing && self.pending.values().filter(|o| o.height == height).count() < LIMIT {
            self.pending.entry(id).or_insert(Observation {
                height,
                rate,
                outcome: Outcome::Waiting,
            });
        }
    }

    pub(super) fn removed(&mut self, id: &Id) {
        self.finish_waiting(id, Outcome::Miss);
    }

    fn finish_waiting(&mut self, id: &Id, outcome: Outcome) {
        if let Some(o) = self.pending.get_mut(id) {
            if matches!(o.outcome, Outcome::Waiting) {
                o.outcome = outcome;
            }
        }
    }

    fn advance(&mut self, height: u32, hash: Id, parent: Id, confirmed: &[Id]) {
        if self.tip == Some((height, hash)) {
            return;
        }
        if !self
            .tip
            .is_some_and(|(h, id)| h.checked_add(1) == Some(height) && id == parent)
        {
            self.anchor(height, hash);
            return;
        }
        self.tip = Some((height, hash));
        for id in confirmed {
            if let Some(o) = self.pending.get_mut(id) {
                if matches!(o.outcome, Outcome::Waiting) {
                    o.outcome = Outcome::Confirmed((height - o.height) as u8);
                }
            }
        }
        let mut batch = BTreeMap::<u64, Counts>::new();
        self.pending.retain(|_, o| {
            if height - o.height < 6 {
                return true;
            }
            let delay = match o.outcome {
                Outcome::Confirmed(n) => n,
                Outcome::Excluded => return false,
                _ => 0,
            };
            batch.entry(o.rate).or_default()[delay as usize] += 1;
            false
        });
        let expired = self
            .completed
            .remove(&height.saturating_sub(WINDOW))
            .is_some();
        if !batch.is_empty() {
            self.completed.insert(height, batch);
        } else if !expired {
            return;
        }
        self.refresh();
    }

    fn refresh(&mut self) {
        let mut totals = BTreeMap::<u64, ([u32; 7], u32)>::new();
        for batch in self.completed.values() {
            for (&rate, counts) in batch {
                let (sum, heights) = totals.entry(rate).or_default();
                *heights += 1;
                for (n, count) in sum.iter_mut().zip(counts) {
                    *n += u32::from(*count);
                }
            }
        }
        self.winners = TARGETS.map(|target| {
            totals.iter().find_map(|(&rate, &(counts, ref_heights))| {
                let samples = counts.iter().sum::<u32>();
                let met_target = counts[1..=target].iter().sum::<u32>();
                (samples >= 20 && ref_heights >= 3 && met_target * 10 >= samples * 9).then_some((
                    rate,
                    Confidence {
                        samples,
                        met_target,
                        distinct_heights: ref_heights,
                    },
                ))
            })
        });
    }

    #[cfg(test)]
    pub(super) fn outcomes(&self) -> (u32, u32) {
        self.completed
            .values()
            .flat_map(|b| b.values())
            .fold((0, 0), |(hits, miss), c| {
                (
                    hits + c[1..].iter().copied().map(u32::from).sum::<u32>(),
                    miss + u32::from(c[0]),
                )
            })
    }
}

impl Mempool {
    pub(super) fn track_admission(&mut self, chain: &crate::chain::Chain, id: Id) {
        let Some(hash) = chain.best_hash() else {
            return;
        };
        self.history.anchor(chain.best_height(), hash);
        let entry = &self.entries[&id];
        if entry.tx.tx_type != TxType::Standard {
            return;
        }
        if let Some(parent) = entry
            .tx
            .inputs
            .iter()
            .find(|i| self.entries.contains_key(&i.prev_txid))
        {
            self.history
                .finish_waiting(&parent.prev_txid, Outcome::Excluded);
            return;
        }
        self.history.record(id, entry.fee_rate());
    }

    /// Called under the chain and pool locks, before removing confirmed entries.
    pub fn observe_block(&mut self, block: &Block, syncing: bool, confirmed: &[Id]) {
        let hash = block.hash();
        if self.history.tip == Some((block.height(), hash)) {
            return;
        }
        if syncing {
            self.history.pending.clear();
        } else if !self.history.pending.is_empty() {
            let tracked: HashSet<_> = confirmed
                .iter()
                .filter(|id| self.history.pending.contains_key(*id))
                .copied()
                .collect();
            if !tracked.is_empty() {
                for input in block.transactions.iter().flat_map(|tx| &tx.inputs) {
                    if tracked.contains(&input.prev_txid) {
                        self.history
                            .finish_waiting(&input.prev_txid, Outcome::Excluded);
                    }
                }
            }
        }
        self.history.advance(
            block.height(),
            hash,
            block.header.prev_block_hash,
            confirmed,
        );
        self.history.syncing = syncing;
    }

    /// Advisory only. Automatic spending keeps the existing recommendation.
    pub fn advisory_fees(&self) -> Vec<FeeEstimate> {
        let mut slower = 0;
        let mut result = Vec::new();
        for ((target_blocks, baseline), winner) in self
            .fee_estimates()
            .into_iter()
            .zip(&self.history.winners)
            .rev()
        {
            let mut estimate = FeeEstimate {
                target_blocks,
                sat_per_byte: baseline,
                source: "mempool",
                confidence: None,
            };
            if let Some((rate, evidence)) = winner {
                if *rate > baseline {
                    estimate.sat_per_byte = *rate;
                    estimate.source = "history";
                    estimate.confidence = Some(evidence.clone());
                }
            }
            if estimate.sat_per_byte < slower {
                estimate.sat_per_byte = slower;
                estimate.source = "monotonic";
                estimate.confidence = None;
            }
            slower = estimate.sat_per_byte;
            result.push(estimate);
        }
        result.reverse();
        result
    }
}

#[cfg(test)]
mod tests;
