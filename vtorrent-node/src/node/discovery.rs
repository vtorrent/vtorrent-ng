//! In-process enrollment for isolated Linux discovery fixtures.
use super::Node;
use anyhow::{ensure, Context, Result};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
};
use tokio::{
    net::UdpSocket,
    sync::{mpsc, watch},
};
use vtorrent_overlay::{ConnectionId, Endpoint, Overlay, OverlayEvent};

pub type Identity = [u8; 32];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link(pub Identity, pub ConnectionId);

impl Link {
    #[cfg(feature = "discovery-lab")]
    pub fn generation_raw(self) -> u64 {
        self.1.raw()
    }
    #[cfg(feature = "discovery-lab")]
    pub fn from_parts(peer: Identity, generation: u64) -> Self {
        Self(peer, ConnectionId::from_raw(generation))
    }
}

pub type Inbox = mpsc::Receiver<(Link, Vec<u8>)>;
pub type Status = watch::Receiver<Option<Transport>>;

#[derive(Clone)]
struct Peer {
    remote: Option<Weak<State>>,
    addr: SocketAddr,
    generation: Option<ConnectionId>,
}

pub type InboundCharge = Arc<dyn Fn(bool, usize) -> bool + Send + Sync>;
pub type InboundDrop = Arc<dyn Fn(&'static str) + Send + Sync>;

#[derive(Clone)]
struct InboundHooks {
    charge: InboundCharge,
    drop: InboundDrop,
}

struct State {
    id: Identity,
    overlay: Overlay,
    peers: Mutex<HashMap<Identity, Peer>>,
    inbound: Mutex<Option<InboundHooks>>,
    stopped: AtomicBool,
}

#[derive(Clone)]
pub struct Transport(Arc<State>);

fn supported(bytes: &[u8]) -> bool {
    bytes.len() > 4
        && ((bytes.starts_with(b"LAB1") && bytes.len() <= 512)
            || (bytes.starts_with(b"BMT1") && bytes.len() <= 1200))
}

impl Transport {
    pub fn id(&self) -> Identity {
        self.0.id
    }
    pub fn local_addr(&self) -> SocketAddr {
        self.0.overlay.local_addr
    }

    pub fn set_inbound_hooks(&self, charge: InboundCharge, drop: InboundDrop) {
        *self.0.inbound.lock().unwrap() = Some(InboundHooks { charge, drop });
    }

    pub fn clear_inbound_hooks(&self) {
        self.0.inbound.lock().unwrap().take();
    }

    fn charge_inbound(&self, metadata: bool, bytes: usize) -> bool {
        let hooks = self.0.inbound.lock().unwrap().clone();
        hooks.is_none_or(|hooks| (hooks.charge)(metadata, bytes))
    }

    fn drop_inbound(&self, failure: &'static str) {
        let hooks = self.0.inbound.lock().unwrap().clone();
        if let Some(hooks) = hooks {
            (hooks.drop)(failure);
        }
    }

    /// Allow this pair of live fixtures to authenticate each other, without dialing.
    pub fn enroll(&self, other: &Self) -> Result<()> {
        ensure!(
            self.id() != other.id() && self.local_addr() != other.local_addr(),
            "duplicate fixture"
        );
        let (first, second) = if self.id() < other.id() {
            (self, other)
        } else {
            (other, self)
        };
        let mut a = first.0.peers.lock().unwrap();
        let mut b = second.0.peers.lock().unwrap();
        for (peers, remote) in [(&a, second), (&b, first)] {
            ensure!(!remote.0.stopped.load(Ordering::Acquire), "fixture stopped");
            if let Some(peer) = peers.get(&remote.id()) {
                ensure!(
                    peer.addr == remote.local_addr()
                        && peer
                            .remote
                            .as_ref()
                            .is_some_and(|p| p.ptr_eq(&Arc::downgrade(&remote.0))),
                    "identity already enrolled"
                );
            }
        }
        for (peers, remote) in [(&mut a, second), (&mut b, first)] {
            peers.entry(remote.id()).or_insert_with(|| Peer {
                remote: Some(Arc::downgrade(&remote.0)),
                addr: remote.local_addr(),
                generation: None,
            });
        }
        Ok(())
    }

    /// Allow an explicit remote fixture peer from another process.
    pub fn enroll_remote(&self, id: Identity, addr: SocketAddr) -> Result<()> {
        ensure!(
            self.id() != id && self.local_addr() != addr,
            "duplicate fixture"
        );
        ensure!(!self.0.stopped.load(Ordering::Acquire), "fixture stopped");
        let mut peers = self.0.peers.lock().unwrap();
        let generation = self.authenticated(id, addr);
        if let Some(peer) = peers.get_mut(&id) {
            ensure!(peer.addr == addr, "identity already enrolled");
            if generation.is_some() {
                peer.generation = generation;
            }
            return Ok(());
        }
        peers.insert(
            id,
            Peer {
                remote: None,
                addr,
                generation,
            },
        );
        Ok(())
    }

    fn authenticated(&self, id: Identity, addr: SocketAddr) -> Option<ConnectionId> {
        let key = hex::encode(id);
        let generation = self.0.overlay.current_connection(&key)?;
        (self.0.overlay.observed_for_test(&key, generation)? == addr).then_some(generation)
    }

    pub async fn connect(&self, id: Identity, addr: SocketAddr) -> Result<Link> {
        let peer = self
            .0
            .peers
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .context("unenrolled fixture")?;
        ensure!(peer.addr == addr, "unexpected fixture endpoint");
        let remote = match peer.remote.as_ref() {
            Some(remote) => {
                let remote = remote.upgrade().context("fixture stopped")?;
                ensure!(
                    remote
                        .peers
                        .lock()
                        .unwrap()
                        .get(&self.id())
                        .is_some_and(|p| {
                            p.addr == self.local_addr()
                                && p.remote
                                    .as_ref()
                                    .is_some_and(|weak| weak.ptr_eq(&Arc::downgrade(&self.0)))
                        }),
                    "unexpected fixture endpoint"
                );
                Some(Transport(remote))
            }
            None => None,
        };
        ensure!(self.link(id).is_none(), "already connected");
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.0
                .overlay
                .connect(&Endpoint::new(hex::encode(id), addr)),
        )
        .await??;
        let local = self
            .authenticated(id, addr)
            .context("missing local generation")?;
        let reverse = match &remote {
            Some(remote) => remote
                .authenticated(self.id(), self.local_addr())
                .context("missing remote generation")?,
            None => ConnectionId::fresh(),
        };
        self.0
            .peers
            .lock()
            .unwrap()
            .get_mut(&id)
            .context("fixture stopped")?
            .generation = Some(local);
        if let Some(remote) = remote {
            remote
                .0
                .peers
                .lock()
                .unwrap()
                .get_mut(&self.id())
                .context("fixture stopped")?
                .generation = Some(reverse);
        }
        Ok(Link(id, local))
    }

    pub fn link(&self, id: Identity) -> Option<Link> {
        let generation = self.0.peers.lock().unwrap().get(&id)?.generation?;
        let link = Link(id, generation);
        self.observed(link).map(|_| link)
    }

    pub(super) fn connected(&self, node_id: &str, generation: ConnectionId) {
        let mut id = [0u8; 32];
        if !self.0.stopped.load(Ordering::Acquire) && hex::decode_to_slice(node_id, &mut id).is_ok()
        {
            let addr = self.0.peers.lock().unwrap().get(&id).map(|peer| peer.addr);
            let Some(addr) = addr else { return };
            if self.authenticated(id, addr) != Some(generation) {
                return;
            }
            if let Some(peer) = self.0.peers.lock().unwrap().get_mut(&id) {
                if peer.addr == addr {
                    peer.generation = Some(generation);
                }
            }
        }
    }

    pub(super) fn disconnected(&self, node_id: &str, generation: ConnectionId) {
        let mut id = [0u8; 32];
        if hex::decode_to_slice(node_id, &mut id).is_ok() {
            if let Some(peer) = self.0.peers.lock().unwrap().get_mut(&id) {
                if peer.generation == Some(generation) {
                    peer.generation = None;
                }
            }
        }
    }

    pub fn observed(&self, link: Link) -> Option<SocketAddr> {
        let peer = self.0.peers.lock().unwrap().get(&link.0).cloned()?;
        if self.0.stopped.load(Ordering::Acquire) || peer.generation != Some(link.1) {
            return None;
        }
        if self.authenticated(link.0, peer.addr)? != link.1 {
            return None;
        }
        if let Some(remote) = peer.remote.as_ref() {
            let remote = Transport(remote.upgrade()?);
            if remote.0.stopped.load(Ordering::Acquire) {
                return None;
            }
            let reverse = remote.0.peers.lock().unwrap().get(&self.id())?.generation?;
            if remote.authenticated(self.id(), self.local_addr())? != reverse {
                return None;
            }
        }
        Some(peer.addr)
    }

    pub async fn send(&self, link: Link, payload: &[u8]) -> Result<()> {
        ensure!(
            supported(payload) && self.observed(link).is_some(),
            "invalid discovery frame or stale link"
        );
        self.0
            .overlay
            .send_on(&hex::encode(link.0), link.1, payload)
            .await?;
        Ok(())
    }

    pub async fn disconnect(&self, link: Link) -> bool {
        self.observed(link).is_some()
            && self
                .0
                .overlay
                .disconnect_if_current(&hex::encode(link.0), link.1)
                .await
    }
}

