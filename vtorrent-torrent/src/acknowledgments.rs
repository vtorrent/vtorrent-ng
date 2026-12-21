use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::RwLock;
use vtorrent_core::crypto::sha256;
use vtorrent_core::receipt::BandwidthReceipt;

use crate::session::SessionManager;

pub const MAX_ACKNOWLEDGMENT_ENTRIES: usize = 65_536;
const HISTORY_FILE_NAME: &str = "torrent-acknowledgments";
const LOCK_FILE_NAME: &str = "torrent-acknowledgments.lock";
const MAGIC: &[u8; 4] = b"VTRA";
const VERSION: u8 = 1;
const HEADER_BYTES: usize = 4 + 1 + 1 + 4;
const ENTRY_BYTES: usize = 32 + 8 + 8 + 8;
const MAX_FILE_BYTES: u64 = (HEADER_BYTES + MAX_ACKNOWLEDGMENT_ENTRIES * ENTRY_BYTES) as u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptSource {
    Seeding,
    Downloading,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryObservation {
    Accepted { increase: u64 },
    Withheld,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AcknowledgedTotal {
    epoch: u64,
    settlement_id: u64,
    downloaded: u64,
}

#[derive(Debug, Default)]
struct HistoryState {
    entries: HashMap<[u8; 32], AcknowledgedTotal>,
    incomplete: bool,
}

fn open_private(path: &Path, create: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    set_private(&file)?;
    Ok(file)
}

fn set_private(file: &File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::Permissions::from_mode(0o600);
        if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(permissions)?;
        }
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

fn write_snapshot_to(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "history path has no parent"))?;
    let temporary = directory.join(format!(".{HISTORY_FILE_NAME}-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        set_private(&file)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(windows)]
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        std::fs::rename(&temporary, path)?;
        #[cfg(unix)]
        File::open(directory)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn encode_history(
    entries: &HashMap<[u8; 32], AcknowledgedTotal>,
    incomplete: bool,
    update: Option<([u8; 32], AcknowledgedTotal)>,
) -> Vec<u8> {
    let mut sorted: Vec<([u8; 32], AcknowledgedTotal)> =
        entries.iter().map(|(key, value)| (*key, *value)).collect();
    if let Some((key, value)) = update {
        match sorted.binary_search_by_key(&key, |(existing, _)| *existing) {
            Ok(index) => sorted[index].1 = value,
            Err(index) => sorted.insert(index, (key, value)),
        }
    }
    let mut bytes = Vec::with_capacity(HEADER_BYTES + sorted.len() * ENTRY_BYTES);
    bytes.extend_from_slice(MAGIC);
    bytes.push(VERSION);
    bytes.push(u8::from(incomplete));
    bytes.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
    for (key, value) in sorted {
        bytes.extend_from_slice(&key);
        bytes.extend_from_slice(&value.epoch.to_le_bytes());
        bytes.extend_from_slice(&value.settlement_id.to_le_bytes());
        bytes.extend_from_slice(&value.downloaded.to_le_bytes());
    }
    bytes
}

fn read_history_file(path: &Path) -> std::io::Result<(bool, HashMap<[u8; 32], AcknowledgedTotal>)> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "history exceeds size limit",
        ));
    }
    if bytes.len() < HEADER_BYTES || &bytes[..4] != MAGIC || bytes[4] != VERSION {
        return Err(Error::new(ErrorKind::InvalidData, "invalid history header"));
    }
    let incomplete = match bytes[5] {
        0 => false,
        1 => true,
        _ => return Err(Error::new(ErrorKind::InvalidData, "invalid history flag")),
    };
    let count = u32::from_le_bytes(bytes[6..10].try_into().unwrap()) as usize;
    if count > MAX_ACKNOWLEDGMENT_ENTRIES
        || bytes.len() != HEADER_BYTES + count.saturating_mul(ENTRY_BYTES)
    {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "invalid history entry count",
        ));
    }
    let mut entries = HashMap::with_capacity(count);
    for chunk in bytes[HEADER_BYTES..].chunks_exact(ENTRY_BYTES) {
        let key: [u8; 32] = chunk[..32].try_into().unwrap();
        let epoch = u64::from_le_bytes(chunk[32..40].try_into().unwrap());
        let settlement_id = u64::from_le_bytes(chunk[40..48].try_into().unwrap());
        let downloaded = u64::from_le_bytes(chunk[48..56].try_into().unwrap());
        if entries
            .insert(
                key,
                AcknowledgedTotal {
                    epoch,
                    settlement_id,
                    downloaded,
                },
            )
            .is_some()
        {
            return Err(Error::new(ErrorKind::InvalidData, "duplicate history key"));
        }
    }
    Ok((incomplete, entries))
}

