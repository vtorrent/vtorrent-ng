use super::*;
pub(crate) mod cache;
mod verify;
pub(crate) mod wire;
pub(super) use cache::{canonical, Cache, Grant, Key};
pub(super) use wire::{frames, Receiver, Record};

impl Key {
    pub(super) fn listing(self) -> Listing {
        Listing {
            network: "public-testnet".into(),
            block_hash: hex::encode(self.block),
            txid: hex::encode(self.tx),
            info_hash: hex::encode(self.hash),
        }
    }
    pub(super) fn valid_info(self, raw: &[u8]) -> bool {
        verify::public(raw).is_some_and(|m| m.info_hash == self.hash && m.total_size == self.size)
    }
}

pub(super) async fn seed_record(
    state: &AppState,
    key: Key,
) -> Option<(Seed, Record, CancellationToken)> {
    let registry = state.torrent_seeder.read().await.clone()?;
    let (session_id, raw, stop) = registry.discovery_metadata(&key.hash).await?;
    let m = verify::public(&raw)?;
    if m.info_hash != key.hash || m.total_size != key.size {
        return None;
    }
    let sessions = state.torrent_sessions.read().await;
    let s = sessions.get_session(&session_id).ok()?;
    if !s.can_seed()
        || s.selected_bytes_total != key.size
        || s.metainfo.info_hash != key.hash
        || s.metainfo.is_private
        || stop.is_cancelled()
    {
        return None;
    }
    let files = if m.single_file {
        vec![m.name]
    } else {
        m.files
            .iter()
            .map(|file| format!("{}/{}", m.name, file.path.join("/")))
            .collect()
    };
    let enabled = state
        .discovery
        .local()
        .consent
        .get(&session_id)
        .is_some_and(|(k, t)| *k == key && !t.is_cancelled());
    Some((
        Seed {
            listing: key.listing(),
            session_id,
            files,
            enabled,
        },
        Record {
            block: key.block,
            tx: key.tx,
            raw,
        },
        stop,
    ))
}
