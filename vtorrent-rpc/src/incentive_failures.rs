use crate::error::{RpcError, RpcResult};
use crate::incentive::ledger::IncentiveLedger;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use vtorrent_torrent::incentive::{sanitize_payment_error, IncentiveSummary};

/// Maximum number of queued manual incentive payment retries.
pub const MAX_INCENTIVE_RETRY_REQUESTS: usize = 1024;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SettlementStatus {
    pub settlement_last_error: Option<String>,
    pub settlement_next_attempt_at: u64,
    pub settlement_failed_debts: usize,
    pub settlement_review_required: usize,
    pub settlement_ledger_unavailable: bool,
}

/// Summarize the active network's ledger without exposing account records.
pub fn settlement_status(state: &AppState) -> SettlementStatus {
    let Some(ledger) = state
        .incentive_ledger_path
        .as_deref()
        .and_then(|path| IncentiveLedger::load(path).ok())
    else {
        return SettlementStatus {
            settlement_ledger_unavailable: true,
            ..Default::default()
        };
    };
    let mut status = SettlementStatus::default();
    let mut latest = 0;
    let retries_available = state.incentive_retries_available();
    for debt in ledger.debts {
        if debt.review_required {
            status.settlement_review_required += 1;
        } else if debt.last_error.is_some() || debt.failures > 0 {
            status.settlement_failed_debts += 1;
            if debt.last_attempt_at >= latest {
                latest = debt.last_attempt_at;
                status.settlement_last_error =
                    Some(sanitize_payment_error(debt.last_error.as_deref()));
            }
            if retries_available {
                status.settlement_next_attempt_at =
                    min_positive(status.settlement_next_attempt_at, debt.next_attempt_at);
            }
        }
    }
    status
}

/// Per-session payment failure state merged from live accounts and the ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionPaymentFailure {
    pub failed_peers: usize,
    pub last_error: Option<String>,
    pub next_retry_at: u64,
}

#[derive(Debug, Deserialize)]
struct LedgerFile {
    #[serde(default)]
    debts: Vec<LedgerDebt>,
}

#[derive(Debug, Deserialize)]
struct LedgerDebt {
    #[serde(default)]
    review_required: bool,
    #[serde(default)]
    key: String,
    #[serde(default)]
    last_error: Option<String>,
    #[serde(default)]
    failures: u32,
    #[serde(default)]
    next_attempt_at: u64,
    #[serde(default)]
    next_attempt: u64,
}

fn min_positive(left: u64, right: u64) -> u64 {
    match (left > 0, right > 0) {
        (true, true) => left.min(right),
        (true, false) => left,
        (false, true) => right,
        (false, false) => 0,
    }
}

fn parse_info_hash(key: &str) -> Option<[u8; 20]> {
    let (hash, _) = key.split_once(':')?;
    if hash.len() != 40 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = hex::decode(hash).ok()?;
    bytes.try_into().ok()
}

/// Read failed ledger debts grouped by the info hash prefix of their key.
///
/// Missing, unreadable, or malformed ledgers yield an empty map so read-only
/// listing endpoints keep working.
pub fn load_ledger_failures(path: Option<&Path>) -> HashMap<[u8; 20], SessionPaymentFailure> {
    let mut failures = HashMap::new();
    let Some(path) = path else {
        return failures;
    };
    let Ok(bytes) = std::fs::read(path) else {
        return failures;
    };
    let Ok(file) = serde_json::from_slice::<LedgerFile>(&bytes) else {
        return failures;
    };
    for debt in file.debts {
        if debt.review_required || (debt.last_error.is_none() && debt.failures == 0) {
            continue;
        }
        let Some(info_hash) = parse_info_hash(&debt.key) else {
            continue;
        };
        let entry = failures
            .entry(info_hash)
            .or_insert_with(SessionPaymentFailure::default);
        entry.failed_peers = entry.failed_peers.saturating_add(1);
        if let Some(error) = debt.last_error.as_deref() {
            entry.last_error = Some(sanitize_payment_error(Some(error)));
        }
        let retry_at = min_positive(debt.next_attempt_at, debt.next_attempt);
        if retry_at > 0 {
            entry.next_retry_at = if entry.next_retry_at == 0 {
                retry_at
            } else {
                entry.next_retry_at.min(retry_at)
            };
        }
    }
    failures
}

/// Merge live session failures with failures retained in the persistent ledger.
pub fn merge_session_payment_failure(
    live: &IncentiveSummary,
    ledger: Option<&SessionPaymentFailure>,
) -> SessionPaymentFailure {
    let ledger = ledger.cloned().unwrap_or_default();
    let last_error = live
        .last_payment_error
        .as_deref()
        .or(ledger.last_error.as_deref())
        .map(|error| sanitize_payment_error(Some(error)));
    SessionPaymentFailure {
        failed_peers: live.failed_payment_peers.max(ledger.failed_peers),
        last_error,
        next_retry_at: min_positive(live.next_payment_retry_at, ledger.next_retry_at),
    }
}

