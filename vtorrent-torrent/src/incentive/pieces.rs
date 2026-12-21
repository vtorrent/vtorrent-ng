use serde::{Deserialize, Serialize, Serializer};
use std::sync::{Arc, Weak};

#[derive(Debug, Clone)]
struct LiveBuffer {
    owner: Weak<()>,
    active: u64,
    retired: u64,
    receipt_active: u64,
}

#[derive(Debug, Clone, Default)]
pub struct PieceAccounting {
    discarded: u64,
    discarded_baseline: u64,
    excluded: u64,
    excluded_baseline: u64,
    legacy_buffered: u64,
    receipt_legacy_buffered: u64,
    receipt_snapshot_active: bool,
    live: Vec<LiveBuffer>,
}

#[derive(Serialize, Deserialize)]
struct PersistedPieces {
    #[serde(default)]
    discarded: u64,
    #[serde(default)]
    discarded_baseline: u64,
    #[serde(default)]
    excluded: u64,
    #[serde(default)]
    excluded_baseline: u64,
}

impl Serialize for PieceAccounting {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let active = self
            .live
            .iter()
            .map(|entry| entry.active)
            .fold(self.legacy_buffered, u64::saturating_add);
        let excluded = self
            .live
            .iter()
            .map(|entry| entry.retired)
            .fold(self.excluded, u64::saturating_add);
        PersistedPieces {
            discarded: self.discarded.saturating_add(active),
            discarded_baseline: self.discarded_baseline,
            excluded,
            excluded_baseline: self.excluded_baseline,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PieceAccounting {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let persisted = PersistedPieces::deserialize(deserializer)?;
        Ok(Self {
            discarded: persisted.discarded,
            discarded_baseline: persisted.discarded_baseline,
            excluded: persisted.excluded,
            excluded_baseline: persisted.excluded_baseline,
            legacy_buffered: 0,
            receipt_legacy_buffered: 0,
            receipt_snapshot_active: false,
            live: Vec::new(),
        })
    }
}

impl PieceAccounting {
    fn persisted_discarded(&self) -> u64 {
        self.live.iter().map(|entry| entry.active).fold(
            self.discarded.saturating_add(self.legacy_buffered),
            u64::saturating_add,
        )
    }

