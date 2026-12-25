//! Bounded local payment-request lifecycle and confirmed-payment matching.
//!
//! Requests live in a private `payment_requests.json` sidecar beside the wallet
//! file, keeping wallet formats unchanged. Matching uses confirmed receive
//! transactions for the request address after the request creation time.

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::error::{RpcError, RpcResult};
use crate::state::AppState;

const MAX_REQUESTS: usize = 256;
const DEFAULT_TTL_SECS: u64 = 24 * 3600;
const MIN_TTL_SECS: u64 = 60;
const MAX_TTL_SECS: u64 = 7 * 24 * 3600;
const MATCH_LOOKBACK_TXS: usize = 1000;
static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(0);
static STORE_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

fn store_lock() -> &'static tokio::sync::Mutex<()> {
    STORE_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PaymentRequestStatus {
    Pending,
    Paid,
    Underpaid,
    Overpaid,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredPaymentRequest {
    pub id: String,
    pub address: String,
    pub amount_sats: Option<u64>,
    pub label: Option<String>,
    pub message: Option<String>,
    pub created_at: u64,
    pub expires_at: u64,
    pub status: PaymentRequestStatus,
    pub matched_txid: Option<String>,
    pub received_sats: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    version: u8,
    #[serde(default)]
    requests: Vec<StoredPaymentRequest>,
}

fn store_path(wallet_path: &Path) -> PathBuf {
    wallet_path.with_file_name("payment_requests.json")
}

fn quarantine_corrupt_store(
    path: &Path,
    bytes: &[u8],
    stamp: u128,
) -> std::result::Result<PathBuf, String> {
    for attempt in 0..1000u32 {
        let suffix = if attempt == 0 {
            format!("json.corrupt.{stamp}")
        } else {
            format!("json.corrupt.{stamp}.{attempt}")
        };
        let candidate = path.with_extension(suffix);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&candidate) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "could not create quarantine file {}: {error}",
                    candidate.display()
                ))
            }
        };
        if let Err(error) =
            std::io::Write::write_all(&mut file, bytes).and_then(|()| file.sync_all())
        {
            drop(file);
            let _ = std::fs::remove_file(&candidate);
            return Err(format!(
                "could not write quarantine file {}: {error}",
                candidate.display()
            ));
        }
        drop(file);
        if let Err(error) = std::fs::remove_file(path) {
            let _ = std::fs::remove_file(&candidate);
            return Err(format!(
                "could not remove corrupt store after quarantine: {error}"
            ));
        }
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            let _ = std::fs::File::open(parent).and_then(|dir| dir.sync_all());
        }
        return Ok(candidate);
    }
    Err("exhausted quarantine filename attempts".into())
}

fn load_store(path: &Path) -> RpcResult<Store> {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(store) => Ok(store),
            Err(error) => {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos();
                match quarantine_corrupt_store(path, &bytes, stamp) {
                    Ok(quarantine) => {
                        tracing::warn!(
                            path = %quarantine.display(),
                            "Quarantined corrupt payment request store; starting empty"
                        );
                        Ok(Store::default())
                    }
                    Err(quarantine_error) => Err(RpcError::Internal(format!(
                        "payment request store is corrupt ({error}) and could not be quarantined: {quarantine_error}"
                    ))),
                }
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Store::default()),
        Err(error) => Err(RpcError::Internal(format!(
            "could not read payment request store: {error}"
        ))),
    }
}

fn save_store(path: &Path, store: &Store) -> RpcResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| RpcError::Internal(format!("payment store mkdir failed: {error}")))?;
    }
    let bytes = serde_json::to_vec_pretty(store)
        .map_err(|error| RpcError::Internal(format!("payment store serialize failed: {error}")))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), nanos));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|error| RpcError::Internal(format!("payment store open failed: {error}")))?;
    std::io::Write::write_all(&mut file, &bytes)
        .map_err(|error| RpcError::Internal(format!("payment store write failed: {error}")))?;
    file.sync_all()
        .map_err(|error| RpcError::Internal(format!("payment store sync failed: {error}")))?;
    drop(file);
    std::fs::rename(&tmp, path)
        .map_err(|error| RpcError::Internal(format!("payment store rename failed: {error}")))?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        let _ = std::fs::File::open(parent).and_then(|dir| dir.sync_all());
    }
    Ok(())
}

