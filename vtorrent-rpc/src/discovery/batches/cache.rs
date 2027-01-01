use super::{verify::public, wire::Record, AppState};
use crate::handlers::torrent_catalog::{decode_announcement, decode_tracker, op_return_payload};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub block: [u8; 32],
    pub tx: [u8; 32],
    pub hash: [u8; 20],
    pub size: u64,
}

#[derive(Default, Clone)]
pub(crate) struct Cache(std::sync::Arc<std::sync::Mutex<Vec<Grant>>>);

#[derive(Clone, Copy)]
pub(crate) struct Grant {
    pub key: Key,
    until: u64,
    generation: u128,
}
impl Grant {
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn parts(self) -> (Key, u64, u128) {
        (self.key, self.until, self.generation)
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn from_parts(key: Key, until: u64, generation: u128) -> Self {
        Self {
            key,
            until,
            generation,
        }
    }
}
impl Cache {
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    pub fn insert(&self, key: Key, now: u64) {
        let mut entries = self.0.lock().unwrap();
        let generation = entries
            .iter()
            .find(|old| old.key == key && old.until > now)
            .map(|old| old.generation)
            .unwrap_or_else(rand::random);
        entries.retain(|old| old.key.tx != key.tx && old.key.hash != key.hash && old.until > now);
        if entries.len() == 256 {
            entries.remove(0);
        }
        entries.push(Grant {
            key,
            until: now.saturating_add(600),
            generation,
        });
    }
    pub fn select(&self, tx: Option<[u8; 32]>, now: u64) -> Option<Grant> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|entry| Some(entry.key.tx) == tx && entry.until > now)
            .copied()
    }
    pub fn reconcile(&self, catalog: &[Key], enabled: bool) {
        self.0
            .lock()
            .unwrap()
            .retain(|entry| enabled && catalog.contains(&entry.key));
    }
    pub fn valid(&self, queued: Grant, now: u64) -> bool {
        now < queued.until
            && self.select(Some(queued.key.tx), now).is_some_and(|entry| {
                entry.key == queued.key && entry.generation == queued.generation
            })
    }
}

impl Key {
    pub fn matches(self, r: &Record) -> bool {
        self.tx == r.tx
            && self.block == r.block
            && public(&r.raw).is_some_and(|m| m.info_hash == self.hash && m.total_size == self.size)
    }
}

pub(crate) async fn canonical(state: &AppState) -> Vec<Key> {
    if !state.public_testnet {
        return vec![];
    }
    let chain = state.chain.lock().await;
    let catalog = state.torrent_catalog.read().await;
    #[cfg(feature = "discovery-lab")]
    if state.discovery.suspended() {
        return vec![];
    }
    if !catalog.missing.is_empty()
        || catalog.last_height != chain.best_height()
        || chain.best_hash().map(hex::encode).as_ref() != Some(&catalog.last_hash)
    {
        return vec![];
    }
    let mut rows: Vec<_> = catalog
        .entries
        .iter()
        .filter_map(|entry| {
            if entry.tracker.is_some() {
                return None;
            }
            let block = chain.get_block_at_height(entry.block_height)?;
            let id = block.hash();
            if entry.block_hash != hex::encode(id) {
                return None;
            }
            let tx = block
                .transactions
                .iter()
                .find(|tx| hex::encode(tx.txid()) == entry.txid)?;
            let mut found = None;
            for data in tx
                .outputs
                .iter()
                .filter_map(|o| op_return_payload(&o.script_pubkey))
            {
                if decode_tracker(data).is_some() {
                    return None;
                }
                if let Some((hash, _, size, _)) = decode_announcement(data) {
                    if found.is_some()
                        || entry.info_hash != hex::encode(hash)
                        || entry.total_size != size
                    {
                        return None;
                    }
                    found = Some(Key {
                        block: id,
                        tx: tx.txid(),
                        hash,
                        size,
                    });
                }
            }
            Some((entry.block_height, found?))
        })
        .collect();
    rows.sort_by_key(|(height, key)| (std::cmp::Reverse(*height), key.tx));
    rows.into_iter().map(|(_, key)| key).collect()
}

#[test]
fn renewal_cannot_extend_a_queued_add() {
    let cache = Cache::default();
    let key = Key {
        block: [0; 32],
        tx: [0; 32],
        hash: [0; 20],
        size: 1,
    };
    cache.insert(key, 0);
    let queued = cache.select(Some(key.tx), 0).unwrap();
    cache.insert(key, 540);
    assert!(cache.valid(queued, 599));
    assert!(!cache.valid(queued, 600));
    assert!(cache.select(Some(key.tx), 600).is_some());
    for (rows, enabled) in [
        (
            vec![Key {
                block: [1; 32],
                ..key
            }],
            true,
        ),
        (vec![Key { tx: [1; 32], ..key }], true),
        (vec![], true),
        (vec![key], false),
    ] {
        cache.insert(key, 601);
        let pending = cache.select(Some(key.tx), 601).unwrap();
        cache.reconcile(&rows, enabled);
        cache.reconcile(&[key], true);
        assert_eq!(cache.len(), 0);
        cache.insert(key, 602);
        assert!(!cache.valid(pending, 602));
    }
}

#[test]
fn expiry_and_eviction() {
    let cache = Cache::default();
    let key = Key {
        block: [0; 32],
        tx: [0; 32],
        hash: [0; 20],
        size: 1,
    };
    cache.insert(key, 0);
    assert!(cache.select(None, 0).is_none());
    assert!(cache.select(Some(key.tx), 599).is_some());
    assert!(cache.select(Some(key.tx), 600).is_none());
    for n in 1..=256_u16 {
        let mut other = key;
        other.tx[..2].copy_from_slice(&n.to_be_bytes());
        other.hash[..2].copy_from_slice(&n.to_be_bytes());
        cache.insert(other, 1);
    }
    assert_eq!(cache.len(), 256);
    assert!(cache.select(Some(key.tx), 1).is_none());
}