#[derive(Clone)]
pub(super) struct Route {
    ingress: mpsc::Sender<(Link, Vec<u8>)>,
    status: watch::Sender<Option<Transport>>,
}

impl Route {
    pub(super) fn dispatch(&self, from: &str, generation: ConnectionId, payload: &[u8]) -> bool {
        if !payload.starts_with(b"LAB") && !payload.starts_with(b"BMT") {
            return false;
        }
        let transport = self.status.borrow().as_ref().cloned();
        if let Some(transport) = transport.as_ref() {
            if !transport.charge_inbound(payload.starts_with(b"BMT1"), payload.len()) {
                return true;
            }
        }
        if supported(payload) {
            let mut id = [0; 32];
            if hex::decode_to_slice(from, &mut id).is_ok() {
                let link = Link(id, generation);
                if transport
                    .as_ref()
                    .is_some_and(|t| t.observed(link).is_some())
                {
                    match self.ingress.try_reserve() {
                        Ok(slot) => {
                            slot.send((link, payload.to_vec()));
                            return true;
                        }
                        Err(_) => {
                            if let Some(transport) = transport.as_ref() {
                                transport.drop_inbound("inbox full");
                            }
                            return true;
                        }
                    }
                }
            }
        }
        if let Some(transport) = transport.as_ref() {
            transport.drop_inbound("stale frame");
        }
        true
    }