fn new_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let counter = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("req-{now:x}-{counter:x}")
}

fn validate_id(id: &str) -> RpcResult<()> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(RpcError::BadRequest(
            "request id must be 1-64 characters of letters, digits, '-' or '_'".into(),
        ));
    }
    Ok(())
}

fn refresh_expiry(store: &mut Store, now: u64) -> bool {
    let mut changed = false;
    for request in &mut store.requests {
        if request.status == PaymentRequestStatus::Pending && now >= request.expires_at {
            request.status = PaymentRequestStatus::Expired;
            changed = true;
        }
    }
    changed
}

fn match_pending_requests(store: &mut Store, chain: &vtorrent_node::chain::Chain) -> bool {
    let mut changed = false;
    let mut used_txids: std::collections::HashSet<String> = store
        .requests
        .iter()
        .filter_map(|request| request.matched_txid.clone())
        .collect();
    let mut addresses: Vec<String> = store
        .requests
        .iter()
        .filter(|request| {
            request.matched_txid.is_none()
                && matches!(
                    request.status,
                    PaymentRequestStatus::Pending | PaymentRequestStatus::Expired
                )
        })
        .map(|request| request.address.clone())
        .collect();
    addresses.sort();
    addresses.dedup();
    let mut incoming: Vec<(String, String, u64, u64)> = Vec::new();
    for (address, txid, _height, timestamp, tx_type, amount, _fee) in
        chain.get_recent_transactions_by_address(&addresses, MATCH_LOOKBACK_TXS)
    {
        if tx_type == "receive" && amount > 0 {
            incoming.push((address, txid, u64::from(timestamp), amount));
        }
    }
    let mut ordered: Vec<usize> = (0..store.requests.len()).collect();
    ordered.sort_by_key(|index| store.requests[*index].created_at);
    // Allocate exact-amount matches first so an open-amount or mismatched
    // request for the same address cannot consume a payment reserved by a more
    // specific request.
    for exact_pass in [true, false] {
        for &index in &ordered {
            let request = &mut store.requests[index];
            if request.matched_txid.is_some()
                || !matches!(
                    request.status,
                    PaymentRequestStatus::Pending | PaymentRequestStatus::Expired
                )
                || (exact_pass && request.amount_sats.is_none())
            {
                continue;
            }
            let Some((txid, amount)) =
                incoming
                    .iter()
                    .find_map(|(address, txid, timestamp, amount)| {
                        (*address == request.address
                            && !used_txids.contains(txid)
                            && *timestamp >= request.created_at
                            && *timestamp <= request.expires_at
                            && if exact_pass {
                                request.amount_sats == Some(*amount)
                            } else {
                                true
                            })
                        .then(|| (txid.clone(), *amount))
                    })
            else {
                continue;
            };
            request.received_sats = amount;
            request.matched_txid = Some(txid.clone());
            request.status = match request.amount_sats {
                None => PaymentRequestStatus::Paid,
                Some(expected) if amount == expected => PaymentRequestStatus::Paid,
                Some(expected) if amount < expected => PaymentRequestStatus::Underpaid,
                Some(_) => PaymentRequestStatus::Overpaid,
            };
            used_txids.insert(txid);
            changed = true;
        }
    }
    changed
}

async fn refresh_store(state: &AppState, store: &mut Store) -> bool {
    let chain = state.chain.lock().await;
    let mut changed = match_pending_requests(store, &chain);
    drop(chain);
    let now = vtorrent_core::time::now_secs();
    changed |= refresh_expiry(store, now);
    changed
}

