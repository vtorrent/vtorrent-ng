//! One controlled engine attempt. A peer is never saved as a discovery source.
use crate::{
    error::{Result, TorrentError},
    tracker::TrackerPeer,
};
use std::{future::Future, net::SocketAddr, sync::Arc};
use tokio_util::sync::CancellationToken;

pub struct Attempt {
    pub hash: [u8; 20],
    pub endpoint: SocketAddr,
    pub current: Arc<dyn Fn() -> bool + Send + Sync>,
    pub cancel: CancellationToken,
}

tokio::task_local! { static ACTIVE: Option<Arc<Attempt>>; }

pub(crate) fn current() -> Option<Arc<Attempt>> {
    ACTIVE.try_with(Clone::clone).ok().flatten()
}

pub fn scope<T>(attempt: Option<Attempt>, run: impl Future<Output = T>) -> impl Future<Output = T> {
    ACTIVE.scope(attempt.map(Arc::new), Box::pin(run))
}

pub(crate) fn inherit<T>(task: impl Future<Output = T>) -> impl Future<Output = T> {
    ACTIVE.scope(current(), task)
}

pub(crate) fn peer(hash: [u8; 20]) -> Option<TrackerPeer> {
    let attempt = current()?;
    (attempt.hash == hash).then(|| TrackerPeer {
        ip: attempt.endpoint.ip().to_string(),
        port: attempt.endpoint.port(),
        peer_id: None,
    })
}

pub(crate) fn guard(addr: SocketAddr, hash: [u8; 20]) -> Result<()> {
    if let Some(a) = current() {
        if a.endpoint != addr || a.hash != hash || a.cancel.is_cancelled() || !(a.current)() {
            return Err(TorrentError::PeerWireError(
                "expired lab introduction".into(),
            ));
        }
    }
    Ok(())
}