    pub(super) fn connected(&self, from: &str, generation: ConnectionId) {
        if let Some(transport) = self.status.borrow().as_ref() {
            transport.connected(from, generation);
        }
    }

    pub(super) fn disconnected(&self, from: &str, generation: ConnectionId) {
        if let Some(transport) = self.status.borrow().as_ref() {
            transport.disconnected(from, generation);
        }
    }

    pub(super) fn shutdown(&self) {
        if let Some(transport) = self.status.send_replace(None) {
            transport.0.stopped.store(true, Ordering::Release);
            transport.0.peers.lock().unwrap().clear();
        }
    }
}

impl Node {
    /// Register once before starting the isolated fixture overlay.
    #[cfg(feature = "discovery-lab")]
    pub fn dispatch_discovery_loopback_for_test(
        &self,
        from: &str,
        link: Link,
        payload: &[u8],
    ) -> bool {
        self.discovery
            .as_ref()
            .is_some_and(|route| route.dispatch(from, link.1, payload))
    }

    pub fn enable_discovery(&mut self) -> (Inbox, Status) {
        let (ingress, inbox) = mpsc::channel(128);
        let (status, watch) = watch::channel(None);
        if self.discovery.is_none() && self.overlay.is_none() {
            self.discovery = Some(Route { ingress, status });
        }
        (inbox, watch)
    }

    pub async fn start_discovery_fixture(&mut self, socket: UdpSocket, key: PathBuf) -> Result<()> {
        ensure!(
            self.discovery.is_some()
                && self.overlay.is_none()
                && self.config.testnet
                && !self.config.public_testnet
                && self.config.isolated
                && !self.config.bootstrap_enabled
                && !self.config.use_dht
                && self.config.extra_seeds.is_empty(),
            "expected isolated testnet fixture"
        );
        let (overlay, events) = match Overlay::start_namespace_for_test(socket, key).await {
            Ok(pair) => pair,
            Err(e) => {
                self.discovery.as_ref().unwrap().status.send_replace(None);
                return Err(e.into());
            }
        };
        self.install_discovery(overlay, events)
    }