#[derive(Debug, Deserialize)]
pub struct CreatePaymentRequestReq {
    #[serde(default)]
    pub address: Option<String>,
    #[serde(default)]
    pub amount_sats: Option<u64>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub req: Option<String>,
    #[serde(default)]
    pub expires_in_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct CreatePaymentRequestResp {
    pub address: String,
    pub uri: String,
    pub request: StoredPaymentRequest,
}

/// POST /api/v1/wallet/payment-request
pub async fn create_payment_request(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreatePaymentRequestReq>,
) -> RpcResult<Json<CreatePaymentRequestResp>> {
    let address = match req.address {
        Some(address) => address,
        None => state
            .wallet_change_address
            .read()
            .await
            .clone()
            .ok_or_else(|| {
                RpcError::BadRequest("no wallet address; import a wallet or pass ?address".into())
            })?,
    };
    if let Some(amount) = req.amount_sats {
        if amount == 0 {
            return Err(RpcError::BadRequest(
                "amount_sats must be greater than 0".into(),
            ));
        }
        if amount > vtorrent_node::consensus::MAX_SUPPLY {
            return Err(RpcError::BadRequest(format!(
                "amount {} exceeds MAX_SUPPLY {}",
                amount,
                vtorrent_node::consensus::MAX_SUPPLY
            )));
        }
    }
    let id = match req
        .req
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(id) => {
            validate_id(id)?;
            id.to_string()
        }
        None => new_id(),
    };
    let now = vtorrent_core::time::now_secs();
    let ttl = req
        .expires_in_secs
        .unwrap_or(DEFAULT_TTL_SECS)
        .clamp(MIN_TTL_SECS, MAX_TTL_SECS);
    let uri = vtorrent_core::payment_uri::PaymentUri {
        address: address.clone(),
        amount_sats: req.amount_sats,
        label: req.label.clone(),
        message: req.message.clone(),
        req: Some(id.clone()),
    }
    .build()
    .map_err(|error| RpcError::BadRequest(format!("invalid payment request: {error}")))?;
    let request = StoredPaymentRequest {
        id: id.clone(),
        address: address.clone(),
        amount_sats: req.amount_sats,
        label: req.label,
        message: req.message,
        created_at: now,
        expires_at: now.saturating_add(ttl),
        status: PaymentRequestStatus::Pending,
        matched_txid: None,
        received_sats: 0,
    };
    if let Some(wallet_path) = state.wallet_path.as_deref() {
        let _guard = store_lock().lock().await;
        let path = store_path(wallet_path);
        let mut store = load_store(&path)?;
        refresh_store(state.as_ref(), &mut store).await;
        if store.requests.iter().any(|existing| existing.id == id) {
            return Err(RpcError::BadRequest(format!(
                "payment request id already exists: {id}"
            )));
        }
        store.requests.push(request.clone());
        if store.requests.len() > MAX_REQUESTS {
            let excess = store.requests.len() - MAX_REQUESTS;
            store.requests.drain(..excess);
        }
        save_store(&path, &store)?;
    }
    Ok(Json(CreatePaymentRequestResp {
        address,
        uri,
        request,
    }))
}

