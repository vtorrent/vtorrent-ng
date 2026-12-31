mod cache;
mod verify;
mod wire;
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
    let mut valid = vec![];
    for r in receiver.finish() {
        if let Some(key) = active.iter().find(|k| k.matches(&r)) {
            stats.records.push((key.tx, r.raw.len()));
            valid.push((*key, r));
        } else {
            stats.rejected += 1;
        }
    }
    (stats, valid)
}

struct Schedule<'a> {
    relay: &'a AppState,
    down: &'a AppState,
    cache: Cache,
    forward: bool,
    receive: CancellationToken,
}

impl Schedule<'_> {
    async fn tick(&mut self, lab: &mut Lab, now: u64, records: &[Record]) -> [Stats; 2] {
        let round = now / 60;
        let (first, verified) = hop(
            &lab.seed,
            &mut lab.middle,
            round,
            records,
            self.relay,
            &CancellationToken::new(),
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
        self.cache
            .reconcile(&canonical(self.down).await, !self.receive.is_cancelled());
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
        let selected = hex::decode(txid).unwrap().try_into().unwrap();
        let mut feed = Schedule {
            relay: &relay,
            down,
            cache: Cache::default(),
            forward,
            receive: CancellationToken::new(),
        };
        assert!(feed.cache.select(Some(selected), 0).is_none());
        let first = feed.tick(self, 0, &records).await;
        assert_eq!(first[0].records.len(), 2);
        assert_eq!(feed.cache.0.len(), if forward { 2 } else { 0 });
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
        eprintln!("batch rounds=5 first_frames={} first_bytes={} forwarded_frames={} forwarded_bytes={} cached={} rejected_per_hop=3 (private, block mismatch, trailing data)",first[0].frames,first[0].bytes,first[1].frames,first[1].bytes,feed.cache.0.len());
        if !forward {
            return None;
        }
        assert_eq!(first[0], first[1]);
        let queued = feed.cache.select(Some(selected), 420)?;
        let mut switched = down.clone();
        switched.public_testnet = false;
        assert!(canonical(&switched).await.is_empty());
        let saved = down.torrent_catalog.read().await.clone();
        let height = saved.entries.iter().map(|e| e.block_height).min().unwrap();
        crate::handlers::torrent_catalog::rollback_catalog(down, height).await;
        feed.cache.reconcile(&canonical(down).await, true);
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
        }
        assert!(!feed.cache.valid(queued, 420));
        assert_eq!(feed.tick(self, 420, &records).await, first);
        assert!(!feed.cache.valid(queued, 420));
        feed.receive.cancel();
        assert_eq!(feed.tick(self, 480, &records).await[1].frames, 0);
        assert!(feed.cache.0.is_empty());
        feed.receive = CancellationToken::new();
        assert_eq!(feed.tick(self, 540, &records).await, first);
        let queued = feed.cache.select(Some(selected), 540)?;
        feed.forward = false;
        assert_eq!(feed.tick(self, 600, &records).await[1].frames, 0);
        assert!(feed.cache.valid(queued, 600));
        let mut permit = Permit {
            state: down.clone(),
            cache: feed.cache,
            queued,
            consent: feed.receive,
            start: Instant::now(),
            tick: 1140,
        };
        let ticket = queued.key.ticket();
        assert!(permit.check(ticket).await.is_err());
        permit.tick = 600;
        self.permit = Some(permit);
        let admitted = ticket.select(down, Some(txid)).await;
        assert!(self
            .introduce(admitted, lease, feed.forward, &CancellationToken::new())
            .await
            .is_none());
        assert_eq!(self.counts(), [1, 0, 0]);
        admitted
    }
}
