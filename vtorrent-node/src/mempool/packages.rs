use super::{HashSet, Mempool, MempoolEntry, NodeError, Result, Transaction};
use std::cmp::Ordering;

type TxId = [u8; 32];

#[derive(Clone, Copy, Eq)]
pub(super) struct Rate {
    fee: u128,
    bytes: u64,
}

impl Rate {
    pub(super) fn new(fee: u64, bytes: usize) -> Self {
        Self {
            fee: fee.into(),
            bytes: bytes as u64,
        }
    }

    pub(super) fn combine(self, entry: &MempoolEntry) -> Self {
        Self {
            fee: self.fee + u128::from(entry.fee_sats),
            bytes: self.bytes + entry.size_bytes as u64,
        }
    }
}

impl From<&MempoolEntry> for Rate {
    fn from(entry: &MempoolEntry) -> Self {
        Self::new(entry.fee_sats, entry.size_bytes)
    }
}

impl Ord for Rate {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.fee * u128::from(other.bytes)).cmp(&(other.fee * u128::from(self.bytes)))
    }
}

impl PartialOrd for Rate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Rate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Mempool {
    fn children(&self, id: TxId) -> impl Iterator<Item = TxId> + '_ {
        self.entries.get(&id).into_iter().flat_map(move |entry| {
            (0..entry.tx.outputs.len())
                .filter_map(move |index| self.spent_inputs.get(&(id, index as u32)).copied())
        })
    }

    pub(super) fn with_descendants(&self, mut queue: Vec<TxId>) -> HashSet<TxId> {
        let mut removed = HashSet::new();
        while let Some(id) = queue.pop() {
            if removed.insert(id) {
                queue.extend(self.children(id));
            }
        }
        removed
    }

    // Plan all removals before touching the input index or dynamic fee floor.
    pub(super) fn make_room(
        &mut self,
        tx: &Transaction,
        mut incoming: Rate,
        conflicts: Vec<TxId>,
    ) -> Result<()> {
        let mut removed = self.with_descendants(conflicts);
        let mut bytes = self.total_bytes() + incoming.bytes;
        for id in &removed {
            bytes -= self.entries[id].size_bytes as u64;
        }
        let mut count = self.entries.len() + 1 - removed.len();
        let mut floor = self.min_fee_rate;
        let parent = tx
            .inputs
            .iter()
            .map(|i| i.prev_txid)
            .find(|id| self.entries.contains_key(id));
        if let Some(id) = parent {
            if removed.contains(&id) {
                return Err(NodeError::PolicyRejected(
                    "Replacement removes its own parent".into(),
                ));
            }
            incoming = incoming.combine(&self.entries[&id]);
        }
        if count > self.max_size || bytes > self.max_bytes {
            let mut candidates = Vec::new();
            for (&id, entry) in &self.entries {
                if Some(id) == parent
                    || removed.contains(&id)
                    || entry
                        .tx
                        .inputs
                        .iter()
                        .any(|i| self.entries.contains_key(&i.prev_txid))
                {
                    continue;
                }
                let rate = self
                    .children(id)
                    .filter(|child| !removed.contains(child))
                    .fold(Rate::from(entry), |rate, child| {
                        rate.combine(&self.entries[&child])
                    });
                candidates.push((rate, id));
            }
            candidates.sort_unstable();
            for (rate, id) in candidates {
                if count <= self.max_size && bytes <= self.max_bytes {
                    break;
                }
                if rate >= incoming {
                    break;
                }
                for victim in std::iter::once(id).chain(self.children(id)) {
                    if removed.insert(victim) {
                        count -= 1;
                        bytes -= self.entries[&victim].size_bytes as u64;
                    }
                }
                floor = floor.max((rate.fee / u128::from(rate.bytes)) as u64 + 1);
            }
            if count > self.max_size || bytes > self.max_bytes {
                return Err(NodeError::Chain(
                    "Mempool full; insufficient package fee or space".into(),
                ));
            }
        }
        for id in removed {
            self.remove_entry(&id);
        }
        self.min_fee_rate = floor;
        Ok(())
    }
}