/// GET /api/v1/wallet/payment-requests
pub async fn list_payment_requests(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<Vec<StoredPaymentRequest>>> {
    let Some(wallet_path) = state.wallet_path.as_deref() else {
        return Ok(Json(Vec::new()));
    };
    let _guard = store_lock().lock().await;
    let path = store_path(wallet_path);
    let mut store = load_store(&path)?;
    let changed = refresh_store(&state, &mut store).await;
    if changed {
        save_store(&path, &store)?;
    }
    let mut requests = store.requests;
    requests.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(Json(requests))
}

/// POST /api/v1/wallet/payment-requests/match — refresh expiry and confirmed
/// payment matching explicitly.
pub async fn match_payment_requests(
    state: State<Arc<AppState>>,
) -> RpcResult<Json<Vec<StoredPaymentRequest>>> {
    list_payment_requests(state).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_id_validation_bounds_characters() {
        assert!(validate_id("req-1_a").is_ok());
        assert!(validate_id("").is_err());
        assert!(validate_id("../bad").is_err());
        assert!(validate_id(&"a".repeat(65)).is_err());
    }

    #[test]
    fn corrupt_store_is_quarantined_and_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payment_requests.json");
        std::fs::write(&path, b"not json").unwrap();
        let store = load_store(&path).unwrap();
        assert!(store.requests.is_empty());
        assert!(!path.exists());
        let quarantined: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".corrupt."))
            .collect();
        assert_eq!(quarantined.len(), 1);
        assert_eq!(std::fs::read(quarantined[0].path()).unwrap(), b"not json");
        save_store(&path, &Store::default()).unwrap();
        assert!(load_store(&path).unwrap().requests.is_empty());
    }

    #[test]
    fn quarantine_filenames_do_not_overwrite_an_existing_quarantine() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payment_requests.json");
        std::fs::write(&path, b"first corrupt payload").unwrap();
        let first = quarantine_corrupt_store(&path, b"first corrupt payload", 42).unwrap();
        assert_eq!(
            first.file_name().unwrap(),
            "payment_requests.json.corrupt.42"
        );

        std::fs::write(&path, b"second corrupt payload").unwrap();
        let second = quarantine_corrupt_store(&path, b"second corrupt payload", 42).unwrap();
        assert_eq!(
            second.file_name().unwrap(),
            "payment_requests.json.corrupt.42.1"
        );
        assert_eq!(std::fs::read(&first).unwrap(), b"first corrupt payload");
        assert_eq!(std::fs::read(&second).unwrap(), b"second corrupt payload");
        assert!(!path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&second).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn expiry_is_applied_only_to_pending_requests() {
        let mut store = Store {
            version: 1,
            requests: vec![
                StoredPaymentRequest {
                    id: "a".into(),
                    address: "V".into(),
                    amount_sats: None,
                    label: None,
                    message: None,
                    created_at: 1,
                    expires_at: 10,
                    status: PaymentRequestStatus::Pending,
                    matched_txid: None,
                    received_sats: 0,
                },
                StoredPaymentRequest {
                    id: "b".into(),
                    address: "V".into(),
                    amount_sats: None,
                    label: None,
                    message: None,
                    created_at: 1,
                    expires_at: 10,
                    status: PaymentRequestStatus::Paid,
                    matched_txid: Some("tx".into()),
                    received_sats: 1,
                },
            ],
        };
        assert!(refresh_expiry(&mut store, 11));
        assert_eq!(store.requests[0].status, PaymentRequestStatus::Expired);
        assert_eq!(store.requests[1].status, PaymentRequestStatus::Paid);
    }
}

#[derive(Debug, Deserialize)]
pub struct ParsePaymentUriReq {
    pub uri: String,
}

#[derive(Debug, Serialize)]
pub struct ParsePaymentUriResp {
    pub address: String,
    pub amount_sats: Option<u64>,
    pub label: Option<String>,
    pub message: Option<String>,
    pub req: Option<String>,
}

/// POST /api/v1/wallet/payment-uri/parse
pub async fn parse_payment_uri(
    Json(req): Json<ParsePaymentUriReq>,
) -> RpcResult<Json<ParsePaymentUriResp>> {
    let parsed = vtorrent_core::payment_uri::PaymentUri::parse(req.uri.trim())
        .map_err(|error| RpcError::BadRequest(format!("invalid payment URI: {error}")))?;
    Ok(Json(ParsePaymentUriResp {
        address: parsed.address,
        amount_sats: parsed.amount_sats,
        label: parsed.label,
        message: parsed.message,
        req: parsed.req,
    }))
}

#[cfg(test)]
mod payment_uri_tests {
    use super::*;

    #[tokio::test]
    async fn parse_uri_uses_shared_core_validation() {
        let ok = parse_payment_uri(Json(ParsePaymentUriReq {
            uri: "vtorrent:VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k?amount=1.5&label=Rent".into(),
        }))
        .await
        .unwrap();
        assert_eq!(ok.amount_sats, Some(150_000_000));
        assert_eq!(ok.label.as_deref(), Some("Rent"));
        assert!(parse_payment_uri(Json(ParsePaymentUriReq {
            uri: "vtorrent:not-an-address?amount=1.5".into(),
        }))
        .await
        .is_err());
    }
}
