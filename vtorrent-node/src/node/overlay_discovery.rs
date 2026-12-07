//! Outgoing overlay endpoint discovery and connect scheduling.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::{interval, Instant};
use vtorrent_overlay::error::OverlayError;
use vtorrent_overlay::rendezvous::EndpointSource;
use vtorrent_overlay::{Endpoint, Overlay};

/// Where a candidate endpoint came from. Higher ranks may not be overwritten
/// by lower-ranked sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum OverlayCandidateSource {
    Dht = 0,
    Pex = 1,
    Github = 2,
    #[allow(dead_code)] // reserved for operator-pinned endpoints
    Manual = 3,
}

/// A discovered overlay endpoint. `endpoint` is `None` for a DHT address whose
/// node ID is learned during the handshake.
#[derive(Debug, Clone)]
pub(crate) struct OverlayCandidate {
    pub endpoint: Option<Endpoint>,
    pub addr: SocketAddr,
    pub source: OverlayCandidateSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum CandidateKey {
    Known(String),
    Unknown(SocketAddr),
}

#[derive(Debug, Clone)]
struct TrackedCandidate {
    candidate: OverlayCandidate,
    last_attempt: Option<Instant>,
    failures: u8,
    expires_at: Instant,
}

const KNOWN_CAP: usize = 64;
const UNKNOWN_CAP: usize = 128;
const CANDIDATE_TTL: Duration = Duration::from_secs(3600);
const MAX_ATTEMPTS: u8 = 3;
const MAX_CONCURRENT: usize = 8;

fn backoff(failures: u8) -> Duration {
    match failures {
        0 => Duration::ZERO,
        1 => Duration::from_secs(60),
        2 => Duration::from_secs(300),
        _ => Duration::from_secs(1800),
    }
}

/// Pure candidate state used by the scheduler and its tests.
pub(crate) struct CandidateBook {
    known: HashMap<String, TrackedCandidate>,
    unknown: HashMap<SocketAddr, TrackedCandidate>,
    inflight: HashSet<CandidateKey>,
}

impl CandidateBook {
    pub(crate) fn new() -> Self {
        Self {
            known: HashMap::new(),
            unknown: HashMap::new(),
            inflight: HashSet::new(),
        }
    }

    pub(crate) fn upsert(&mut self, candidate: OverlayCandidate, now: Instant) {
        let expires_at = now + CANDIDATE_TTL;
        if let Some(endpoint) = &candidate.endpoint {
            let key = endpoint.node_id.clone();
            let (last_attempt, failures) = if let Some(existing) = self.known.get_mut(&key) {
                if candidate.source < existing.candidate.source {
                    return;
                }
                if candidate.source == existing.candidate.source
                    && candidate.addr != existing.candidate.addr
                {
                    // First-seen wins within a source tier; refresh only the
                    // TTL so a peer cannot hijack a known node ID at equal rank.
                    existing.expires_at = expires_at;
                    return;
                }
                if candidate.source > existing.candidate.source {
                    (None, 0)
                } else {
                    (existing.last_attempt, existing.failures)
                }
            } else {
                (None, 0)
            };
            self.known.insert(
                key,
                TrackedCandidate {
                    candidate,
                    last_attempt,
                    failures,
                    expires_at,
                },
            );
            self.evict_known(now);
        } else {
            let addr = candidate.addr;
            let (last_attempt, failures) = self
                .unknown
                .get(&addr)
                .map(|existing| (existing.last_attempt, existing.failures))
                .unwrap_or((None, 0));
            self.unknown.insert(
                addr,
                TrackedCandidate {
                    candidate,
                    last_attempt,
                    failures,
                    expires_at,
                },
            );
            self.evict_unknown(now);
        }
    }