    fn persisted_excluded(&self) -> u64 {
        self.live
            .iter()
            .map(|entry| entry.retired)
            .fold(self.excluded, u64::saturating_add)
    }
}

impl PartialEq for PieceAccounting {
    fn eq(&self, other: &Self) -> bool {
        self.persisted_discarded() == other.persisted_discarded()
            && self.discarded_baseline == other.discarded_baseline
            && self.persisted_excluded() == other.persisted_excluded()
            && self.excluded_baseline == other.excluded_baseline
    }
}

impl Eq for PieceAccounting {}

impl PieceAccounting {
    pub fn accept(&mut self, owner: &Arc<()>, bytes: u64) {
        self.snapshot();
        if bytes == 0 {
            return;
        }
        if let Some(entry) = self.live.iter_mut().find(|entry| {
            entry
                .owner
                .upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, owner))
        }) {
            entry.active = entry.active.saturating_add(bytes);
        } else {
            self.live.push(LiveBuffer {
                owner: Arc::downgrade(owner),
                active: bytes,
                retired: 0,
                receipt_active: 0,
            });
        }
    }

    pub fn snapshot(&mut self) {
        let mut alive = Vec::with_capacity(self.live.len());
        for entry in self.live.drain(..) {
            if entry.owner.upgrade().is_some() {
                if entry.active != 0 || entry.retired != 0 {
                    alive.push(entry);
                }
            } else {
                self.discarded = self.discarded.saturating_add(entry.active);
                self.excluded = self.excluded.saturating_add(entry.retired);
            }
        }
        self.live = alive;
    }

    pub fn complete(&mut self, owner: &Arc<()>) -> u64 {
        self.snapshot();
        let Some(position) = self.live.iter().position(|entry| {
            entry
                .owner
                .upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, owner))
        }) else {
            return 0;
        };
        let entry = self.live.remove(position);
        self.excluded = self.excluded.saturating_add(entry.retired);
        entry.active
    }

    pub fn retire_epoch(&mut self) {
        self.snapshot();
        for entry in &mut self.live {
            entry.retired = entry.retired.saturating_add(entry.active);
            entry.active = 0;
            entry.receipt_active = 0;
        }
        self.excluded = self.excluded.saturating_add(self.legacy_buffered);
        self.legacy_buffered = 0;
        self.receipt_legacy_buffered = 0;
        self.receipt_snapshot_active = false;
        self.discarded = 0;
        self.discarded_baseline = 0;
        self.excluded_baseline = 0;
    }

    pub fn set_legacy_buffered(&mut self, bytes: u64) {
        self.legacy_buffered = bytes;
    }

    pub fn clear_legacy_buffered(&mut self) {
        self.legacy_buffered = 0;
        self.receipt_legacy_buffered = 0;
    }

    pub fn snapshot_receipt(&mut self) {
        self.snapshot();
        for entry in &mut self.live {
            entry.receipt_active = entry.active;
        }
        self.receipt_legacy_buffered = self.legacy_buffered;
        self.receipt_snapshot_active = true;
    }

    pub fn clear_receipt_snapshot(&mut self) {
        for entry in &mut self.live {
            entry.receipt_active = 0;
        }
        self.receipt_legacy_buffered = 0;
        self.receipt_snapshot_active = false;
    }

    fn receipt_buffered(&self) -> u64 {
        if !self.receipt_snapshot_active {
            return self.active_buffered();
        }
        let legacy = self.receipt_legacy_buffered.min(self.legacy_buffered);
        self.live
            .iter()
            .filter(|entry| entry.owner.upgrade().is_some())
            .map(|entry| entry.receipt_active.min(entry.active))
            .fold(legacy, u64::saturating_add)
    }

    fn effective_discarded(&self) -> u64 {
        self.live
            .iter()
            .filter(|entry| entry.owner.upgrade().is_none())
            .map(|entry| entry.active)
            .fold(self.discarded, u64::saturating_add)
    }

    fn effective_excluded(&self) -> u64 {
        self.live
            .iter()
            .map(|entry| entry.retired)
            .fold(self.excluded, u64::saturating_add)
    }

    pub fn active_buffered(&self) -> u64 {
        self.live
            .iter()
            .filter(|entry| entry.owner.upgrade().is_some())
            .map(|entry| entry.active)
            .fold(self.legacy_buffered, u64::saturating_add)
    }

    fn remaining_discarded(&self) -> u64 {
        self.effective_discarded()
            .saturating_sub(self.discarded_baseline)
    }

    fn remaining_excluded(&self) -> u64 {
        self.effective_excluded()
            .saturating_sub(self.excluded_baseline)
    }

    pub fn settlement_counts(&self, signed: u64, verified: u64) -> (u64, u64, u64) {
        let discarded = signed.min(self.remaining_discarded());
        let after = signed.saturating_sub(discarded);
        let excess = after.saturating_sub(verified);
        let buffered = excess.min(self.receipt_buffered());
        let excess = excess.saturating_sub(buffered);
        let excluded = excess.min(self.remaining_excluded());
        let supported = after.saturating_sub(buffered).saturating_sub(excluded);
        (discarded, excluded, supported)
    }

    pub fn supported(&self, signed: u64, verified: u64) -> u64 {
        self.settlement_counts(signed, verified).2
    }

    pub fn consume(&mut self, discarded: u64, excluded: u64) {
        self.snapshot();
        self.discarded_baseline = self.discarded_baseline.saturating_add(discarded);
        self.excluded_baseline = self.excluded_baseline.saturating_add(excluded);
    }
}
