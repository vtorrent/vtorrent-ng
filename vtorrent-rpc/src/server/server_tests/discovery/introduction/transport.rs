mod batches;

use super::{protocol::*, Lease, Ticket, IP};
use std::{net::SocketAddr, path::Path, sync::Arc};
use tokio::{
    net::UdpSocket,
    sync::mpsc,
    time::{timeout_at, Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use vtorrent_overlay::{Endpoint, Overlay, OverlayEvent};
use vtorrent_torrent::lab::Attempt;

const WINDOW: Duration = Duration::from_secs(5);

#[tokio::test]
async fn ingress_drops_excess_before_dispatch() {
    let (tx, rx) = mpsc::channel(130);
    let (mut inbox, task) = ingress(rx, mpsc::channel(1).0);
    let connection = vtorrent_overlay::ConnectionId::fresh();
    for i in 0..129 {
        let frame = Frame {
            request: Request {
                listing: [1; 32],
                nonce: [i; 16],
            },
            message: Message::Request,
        };
        tx.try_send(OverlayEvent::DataReceived {
            from_node_id: hex::encode([1; 32]),
            connection,
            payload: frame.encode(),
        })
        .unwrap();
    }
    drop(tx);
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inbox.len(), 128);
    for i in 0..128 {
        assert_eq!(inbox.try_recv().unwrap().1.request.nonce, [i; 16]);
    }
}

#[test]
fn reject_forged_confirmations_and_redirects() {
    let guard = Sockets {
        udp: SocketAddr::from((IP, 3000)),
        tcp: SocketAddr::from((IP, 4000)),
    };
    let valid = Message::Confirm([1; 16], 4000);
    assert_eq!(guard.confirm(guard.udp, [1; 16], valid), Some(guard.tcp));
    assert_eq!(guard.confirm(guard.udp, [2; 16], valid), None);
    for port in [0, 3000, 4001] {
        assert_eq!(
            guard.confirm(guard.udp, [1; 16], Message::Confirm([1; 16], port)),
            None
        );
    }
    assert_eq!(
        guard.confirm(SocketAddr::from(([198, 18, 0, 1], 3000)), [1; 16], valid),
        None
    );
    assert_eq!(guard.confirm(guard.udp, [1; 16], Message::Request), None);
}

struct Node {
    batches: mpsc::Receiver<(Link, Vec<u8>)>,
    last_round: Option<u64>,
    overlay: Overlay,
    pump: tokio::task::JoinHandle<()>,
    inbox: mpsc::Receiver<(Link, Frame)>,
    budget: Budget,
    sent: usize,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.pump.abort();
        self.overlay.shutdown();
    }
}

fn ingress(
    mut events: mpsc::Receiver<OverlayEvent>,
    batches: mpsc::Sender<(Link, Vec<u8>)>,
) -> (mpsc::Receiver<(Link, Frame)>, tokio::task::JoinHandle<()>) {
    let (tx, inbox) = mpsc::channel(128);
    let pump = tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            if let OverlayEvent::DataReceived {
                from_node_id,
                connection,
                payload,
            } = event
            {
                let Some(id) = identity(&from_node_id) else {
                    continue;
                };
                let link = Link(id, connection);
                if payload.starts_with(batches::TAG) && payload.len() <= 1200 {
                    let _ = batches.try_send((link, payload));
                } else if let Some(frame) = Frame::decode(&payload) {
                    let _ = tx.try_send((link, frame));
                }
            }
        }
    });
    (inbox, pump)
}

impl Node {
    async fn new(path: &Path) -> Self {
        let socket = UdpSocket::bind((IP, 0)).await.unwrap();
        let (overlay, events) = Overlay::start_namespace_for_test(socket, path.to_owned())
            .await
            .unwrap();
        let (tx, batches) = mpsc::channel(128);
        let (inbox, pump) = ingress(events, tx);
        Self {
            batches,
            last_round: None,
            overlay,
            pump,
            inbox,
            budget: Budget::default(),
            sent: 0,
        }
    }

    fn id(&self) -> Identity {
        identity(&self.overlay.keypair.node_id()).unwrap()
    }

    fn link(&self, id: Identity) -> Option<Link> {
        Some(Link(id, self.overlay.current_connection(&hex::encode(id))?))
    }

    fn observed(&self, link: Link) -> Option<SocketAddr> {
        self.overlay.observed_for_test(&hex::encode(link.0), link.1)
    }

    async fn send(&mut self, link: Link, request: Request, message: Message) -> Result<(), ()> {
        self.overlay
            .send_on(
                &hex::encode(link.0),
                link.1,
                &Frame { request, message }.encode(),
            )
            .await
            .map_err(|_| ())?;
        self.sent += 1;
        Ok(())
    }

    async fn next(&mut self) -> Result<(Link, Frame), ()> {
        let (link, frame) = self.inbox.recv().await.ok_or(())?;
        self.observed(link).ok_or(())?;
        Ok((link, frame))
    }

    async fn reply(&mut self, pending: Pending) -> Result<Message, ()> {
        let (link, frame) = self.next().await?;
        pending
            .matches(Instant::now(), link, frame)
            .then_some(frame.message)
            .ok_or(())
    }

