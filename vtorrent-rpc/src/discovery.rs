use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
#[cfg(any(test, target_os = "linux"))]
use tokio::time::Duration;
use tokio::time::Instant;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Listing {
    pub network: String,
    pub block_hash: String,
    pub txid: String,
    pub info_hash: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub find: bool,
    pub help: bool,
    pub share: bool,
    pub kib: u8,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            find: false,
            help: false,
            share: false,
            kib: 8,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Action {
    Status,
    Settings {
        settings: Settings,
    },
    Consent {
        listing: Listing,
        session_id: String,
        enabled: bool,
    },
    Add {
        listing: Listing,
        wallet_address: String,
        download_dir: Option<String>,
    },
    Retry {
        listing: Listing,
        session_id: String,
    },
    Tracker {
        session_id: String,
        tracker: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub session_id: String,
    pub info_hash: String,
    pub status: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Seed {
    pub listing: Listing,
    pub session_id: String,
    pub files: Vec<String>,
    pub enabled: bool,
}
#[derive(Debug, Default, Serialize)]
pub struct Status {
    pub available: bool,
    pub settings: Settings,
    pub verified: Vec<Listing>,
    pub seeds: Vec<Seed>,
    pub sessions: Vec<Session>,
    pub sent: u64,
    pub received: u64,
    pub drops: u64,
    #[serde(rename = "lastFailure")]
    pub last_failure: Option<&'static str>,
}

#[cfg(target_os = "linux")]
pub mod agent;
pub(crate) mod batches;
#[cfg(target_os = "linux")]
mod fixture;
#[cfg(all(feature = "discovery-lab", target_os = "linux"))]
pub mod peer;
#[cfg(not(target_os = "linux"))]
mod fixture {
    use super::*;
    pub(super) struct Handle;
    impl Handle {
        pub fn live(&self) -> bool {
            false
        }
        pub fn receiver(&self, _: &Service) -> bool {
            false
        }
        pub fn receiver_state(&self, _: &AppState) -> bool {
            false
        }
        pub fn publisher(&self, _: &Service) -> bool {
            false
        }
        pub fn now(&self) -> u64 {
            0
        }
        pub fn stop_token(&self) -> CancellationToken {
            CancellationToken::new()
        }
        pub async fn introduce(
            &self,
            _: &AppState,
            _: &str,
            _: Grant,
            _: CancellationToken,
        ) -> Result<vtorrent_torrent::engine::DiscoveryPeer, String> {
            Err(OFF.into())
        }
    }
}
pub(crate) mod protocol;
use crate::handlers::torrent;
use batches::*;
#[cfg(target_os = "linux")]
pub use fixture::{
    agent_canonical_has, agent_expire_cache, agent_insert_verified, agent_publisher_consent_for,
    agent_publisher_consents_active, agent_publisher_records, agent_receive_frame,
    agent_receiver_cache_valid, agent_receiver_check, agent_send_frame, Fixture,
};
use protocol::*;
use std::{collections::HashMap, sync::Weak};
use tokio_util::sync::CancellationToken;

struct Consent {
    key: Key,
    stop: CancellationToken,
    #[cfg(target_os = "linux")]
    activation: [u8; 16],
}

impl Consent {
    fn new(key: Key, stop: CancellationToken) -> Self {
        Self {
            key,
            stop,
            #[cfg(target_os = "linux")]
            activation: rand::random(),
        }
    }

    fn active(&self, key: Key) -> bool {
        self.key == key && !self.stop.is_cancelled()
    }
}

#[derive(Default)]
struct Local {
    fixture: Weak<fixture::Handle>,
    settings: Settings,
    consent: HashMap<String, Consent>,
    queue: HashMap<String, (Option<Grant>, CancellationToken)>,
    generation: u64,
    cache: Cache,
    rates: [Rate; 2],
    bytes: [u64; 2],
    drops: u64,
    last_failure: Option<&'static str>,
    suspended: bool,
}
impl Local {
    fn attach(&mut self, fixture: Weak<fixture::Handle>) {
        self.clear();
        *self = Self {
            fixture,
            ..Self::default()
        };
    }
    fn begin(&mut self, id: &str) -> Option<(Grant, CancellationToken)> {
        let (grant, stop) = self.queue.get_mut(id)?;
        Some((grant.take()?, stop.clone()))
    }
    fn clear(&mut self) {
        self.generation += 1;
        self.cache.reconcile(&[], false);
        for (_, (_, stop)) in self.queue.drain() {
            stop.cancel()
        }
        for (_, consent) in self.consent.drain() {
            consent.stop.cancel()
        }
    }
}
#[derive(Default)]
pub struct Service(Mutex<Local>);
const OFF: &str = "Discovery unavailable";
const STALE: &str = "Discovery authorization expired";
impl Service {
    fn local(&self) -> std::sync::MutexGuard<'_, Local> {
        self.0.lock().unwrap()
    }
    fn network(&self) -> Result<Arc<fixture::Handle>, String> {
        self.local()
            .fixture
            .upgrade()
            .filter(|f| f.live())
            .ok_or_else(|| OFF.into())
    }
    pub fn generation(&self) -> u64 {
        self.local().generation
    }
    pub fn now(&self) -> u64 {
        self.network().map(|handle| handle.now()).unwrap_or(0)
    }
    #[cfg(target_os = "linux")]
    pub fn peer_metrics(&self) -> Option<peer::PeerMetrics> {
        self.network().ok().and_then(|handle| handle.metrics())
    }
    pub async fn shutdown(&self) {
        let mut l = self.local();
        if let Some(f) = l.fixture.upgrade() {
            f.stop_token().cancel()
        }
        l.clear();
        *l = Local::default();
    }
    pub(crate) fn invalidate(&self) {
        self.local().clear()
    }
    pub(crate) fn attached(&self) -> bool {
        self.network().is_ok()
    }
    pub(crate) fn suspend(&self) {
        let mut l = self.local();
        l.clear();
        l.suspended = true;
        l.last_failure = Some("catalog lag");
    }
    pub fn suspended(&self) -> bool {
        self.local().suspended
    }
    pub(crate) fn reconciled(&self) {
        self.local().suspended = false;
    }
    pub(crate) fn catalog_changed(&self, entries: &[crate::state::CatalogEntry]) {
        let keys: Vec<_> = entries
            .iter()
            .filter(|e| e.tracker.is_none())
            .filter_map(|e| {
                Some(Key {
                    block: hex::decode(&e.block_hash).ok()?.try_into().ok()?,
                    tx: hex::decode(&e.txid).ok()?.try_into().ok()?,
                    hash: hex::decode(&e.info_hash).ok()?.try_into().ok()?,
                    size: e.total_size,
                })
            })
            .collect();
        self.reconcile(&keys);
    }
    fn reconcile(&self, keys: &[Key]) {
        let mut l = self.local();
        l.cache.reconcile(keys, true);
        l.consent.retain(|_, consent| {
            if keys.contains(&consent.key) {
                return !consent.stop.is_cancelled();
            }
            consent.stop.cancel();
            false
        });
        l.queue.retain(|_, (grant, stop)| {
            if grant.is_none_or(|g| keys.contains(&g.key)) {
                return true;
            }
            stop.cancel();
            false
        });
    }
    pub(crate) fn cancel_all(&self) {
        for (_, (_, stop)) in self.local().queue.drain() {
            stop.cancel()
        }
    }
    pub(crate) fn cancel(&self, id: &str) {
        if let Some((_, stop)) = self.local().queue.remove(id) {
            stop.cancel()
        }
    }
    pub(crate) fn pending(&self, id: &str) -> bool {
        let Ok(f) = self.network() else { return false };
        let l = self.local();
        matches!(l.queue.get(id),Some((Some(g),stop)) if !stop.is_cancelled() && l.cache.valid(*g,f.now()))
    }
    pub(crate) async fn reserve(
        &self,
        state: &AppState,
        listing: &Listing,
        id: &str,
    ) -> Result<(), String> {
        let f = self.network()?;
        let rows = canonical(state).await;
        let key = rows.iter().find(|k| k.listing() == *listing).ok_or(STALE)?;
        let mut l = self.local();
        if !l.settings.find || l.queue.len() >= 128 || l.queue.contains_key(id) || !f.receiver(self)
        {
            return Err(OFF.into());
        }
        let grant = l
            .cache
            .select(Some(key.tx), f.now())
            .filter(|g| g.key == *key)
            .ok_or(STALE)?;
        l.queue
            .insert(id.into(), (Some(grant), f.stop_token().child_token()));
        Ok(())
    }
    pub(crate) async fn lookup(
        &self,
        state: &AppState,
        id: &str,
    ) -> Result<vtorrent_torrent::engine::DiscoveryPeer, String> {
        let f = self.network()?;
        let (grant, stop) = self.local().begin(id).ok_or(STALE)?;
        if !f.receiver(self) || !f.receiver_state(state) {
            return Err(OFF.into());
        }
        let result = tokio::select! {
            biased;
            _=stop.cancelled()=>Err(STALE.into()),
            result=f.introduce(state,id,grant,stop.clone())=>result,
        };
        if result.is_err() {
            self.local().last_failure = Some("introduction failed");
        }
        result
    }
}

pub async fn execute(state: &Arc<AppState>, action: Action) -> Result<Status, String> {
    let service = &state.discovery;
    let Ok(f) = service.network() else {
        return if matches!(action, Action::Status) {
            Ok(Status::default())
        } else {
            Err(OFF.into())
        };
    };
    match action {
        Action::Status => {}
        Action::Settings { settings } => {
            if !(1..=32).contains(&settings.kib) {
                return Err("Expected 1–32 KiB/s".into());
            }
            let mut l = service.local();
            if l.settings.find && !settings.find {
                l.cache.reconcile(&[], false);
                for (_, (_, stop)) in l.queue.drain() {
                    stop.cancel()
                }
            }
            if !settings.share {
                for (_, consent) in l.consent.drain() {
                    consent.stop.cancel()
                }
            }
            if settings != l.settings {
                l.generation += 1;
            }
            l.settings = settings;
        }
        Action::Consent {
            listing,
            session_id,
            enabled,
        } => {
            if enabled {
                let generation = service.local().generation;
                let key = canonical(state)
                    .await
                    .into_iter()
                    .find(|k| k.listing() == listing)
                    .ok_or(STALE)?;
                let (seed, _, token) = seed_record(state, key).await.ok_or(STALE)?;
                let mut l = service.local();
                if !l.settings.share
                    || !f.publisher(service)
                    || seed.session_id != session_id
                    || generation != l.generation
                    || token.is_cancelled()
                {
                    return Err(STALE.into());
                }
                if let Some(old) = l.consent.insert(session_id, Consent::new(key, token)) {
                    old.stop.cancel()
                }
            } else if let Some(old) = service.local().consent.remove(&session_id) {
                old.stop.cancel()
            }
        }
        other => torrent::discovery_action(state, other).await?,
    }
    let rows = canonical(state).await;
    let mut status = Status {
        available: f.live() && !service.suspended(),
        sessions: torrent::discovery_sessions(state).await,
        ..Default::default()
    };
    if f.publisher(service) {
        for &key in &rows {
            if let Some((seed, _, _)) = seed_record(state, key).await {
                status.seeds.push(seed)
            }
        }
    }
    let l = service.local();
    status.settings = l.settings;
    [status.sent, status.received] = l.bytes;
    status.drops = l.drops;
    status.last_failure = l.last_failure;
    if l.settings.find {
        status.verified = rows
            .into_iter()
            .filter(|k| {
                l.cache
                    .select(Some(k.tx), f.now())
                    .is_some_and(|g| g.key == *k)
            })
            .map(Key::listing)
            .collect();
    }
    Ok(status)
}

#[derive(Default)]
struct Rate([Option<(Instant, u128)>; 2]);
impl Rate {
    fn take(&mut self, now: Instant, rate: u64, metadata: bool, bytes: u64) -> bool {
        let cap = if metadata { 1200 } else { 512 };
        let scale = 4_000_000_000u128;
        let (last, balance) = self.0[metadata as usize].get_or_insert((now, cap * scale));
        let accrued =
            now.duration_since(*last).as_nanos() * u128::from(rate) * if metadata { 3 } else { 1 };
        *last = now;
        *balance = (*balance + accrued).min(cap * scale);
        let limit = cap * scale;
        let cost = u128::from(bytes) * scale;
        let allowed = cost <= limit && cost <= *balance;
        if allowed {
            *balance -= cost;
        } else if cost > limit {
            *balance = 0;
        }
        allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn no_fixture_no_discovery() {
        let s = Arc::new(AppState::new());
        let status = execute(&s, Action::Status).await.unwrap();
        assert!(!status.available);
        assert_eq!(
            status.settings,
            Settings {
                find: false,
                help: false,
                share: false,
                kib: 8
            }
        );
        assert!(execute(
            &s,
            Action::Settings {
                settings: Settings {
                    find: true,
                    ..status.settings
                }
            }
        )
        .await
        .is_err());
        assert_eq!(execute(&s, Action::Status).await.unwrap().sent, 0);
    }

    #[test]
    fn a_reservation_can_start_only_once() {
        let mut l = Local::default();
        let key = Key {
            tx: [1; 32],
            block: [2; 32],
            hash: [3; 20],
            size: 1,
        };
        l.cache.insert(key, 0);
        let grant = l.cache.select(Some(key.tx), 0).unwrap();
        l.queue
            .insert("session".into(), (Some(grant), CancellationToken::new()));
        let (_, stop) = l.begin("session").unwrap();
        assert!(l.begin("session").is_none());
        l.clear();
        assert!(stop.is_cancelled());
    }

    #[test]
    fn dropping_a_fixture_cannot_reuse_consent_or_settings() {
        let mut l = Local::default();
        l.settings.share = true;
        let token = CancellationToken::new();
        l.consent.insert(
            "old".into(),
            Consent::new(
                Key {
                    tx: [1; 32],
                    block: [2; 32],
                    hash: [3; 20],
                    size: 1,
                },
                token.clone(),
            ),
        );
        l.attach(Weak::new());
        assert!(token.is_cancelled());
        assert_eq!(l.settings, Settings::default());
        assert!(l.consent.is_empty());
    }

    #[test]
    fn unrelated_rows_preserve_grants_and_lag_suspends_them() {
        let service = Service::default();
        let key = Key {
            tx: [1; 32],
            block: [2; 32],
            hash: [3; 20],
            size: 1,
        };
        service.local().cache.insert(key, 1);
        service.reconcile(&[key]);
        assert!(service.local().cache.select(Some(key.tx), 1).is_some());
        service.suspend();
        assert!(service.suspended());
        assert!(service.local().cache.select(Some(key.tx), 1).is_none());
        service.reconcile(&[key]);
        assert!(service.suspended());
    }

    #[test]
    fn separate_budgets() {
        for kib in [1, 8, 32] {
            let mut rate = Rate::default();
            let now = Instant::now();
            assert!(rate.take(now, kib * 1024, true, 1200));
            assert!(!rate.take(now, kib * 1024, true, 1));
            assert!(rate.take(now, kib * 1024, false, 512));
            assert!(!rate.take(now, kib * 1024, false, 1));
            let later = now + Duration::from_micros(31250);
            assert!(rate.take(later, kib * 1024, true, kib * 24));
            assert!(!rate.take(later, kib * 1024, true, 1));
            assert!(rate.take(later, kib * 1024, false, kib * 8));
            assert!(!rate.take(later, kib * 1024, false, 1));
        }
    }
}
