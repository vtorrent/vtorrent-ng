#[cfg(feature = "discovery-lab")]
use crate::discovery::batches::{cache, wire};
#[cfg(not(feature = "discovery-lab"))]
#[path = "../../../../../discovery/batches/cache.rs"]
mod cache;
#[cfg(not(feature = "discovery-lab"))]
#[path = "../../../../../discovery/batches/verify.rs"]
mod verify;
#[cfg(not(feature = "discovery-lab"))]
#[path = "../../../../../discovery/batches/wire.rs"]
mod wire;
impl Key {
    fn ticket(self) -> Ticket {
        Ticket {
            txid: self.tx,
            hash: self.hash,
        }
    }
}
use super::super::{index_catalog_block, testnet_state, AppState};
use super::{timeout_at, Duration, Instant, Lab, Lease, Node, Ticket, WINDOW};
use cache::{canonical, Cache, Key};
use tokio_util::sync::CancellationToken;
use vtorrent_torrent::metainfo::info_dict_bytes;
pub(super) use wire::TAG;
use wire::{frames, Receiver, Record, MAX_BYTES};

pub(super) struct Permit {
    state: AppState,
    cache: Cache,
    queued: cache::Grant,
    consent: CancellationToken,
    start: Instant,
    tick: u64,
}

impl Permit {
    pub async fn check(&self, ticket: Ticket) -> Result<(), ()> {
        self.cache
            .reconcile(&canonical(&self.state).await, !self.consent.is_cancelled());
        if ticket != self.queued.key.ticket()
            || ticket
                .select(&self.state, Some(&hex::encode(ticket.txid)))
                .await
                .is_none()
        {
            return Err(());
        }
        let active = canonical(&self.state).await;
        (!self.consent.is_cancelled()
            && active.contains(&self.queued.key)
            && self
                .cache
                .valid(self.queued, self.tick + self.start.elapsed().as_secs()))
        .then_some(())
        .ok_or(())
    }
}

async fn index(seed: &AppState, relay: &AppState) {
    let tip = seed.chain.lock().await.best_height();
    for height in 1..=tip {
        let block = seed
            .chain
            .lock()
            .await
            .get_block_at_height_owned(height)
            .unwrap();
        relay.chain.lock().await.add_block(block.clone()).unwrap();
        for state in [seed, relay] {
            index_catalog_block(
                state,
                height,
                &block.hash(),
                block.header.timestamp,
                &block.transactions,
            )
            .await;
        }
    }
}