    pub(crate) fn due(&self, now: Instant, limit: usize) -> Vec<(CandidateKey, OverlayCandidate)> {
        let mut out = Vec::new();
        for (key, tracked) in &self.known {
            if out.len() >= limit {
                break;
            }
            if tracked.expires_at <= now
                || self.inflight.contains(&CandidateKey::Known(key.clone()))
            {
                continue;
            }
            if tracked
                .last_attempt
                .is_some_and(|last| now < last + backoff(tracked.failures))
            {
                continue;
            }
            out.push((CandidateKey::Known(key.clone()), tracked.candidate.clone()));
        }
        for (addr, tracked) in &self.unknown {
            if out.len() >= limit {
                break;
            }
            if tracked.expires_at <= now || self.inflight.contains(&CandidateKey::Unknown(*addr)) {
                continue;
            }
            if tracked
                .last_attempt
                .is_some_and(|last| now < last + backoff(tracked.failures))
            {
                continue;
            }
            out.push((CandidateKey::Unknown(*addr), tracked.candidate.clone()));
        }
        out.truncate(limit);
        out
    }

    pub(crate) fn mark_inflight(&mut self, key: &CandidateKey) -> bool {
        self.inflight.insert(key.clone())
    }

    pub(crate) fn record_success(&mut self, key: &CandidateKey) {
        self.inflight.remove(key);
        self.remove(key);
    }

    pub(crate) fn record_failure(&mut self, key: &CandidateKey, now: Instant) {
        self.inflight.remove(key);
        let tracked = match key {
            CandidateKey::Known(id) => self.known.get_mut(id),
            CandidateKey::Unknown(addr) => self.unknown.get_mut(addr),
        };
        if let Some(tracked) = tracked {
            tracked.last_attempt = Some(now);
            tracked.failures = tracked.failures.saturating_add(1).min(MAX_ATTEMPTS);
        }
    }

    pub(crate) fn remove(&mut self, key: &CandidateKey) {
        self.inflight.remove(key);
        match key {
            CandidateKey::Known(id) => {
                self.known.remove(id);
            }
            CandidateKey::Unknown(addr) => {
                self.unknown.remove(addr);
            }
        }
    }

    pub(crate) fn expire(&mut self, now: Instant) {
        self.known.retain(|_, tracked| tracked.expires_at > now);
        self.unknown.retain(|_, tracked| tracked.expires_at > now);
        self.inflight.retain(|key| match key {
            CandidateKey::Known(id) => self.known.contains_key(id),
            CandidateKey::Unknown(addr) => self.unknown.contains_key(addr),
        });
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.known.len() + self.unknown.len()
    }

    fn evict_known(&mut self, now: Instant) {
        self.known.retain(|_, tracked| tracked.expires_at > now);
        while self.known.len() > KNOWN_CAP {
            let Some(oldest) = self
                .known
                .iter()
                .min_by_key(|(_, tracked)| {
                    (
                        tracked.candidate.source as u8,
                        tracked.expires_at,
                        tracked.candidate.addr,
                    )
                })
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.known.remove(&oldest);
        }
    }