#[derive(Debug)]
struct HistoryStorage {
    path: PathBuf,
    _lock: File,
    writers: tokio_util::task::TaskTracker,
}

#[derive(Debug)]
pub struct ReceiptHistory {
    network: Vec<u8>,
    state: Mutex<HistoryState>,
    gate: tokio::sync::Mutex<()>,
    storage: Option<HistoryStorage>,
    failed: bool,
}

impl Default for ReceiptHistory {
    fn default() -> Self {
        Self::memory(Vec::new())
    }
}

impl ReceiptHistory {
    pub fn memory(network: Vec<u8>) -> Self {
        Self {
            network,
            state: Mutex::new(HistoryState::default()),
            gate: tokio::sync::Mutex::new(()),
            storage: None,
            failed: false,
        }
    }

    pub fn incomplete(network: Vec<u8>) -> Self {
        Self {
            network,
            state: Mutex::new(HistoryState {
                entries: HashMap::new(),
                incomplete: true,
            }),
            gate: tokio::sync::Mutex::new(()),
            storage: None,
            failed: false,
        }
    }

    pub fn open(directory: &Path, network: &[u8], writers: tokio_util::task::TaskTracker) -> Self {
        let path = directory.join(HISTORY_FILE_NAME);
        let lock_path = directory.join(LOCK_FILE_NAME);
        let failure = |storage: Option<HistoryStorage>, error: std::io::Error| {
            tracing::warn!("Could not open torrent acknowledgment history: {error}");
            Self {
                network: network.to_vec(),
                state: Mutex::new(HistoryState::default()),
                gate: tokio::sync::Mutex::new(()),
                storage,
                failed: true,
            }
        };
        if let Err(error) = std::fs::create_dir_all(directory) {
            return failure(None, error);
        }
        let lock = match open_private(&lock_path, true) {
            Ok(file) => file,
            Err(error) => return failure(None, error),
        };
        if let Err(error) = fs2::FileExt::try_lock_exclusive(&lock) {
            return failure(None, error);
        }
        let storage = Some(HistoryStorage {
            path: path.clone(),
            _lock: lock,
            writers,
        });
        if path.exists() {
            if let Err(error) = set_private_path(&path) {
                return failure(storage, error);
            }
            match read_history_file(&path) {
                Ok((incomplete, entries)) => Self {
                    network: network.to_vec(),
                    state: Mutex::new(HistoryState {
                        entries,
                        incomplete,
                    }),
                    gate: tokio::sync::Mutex::new(()),
                    storage,
                    failed: false,
                },
                Err(error) => failure(storage, error),
            }
        } else {
            let incomplete = [
                "torrents.json",
                "incentive-journal.jsonl",
                "incentive-ledger.json",
            ]
            .iter()
            .any(|name| directory.join(name).exists());
            let state = HistoryState {
                entries: HashMap::new(),
                incomplete,
            };
            let bytes = encode_history(&state.entries, state.incomplete, None);
            match write_snapshot_to(&path, &bytes) {
                Ok(()) => Self {
                    network: network.to_vec(),
                    state: Mutex::new(state),
                    gate: tokio::sync::Mutex::new(()),
                    storage,
                    failed: false,
                },
                Err(error) => failure(storage, error),
            }
        }
    }

