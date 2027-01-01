use super::*;

pub(super) fn fixture_address(addr: SocketAddr) -> bool {
    #[cfg(test)]
    if addr.ip().is_loopback() {
        return true;
    }
    addr.ip() == std::net::Ipv4Addr::new(9, 9, 9, 9)
        && std::fs::read_to_string("/proc/thread-self/net/dev").is_ok_and(|s| {
            s.lines()
                .skip(2)
                .map(|l| l.split(':').next().unwrap_or_default().trim())
                .eq(["lo"])
        })
        && std::fs::read_to_string("/proc/thread-self/net/route").is_ok_and(|s| {
            s.lines()
                .skip(1)
                .all(|l| l.split_whitespace().nth(7) != Some("00000000"))
        })
        && std::net::UdpSocket::bind((addr.ip(), 0)).is_ok()
}

/// One fixture introduction. The host must check the active allowlist, session,
/// and direct generation on every dial, and verify the exact public v1 info
/// dictionary (including catalog length and safe paths) before accepting it.
pub struct DiscoveryPeer {
    pub(super) session_id: String,
    pub(super) hash: [u8; 20],
    pub(super) endpoint: SocketAddr,
    pub(super) cancel: CancellationToken,
    pub(super) allow_dial: Box<dyn Fn(SocketAddr) -> bool + Send + Sync>,
    pub(super) validate_info: Box<InfoValidator>,
    pub(super) eligible: Box<dyn Fn() -> Eligibility + Send + Sync>,
}
type Eligibility = std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>;

type InfoValidator = dyn Fn(&[u8]) -> bool + Send + Sync;

#[cfg(feature = "discovery-lab")]
impl DiscoveryPeer {
    pub fn endpoint(&self) -> SocketAddr {
        self.endpoint
    }
    pub fn allow_dial(&self, addr: SocketAddr) -> bool {
        (self.allow_dial)(addr)
    }
    pub async fn check_eligible(&self) -> bool {
        (self.eligible)().await
    }
}

impl DiscoveryPeer {
    pub fn new(
        session_id: String,
        hash: [u8; 20],
        endpoint: SocketAddr,
        cancel: CancellationToken,
        allow_dial: impl Fn(SocketAddr) -> bool + Send + Sync + 'static,
        validate_info: impl Fn(&[u8]) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            session_id,
            hash,
            endpoint,
            cancel,
            allow_dial: Box::new(allow_dial),
            validate_info: Box::new(validate_info),
            eligible: Box::new(|| Box::pin(std::future::ready(true))),
        }
    }
    pub fn with_eligibility<F: std::future::Future<Output = bool> + Send + 'static>(
        mut self,
        check: impl Fn() -> F + Send + Sync + 'static,
    ) -> Self {
        self.eligible = Box::new(move || Box::pin(check()));
        self
    }
}

/// Consume a confirmed peer for one trackerless engine attempt.
#[allow(clippy::too_many_arguments)]
pub async fn run_engine_with_discovery(
    session_id: String,
    sessions: Arc<RwLock<SessionManager>>,
    download_dir: PathBuf,
    announce_port: u16,
    limits: Arc<crate::limits::TorrentRateLimiter>,
    seed_ratio_target: Arc<RwLock<f64>>,
    cancel: CancellationToken,
    local_wif: Option<zeroize::Zeroizing<String>>,
    metadata_path: Option<PathBuf>,
    peer: DiscoveryPeer,
) {
    Box::pin(run_engine_from(
        session_id,
        sessions,
        download_dir,
        announce_port,
        limits,
        seed_ratio_target,
        cancel,
        local_wif,
        metadata_path,
        PeerSource::Discovery(Arc::new(peer)),
    ))
    .await
}