async fn publish(lease: &Lease<'_>, consent: &[([u8; 32], Vec<u8>)]) -> Vec<Record> {
    let mut batch = vec![];
    let mut bytes = 0;
    for key in canonical(lease.seed).await {
        if batch.len() == 16 {
            break;
        }
        let Some((_, raw)) = consent.iter().find(|(tx, _)| *tx == key.tx) else {
            continue;
        };
        if raw.len() > 65536 || bytes + raw.len() > MAX_BYTES {
            continue;
        }
        let record = Record {
            block: key.block,
            tx: key.tx,
            raw: raw.clone(),
        };
        let per_listing = Lease {
            ticket: key.ticket(),
            ..*lease
        };
        if key.matches(&record) && per_listing.live(key.tx).await {
            bytes += raw.len();
            batch.push(record);
        }
    }
    batch
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Stats {
    frames: usize,
    bytes: usize,
    records: Vec<([u8; 32], usize)>,
    rejected: usize,
}

async fn hop(
    from: &Node,
    to: &mut Node,
    round: u64,
    batch: &[Record],
    state: &AppState,
    stop: &CancellationToken,
) -> (Stats, Vec<(Key, Record)>) {
    let mut stats = Stats::default();
    if stop.is_cancelled() || to.last_round.is_some_and(|r| r >= round) {
        return (stats, vec![]);
    }
    to.last_round = Some(round);
    let outgoing = from.link(to.id()).unwrap();
    let incoming = to.link(from.id()).unwrap();
    let packets = frames(round, batch);
    if packets.is_empty() {
        return (stats, vec![]);
    }
    let now = Instant::now();
    let mut receiver = Receiver::new(incoming, round, now);
    let send = async {
        for packet in packets {
            if from
                .overlay
                .send_on(&hex::encode(outgoing.0), outgoing.1, &packet)
                .await
                .is_err()
            {
                break;
            }
            stats.frames += 1;
            stats.bytes += packet.len();
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    };
    let receive = async {
        while !receiver.done() {
            let Some((link, bytes)) = to.batches.recv().await else {
                break;
            };
            receiver.push(link, Instant::now(), &bytes);
        }
    };
    let io = async {
        tokio::join!(send, receive);
    };
    let _ = stop.run_until_cancelled(timeout_at(now + WINDOW, io)).await;
    let active = canonical(state).await;
    if stop.is_cancelled() || to.observed(incoming).is_none() {
        return (stats, vec![]);
    }
    let valid = validated(receiver, &active, &mut stats);
    (stats, valid)
}

fn validated(receiver: Receiver, active: &[Key], stats: &mut Stats) -> Vec<(Key, Record)> {
    let mut valid = vec![];
    for r in receiver.finish() {
        if let Some(key) = active.iter().find(|k| k.matches(&r)) {
            stats.records.push((key.tx, r.raw.len()));
            valid.push((*key, r));
        } else {
            stats.rejected += 1;
        }
    }
    valid
}

async fn cold_controls(lab: &mut Lab, lease: &Lease<'_>, down: &AppState, record: &Record) {
    use sha1::{Digest, Sha1};
    let cold = Cache::default();
    let now = Instant::now();
    for suffix in [
        b"7:privatei1ee".as_slice(),
        b"7:privatei0e7:privatei0ee",
        b"7:private1:0e",
        b"3:url1:xe",
        b"ee",
        b"e",
    ] {
        let mut bad = record.clone();
        bad.raw.pop();
        bad.raw.extend(suffix);
        let key = Key {
            tx: bad.tx,
            block: bad.block,
            hash: Sha1::digest(&bad.raw).into(),
            size: super::super::SIZE as u64,
        };
        let mut packet = frames(0, &[bad]).pop().unwrap();
        if suffix == b"e" {
            packet[78..82].copy_from_slice(&65537_u32.to_be_bytes());
        }
        for link in [
            lab.middle.link(lab.seed.id()).unwrap(),
            lab.down.link(lab.middle.id()).unwrap(),
        ] {
            let mut rx = Receiver::new(link, 0, now);
            rx.push(link, now, &packet);
            let accepted = validated(rx, &[key], &mut Stats::default());
            for (key, _) in &accepted {
                cold.insert(*key, 0);
            }
            assert!(accepted.is_empty());
            let selected = cold.select(Some(key.tx), 0).map(|grant| grant.key.ticket());
            assert!(lab
                .introduce(selected, lease, true, &CancellationToken::new())
                .await
                .is_none());
        }
    }
    assert_eq!(lab.counts(), [0; 3]);
    assert!(lab.down.link(lab.seed.id()).is_none());
    assert!(down
        .torrent_sessions
        .read()
        .await
        .list_sessions()
        .is_empty());
    assert!(!down.download_dir.read().await.join("sample").exists());
    assert!(!down
        .torrent_state_path
        .as_ref()
        .unwrap()
        .with_file_name("torrents")
        .exists());
}

struct Schedule<'a> {
    publication: &'a CancellationToken,
    relay: &'a AppState,
    down: &'a AppState,
    cache: Cache,
    forward: bool,
    receive: CancellationToken,
}

impl Schedule<'_> {
    async fn catalog_changed(&self) {
        self.cache
            .reconcile(&canonical(self.down).await, !self.receive.is_cancelled());
    }
    fn permit(&self, queued: cache::Grant, tick: u64) -> Permit {
        Permit {
            state: self.down.clone(),
            cache: self.cache.clone(),
            queued,
            consent: self.receive.clone(),
            start: Instant::now(),
            tick,
        }
    }
    async fn tick(&mut self, lab: &mut Lab, now: u64, records: &[Record]) -> [Stats; 2] {
        let round = now / 60;
        let (first, verified) = hop(
            &lab.seed,
            &mut lab.middle,
            round,
            records,
            self.relay,
            self.publication,
        )
        .await;
        let outgoing: Vec<_> = verified
            .into_iter()
            .filter(|_| self.forward)
            .map(|(_, r)| r)
            .collect();
        let (second, received) = hop(
            &lab.middle,
            &mut lab.down,
            round,
            &outgoing,
            self.down,
            &self.receive,
        )
        .await;
        for (key, _) in received {
            self.cache.insert(key, now);
        }
        self.catalog_changed().await;
        [first, second]
    }
}