    fn evict_unknown(&mut self, now: Instant) {
        self.unknown.retain(|_, tracked| tracked.expires_at > now);
        while self.unknown.len() > UNKNOWN_CAP {
            let Some(oldest) = self
                .unknown
                .iter()
                .min_by_key(|(_, tracked)| {
                    (
                        tracked.candidate.source as u8,
                        tracked.expires_at,
                        tracked.candidate.addr,
                    )
                })
                .map(|(addr, _)| *addr)
            else {
                break;
            };
            self.unknown.remove(&oldest);
        }
    }
}

fn static_mismatch(error: &OverlayError) -> bool {
    matches!(error, OverlayError::StaticKeyMismatch)
}

/// Spawn the scheduler and return the candidate feed.
pub(crate) fn spawn_discovery(
    overlay: Overlay,
) -> (mpsc::Sender<OverlayCandidate>, tokio::task::JoinHandle<()>) {
    let (candidate_tx, mut candidate_rx) = mpsc::channel(256);
    let (result_tx, mut result_rx) = mpsc::channel(MAX_CONCURRENT);
    let local_id = overlay.keypair.node_id();
    let handle = tokio::spawn(async move {
        let mut book = CandidateBook::new();
        let mut ticker = interval(Duration::from_secs(10));
        loop {
            tokio::select! {
                Some(candidate) = candidate_rx.recv() => {
                    book.upsert(candidate, Instant::now());
                }
                Some((key, result)) = result_rx.recv() => {
                    match result {
                        Ok(()) => book.record_success(&key),
                        Err(error) => {
                            if static_mismatch(&error) {
                                book.remove(&key);
                            } else {
                                book.record_failure(&key, Instant::now());
                            }
                        }
                    }
                }
                _ = ticker.tick() => {
                    let now = Instant::now();
                    book.expire(now);
                    for (key, candidate) in book.due(now, MAX_CONCURRENT) {
                        if let Some(endpoint) = &candidate.endpoint {
                            if endpoint.node_id == local_id {
                                book.remove(&key);
                                continue;
                            }
                            if overlay.is_connected(&endpoint.node_id).await {
                                book.remove(&key);
                                continue;
                            }
                        } else {
                            let ours = overlay.our_endpoint();
                            if ours.as_ref().is_some_and(|ours| {
                                ours.addr == candidate.addr
                                    || ours.lan_addr == Some(candidate.addr)
                            }) {
                                book.remove(&key);
                                continue;
                            }
                            if overlay.is_connected_addr(candidate.addr).await {
                                book.remove(&key);
                                continue;
                            }
                        }
                        if !book.mark_inflight(&key) {
                            continue;
                        }
                        let overlay = overlay.clone();
                        let result_tx = result_tx.clone();
                        let source = match candidate.source {
                            OverlayCandidateSource::Manual => EndpointSource::Manual,
                            OverlayCandidateSource::Github => EndpointSource::GithubPeerList,
                            OverlayCandidateSource::Pex => EndpointSource::Pex,
                            OverlayCandidateSource::Dht => EndpointSource::Dht,
                        };
                        tokio::spawn(async move {
                            let result = if let Some(endpoint) = candidate.endpoint {
                                overlay.connect_with_source(&endpoint, source).await
                            } else {
                                overlay
                                    .connect_candidate_with_source(candidate.addr, source)
                                    .await
                                    .map(|_| ())
                            };
                            let _ = result_tx.send((key, result)).await;
                        });
                    }
                }
            }
        }
    });
    (candidate_tx, handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(id: char, addr: &str) -> Endpoint {
        Endpoint::new(id.to_string().repeat(64), addr.parse().unwrap())
    }

    #[test]
    fn scheduler_deduplicates_and_ranks_sources() {
        let now = Instant::now();
        let id = 'a';
        let mut book = CandidateBook::new();
        book.upsert(
            OverlayCandidate {
                endpoint: Some(endpoint(id, "1.2.3.4:22526")),
                addr: "1.2.3.4:22526".parse().unwrap(),
                source: OverlayCandidateSource::Dht,
            },
            now,
        );
        book.upsert(
            OverlayCandidate {
                endpoint: Some(endpoint(id, "5.6.7.8:22526")),
                addr: "5.6.7.8:22526".parse().unwrap(),
                source: OverlayCandidateSource::Pex,
            },
            now,
        );
        let due = book.due(now, 8);
        assert_eq!(due.len(), 1);
        assert_eq!(
            due[0].1.endpoint.as_ref().unwrap().addr,
            "5.6.7.8:22526".parse().unwrap()
        );

        book.upsert(
            OverlayCandidate {
                endpoint: Some(endpoint(id, "9.9.9.9:22526")),
                addr: "9.9.9.9:22526".parse().unwrap(),
                source: OverlayCandidateSource::Dht,
            },
            now,
        );
        let due = book.due(now, 8);
        assert_eq!(
            due[0].1.endpoint.as_ref().unwrap().addr,
            "5.6.7.8:22526".parse().unwrap(),
            "a lower-ranked source must not overwrite PEX"
        );

        book.upsert(
            OverlayCandidate {
                endpoint: Some(endpoint(id, "10.0.0.1:22526")),
                addr: "10.0.0.1:22526".parse().unwrap(),
                source: OverlayCandidateSource::Github,
            },
            now,
        );
        assert_eq!(
            book.due(now, 8)[0].1.endpoint.as_ref().unwrap().addr,
            "10.0.0.1:22526".parse().unwrap()
        );
    }

    #[test]
    fn scheduler_backs_off_failures_and_caps_concurrency() {
        let now = Instant::now();
        let mut book = CandidateBook::new();
        let candidate = OverlayCandidate {
            endpoint: Some(endpoint('b', "1.2.3.4:22526")),
            addr: "1.2.3.4:22526".parse().unwrap(),
            source: OverlayCandidateSource::Pex,
        };
        book.upsert(candidate, now);
        let due = book.due(now, 8);
        assert_eq!(due.len(), 1);
        let key = due[0].0.clone();
        assert!(book.mark_inflight(&key));
        assert!(
            book.due(now, 8).is_empty(),
            "an in-flight candidate must not be spawned again on the next tick"
        );
        book.record_failure(&key, now);
        assert!(book.due(now + Duration::from_secs(30), 8).is_empty());
        assert_eq!(book.due(now + Duration::from_secs(61), 8).len(), 1);
        book.record_failure(&key, now + Duration::from_secs(61));
        assert!(book.due(now + Duration::from_secs(301), 8).is_empty());
        book.record_failure(&key, now + Duration::from_secs(301));
        assert_eq!(book.due(now + Duration::from_secs(2101), 8).len(), 1);

        let mut many = CandidateBook::new();
        for i in 0..10u8 {
            many.upsert(
                OverlayCandidate {
                    endpoint: None,
                    addr: SocketAddr::from(([10, 0, 0, i], 22526)),
                    source: OverlayCandidateSource::Dht,
                },
                now,
            );
        }
        assert_eq!(many.due(now, 8).len(), 8);
    }

    #[test]
    fn scheduler_keeps_first_seen_pex_address_at_equal_rank() {
        let now = Instant::now();
        let mut book = CandidateBook::new();
        for addr in ["1.2.3.4:22526", "5.6.7.8:22526"] {
            book.upsert(
                OverlayCandidate {
                    endpoint: Some(endpoint('c', addr)),
                    addr: addr.parse().unwrap(),
                    source: OverlayCandidateSource::Pex,
                },
                now,
            );
        }
        assert_eq!(
            book.due(now, 8)[0].1.endpoint.as_ref().unwrap().addr,
            "1.2.3.4:22526".parse().unwrap()
        );
    }

    #[test]
    fn unknown_candidate_refresh_preserves_backoff() {
        let now = Instant::now();
        let mut book = CandidateBook::new();
        let candidate = OverlayCandidate {
            endpoint: None,
            addr: "1.2.3.4:22526".parse().unwrap(),
            source: OverlayCandidateSource::Dht,
        };
        book.upsert(candidate.clone(), now);
        let key = book.due(now, 8)[0].0.clone();
        book.record_failure(&key, now);
        book.upsert(candidate, now + Duration::from_secs(300));
        assert!(book.due(now + Duration::from_secs(31), 8).is_empty());
        assert_eq!(book.due(now + Duration::from_secs(61), 8).len(), 1);
    }

    #[test]
    fn scheduler_expires_unrefreshed_candidates() {
        let now = Instant::now();
        let mut book = CandidateBook::new();
        book.upsert(
            OverlayCandidate {
                endpoint: None,
                addr: "1.2.3.4:22526".parse().unwrap(),
                source: OverlayCandidateSource::Dht,
            },
            now,
        );
        assert_eq!(book.len(), 1);
        book.expire(now + Duration::from_secs(3601));
        assert_eq!(book.len(), 0);
    }
}