    fn key(&self, local_address: &str, info_hash: &[u8; 20], signer: &str) -> [u8; 32] {
        let mut bytes = Vec::new();
        for part in [
            self.network.as_slice(),
            local_address.as_bytes(),
            info_hash.as_slice(),
            signer.as_bytes(),
        ] {
            bytes.extend_from_slice(&(part.len() as u64).to_be_bytes());
            bytes.extend_from_slice(part);
        }
        sha256(&bytes)
    }

    pub async fn observe(
        &self,
        local_address: &str,
        receipt: &BandwidthReceipt,
        total_uploaded: u64,
    ) -> std::io::Result<HistoryObservation> {
        if self.failed {
            return Err(Error::other("history unavailable"));
        }
        let _gate = self.gate.lock().await;
        let pending = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| Error::other("receipt history lock failed"))?;
            let key = self.key(local_address, &receipt.info_hash, &receipt.signer);
            let (observation, next) = if let Some(entry) = state.entries.get(&key) {
                if receipt.epoch < entry.epoch {
                    return Ok(HistoryObservation::Rejected);
                }
                if receipt.epoch == entry.epoch {
                    if receipt.settlement_id <= entry.settlement_id
                        || receipt.downloaded_by_me < entry.downloaded
                    {
                        return Ok(HistoryObservation::Rejected);
                    }
                    let next = AcknowledgedTotal {
                        epoch: receipt.epoch,
                        settlement_id: receipt.settlement_id,
                        downloaded: receipt.downloaded_by_me,
                    };
                    (
                        HistoryObservation::Accepted {
                            increase: receipt.downloaded_by_me - entry.downloaded,
                        },
                        next,
                    )
                } else {
                    (
                        HistoryObservation::Accepted {
                            increase: receipt.downloaded_by_me,
                        },
                        AcknowledgedTotal {
                            epoch: receipt.epoch,
                            settlement_id: receipt.settlement_id,
                            downloaded: receipt.downloaded_by_me,
                        },
                    )
                }
            } else {
                if state.entries.len() >= MAX_ACKNOWLEDGMENT_ENTRIES {
                    return Ok(HistoryObservation::Withheld);
                }
                let increase = if state.incomplete || receipt.downloaded_by_me > total_uploaded {
                    0
                } else {
                    receipt.downloaded_by_me
                };
                (
                    HistoryObservation::Accepted { increase },
                    AcknowledgedTotal {
                        epoch: receipt.epoch,
                        settlement_id: receipt.settlement_id,
                        downloaded: receipt.downloaded_by_me,
                    },
                )
            };
            if self.storage.is_none() {
                state.entries.insert(key, next);
                return Ok(observation);
            }
            let storage = self.storage.as_ref().unwrap();
            if storage.writers.is_closed() {
                return Err(Error::other("history writers closed"));
            }
            let bytes = encode_history(&state.entries, state.incomplete, Some((key, next)));
            (
                key,
                next,
                observation,
                bytes,
                storage.path.clone(),
                storage.writers.clone(),
            )
        };
        let (key, next, observation, bytes, path, writers) = pending;
        let written = writers
            .spawn_blocking(move || write_snapshot_to(&path, &bytes))
            .await
            .map_err(|_| Error::other("history writer failed"))?;
        if let Err(error) = written {
            tracing::warn!("Could not persist torrent acknowledgment history; earnings withheld");
            return Err(error);
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| Error::other("receipt history lock failed"))?;
        state.entries.insert(key, next);
        Ok(observation)
    }

    pub fn len(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.entries.len())
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn set_private_path(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::Permissions::from_mode(0o600);
        if std::fs::metadata(path)?.permissions().mode() & 0o777 != 0o600 {
            std::fs::set_permissions(path, permissions)?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub fn network_label(public_testnet: bool, testnet: bool, regtest: bool) -> &'static [u8] {
    if public_testnet {
        b"public-testnet"
    } else if regtest {
        b"regtest"
    } else if testnet {
        b"testnet"
    } else {
        b"mainnet"
    }
}

pub async fn record_verified_receipt(
    sessions: &RwLock<SessionManager>,
    session_id: &str,
    receipt: BandwidthReceipt,
    source: ReceiptSource,
) -> bool {
    tracing::debug!(?source, "Observing verified torrent bandwidth receipt");
    let (wallet, history, local_epoch, total_uploaded) = {
        let guard = sessions.read().await;
        let Some(history) = guard.receipt_history() else {
            return false;
        };
        let Ok(session) = guard.get_session(session_id) else {
            return false;
        };
        if session.metainfo.info_hash != receipt.info_hash || session.wallet_address != receipt.peer
        {
            return false;
        }
        let account = session.incentive_accounts.get(&receipt.signer);
        (
            session.wallet_address.clone(),
            history,
            account.map(|account| account.receipt_epoch),
            account.map_or(0, |account| account.total_bytes_uploaded),
        )
    };
    let credit = match history.observe(&wallet, &receipt, total_uploaded).await {
        Ok(HistoryObservation::Accepted { increase }) => increase,
        Ok(HistoryObservation::Withheld) => 0,
        Ok(HistoryObservation::Rejected) => return false,
        Err(_) => {
            tracing::warn!("Could not record torrent acknowledgment history; earnings withheld");
            0
        }
    };
    let Some(local_epoch) = local_epoch else {
        return false;
    };
    let (updated, journal) = {
        let mut guard = sessions.write().await;
        let settle_epoch = guard.incentive_payments_enabled();
        let journal = guard.journal();
        let Ok(session) = guard.get_session_mut(session_id) else {
            return false;
        };
        if session.wallet_address != receipt.peer {
            return false;
        }
        let Some(account) = session.incentive_accounts.get_mut(&receipt.signer) else {
            return false;
        };
        if account.receipt_epoch != local_epoch
            || !account.record_receipt_with_credit_settlement(receipt.clone(), credit, settle_epoch)
        {
            return false;
        }
        (account.clone(), journal)
    };
    if let Some(journal) = journal {
        match journal
            .write_account(receipt.info_hash, receipt.signer, updated)
            .await
        {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                tracing::debug!("Incentive journal already holds a newer account state")
            }
            Ok(Err(error)) => {
                tracing::warn!("Could not journal incentive receipt: {error}")
            }
            Err(error) => {
                tracing::warn!("Incentive journal task failed: {error}")
            }
        }
    }
    true
}