    #[cfg(feature = "discovery-lab")]
    pub async fn start_discovery_loopback_for_test(
        &mut self,
        socket: UdpSocket,
        key: PathBuf,
    ) -> Result<()> {
        ensure!(
            self.discovery.is_some()
                && self.overlay.is_none()
                && self.config.testnet
                && !self.config.public_testnet
                && self.config.isolated
                && !self.config.bootstrap_enabled
                && !self.config.use_dht
                && self.config.extra_seeds.is_empty(),
            "expected isolated testnet fixture"
        );
        let (overlay, events) = match Overlay::start_loopback_for_test(socket, key).await {
            Ok(pair) => pair,
            Err(e) => {
                self.discovery.as_ref().unwrap().status.send_replace(None);
                return Err(e.into());
            }
        };
        self.install_discovery(overlay, events)
    }

    fn install_discovery(
        &mut self,
        overlay: Overlay,
        events: mpsc::Receiver<OverlayEvent>,
    ) -> Result<()> {
        let mut id = [0; 32];
        hex::decode_to_slice(overlay.keypair.node_id(), &mut id)?;
        self.overlay = Some(overlay.clone());
        self.spawn_overlay_dispatch(events);
        self.discovery
            .as_ref()
            .unwrap()
            .status
            .send_replace(Some(Transport(Arc::new(State {
                id,
                overlay,
                peers: Mutex::default(),
                inbound: Mutex::default(),
                stopped: AtomicBool::new(false),
            }))));
        Ok(())
    }