impl Lab {
    pub(in super::super) async fn scheduled(
        &mut self,
        lease: &Lease<'_>,
        down: &AppState,
        txid: &str,
        forward: bool,
    ) -> Option<Ticket> {
        let relay = testnet_state();
        index(lease.seed, &relay).await;
        let keys = canonical(lease.seed).await;
        assert_eq!(keys.len(), 2);
        assert_eq!(keys, canonical(&relay).await);
        assert_eq!(keys, canonical(down).await);
        let dir = lease.seed.download_dir.read().await.clone();
        let consent: Vec<_> = ["second.torrent", "original.torrent"]
            .into_iter()
            .zip(&keys)
            .map(|(file, key)| {
                let data = std::fs::read(dir.with_file_name(file)).unwrap();
                (key.tx, info_dict_bytes(&data).unwrap().to_vec())
            })
            .collect();
        assert!(publish(lease, &[]).await.is_empty());
        let records = publish(lease, &consent).await;
        assert_eq!(records.len(), 2);
        cold_controls(self, lease, down, &records[1]).await;
        let selected = hex::decode(txid).unwrap().try_into().unwrap();
        let mut feed = Schedule {
            publication: lease.publication,
            relay: &relay,
            down,
            cache: Cache::default(),
            forward,
            receive: CancellationToken::new(),
        };
        assert!(feed.cache.select(Some(selected), 0).is_none());
        let first = feed.tick(self, 0, &records).await;
        assert_eq!(first[0].records.len(), 2);
        assert_eq!(feed.cache.len(), if forward { 2 } else { 0 });
        assert_eq!(
            feed.tick(self, 59, &records).await,
            [Stats::default(), Stats::default()]
        );
        for (tick, selection) in [
            (60, None),
            (120, Some(keys[0].tx)),
            (180, Some([0; 32])),
            (240, Some(selected)),
        ] {
            assert_eq!(
                feed.cache.select(selection, tick).is_some(),
                forward && matches!(tick, 120 | 240)
            );
            let batch = publish(lease, &consent).await;
            assert_eq!(feed.tick(self, tick, &batch).await, first);
        }
        assert_eq!(self.counts(), [0, 0, 0]);
        let mut bad = records[0].clone();
        bad.raw.pop();
        bad.raw.extend(b"7:privatei1ee");
        let mut mismatch = records[1].clone();
        mismatch.block[0] ^= 1;
        let mut malformed = records[0].clone();
        malformed.raw.push(0);
        let hostile = [bad, mismatch, malformed];
        let reject = feed.tick(self, 300, &hostile).await;
        assert_eq!(reject[0].rejected, 3);
        assert_eq!(reject[1].frames, 0);
        let (direct, accepted) = hop(
            &self.middle,
            &mut self.down,
            6,
            &hostile,
            down,
            &feed.receive,
        )
        .await;
        assert_eq!(direct.rejected, 3);
        assert!(accepted.is_empty());
        eprintln!("batch rounds=5 first_frames={} first_bytes={} forwarded_frames={} forwarded_bytes={} cached={} rejected_per_hop=3 (private, block mismatch, trailing data)",first[0].frames,first[0].bytes,first[1].frames,first[1].bytes,feed.cache.len());
        if !forward {
            return None;
        }
        assert_eq!(first[0], first[1]);
        let raw = format!(
            "magnet:?xt=urn:btih:{}&dn=second",
            hex::encode(keys[0].hash)
        );
        let id = super::super::access(down, 100 * super::super::COIN, &raw)
            .await
            .unwrap();
        crate::handlers::torrent::pause_torrent_session(down, &id)
            .await
            .unwrap();
        assert_eq!(self.counts(), [0; 3]);
        assert!(down
            .torrent_sessions
            .read()
            .await
            .get_session(&id)
            .unwrap()
            .peers
            .is_empty());
        let queued = feed.cache.select(Some(selected), 420)?;
        self.permit = Some(feed.permit(queued, 420));
        let old = Some(queued.key.ticket());
        let mut switched = down.clone();
        switched.public_testnet = false;
        assert!(canonical(&switched).await.is_empty());
        let saved = down.torrent_catalog.read().await.clone();
        let height = saved.entries.iter().map(|e| e.block_height).min().unwrap();
        crate::handlers::torrent_catalog::rollback_catalog(down, height).await;
        feed.catalog_changed().await;
        assert!(self
            .introduce(old, lease, true, &CancellationToken::new())
            .await
            .is_none());
        for h in height..=saved.last_height {
            let block = down
                .chain
                .lock()
                .await
                .get_block_at_height_owned(h)
                .unwrap();
            index_catalog_block(
                down,
                h,
                &block.hash(),
                block.header.timestamp,
                &block.transactions,
            )
            .await;
            feed.catalog_changed().await;
        }
        assert!(!feed.cache.valid(queued, 420));
        assert!(self
            .introduce(old, lease, true, &CancellationToken::new())
            .await
            .is_none());
        assert_eq!(feed.tick(self, 420, &records).await, first);
        assert!(!feed.cache.valid(queued, 420));
        assert!(self
            .introduce(old, lease, true, &CancellationToken::new())
            .await
            .is_none());
        assert_eq!(self.counts(), [0; 3]);
        feed.receive.cancel();
        assert_eq!(feed.tick(self, 480, &records).await[1].frames, 0);
        assert_eq!(feed.cache.len(), 0);
        feed.receive = CancellationToken::new();
        assert_eq!(feed.tick(self, 540, &records).await, first);
        let queued = feed.cache.select(Some(selected), 540)?;
        feed.forward = false;
        assert_eq!(feed.tick(self, 600, &records).await[1].frames, 0);
        assert!(feed.cache.valid(queued, 600));
        let permit = feed.permit(queued, 600);
        let ticket = queued.key.ticket();
        assert!(feed.permit(queued, 1140).check(ticket).await.is_err());
        let saved = down.torrent_catalog.read().await.clone();
        down.torrent_catalog
            .write()
            .await
            .entries
            .iter_mut()
            .find(|e| e.txid == txid)
            .unwrap()
            .txid = "00".repeat(32);
        feed.catalog_changed().await;
        *down.torrent_catalog.write().await = saved;
        feed.catalog_changed().await;
        assert!(permit.check(ticket).await.is_err());
        feed.forward = true;
        assert_eq!(feed.tick(self, 660, &records).await, first);
        assert!(permit.check(ticket).await.is_err());
        let renewed = feed.cache.select(Some(selected), 660)?;
        self.permit = Some(feed.permit(renewed, 660));
        feed.forward = false;
        let admitted = ticket.select(down, Some(txid)).await;
        assert!(self
            .introduce(admitted, lease, feed.forward, &CancellationToken::new())
            .await
            .is_none());
        assert_eq!(self.counts(), [1, 0, 0]);
        let revoked = CancellationToken::new();
        revoked.cancel();
        let withdrawn = Lease {
            publication: &revoked,
            ..*lease
        };
        feed.publication = &revoked;
        assert_eq!(
            feed.tick(self, 720, &records).await,
            [Stats::default(), Stats::default()]
        );
        assert!(publish(&withdrawn, &consent).await.is_empty());
        assert!(self
            .introduce(admitted, &withdrawn, true, &CancellationToken::new())
            .await
            .is_none());
        assert_eq!(self.counts(), [2, 1, 0]);
        admitted
    }
}