pub fn shared_history(history: ReceiptHistory) -> Arc<ReceiptHistory> {
    Arc::new(history)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incentive::PeerBandwidthAccount;
    use crate::metainfo::{Metainfo, TorrentFile};
    use crate::session::TorrentSession;

    const MIB: u64 = 1024 * 1024;

    fn session() -> TorrentSession {
        TorrentSession::new(
            Metainfo {
                info_hash: [3; 20],
                name: "receipts".into(),
                total_size: MIB,
                piece_length: MIB,
                piece_count: 1,
                pieces: vec![[2; 20]],
                announce: None,
                announce_list: Vec::new(),
                files: vec![TorrentFile {
                    path: vec!["data".into()],
                    length: MIB,
                    md5sum: None,
                }],
                created_at: None,
                comment: None,
                single_file: false,
                is_private: false,
            },
            "VLocal".into(),
        )
    }

    fn receipt(id: u64, downloaded_by_me: u64) -> BandwidthReceipt {
        BandwidthReceipt {
            info_hash: [3; 20],
            window_start: 0,
            window_end: 300,
            uploaded_by_me: 0,
            downloaded_by_me,
            peer: "VLocal".into(),
            signer: "VPeer".into(),
            settlement_id: id,
            epoch: 7,
        }
    }

    fn account(uploaded: u64) -> PeerBandwidthAccount {
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.peer_epoch = Some(7);
        account.record_upload(uploaded);
        account
    }

    fn fresh_account(uploaded: u64) -> PeerBandwidthAccount {
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.record_upload(uploaded);
        account
    }

    async fn open_sessions(
        directory: &Path,
        tracker: &tokio_util::task::TaskTracker,
    ) -> RwLock<SessionManager> {
        let mut manager = SessionManager::new();
        manager.set_receipt_history(Arc::new(ReceiptHistory::open(
            directory,
            b"regtest",
            tracker.clone(),
        )));
        RwLock::new(manager)
    }

    #[tokio::test]
    async fn recreated_account_cannot_reuse_an_acknowledgment() {
        let sessions = RwLock::new(SessionManager::new());
        let id = sessions.write().await.add_session(session()).unwrap();
        sessions
            .write()
            .await
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .insert("VPeer".into(), account(8 * MIB));
        assert!(
            record_verified_receipt(&sessions, &id, receipt(1, 8 * MIB), ReceiptSource::Seeding)
                .await
        );
        {
            let mut guard = sessions.write().await;
            let account = guard
                .get_session_mut(&id)
                .unwrap()
                .incentive_accounts
                .get_mut("VPeer")
                .unwrap();
            assert_eq!(account.settle_uploads(), 390_625);
            assert_eq!(account.bytes_uploaded, 0);
            assert_eq!(account.total_earned_satoshis, 390_625);
        }
        sessions
            .write()
            .await
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .insert("VPeer".into(), fresh_account(512 * 1024));
        assert!(
            record_verified_receipt(&sessions, &id, receipt(2, 8 * MIB), ReceiptSource::Seeding)
                .await
        );
        {
            let mut guard = sessions.write().await;
            let account = guard
                .get_session_mut(&id)
                .unwrap()
                .incentive_accounts
                .get_mut("VPeer")
                .unwrap();
            assert_eq!(account.settle_uploads(), 0);
            assert_eq!(account.bytes_uploaded, 512 * 1024);
            assert_eq!(account.total_earned_satoshis, 0);
        }
        assert!(
            record_verified_receipt(
                &sessions,
                &id,
                receipt(3, 8 * MIB + 512 * 1024),
                ReceiptSource::Downloading
            )
            .await
        );
        {
            let mut guard = sessions.write().await;
            let account = guard
                .get_session_mut(&id)
                .unwrap()
                .incentive_accounts
                .get_mut("VPeer")
                .unwrap();
            assert_eq!(account.settle_uploads(), 24_414);
            assert_eq!(account.bytes_uploaded, 0);
            assert_eq!(account.total_earned_satoshis, 24_414);
        }
        assert!(
            record_verified_receipt(&sessions, &id, receipt(4, 9 * MIB), ReceiptSource::Seeding)
                .await
        );
        let mut guard = sessions.write().await;
        let account = guard
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .get_mut("VPeer")
            .unwrap();
        assert_eq!(account.settle_uploads(), 0);
        assert_eq!(account.total_earned_satoshis, 24_414);
    }

    #[tokio::test]
    async fn evicted_account_still_records_acknowledgment_history() {
        let sessions = RwLock::new(SessionManager::new());
        let id = sessions.write().await.add_session(session()).unwrap();
        assert!(
            !record_verified_receipt(&sessions, &id, receipt(1, 8 * MIB), ReceiptSource::Seeding)
                .await
        );
        sessions
            .write()
            .await
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .insert("VPeer".into(), fresh_account(512 * 1024));
        assert!(
            record_verified_receipt(
                &sessions,
                &id,
                receipt(2, 8 * MIB + 512 * 1024),
                ReceiptSource::Seeding
            )
            .await
        );
        let mut guard = sessions.write().await;
        let account = guard
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .get_mut("VPeer")
            .unwrap();
        assert_eq!(account.settle_uploads(), 24_414);
        assert_eq!(account.total_earned_satoshis, 24_414);
    }

    #[tokio::test]
    async fn replayed_receipt_does_not_recredit_after_recreation() {
        let sessions = RwLock::new(SessionManager::new());
        let id = sessions.write().await.add_session(session()).unwrap();
        sessions
            .write()
            .await
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .insert("VPeer".into(), account(8 * MIB));
        assert!(
            record_verified_receipt(&sessions, &id, receipt(5, 8 * MIB), ReceiptSource::Seeding)
                .await
        );
        sessions
            .write()
            .await
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .insert("VPeer".into(), fresh_account(8 * MIB));
        assert!(
            !record_verified_receipt(&sessions, &id, receipt(5, 8 * MIB), ReceiptSource::Seeding)
                .await
        );
        assert!(
            !record_verified_receipt(&sessions, &id, receipt(1, 8 * MIB), ReceiptSource::Seeding)
                .await
        );
        let mut guard = sessions.write().await;
        let account = guard
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .get_mut("VPeer")
            .unwrap();
        assert_eq!(account.bytes_uploaded, 8 * MIB);
        assert_eq!(account.settle_uploads(), 0);
    }

    #[tokio::test]
    async fn restart_preserves_acknowledgments_and_advances_once() {
        let directory = tempfile::tempdir().unwrap();
        let tracker = tokio_util::task::TaskTracker::new();
        for pass in 0..2 {
            let sessions = open_sessions(directory.path(), &tracker).await;
            let id = sessions.write().await.add_session(session()).unwrap();
            let uploaded = 8 * MIB;
            sessions
                .write()
                .await
                .get_session_mut(&id)
                .unwrap()
                .incentive_accounts
                .insert(
                    "VPeer".into(),
                    if pass == 0 {
                        account(uploaded)
                    } else {
                        fresh_account(uploaded)
                    },
                );
            let (settlement_id, acknowledged) = if pass == 0 {
                (1, 8 * MIB)
            } else {
                (2, 8 * MIB)
            };
            assert!(
                record_verified_receipt(
                    &sessions,
                    &id,
                    receipt(settlement_id, acknowledged),
                    ReceiptSource::Seeding
                )
                .await
            );
            let mut guard = sessions.write().await;
            let earned = guard
                .get_session_mut(&id)
                .unwrap()
                .incentive_accounts
                .get_mut("VPeer")
                .unwrap()
                .settle_uploads();
            if pass == 0 {
                assert_eq!(earned, 390_625);
            } else {
                assert_eq!(earned, 0);
            }
            assert_eq!(
                guard.get_session(&id).unwrap().incentive_accounts["VPeer"].total_earned_satoshis,
                if pass == 0 { 390_625 } else { 0 }
            );
            drop(guard);
            drop(sessions);
        }
        let sessions = open_sessions(directory.path(), &tracker).await;
        let id = sessions.write().await.add_session(session()).unwrap();
        sessions
            .write()
            .await
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .insert("VPeer".into(), fresh_account(512 * 1024));
        assert!(
            record_verified_receipt(
                &sessions,
                &id,
                receipt(3, 8 * MIB + 512 * 1024),
                ReceiptSource::Seeding
            )
            .await
        );
        let mut guard = sessions.write().await;
        let account = guard
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .get_mut("VPeer")
            .unwrap();
        assert_eq!(account.settle_uploads(), 24_414);
        assert_eq!(account.total_earned_satoshis, 24_414);
        drop(guard);
        drop(sessions);
        tracker.close();
        tracker.wait().await;
    }

    #[tokio::test]
    async fn fresh_legacy_and_corrupt_history_files() {
        let tracker = tokio_util::task::TaskTracker::new();
        let fresh = tempfile::tempdir().unwrap();
        let history = ReceiptHistory::open(fresh.path(), b"regtest", tracker.clone());
        let file = fresh.path().join(HISTORY_FILE_NAME);
        assert!(file.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            history
                .observe("VLocal", &receipt(1, MIB), MIB)
                .await
                .unwrap(),
            HistoryObservation::Accepted { increase: MIB }
        );
        drop(history);

        let legacy = tempfile::tempdir().unwrap();
        std::fs::write(legacy.path().join("torrents.json"), b"{}").unwrap();
        let history = ReceiptHistory::open(legacy.path(), b"regtest", tracker.clone());
        assert_eq!(
            history
                .observe("VLocal", &receipt(1, MIB), MIB)
                .await
                .unwrap(),
            HistoryObservation::Accepted { increase: 0 }
        );
        assert_eq!(
            history
                .observe("VLocal", &receipt(2, 2 * MIB), 2 * MIB)
                .await
                .unwrap(),
            HistoryObservation::Accepted { increase: MIB }
        );
        drop(history);
        let reopened = ReceiptHistory::open(legacy.path(), b"regtest", tracker.clone());
        assert_eq!(
            reopened
                .observe(
                    "VOther",
                    &BandwidthReceipt {
                        signer: "VOther".into(),
                        ..receipt(1, MIB)
                    },
                    MIB
                )
                .await
                .unwrap(),
            HistoryObservation::Accepted { increase: 0 }
        );
        drop(reopened);

        let corrupt = tempfile::tempdir().unwrap();
        std::fs::write(corrupt.path().join(HISTORY_FILE_NAME), b"corrupt").unwrap();
        let history = ReceiptHistory::open(corrupt.path(), b"regtest", tracker.clone());
        assert!(history
            .observe("VLocal", &receipt(1, MIB), MIB)
            .await
            .is_err());
        assert_eq!(
            std::fs::read(corrupt.path().join(HISTORY_FILE_NAME)).unwrap(),
            b"corrupt"
        );
        drop(history);
        let unsupported = tempfile::tempdir().unwrap();
        let mut bytes = encode_history(&HashMap::new(), false, None);
        bytes[4] = 2;
        std::fs::write(unsupported.path().join(HISTORY_FILE_NAME), &bytes).unwrap();
        let history = ReceiptHistory::open(unsupported.path(), b"regtest", tracker.clone());
        assert!(history
            .observe("VLocal", &receipt(1, MIB), MIB)
            .await
            .is_err());
        assert_eq!(
            std::fs::read(unsupported.path().join(HISTORY_FILE_NAME)).unwrap(),
            bytes
        );
        drop(history);
        let oversized = tempfile::tempdir().unwrap();
        let bytes = vec![0u8; MAX_FILE_BYTES as usize + 1];
        std::fs::write(oversized.path().join(HISTORY_FILE_NAME), &bytes).unwrap();
        let history = ReceiptHistory::open(oversized.path(), b"regtest", tracker.clone());
        assert!(history
            .observe("VLocal", &receipt(1, MIB), MIB)
            .await
            .is_err());
        assert_eq!(
            std::fs::metadata(oversized.path().join(HISTORY_FILE_NAME))
                .unwrap()
                .len(),
            MAX_FILE_BYTES + 1
        );
        tracker.close();
        tracker.wait().await;
    }

    #[tokio::test]
    async fn second_writer_is_rejected_and_concurrent_observation_is_serialized() {
        let directory = tempfile::tempdir().unwrap();
        let tracker = tokio_util::task::TaskTracker::new();
        let first = ReceiptHistory::open(directory.path(), b"regtest", tracker.clone());
        let second = ReceiptHistory::open(directory.path(), b"regtest", tracker.clone());
        assert_eq!(
            first
                .observe("VLocal", &receipt(1, MIB), MIB)
                .await
                .unwrap(),
            HistoryObservation::Accepted { increase: MIB }
        );
        let saved = std::fs::read(directory.path().join(HISTORY_FILE_NAME)).unwrap();
        assert!(second
            .observe("VLocal", &receipt(2, 2 * MIB), 2 * MIB)
            .await
            .is_err());
        assert_eq!(
            std::fs::read(directory.path().join(HISTORY_FILE_NAME)).unwrap(),
            saved
        );
        let third = receipt(3, 3 * MIB);
        let (a, b) = tokio::join!(
            first.observe("VLocal", &third, 3 * MIB),
            first.observe("VLocal", &third, 3 * MIB)
        );
        let outcomes = [a.unwrap(), b.unwrap()];
        assert_eq!(
            outcomes
                .iter()
                .filter(|value| **value == HistoryObservation::Accepted { increase: 2 * MIB })
                .count(),
            1
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|value| **value == HistoryObservation::Rejected)
                .count(),
            1
        );
        tracker.close();
        tracker.wait().await;
    }

    #[tokio::test]
    async fn epoch_changes_rebase_and_reject_older_counters() {
        let history = ReceiptHistory::memory(b"regtest".to_vec());
        let mut first = receipt(1, 8 * MIB);
        first.epoch = 7;
        assert_eq!(
            history.observe("VLocal", &first, 8 * MIB).await.unwrap(),
            HistoryObservation::Accepted { increase: 8 * MIB }
        );
        let mut older = receipt(99, 8 * MIB);
        older.epoch = 6;
        assert_eq!(
            history.observe("VLocal", &older, 8 * MIB).await.unwrap(),
            HistoryObservation::Rejected
        );
        let mut reset = receipt(1, 512 * 1024);
        reset.epoch = 8;
        assert_eq!(
            history.observe("VLocal", &reset, 512 * 1024).await.unwrap(),
            HistoryObservation::Accepted {
                increase: 512 * 1024
            }
        );
        let mut next = receipt(2, MIB);
        next.epoch = 8;
        assert_eq!(
            history.observe("VLocal", &next, MIB).await.unwrap(),
            HistoryObservation::Accepted {
                increase: 512 * 1024
            }
        );
        let mut lower = receipt(3, 512 * 1024);
        lower.epoch = 8;
        assert_eq!(
            history.observe("VLocal", &lower, MIB).await.unwrap(),
            HistoryObservation::Rejected
        );
    }

    #[tokio::test]
    async fn history_separates_wallets_networks_and_fresh_baselines() {
        let main = ReceiptHistory::memory(b"mainnet".to_vec());
        let test = ReceiptHistory::memory(b"testnet".to_vec());
        assert_eq!(
            main.observe("VLocal", &receipt(1, MIB), 512 * 1024)
                .await
                .unwrap(),
            HistoryObservation::Accepted { increase: 0 }
        );
        assert_eq!(
            main.observe("VLocal", &receipt(2, 2 * MIB), 2 * MIB)
                .await
                .unwrap(),
            HistoryObservation::Accepted { increase: MIB }
        );
        let mut other_wallet = receipt(1, MIB);
        other_wallet.peer = "VOtherLocal".into();
        assert_eq!(
            main.observe("VOtherLocal", &other_wallet, MIB)
                .await
                .unwrap(),
            HistoryObservation::Accepted { increase: MIB }
        );
        assert_eq!(main.len(), 2);
        assert_eq!(
            test.observe("VLocal", &receipt(1, MIB), MIB).await.unwrap(),
            HistoryObservation::Accepted { increase: MIB }
        );
        assert_eq!(test.len(), 1);
    }

    #[tokio::test]
    async fn capacity_preserves_existing_entries_and_withholds_new_keys() {
        let history = ReceiptHistory::memory(b"regtest".to_vec());
        let existing_key = history.key("VLocal", &[3; 20], "VPeer");
        {
            let mut state = history.state.lock().unwrap();
            state.entries.insert(
                existing_key,
                AcknowledgedTotal {
                    epoch: 7,
                    settlement_id: 0,
                    downloaded: 0,
                },
            );
            for index in 1..MAX_ACKNOWLEDGMENT_ENTRIES {
                let mut key = [0u8; 32];
                key[..8].copy_from_slice(&(index as u64).to_le_bytes());
                state.entries.insert(
                    key,
                    AcknowledgedTotal {
                        epoch: 1,
                        settlement_id: 1,
                        downloaded: 0,
                    },
                );
            }
        }
        assert_eq!(
            history
                .observe("VLocal", &receipt(1, MIB), MIB)
                .await
                .unwrap(),
            HistoryObservation::Accepted { increase: MIB }
        );
        assert_eq!(history.len(), MAX_ACKNOWLEDGMENT_ENTRIES);
        let mut newcomer = receipt(1, MIB);
        newcomer.signer = "VNewPeer".into();
        assert_eq!(
            history.observe("VLocal", &newcomer, MIB).await.unwrap(),
            HistoryObservation::Withheld
        );
        assert_eq!(history.len(), MAX_ACKNOWLEDGMENT_ENTRIES);
    }
}