    async fn mediate(
        &mut self,
        down: Link,
        seed: Link,
        until: Instant,
        enabled: bool,
    ) -> Result<(), ()> {
        let (from, frame) = self.next().await?;
        let request = frame.request;
        if from != down
            || frame.message != Message::Request
            || !enabled
            || seed.0 == down.0
            || !self.budget.admit(Instant::now(), down.0, request)
        {
            return Err(());
        }
        self.send(seed, request, Message::Forward(down.0)).await?;
        let Message::Candidate(id, addr) = self
            .reply(Pending {
                link: seed,
                request,
                until,
            })
            .await?
        else {
            return Err(());
        };
        if id != seed.0 || self.observed(seed) != Some(addr) {
            return Err(());
        }
        self.send(down, request, Message::Candidate(id, addr)).await
    }

    async fn offer(&mut self, via: Link, lease: &Lease<'_>, until: Instant) -> Result<(), ()> {
        let (from, frame) = self.next().await?;
        let request = frame.request;
        let Message::Forward(requester) = frame.message else {
            return Err(());
        };
        if from != via
            || requester == self.id()
            || requester == via.0
            || !self.budget.admit(Instant::now(), via.0, request)
            || !lease.live(request.listing).await
        {
            return Err(());
        }
        self.send(
            via,
            request,
            Message::Candidate(self.id(), self.overlay.local_addr),
        )
        .await?;
        loop {
            let (direct, challenge) = timeout_at(until, self.next()).await.map_err(|_| ())??;
            if Instant::now() >= until || self.observed(via).is_none() {
                return Err(());
            }
            let Message::Challenge(nonce) = challenge.message else {
                continue;
            };
            if direct.0 != requester || challenge.request != request {
                continue;
            }
            if !lease.live(request.listing).await
                || self.observed(via).is_none()
                || Instant::now() >= until
            {
                return Err(());
            }
            return self
                .send(direct, request, Message::Confirm(nonce, lease.port))
                .await;
        }
    }

    async fn lookup(
        &mut self,
        via: Link,
        ticket: Ticket,
        guard: &Sockets,
        permit: Option<&batches::Permit>,
        until: Instant,
    ) -> Result<Attempt, ()> {
        if let Some(p) = permit {
            p.check(ticket).await?;
        }
        let request = Request {
            listing: ticket.txid,
            nonce: rand::random(),
        };
        if !self.budget.admit(Instant::now(), via.0, request) {
            return Err(());
        }
        self.send(via, request, Message::Request).await?;
        let Message::Candidate(id, udp) = self
            .reply(Pending {
                link: via,
                request,
                until,
            })
            .await?
        else {
            return Err(());
        };
        if id == self.id() || id == via.0 || self.link(id).is_some() || udp != guard.udp {
            return Err(());
        }
        if let Some(p) = permit {
            p.check(ticket).await?;
        }
        self.overlay
            .connect(&Endpoint::new(hex::encode(id), udp))
            .await
            .map_err(|_| ())?;
        let direct = self.link(id).ok_or(())?;
        let challenge = rand::random();
        self.send(direct, request, Message::Challenge(challenge))
            .await?;
        let confirmation = self
            .reply(Pending {
                link: direct,
                request,
                until,
            })
            .await?;
        let observed = self.observed(direct).ok_or(())?;
        self.observed(via).ok_or(())?;
        let endpoint = guard.confirm(observed, challenge, confirmation).ok_or(())?;
        if let Some(p) = permit {
            p.check(ticket).await?;
        }
        let overlay = self.overlay.clone();
        Ok(Attempt {
            hash: ticket.hash,
            endpoint,
            current: Arc::new(move || {
                overlay.observed_for_test(&hex::encode(id), direct.1) == Some(observed)
            }),
            cancel: CancellationToken::new(),
        })
    }
}

fn identity(id: &str) -> Option<Identity> {
    hex::decode(id).ok()?.try_into().ok()
}

struct Sockets {
    udp: SocketAddr,
    tcp: SocketAddr,
}

impl Sockets {
    fn confirm(
        &self,
        observed: SocketAddr,
        challenge: [u8; 16],
        message: Message,
    ) -> Option<SocketAddr> {
        let Message::Confirm(echo, port) = message else {
            return None;
        };
        let endpoint = SocketAddr::new(observed.ip(), port);
        (echo == challenge
            && observed == self.udp
            && endpoint == self.tcp
            && port != 0
            && vtorrent_torrent::tracker::tracker_target_allowed_with(endpoint.ip(), false))
        .then_some(endpoint)
    }
}

pub(super) struct Lab {
    permit: Option<batches::Permit>,
    down: Node,
    middle: Node,
    seed: Node,
    sockets: Sockets,
}