/// Queue an immediate incentive payment retry for an existing live session.
///
/// The settlement worker drains this queue; the handler itself performs no
/// wallet, signing, or payment operation.
pub async fn request_incentive_retry(state: &AppState, session_id: &str) -> RpcResult<()> {
    if !state.incentive_payments_enabled() {
        return Err(RpcError::BadRequest(
            "torrent incentive payments are disabled".into(),
        ));
    }
    let info_hash = {
        let sessions = state.torrent_sessions.read().await;
        sessions
            .get_session(session_id)
            .map(|session| session.metainfo.info_hash)
            .map_err(|_| RpcError::NotFound("torrent session not found".into()))?
    };
    let mut queue = state
        .incentive_retry_requests
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !state.incentive_retries_available() {
        return Err(RpcError::BadRequest(
            "Incentive settlement stopped. Restart the node before retrying.".into(),
        ));
    }
    if queue.contains(&info_hash) {
        return Ok(());
    }
    if queue.len() >= MAX_INCENTIVE_RETRY_REQUESTS {
        return Err(RpcError::BadRequest("retry queue is full".into()));
    }
    queue.push(info_hash);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn write_ledger(dir: &tempfile::TempDir, value: serde_json::Value) -> PathBuf {
        let path = dir.path().join("incentive-ledger.json");
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        path
    }

    #[test]
    fn ledger_failure_parser_handles_desktop_and_daemon_fields_and_malformed_data() {
        let dir = tempfile::tempdir().unwrap();
        let desktop = [0x11; 20];
        let daemon = [0x22; 20];
        let combined = [0x33; 20];
        let path = write_ledger(
            &dir,
            serde_json::json!({
                "next_id": 4,
                "emitted_total": 0,
                "debts": [
                    {
                        "id": 1,
                        "key": format!("{}:VDesktop:1", hex::encode(desktop)),
                        "last_error": "  insufficient\n\tfunds  ",
                        "failures": 0,
                        "next_attempt_at": 200
                    },
                    {
                        "id": 2,
                        "key": format!("{}:VDaemon:1", hex::encode(daemon)),
                        "failures": 2,
                        "next_attempt": 150
                    },
                    {
                        "id": 3,
                        "key": format!("{}:VPeerA:1", hex::encode(combined)),
                        "last_error": "first failure",
                        "next_attempt_at": 300
                    },
                    {
                        "id": 4,
                        "key": format!("{}:VPeerB:1", hex::encode(combined)),
                        "last_error": "second\n\tfailure",
                        "failures": 1,
                        "next_attempt": 250
                    },
                    {
                        "id": 5,
                        "key": "not-a-valid-key",
                        "last_error": "ignored",
                        "failures": 1,
                        "next_attempt": 10
                    },
                    {
                        "id": 6,
                        "key": format!("{}:VShort:1", "ab".repeat(19)),
                        "last_error": "ignored",
                        "failures": 1,
                        "next_attempt": 10
                    },
                    {
                        "id": 7,
                        "key": format!("{}:VNonHex:1", "zz".repeat(20)),
                        "last_error": "ignored",
                        "failures": 1,
                        "next_attempt": 10
                    },
                    {
                        "id": 8,
                        "key": format!("{}:VHealthy:1", "ab".repeat(20)),
                        "last_error": null,
                        "failures": 0,
                        "next_attempt_at": 0
                    },
                    {
                        "id": 9,
                        "key": format!("{}:VHeld:1", hex::encode(desktop)),
                        "review_required": true,
                        "last_error": "held",
                        "next_attempt_at": 1
                    }
                ]
            }),
        );

        let failures = load_ledger_failures(Some(&path));
        assert_eq!(failures.len(), 3);
        assert_eq!(
            failures.get(&desktop),
            Some(&SessionPaymentFailure {
                failed_peers: 1,
                last_error: Some("insufficient funds".into()),
                next_retry_at: 200,
            })
        );
        assert_eq!(
            failures.get(&daemon),
            Some(&SessionPaymentFailure {
                failed_peers: 1,
                last_error: None,
                next_retry_at: 150,
            })
        );
        assert_eq!(
            failures.get(&combined),
            Some(&SessionPaymentFailure {
                failed_peers: 2,
                last_error: Some("second failure".into()),
                next_retry_at: 250,
            })
        );
        assert!(!failures.contains_key(&[0xab; 20]));

        assert!(load_ledger_failures(None).is_empty());
        assert!(load_ledger_failures(Some(&dir.path().join("missing-ledger.json"))).is_empty());

        let invalid = dir.path().join("invalid.json");
        std::fs::write(&invalid, b"{not json").unwrap();
        assert!(load_ledger_failures(Some(&invalid)).is_empty());

        let no_debts = write_ledger(&dir, serde_json::json!({ "next_id": 0 }));
        assert!(load_ledger_failures(Some(&no_debts)).is_empty());
    }
}