    pub async fn stop_discovery_fixture(&mut self) {
        if let Some(route) = self.discovery.take() {
            if route.status.borrow().is_none() {
                return;
            }
            route.shutdown();
            for handle in self.overlay_tasks.drain(..) {
                handle.abort();
                let _ = handle.await;
            }
            if let Some(overlay) = self.overlay.take() {
                overlay.shutdown_and_join_for_test().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::{NodeConfig, OverlayIngress};
    use tokio::time::{timeout, Duration};

    fn node() -> Node {
        Node::new(NodeConfig {
            testnet: true,
            isolated: true,
            bootstrap_enabled: false,
            use_dht: false,
            ..Default::default()
        })
        .unwrap()
    }

    #[tokio::test]
    async fn discovery_failed_start_publishes_unavailable() {
        let mut n = node();
        let (_, mut status) = n.enable_discovery();
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        assert!(n
            .start_discovery_fixture(socket, "unused".into())
            .await
            .is_err());
        assert!(status.has_changed().unwrap());
        assert!(status.borrow_and_update().is_none());
        assert!(n.overlay.is_none());
    }

    #[tokio::test]
    async fn loopback_transport_exchanges_frames_between_enrolled_peers() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = node();
        let mut b = node();
        let (_, wa) = a.enable_discovery();
        let (mut inbox, wb) = b.enable_discovery();
        for (node, name) in [(&mut a, "a"), (&mut b, "b")] {
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            node.start_discovery_loopback_for_test(socket, dir.path().join(name))
                .await
                .unwrap();
        }
        let x = wa.borrow().clone().unwrap();
        let y = wb.borrow().clone().unwrap();
        assert!(x.connect(y.id(), y.local_addr()).await.is_err());
        x.enroll(&y).unwrap();
        let link = x.connect(y.id(), y.local_addr()).await.unwrap();
        assert_eq!(x.observed(link), Some(y.local_addr()));
        x.send(link, b"LAB1x").await.unwrap();
        let (reverse, payload) = timeout(Duration::from_secs(2), inbox.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(payload, b"LAB1x");
        assert_eq!(Some(reverse), y.link(x.id()));
        a.stop_discovery_fixture().await;
        b.stop_discovery_fixture().await;
    }

    #[tokio::test]
    async fn enroll_remote_after_connect_observes_existing_generation() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = node();
        let mut b = node();
        let (_, wa) = a.enable_discovery();
        let (_, wb) = b.enable_discovery();
        for (node, name) in [(&mut a, "a"), (&mut b, "b")] {
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            node.start_discovery_loopback_for_test(socket, dir.path().join(name))
                .await
                .unwrap();
        }
        let x = wa.borrow().clone().unwrap();
        let y = wb.borrow().clone().unwrap();
        x.enroll_remote(y.id(), y.local_addr()).unwrap();
        x.connect(y.id(), y.local_addr()).await.unwrap();
        for _ in 0..100 {
            if y.0
                .overlay
                .current_connection(&hex::encode(x.id()))
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(y
            .0
            .overlay
            .current_connection(&hex::encode(x.id()))
            .is_some());
        tokio::time::sleep(Duration::from_millis(100)).await;
        y.enroll_remote(x.id(), x.local_addr()).unwrap();
        assert_eq!(
            y.observed(y.link(x.id()).expect("incoming connection generation")),
            Some(x.local_addr())
        );
        assert_eq!(x.observed(x.link(y.id()).unwrap()), Some(y.local_addr()));
        let current = y.link(x.id()).unwrap();
        y.connected(&hex::encode(x.id()), ConnectionId::fresh());
        assert_eq!(
            y.link(x.id()),
            Some(current),
            "a late event must not replace the authenticated generation"
        );
        y.0.peers
            .lock()
            .unwrap()
            .get_mut(&x.id())
            .unwrap()
            .generation = Some(ConnectionId::fresh());
        y.enroll_remote(x.id(), x.local_addr()).unwrap();
        assert_eq!(
            y.link(x.id()),
            Some(current),
            "enrollment must reconcile a missed connection event"
        );
    }

    #[tokio::test]
    async fn discovery_enrollment_dispatch_saturation_and_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = node();
        let mut b = node();
        let (mut chat, _) = b.enable_chat();
        let (_, wa) = a.enable_discovery();
        let (mut inbox, wb) = b.enable_discovery();
        for (n, name) in [(&mut a, "a"), (&mut b, "b")] {
            if std::env::var_os("VTORRENT_DISCOVERY_NAMESPACE_TEST").is_some() {
                let socket = UdpSocket::bind("9.9.9.9:0").await.unwrap();
                n.start_discovery_fixture(socket, dir.path().join(name))
                    .await
                    .unwrap();
                continue;
            }
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let (overlay, events) = Overlay::start_loopback_for_test(socket, dir.path().join(name))
                .await
                .unwrap();
            n.install_discovery(overlay, events).unwrap();
        }
        let x = wa.borrow().clone().unwrap();
        let y = wb.borrow().clone().unwrap();
        assert!(x.connect(y.id(), y.local_addr()).await.is_err());
        x.enroll(&y).unwrap();
        assert!(x.connect(y.id(), x.local_addr()).await.is_err());
        let link = x.connect(y.id(), y.local_addr()).await.unwrap();
        assert_eq!(x.observed(link), Some(y.local_addr()));
        assert!(x.send(link, b"LAB2xx").await.is_err());
        assert!(x
            .send(link, &[b"LAB1".as_slice(), &[0; 509]].concat())
            .await
            .is_err());
        assert!(x
            .send(link, &[b"BMT1".as_slice(), &[0; 1197]].concat())
            .await
            .is_err());
        x.send(link, b"BMT1x").await.unwrap();
        let (reverse, payload) = timeout(Duration::from_secs(2), inbox.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(payload, b"BMT1x");
        assert_eq!(Some(reverse), y.link(x.id()));
        let route = b.discovery.as_ref().unwrap();
        let dispatch = |payload: Vec<u8>, connection| {
            super::super::dispatch_overlay_event(
                OverlayEvent::DataReceived {
                    from_node_id: hex::encode(x.id()),
                    connection,
                    payload,
                },
                b.chat_tx.as_ref(),
                &b.overlay_tx,
                Some(route),
            )
        };
        dispatch(b"LAB1x".to_vec(), ConnectionId::fresh()).await;
        dispatch(b"LAB2x".to_vec(), reverse.1).await;
        assert!(inbox.is_empty());
        timeout(Duration::from_secs(1), async {
            for i in 0..129u8 {
                dispatch([b"LAB1".as_slice(), &[i]].concat(), reverse.1).await;
            }
            dispatch(crate::node::encode_chat_netmessage(b"hi"), reverse.1).await;
            dispatch(
                super::super::encode_overlay_message(&vtorrent_p2p::message::NetMessage::new(
                    "ping",
                    vec![],
                )),
                reverse.1,
            )
            .await;
            assert_eq!(chat.recv().await.unwrap().payload, b"hi");
            while !matches!(
                b.overlay_rx.recv().await,
                Some(OverlayIngress::Message { .. })
            ) {}
        })
        .await
        .unwrap();
        assert_eq!(inbox.len(), 128);
        assert!(x.disconnect(link).await);
        assert!(x.send(link, b"LAB1x").await.is_err());
        let replacement = x.connect(y.id(), y.local_addr()).await.unwrap();
        assert_ne!(replacement, link);
        assert!(x.send(link, b"LAB1x").await.is_err());
        assert!(y.observed(reverse).is_none());
        b.stop_discovery_fixture().await;
        assert!(x.observed(replacement).is_none());
        assert!(x.send(replacement, b"LAB1x").await.is_err());
        assert!(wb.borrow().is_none());
        assert!(y.observed(reverse).is_none());
        assert!(inbox.is_closed());
    }

    #[tokio::test]
    async fn dispatch_charges_invalid_stale_and_saturated_frames_before_drop() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = node();
        let mut b = node();
        let (_, wa) = a.enable_discovery();
        let (mut inbox, wb) = b.enable_discovery();
        for (node, name) in [(&mut a, "a"), (&mut b, "b")] {
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            node.start_discovery_loopback_for_test(socket, dir.path().join(name))
                .await
                .unwrap();
        }
        let x = wa.borrow().clone().unwrap();
        let y = wb.borrow().clone().unwrap();
        x.enroll(&y).unwrap();
        let _link = x.connect(y.id(), y.local_addr()).await.unwrap();
        let reverse = y.link(x.id()).unwrap();
        let charges = Arc::new(Mutex::new(Vec::new()));
        let drops = Arc::new(Mutex::new(Vec::new()));
        let (charge_log, drop_log) = (charges.clone(), drops.clone());
        let rejected = drops.clone();
        y.set_inbound_hooks(
            Arc::new(move |metadata, bytes| {
                charge_log.lock().unwrap().push((metadata, bytes));
                let accepted = bytes <= if metadata { 1200 } else { 512 };
                if !accepted {
                    rejected.lock().unwrap().push("rate limit");
                }
                accepted
            }),
            Arc::new(move |failure| drop_log.lock().unwrap().push(failure)),
        );
        let route = b.discovery.as_ref().unwrap();
        let from = hex::encode(x.id());
        let dispatch = |payload: &[u8], link: Link| route.dispatch(&from, link.1, payload);
        assert!(!dispatch(b"hello", reverse));
        assert!(dispatch(b"LAB1x", reverse));
        let (received, payload) = timeout(Duration::from_secs(1), inbox.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, reverse);
        assert_eq!(payload, b"LAB1x");
        assert_eq!(*charges.lock().unwrap(), vec![(false, 5)]);
        assert!(drops.lock().unwrap().is_empty());
        charges.lock().unwrap().clear();
        let oversized_lab = [b"LAB1".as_slice(), &[0; 509]].concat();
        let oversized_bmt = [b"BMT1".as_slice(), &[0; 1197]].concat();
        for bytes in [
            b"LAB2x".as_slice(),
            b"BMT2x".as_slice(),
            oversized_lab.as_slice(),
            oversized_bmt.as_slice(),
        ] {
            assert!(dispatch(bytes, reverse));
        }
        assert!(dispatch(b"LAB1x", Link::from_parts(x.id(), 1)));
        assert!(route.dispatch("zz", reverse.1, b"LAB1x"));
        assert_eq!(
            *charges.lock().unwrap(),
            vec![
                (false, 5),
                (false, 5),
                (false, 513),
                (true, 1201),
                (false, 5),
                (false, 5),
            ]
        );
        assert_eq!(
            *drops.lock().unwrap(),
            vec![
                "stale frame",
                "stale frame",
                "rate limit",
                "rate limit",
                "stale frame",
                "stale frame",
            ]
        );
        charges.lock().unwrap().clear();
        drops.lock().unwrap().clear();
        for _ in 0..128 {
            assert!(dispatch(b"LAB1x", reverse));
        }
        assert!(dispatch(b"LAB1x", reverse));
        assert_eq!(charges.lock().unwrap().len(), 129);
        assert_eq!(*drops.lock().unwrap(), vec!["inbox full"]);
        assert_eq!(inbox.len(), 128);
        a.stop_discovery_fixture().await;
        b.stop_discovery_fixture().await;
    }
}