impl Lab {
    pub async fn new(dir: &Path, tcp: SocketAddr) -> Self {
        let down = Node::new(&dir.join("d.key")).await;
        let seed = Node::new(&dir.join("s.key")).await;
        let middle = Node::new(&dir.join("m.key")).await;
        let endpoint = middle.overlay.our_endpoint().unwrap();
        for n in [&down, &seed] {
            n.overlay.connect(&endpoint).await.unwrap();
            while middle.link(n.id()).is_none() {
                tokio::task::yield_now().await;
            }
        }
        assert_eq!(middle.overlay.peer_count().await, 2);
        assert!(down.link(seed.id()).is_none() && seed.link(down.id()).is_none());
        let sockets = Sockets {
            udp: seed.overlay.local_addr,
            tcp,
        };
        Self {
            permit: None,
            down,
            middle,
            seed,
            sockets,
        }
    }

    pub fn counts(&self) -> [usize; 3] {
        [self.down.sent, self.middle.sent, self.seed.sent]
    }

    pub async fn disconnect(&self) {
        let link = self.down.link(self.seed.id()).unwrap();
        assert!(
            self.down
                .overlay
                .disconnect_if_current(&hex::encode(link.0), link.1)
                .await
        );
    }

    pub async fn check_rejections(&mut self, lease: &Lease<'_>) {
        let via = self.seed.link(self.middle.id()).unwrap();
        let provider = self.middle.link(self.seed.id()).unwrap();
        let requester = self.down.id();
        let direct = self.down.link(self.seed.id()).unwrap();
        let until = Instant::now() + WINDOW;
        let initial = self.seed.sent;
        for wrong_identity in [true, false] {
            let request = Request {
                listing: lease.ticket.txid,
                nonce: rand::random(),
            };
            let forward = Message::Forward(requester);
            let challenge = Message::Challenge(rand::random());
            let drive = async {
                self.middle.send(provider, request, forward).await.unwrap();
                let pending = Pending {
                    link: provider,
                    request,
                    until,
                };
                assert!(matches!(
                    self.middle.reply(pending).await,
                    Ok(Message::Candidate(..))
                ));
                if wrong_identity {
                    self.middle
                        .send(provider, request, challenge)
                        .await
                        .unwrap();
                    tokio::task::yield_now().await;
                    self.down.send(direct, request, challenge).await.unwrap();
                    let pending = Pending {
                        link: direct,
                        request,
                        until,
                    };
                    let Message::Challenge(nonce) = challenge else {
                        unreachable!()
                    };
                    assert_eq!(
                        self.down.reply(pending).await,
                        Ok(Message::Confirm(nonce, lease.port))
                    );
                    self.down.send(direct, request, challenge).await.unwrap();
                } else {
                    if self.permit.is_some() {
                        lease.publication.cancel();
                    } else {
                        lease.stop.cancel();
                    }
                    self.down.send(direct, request, challenge).await.unwrap();
                }
            };
            let (_, result) = timeout_at(until, async {
                tokio::join!(drive, self.seed.offer(via, lease, until))
            })
            .await
            .unwrap();
            assert_eq!(result.is_ok(), wrong_identity);
            if wrong_identity {
                assert_eq!(self.seed.next().await.unwrap().1.message, challenge);
            }
            self.middle.send(provider, request, forward).await.unwrap();
            assert!(timeout_at(until, self.seed.offer(via, lease, until))
                .await
                .unwrap()
                .is_err());
        }
        assert_eq!(self.seed.sent, initial + 3);
    }

    pub async fn interrupted(&mut self, ticket: Ticket) {
        let via = self.down.link(self.middle.id()).unwrap();
        let token = CancellationToken::new();
        let pending = token.run_until_cancelled(self.down.lookup(
            via,
            ticket,
            &self.sockets,
            None,
            Instant::now() + WINDOW,
        ));
        let interrupt = async {
            assert_eq!(
                self.middle.next().await.unwrap().1.message,
                Message::Request
            );
            token.cancel();
        };
        let (result, ()) = tokio::join!(pending, interrupt);
        assert!(result.is_none());
        assert!(self.down.link(self.seed.id()).is_none());
    }

    pub fn downloader(&self) -> Overlay {
        self.down.overlay.clone()
    }

    pub async fn introduce(
        &mut self,
        ticket: Option<Ticket>,
        lease: &Lease<'_>,
        forward: bool,
        cancel: &CancellationToken,
    ) -> Option<Attempt> {
        let ticket = ticket?;
        if cancel.is_cancelled() {
            return None;
        }
        let until = Instant::now() + WINDOW;
        let via = self.down.link(self.middle.id())?;
        let requester = self.middle.link(self.down.id())?;
        let provider = self.middle.link(self.seed.id())?;
        let neighbor = self.seed.link(self.middle.id())?;
        let exchange = async {
            tokio::try_join!(
                self.down
                    .lookup(via, ticket, &self.sockets, self.permit.as_ref(), until),
                self.middle.mediate(requester, provider, until, forward),
                self.seed.offer(neighbor, lease, until)
            )
        };
        let (mut attempt, _, _) = cancel
            .run_until_cancelled(timeout_at(until, exchange))
            .await?
            .ok()?
            .ok()?;
        let current = attempt.current;
        let token = cancel.clone();
        attempt.current = Arc::new(move || !token.is_cancelled() && current());
        (Instant::now() < until && !cancel.is_cancelled()).then_some(attempt)
    }
}
