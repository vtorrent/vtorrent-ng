//! Durable payment intents for incentive payments.
//!
//! The payment worker writes the signed transaction and its txid here before
//! admission/broadcast. A crash can therefore never leave an in-flight account
//! whose payment was broadcast but whose txid was lost: startup either sees the
//! confirmed transaction, rebroadcasts the stored raw transaction, or determines
//! that no intent exists and safely releases the reservation.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaymentIntent {
    pub account_key: String,
    pub info_hash: [u8; 20],
    pub receipt_epoch: u64,
    pub peer_address: String,
    pub amount_satoshis: u64,
    pub txid: [u8; 32],
    /// JSON-serialized signed `Transaction`.
    pub raw: Vec<u8>,
    pub created_at: u64,
}

impl PaymentIntent {
    pub fn identity(&self) -> String {
        super::journal::key(&self.info_hash, &self.peer_address, self.receipt_epoch)
    }

    pub fn transaction(&self) -> Result<vtorrent_node::block::Transaction> {
        let tx: vtorrent_node::block::Transaction = serde_json::from_slice(&self.raw)?;
        let script = vtorrent_wallet::tx_builder::output_script_for_address(&self.peer_address)
            .map_err(|_| Error::new(ErrorKind::InvalidData, "Invalid incentive payee"))?;
        if tx.txid() != self.txid
            || !tx.outputs.iter().any(|output| {
                output.value == self.amount_satoshis && output.script_pubkey == script
            })
        {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Payment intent does not match transaction",
            ));
        }
        Ok(tx)
    }
}

pub struct IntentStore {
    path: PathBuf,
    state: Mutex<HashMap<String, PaymentIntent>>,
}

impl IntentStore {
    pub fn open(path: &Path) -> Result<Self> {
        let records: Vec<PaymentIntent> = super::read_json(path)?;
        let mut state = HashMap::new();
        let mut txids = std::collections::HashSet::new();
        for intent in records {
            if !txids.insert(intent.txid)
                || state.insert(intent.account_key.clone(), intent).is_some()
            {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "Duplicate payment intent",
                ));
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            state: Mutex::new(state),
        })
    }

    pub fn list(&self) -> Vec<PaymentIntent> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .cloned()
            .collect()
    }

    pub fn put(&self, intent: PaymentIntent) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.contains_key(&intent.account_key)
            || state.values().any(|saved| saved.txid == intent.txid)
        {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                "Unresolved payment intent",
            ));
        }
        let mut records: Vec<_> = state.values().collect();
        records.push(&intent);
        super::write_json(&self.path, &records)?;
        state.insert(intent.account_key.clone(), intent);
        super::sync_parent(&self.path)
    }

    pub fn remove(&self, account_key: &str) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.contains_key(account_key) {
            let records: Vec<_> = state
                .values()
                .filter(|i| i.account_key != account_key)
                .collect();
            super::write_json(&self.path, &records)?;
            state.remove(account_key);
            super::sync_parent(&self.path)?;
        }
        Ok(())
    }

    pub fn retire(&self, txids: &std::collections::HashSet<[u8; 32]>) -> Result<()> {
        if txids.is_empty() {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let kept: Vec<_> = state
            .values()
            .filter(|i| !txids.contains(&i.txid))
            .collect();
        if kept.len() != state.len() {
            super::write_json(&self.path, &kept)?;
            state.retain(|_, i| !txids.contains(&i.txid));
            super::sync_parent(&self.path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(key: &str, txid: u8) -> PaymentIntent {
        PaymentIntent {
            account_key: key.into(),
            info_hash: [1u8; 20],
            receipt_epoch: 7,
            peer_address: "VPeer".into(),
            amount_satoshis: 1_000,
            txid: [txid; 32],
            raw: vec![1, 2, 3],
            created_at: 1,
        }
    }

    #[test]
    fn disabled_removal_checks_saved_intents_without_writing_recovery_files() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("incentive-ledger.json");
        let path = dir.path().join("incentive-payment-intents.json");
        let blocked = |hash| crate::incentive::saved_debt_blocks_removal(&ledger, hash).unwrap();
        assert!(!blocked([1; 20]));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        IntentStore::open(&path)
            .unwrap()
            .put(intent("original", 1))
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(blocked([1; 20]));
        assert!(!blocked([2; 20]));
        assert!(std::fs::read(&path).unwrap() == before);
    }

    #[test]
    fn a_different_account_cannot_reserve_an_existing_transaction() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("intents.json");
        let store = IntentStore::open(&path).unwrap();
        store.put(intent("a", 1)).unwrap();
        let mut other = intent("b", 1);
        other.receipt_epoch += 1;
        assert!(store.put(other.clone()).is_err());
        assert_eq!(IntentStore::open(&path).unwrap().list().len(), 1);
        std::fs::write(&path, serde_json::to_vec(&[intent("a", 1), other]).unwrap()).unwrap();
        assert!(IntentStore::open(&path).is_err());
    }

    #[test]
    fn pending_payment_store_only_commits_successful_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("intents.json");
        let tmp = path.with_extension("json.tmp");
        let store = IntentStore::open(&path).unwrap();
        store.put(intent("original", 1)).unwrap();
        std::fs::create_dir(&tmp).unwrap();
        assert!(store.remove("original").is_err());
        assert!(store.put(intent("unsaved", 2)).is_err());
        std::fs::remove_dir(tmp).unwrap();
        store.put(intent("new", 3)).unwrap();
        let mut ids: Vec<_> = IntentStore::open(&path)
            .unwrap()
            .list()
            .into_iter()
            .map(|i| i.txid[0])
            .collect();
        ids.sort();
        assert_eq!(ids, [1, 3]);
        assert!(store.put(intent("original", 4)).is_err());
    }

    #[test]
    fn roundtrips_and_removes_intents() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("intents.json");
        let store = IntentStore::open(&path).unwrap();
        store.put(intent("a", 1)).unwrap();
        store.put(intent("b", 2)).unwrap();
        let reopened = IntentStore::open(&path).unwrap();
        assert_eq!(reopened.list().len(), 2);
        reopened.remove("a").unwrap();
        let reopened = IntentStore::open(&path).unwrap();
        assert_eq!(reopened.list().len(), 1);
        assert_eq!(reopened.list()[0].account_key, "b");
    }
}
