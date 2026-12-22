//! Top-level Bitcoin wallet facade.

use crate::error::{BtcError, Result};
use crate::filters::FilterHeaderStore;
use crate::headers::HeaderChain;
use crate::keys::derive_address;
use crate::utxo::{Utxo, UtxoSet, MAX_UNDO_ENTRIES};
use bitcoin::hashes::Hash;
use bitcoin::Network;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Whether `ancestor` is on the main chain ending at `tip`.
fn is_ancestor(chain: &HeaderChain, ancestor: [u8; 32], tip: [u8; 32]) -> bool {
    let ancestor_height = chain.get(&ancestor).map(|entry| entry.height);
    let mut cursor = tip;
    loop {
        if cursor == ancestor {
            return true;
        }
        let Some(entry) = chain.get(&cursor) else {
            return false;
        };
        if let Some(height) = ancestor_height {
            if entry.height <= height {
                return false;
            }
        }
        if entry.height == 0 {
            return false;
        }
        cursor = entry.header.prev_blockhash.to_byte_array();
    }
}

/// Highest height where the old chain and the current main chain agree.
///
/// Returns `None` when the old branch's headers are no longer retained: with
/// finite retention that is the common case for a reorg, and the prune floor
/// must not masquerade as a proven common ancestor.
fn find_fork(chain: &HeaderChain, old_best: [u8; 32]) -> Option<u32> {
    let mut cursor = old_best;
    loop {
        let entry = chain.get(&cursor)?;
        let height = entry.height;
        if chain.hashes_from(height).first().copied() == Some(cursor) {
            return Some(height);
        }
        if height == 0 {
            return Some(0);
        }
        cursor = entry.header.prev_blockhash.to_byte_array();
    }
}

/// A wallet-local send whose delivery has not been confirmed.
#[derive(Debug, Clone)]
pub struct PendingSend {
    pub txid: String,
    pub raw: Option<Vec<u8>>,
    pub inputs: Vec<Utxo>,
}

/// A Bitcoin SPV wallet.
pub struct BtcWallet {
    seed: [u8; 64],
    network: Network,
    headers: Arc<Mutex<HeaderChain>>,
    utxos: Arc<Mutex<UtxoSet>>,
    filter_headers: Arc<Mutex<FilterHeaderStore>>,
    /// Optional path for persisting the UTXO set to disk.
    utxo_path: Option<PathBuf>,
    /// Held for the lifetime of a persistent wallet so two writers cannot
    /// overwrite each other's state.
    state_lock: Option<crate::utxo::StateLock>,
    next_index: u32,
    synced: bool,
    /// Next block height to scan (incremental checkpoint).
    last_scanned_height: u32,
    rescan_on_sync: AtomicBool,
    reset_on_sync: bool,
    /// In-process only: the pending rescan replays from a journalled fork, so
    /// no history below the fork or the retained floor is re-derived. Never
    /// persisted, because a restart cannot continue a journal recovery.
    /// Atomic so the `&self` guard readers can abandon the recovery when the
    /// retained floor advances past the resumed cursor.
    journal_recovered: AtomicBool,
    /// Whether a rescan was already owed when the journal recovery began.
    /// A covered rollback proves nothing below its fork needs re-deriving, so
    /// it may not clear a requirement that predates it: doing so would drop a
    /// standing case-3 alert for a wallet whose birthday is below the floor.
    recovery_rescan_required: AtomicBool,
    completed_scan: Mutex<Option<(u32, [u8; 32])>>,
    /// Whether new transactions signal RBF (Replace-By-Fee).
    rbf_enabled: bool,
}

impl Drop for BtcWallet {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.seed.zeroize();
    }
}

impl BtcWallet {
    /// Create a wallet from a 64-byte BIP39 seed.
    pub fn new(seed: [u8; 64]) -> Self {
        Self::with_network(seed, Network::Bitcoin)
    }

    /// Create a wallet for a specific Bitcoin network (mainnet/regtest).
    pub fn with_network(seed: [u8; 64], network: Network) -> Self {
        Self {
            seed,
            network,
            headers: Arc::new(Mutex::new(HeaderChain::anchored(network))),
            utxos: Arc::new(Mutex::new(UtxoSet::new())),
            filter_headers: Arc::new(Mutex::new(FilterHeaderStore::default())),
            utxo_path: None,
            state_lock: None,
            next_index: 0,
            synced: false,
            last_scanned_height: 0,
            rescan_on_sync: AtomicBool::new(false),
            reset_on_sync: false,
            journal_recovered: AtomicBool::new(false),
            recovery_rescan_required: AtomicBool::new(false),
            completed_scan: Mutex::new(None),
            rbf_enabled: true,
        }
    }

    /// Bound the in-memory header chain to the most recent `retention` headers
    /// (0 = unbounded). Keeps SPV memory flat on mainnet (~870k headers).
    /// Must exceed the difficulty retarget period (~2016) and the UTXO-scan
    /// depth. See `docs/btc-spv-soak-plan.md`.
    pub fn set_header_retention(&self, retention: usize) {
        let mut chain = self.headers.lock();
        chain.set_retention(retention);
        self.filter_headers.lock().prune(&chain);
    }

    /// Open a wallet from an existing UTXO persistence file.
    /// Missing or pre-v3 files are rejected because seed history is unknown.
    ///
    /// The height journal is deliberately not restored. Its scope is one live
    /// process: a crash can leave a journal beside an older cursor, and
    /// replaying it in a new process would undo changes this process never
    /// made. Wallet-local pending sends are retained because their
    /// transactions may still be live; their inputs stay unselectable until a
    /// scan observes the spend or an explicit recovery cancels it. The recorded
    /// tip goes with the journal, since it describes the journal's lineage.
    pub fn with_persistence(
        seed: [u8; 64],
        network: Network,
        utxo_path: PathBuf,
    ) -> std::io::Result<Self> {
        Self::with_persistence_attested_seed(seed, network, utxo_path, false)
    }

    /// Only for a startup path where the operator independently established the
    /// seed has no prior BTC history or outstanding spends. It does not weaken
    /// the pre-v3 or future-version guards.
    pub fn with_persistence_attested_seed(
        seed: [u8; 64],
        network: Network,
        utxo_path: PathBuf,
        attested_new_seed: bool,
    ) -> std::io::Result<Self> {
        let state_lock = crate::utxo::lock_state_path(&utxo_path)?;
        Self::open_with_state_lock(seed, network, utxo_path, attested_new_seed, state_lock)
    }

    /// Open an existing wallet state after running `check` under its writer lock.
    ///
    /// `check` runs after the network writer lock is held and before any state
    /// is loaded or created, so a pending repair cannot appear between the two.
    pub fn with_persistence_checked(
        seed: [u8; 64],
        network: Network,
        utxo_path: PathBuf,
        check: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<Self> {
        let state_lock = crate::utxo::lock_state_path(&utxo_path)?;
        check()?;
        Self::open_with_state_lock(seed, network, utxo_path, false, state_lock)
    }

    fn open_with_state_lock(
        seed: [u8; 64],
        network: Network,
        utxo_path: PathBuf,
        attested_new_seed: bool,
        state_lock: crate::utxo::StateLock,
    ) -> std::io::Result<Self> {
        let state_lock = Some(state_lock);
        let mut created = false;
        if attested_new_seed && !utxo_path.exists() {
            crate::utxo::record_wallet_initialization(&utxo_path, true)?;
            match UtxoSet::new().create_new(&utxo_path) {
                Ok(()) => created = true,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        let mut utxos = UtxoSet::load_for_wallet(&utxo_path)?;
        crate::utxo::record_wallet_initialization(&utxo_path, false)?;
        if created {
            tracing::warn!(
                path = %utxo_path.display(),
                ?network,
                "Created the first BTC wallet state under an operator new-seed assertion; this process did not verify that the seed has no prior history or outstanding sends"
            );
        }
        utxos.clear_journal();
        utxos.set_last_scanned_tip(None);
        let next_index = utxos.next_index();
        let last_scanned_height = utxos.last_scanned_height();
        let rescan_on_sync =
            utxos.rescan_required() || last_scanned_height > 0 || !utxos.list().is_empty();
        Ok(Self {
            seed,
            network,
            headers: Arc::new(Mutex::new(HeaderChain::anchored(network))),
            utxos: Arc::new(Mutex::new(utxos)),
            filter_headers: Arc::new(Mutex::new(FilterHeaderStore::default())),
            utxo_path: Some(utxo_path),
            state_lock,
            next_index,
            synced: false,
            last_scanned_height,
            rescan_on_sync: AtomicBool::new(rescan_on_sync),
            reset_on_sync: rescan_on_sync,
            journal_recovered: AtomicBool::new(false),
            recovery_rescan_required: AtomicBool::new(false),
            completed_scan: Mutex::new(None),
            rbf_enabled: true,
        })
    }

    /// Set or change the UTXO persistence path.  The current in-memory set
    /// is immediately saved to the new path.
    ///
    /// The new path is adopted only after that save succeeds. Otherwise the
    /// wallet would keep a path it never wrote, and every later background save
    /// would fail silently while the wallet appeared to persist.
    pub fn set_utxo_path(&mut self, path: PathBuf) -> std::io::Result<()> {
        let new_lock = if self.utxo_path.as_deref() == Some(path.as_path()) {
            None
        } else {
            Some(crate::utxo::lock_state_path(&path)?)
        };
        self.utxos.lock().save(&path)?;
        self.utxo_path = Some(path);
        if let Some(lock) = new_lock {
            self.state_lock = Some(lock);
        }
        Ok(())
    }

    /// Save the current UTXO set to disk (if a persistence path is set).
    ///
    /// Only for call sites where a failed write is survivable (background
    /// bookkeeping): the error is logged. A path whose in-memory change must be
    /// durable or undone calls [`BtcWallet::try_save_utxos`] instead.
    fn save_utxos(&self) {
        if let Err(error) = self.try_save_utxos() {
            tracing::warn!("Failed to save UTXO set: {}", error);
        }
    }

    /// Save the current UTXO set, reporting a failed write to the caller.
    fn try_save_utxos(&self) -> std::io::Result<()> {
        if let Some(ref path) = self.utxo_path {
            self.utxos.lock().save(path)?;
        }
        Ok(())
    }

    fn reset_chain_cache(&mut self) {
        self.reset_chain_cache_from(None);
    }

    fn reset_chain_cache_from(&mut self, _fork: Option<u32>) {
        self.rescan_on_sync.store(true, Ordering::Release);
        *self.completed_scan.lock() = None;
        self.filter_headers.lock().clear();
        {
            let mut utxos = self.utxos.lock();
            utxos.clear_chain_utxos();
            // A full reset abandons the whole journal: keeping entries from the
            // old branch would let a later journal claim coverage it lost.
            utxos.clear_journal();
            utxos.set_last_scanned_tip(None);
            utxos.set_last_scanned_height(0);
            utxos.set_rescan_required(true);
        }
        self.last_scanned_height = 0;
        self.synced = false;
        self.journal_recovered.store(false, Ordering::Release);
        self.recovery_rescan_required
            .store(false, Ordering::Release);
        self.save_utxos();
    }

    /// Roll the wallet back to `fork` by replaying the undo journal.
    ///
    /// Returns false without changing anything when the journal does not cover
    /// every height above `fork`; the caller then falls back to a full reset.
    /// A replayed reorg resumes scanning at `fork + 1`, so outputs at or below
    /// the fork survive and only a rescan of the shortened branch is required.
    fn reset_chain_cache_from_journal(&mut self, fork: u32) -> bool {
        let next_height = fork.saturating_add(1);
        let rescan_owed_before = {
            let mut utxos = self.utxos.lock();
            if !utxos.undo_above(fork) {
                return false;
            }
            let owed = utxos.rescan_required();
            utxos.set_last_scanned_height(next_height);
            owed
        };
        *self.completed_scan.lock() = None;
        self.filter_headers.lock().clear();
        self.last_scanned_height = next_height;
        // The journal already rewound every height above the fork and the scan
        // resumes at fork + 1, so nothing below the fork — or below the retained
        // floor, which coverage guarantees is at most fork + 1 — is re-derived.
        // Mark the rescan journal-recovered so the missing-history guard and
        // alert stay quiet, then hide the balance until the scan completes.
        // A rescan the wallet already owed survives: the rollback only proves
        // nothing below the fork needs re-deriving.
        self.recovery_rescan_required
            .store(rescan_owed_before, Ordering::Release);
        self.journal_recovered.store(true, Ordering::Release);
        self.rescan_on_sync.store(true, Ordering::Release);
        self.save_utxos();
        true
    }

    /// The Bitcoin network this wallet operates on.
    pub fn network(&self) -> Network {
        self.network
    }

    /// Derive the next unused receiving address.
    pub fn next_address(&mut self) -> Result<String> {
        let addr = derive_address(&self.seed, self.next_index, self.network)?;
        let next_index = self
            .next_index
            .checked_add(1)
            .ok_or_else(|| crate::error::BtcError::Bitcoin("BTC address index overflow".into()))?;
        {
            let mut set = self.utxos.lock();
            let previous = set.clone();
            set.set_next_index(next_index);
            if let Some(path) = &self.utxo_path {
                if let Err(error) = set.save(path) {
                    if crate::utxo::save_may_have_committed(&error) {
                        self.next_index = next_index;
                    } else {
                        *set = previous;
                    }
                    return Err(crate::error::BtcError::Bitcoin(format!(
                        "Could not persist BTC address index: {error}"
                    )));
                }
            }
        }
        self.next_index = next_index;
        Ok(addr)
    }

    /// The current receiving address (without advancing).
    pub fn current_address(&self) -> Result<String> {
        derive_address(&self.seed, self.next_index, self.network)
    }

    /// Derive the WIF private key for the given index.
    pub fn derive_wif(&self, index: u32) -> Result<String> {
        crate::keys::derive_wif(&self.seed, index, self.network)
    }

    /// Find the signing key for an address issued by this wallet.
    pub fn derive_wif_for_address(&self, address: &str) -> Result<String> {
        for index in 0..=self.next_index {
            if derive_address(&self.seed, index, self.network)? == address {
                return self.derive_wif(index);
            }
        }
        Err(crate::error::BtcError::InvalidAddress(
            "Address does not belong to this BTC wallet".into(),
        ))
    }

    /// Derive a gap of addresses (indices 0..=gap) for scanning.
    ///
    /// The wallet must watch a range of derived addresses, not just the
    /// current one, so funds sent to any previously-issued address are still
    /// discovered.
    pub fn watch_addresses(&self, gap: u32) -> Result<Vec<String>> {
        let mut addrs = Vec::with_capacity(gap as usize + 1);
        for i in 0..=gap {
            addrs.push(derive_address(&self.seed, i, self.network)?);
        }
        Ok(addrs)
    }

    /// Total confirmed balance in satoshis.
    ///
    /// Restored chain outputs are hidden until the first successful sync has
    /// rebuilt and rescanned the header lineage.
    pub fn balance(&self) -> u64 {
        if self.rescan_on_sync.load(Ordering::Acquire) {
            return 0;
        }
        self.utxos.lock().total()
    }

    /// List spendable UTXOs.
    ///
    /// Restored chain outputs are hidden until the first successful sync has
    /// rebuilt and rescanned the header lineage.
    pub fn list_utxos(&self) -> Vec<Utxo> {
        if self.rescan_on_sync.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.utxos.lock().list().to_vec()
    }

    /// Exclude a swap funding input from selection and future rescans before broadcast.
    pub fn reserve_swap_input(
        &self,
        input: &Utxo,
        raw: &[u8],
        order_id: String,
        htlc: &crate::htlc::BtcHtlc,
    ) -> Result<()> {
        if self.rescan_on_sync.load(Ordering::Acquire) {
            return Err(crate::error::BtcError::NotSynced);
        }
        let transaction: bitcoin::Transaction = bitcoin::consensus::deserialize(raw)
            .map_err(|error| crate::error::BtcError::Bitcoin(error.to_string()))?;
        let mut set = self.utxos.lock();
        if !set.list().iter().any(|utxo| {
            utxo.txid == input.txid
                && utxo.vout == input.vout
                && utxo.value == input.value
                && utxo.address == input.address
        }) {
            return Err(crate::error::BtcError::Bitcoin(
                "BTC funding input is no longer available".into(),
            ));
        }
        let previous = set.clone();
        set.reserve_utxo(input.clone());
        set.record_swap_transaction(transaction.compute_txid().to_string(), raw.to_vec());
        set.record_swap_contract(crate::utxo::SwapContract {
            order_id,
            funding_txid: transaction.compute_txid().to_string(),
            hash_lock: htlc.hash_lock,
            recipient: htlc.recipient.clone(),
            refund_address: htlc.refund_address.clone(),
            expiry: htlc.expiry,
            amount: htlc.amount,
            refund_raw: None,
            input_txid: Some(input.txid.clone()),
            input_vout: Some(input.vout),
            input_released: false,
        });
        if let Some(path) = &self.utxo_path {
            if let Err(error) = set.save(path) {
                if !crate::utxo::save_may_have_committed(&error) {
                    *set = previous;
                }
                return Err(crate::error::BtcError::Bitcoin(format!(
                    "Could not persist BTC input reservation: {error}"
                )));
            }
        }
        Ok(())
    }

    /// Signed swap transactions retained for reconciliation after restart.
    pub fn pending_swap_transactions(&self) -> std::collections::BTreeMap<String, Vec<u8>> {
        self.utxos.lock().pending_swap_transactions().clone()
    }

    /// Sent transactions whose confirming spend has not been observed.
    ///
    /// A retained raw transaction can be rebroadcast after a restart instead
    /// of releasing inputs whose delivery is uncertain.
    pub fn pending_sends(&self) -> Vec<PendingSend> {
        self.utxos.lock().pending_sends()
    }

    /// The signed bytes retained for a pending send, if recorded.
    pub fn pending_send_raw(&self, txid: &str) -> Option<Vec<u8>> {
        self.pending_send(txid).and_then(|send| send.raw)
    }

    /// The pending record for `txid`, including records without signed bytes.
    pub fn pending_send(&self, txid: &str) -> Option<PendingSend> {
        self.pending_sends()
            .into_iter()
            .find(|send| send.txid == txid)
    }

    pub fn swap_contract(&self, order_id: &str) -> Option<crate::utxo::SwapContract> {
        self.utxos.lock().swap_contract(order_id).cloned()
    }

    /// All persisted swap contracts, for startup reconciliation.
    pub fn swap_contracts(&self) -> Vec<crate::utxo::SwapContract> {
        self.utxos.lock().swap_contracts()
    }

    pub fn reserved_utxo(&self, txid: &str, vout: u32) -> Option<Utxo> {
        self.utxos.lock().reserved_utxo(txid, vout).cloned()
    }

    pub fn reserved_input_spent(&self, txid: &str, vout: u32) -> bool {
        self.utxos.lock().was_reserved_spent(txid, vout)
    }

    /// Scan from the reserved input's confirmation height and report whether a
    /// confirmed transaction spent it. A spent reserved input proves the signed
    /// funding transaction can no longer confirm.
    ///
    /// The scan runs against a scratch set seeded with the reservation, never
    /// the shared set: a reconciliation can start far below the scan cursor,
    /// and rewriting shared chain state from an old height would change it with
    /// no journal entry covering that height. Only the spend outcome is applied.
    /// If the spend predates the retained floor the scan cannot see it and
    /// reports not spent, leaving the reservation in place.
    pub async fn scan_reserved_input_spent(
        &self,
        txid: &str,
        vout: u32,
        peers: &[std::net::SocketAddr],
    ) -> Result<bool> {
        // A confirmed spend observed by an earlier wallet or reconciliation
        // scan is already proof; the reservation record itself was removed by
        // `note_spend`, so do not lose that observation on a retry.
        if self.reserved_input_spent(txid, vout) {
            return Ok(true);
        }
        let Some(utxo) = self.reserved_utxo(txid, vout) else {
            return Ok(false);
        };
        let addresses = self.watch_addresses(self.next_index)?;
        let mut spent = false;
        for addr in peers {
            let Ok(mut peer) = crate::p2p::BtcPeer::connect_with_network(*addr, self.network).await
            else {
                continue;
            };
            let mut scratch = UtxoSet::new();
            scratch.reserve_utxo(utxo.clone());
            let scratch = Arc::new(Mutex::new(scratch));
            let sync = crate::sync::BtcSync::new_with_filter_headers(
                self.headers.clone(),
                scratch.clone(),
                self.filter_headers.clone(),
                addresses.clone(),
                self.network,
            );
            if sync.scan_utxos_bip158(&mut peer, utxo.height).await.is_ok()
                && scratch.lock().was_reserved_spent(txid, vout)
            {
                spent = true;
                break;
            }
        }
        if spent {
            // The observation is only as old as the chain the scan saw, so
            // record the tip it was made against: a rollback above that tip
            // puts the reservation back, one below it leaves it spent.
            let observed_at = self.headers.lock().best_height();
            let mut set = self.utxos.lock();
            if set.note_spend(txid, vout) {
                // No height carries this observation, so remember it as
                // live-process state: a covered rollback puts the reservation
                // back instead of leaving the outpoint spent forever.
                set.record_reservation_spend(utxo, observed_at);
                drop(set);
                self.save_utxos();
            }
        }
        Ok(spent || self.reserved_input_spent(txid, vout))
    }

    /// Release the input reservation for `order_id` and drop its contract.
    ///
    /// The caller must have established that the funding transaction is not
    /// live (not in the chain and not observed in the mempool) and that the
    /// HTLC has expired. Releasing an input whose signed funding tx could still
    /// confirm would let a second swap spend the same outpoint.
    ///
    /// Returns true if a reservation was released. Persists atomically; a
    /// failed save rolls the in-memory set back.
    pub fn release_swap_reservation(&self, order_id: &str) -> Result<bool> {
        let mut set = self.utxos.lock();
        let Some(contract) = set.swap_contract(order_id).cloned() else {
            return Ok(false);
        };
        let (Some(txid), Some(vout)) = (contract.input_txid.clone(), contract.input_vout) else {
            // Contract predates input tracking; nothing to release safely.
            return Ok(false);
        };
        let previous = set.clone();
        let reserved = set.reserved_utxo(&txid, vout).cloned();
        let spent = set.was_reserved_spent(&txid, vout);
        let released = set.release(&txid, vout);
        set.remove_swap_contract(order_id);
        set.clear_spent_reserved(&txid, vout);
        // The observation exists to put the reservation back after a covered
        // rollback. With the contract gone nothing could release it again, so
        // keeping it would hide the outpoint on the next covered reorg.
        set.forget_reservation_spend(&txid, vout);
        if released && !spent {
            if let Some(utxo) = reserved {
                set.add(utxo);
            }
        }
        if let Some(path) = &self.utxo_path {
            if let Err(error) = set.save(path) {
                if !crate::utxo::save_may_have_committed(&error) {
                    *set = previous;
                }
                return Err(crate::error::BtcError::Bitcoin(format!(
                    "Could not persist BTC reservation release: {error}"
                )));
            }
        }
        Ok(released || spent)
    }

    /// Release the reserved input but keep the swap contract.
    ///
    /// Used when a partial scan cannot prove the funding transaction absent:
    /// the outpoint is freed, while `refund_raw` and the HTLC terms stay for a
    /// later covered scan or manual recovery.
    pub fn release_swap_input_keep_contract(&self, order_id: &str) -> Result<bool> {
        let mut set = self.utxos.lock();
        let previous = set.clone();
        let released = set.release_swap_input_keep_contract(order_id);
        if let Some(path) = &self.utxo_path {
            if let Err(error) = set.save(path) {
                if !crate::utxo::save_may_have_committed(&error) {
                    *set = previous;
                }
                return Err(crate::error::BtcError::Bitcoin(format!(
                    "Could not persist BTC reservation release: {error}"
                )));
            }
        }
        Ok(released)
    }

    pub fn record_swap_refund(&self, order_id: &str, raw: &[u8]) -> Result<()> {
        let mut set = self.utxos.lock();
        let mut contract = set.swap_contract(order_id).cloned().ok_or_else(|| {
            crate::error::BtcError::Bitcoin("Persisted BTC swap contract missing".into())
        })?;
        let previous = set.clone();
        contract.refund_raw = Some(raw.to_vec());
        set.record_swap_contract(contract);
        if let Some(path) = &self.utxo_path {
            if let Err(error) = set.save(path) {
                if !crate::utxo::save_may_have_committed(&error) {
                    *set = previous;
                }
                return Err(crate::error::BtcError::Bitcoin(format!(
                    "Could not persist BTC refund: {error}"
                )));
            }
        }
        Ok(())
    }

    /// Best known header height.
    pub fn best_height(&self) -> u32 {
        self.headers.lock().best_height()
    }

    /// Best known header hash.
    pub fn best_hash(&self) -> Option<[u8; 32]> {
        self.headers.lock().best_hash()
    }

    /// Oldest BTC height still available for scanning.
    pub fn retained_floor(&self) -> u32 {
        self.headers.lock().retained_floor()
    }

    /// Snapshot of the chain-derived undo journal, oldest entry first.
    #[cfg(test)]
    pub(crate) fn undo_entries_for_tests(&self) -> Vec<crate::utxo::UndoEntry> {
        self.utxos.lock().undo_entries().to_vec()
    }

    /// Wallet-local spends the scan has not observed yet.
    #[cfg(test)]
    pub(crate) fn pending_removal_count_for_tests(&self) -> usize {
        self.utxos.lock().pending_removals().len()
    }

    /// Append a journal entry as a scan would.
    #[cfg(test)]
    pub(crate) fn push_undo_for_tests(&self, entry: crate::utxo::UndoEntry) {
        self.utxos.lock().push_undo(entry);
    }

    /// Recover from `previous_best` having been orphaned.
    ///
    /// Rolls chain state back to the highest proven common ancestor, replaying
    /// the journal when it covers the fork and falling back to a full rescan
    /// otherwise. Returns true when the journal covered the fork.
    fn reset_for_reorg(&mut self, previous_best: [u8; 32]) -> bool {
        let fork = {
            let chain = self.headers.lock();
            find_fork(&chain, previous_best)
        };
        self.reset_for_reorg_at(fork)
    }

    /// Apply the reorg decision for a known fork.
    ///
    /// `None` means no common ancestor is retained, which forces the full
    /// reset: the journal path may only claim a proven ancestor.
    fn reset_for_reorg_at(&mut self, fork: Option<u32>) -> bool {
        if let Some(fork) = fork {
            if self.reset_chain_cache_from_journal(fork) {
                tracing::warn!(
                    "BTC header reorg detected near height {fork}; replayed the undo journal back to the fork"
                );
                return true;
            }
        }
        self.reset_chain_cache_from(fork);
        match fork {
            Some(fork) => tracing::warn!(
                "BTC header reorg detected near height {fork}; journal does not cover the fork, cleared chain state for a full rescan"
            ),
            None => tracing::warn!(
                "BTC header reorg abandoned a pruned branch; no common ancestor is retained, cleared chain state for a full rescan"
            ),
        }
        false
    }

    /// Take the reorg decision for `fork` as a header sync would.
    #[cfg(test)]
    pub(crate) fn reset_for_reorg_at_for_tests(&mut self, fork: Option<u32>) -> bool {
        self.reset_for_reorg_at(fork)
    }

    /// Take the reorg path a header sync would take for `previous_best`.
    #[cfg(test)]
    pub(crate) fn reset_for_reorg_for_tests(&mut self, previous_best: [u8; 32]) -> bool {
        self.reset_for_reorg(previous_best)
    }

    /// The wallet's record of a spendable outpoint.
    #[cfg(test)]
    pub(crate) fn utxo_for_tests(&self, txid: &str, vout: u32) -> Option<Utxo> {
        self.utxos
            .lock()
            .list()
            .iter()
            .find(|utxo| utxo.txid == txid && utxo.vout == vout)
            .cloned()
    }

    /// Drop a spendable outpoint as a confirmed spend would.
    #[cfg(test)]
    pub(crate) fn remove_utxo_for_tests(&self, txid: &str, vout: u32) {
        self.utxos.lock().remove(txid, vout);
    }

    /// Live-process reservation observations the set is holding.
    #[cfg(test)]
    pub(crate) fn observed_reservation_spend_count_for_tests(&self) -> usize {
        self.utxos.lock().observed_reservation_spend_count()
    }

    /// Whether the persisted UTXO set wants a full rescan.
    #[cfg(test)]
    pub(crate) fn rescan_required_for_tests(&self) -> bool {
        self.utxos.lock().rescan_required()
    }

    /// Whether the balance and spendable list are hidden pending a rescan.
    #[cfg(test)]
    pub(crate) fn rescan_on_sync_for_tests(&self) -> bool {
        self.rescan_on_sync.load(Ordering::Acquire)
    }

    /// Whether the pending rescan replays from a journalled fork.
    #[cfg(test)]
    pub(crate) fn journal_recovered_for_tests(&self) -> bool {
        self.journal_recovered.load(Ordering::Acquire)
    }

    /// Freshly scan a swap contract, without trusting the persisted wallet UTXO cache.
    pub async fn verify_swap_funding(
        &self,
        htlc: &crate::htlc::BtcHtlc,
        funding_txid: [u8; 32],
        peers: &[std::net::SocketAddr],
        now: u64,
    ) -> Result<()> {
        if htlc.network != self.network {
            return Err(crate::error::BtcError::Sync(
                "BTC swap network mismatch".into(),
            ));
        }
        let sync = crate::sync::BtcSync::new(
            Arc::new(Mutex::new(self.headers.lock().clone())),
            Arc::new(Mutex::new(UtxoSet::new())),
            vec![htlc.address()?],
            self.network,
        );
        tokio::time::timeout(
            std::time::Duration::from_secs(120),
            sync.verify_swap_funding(htlc, funding_txid, peers, now),
        )
        .await
        .map_err(|_| crate::error::BtcError::Sync("BTC contract verification timed out".into()))?
    }

    /// Observe confirmed funding and spends without disclosing a preimage or trusting cached UTXOs.
    pub async fn observe_swap(
        &self,
        htlc: &crate::htlc::BtcHtlc,
        funding_txid: [u8; 32],
        peers: &[std::net::SocketAddr],
        now: u64,
        previous: &[crate::sync::SwapAnchor],
    ) -> Result<crate::sync::SwapScan> {
        use crate::error::BtcError;
        if htlc.network != self.network {
            return Err(BtcError::Sync("BTC swap network mismatch".into()));
        }
        let headers = Arc::new(Mutex::new(self.headers.lock().clone()));
        let sync = crate::sync::BtcSync::new(
            headers.clone(),
            Arc::new(Mutex::new(UtxoSet::new())),
            vec![htlc.address()?],
            self.network,
        );
        let mut scan = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            sync.scan_swap_contract(htlc, funding_txid, peers, now, false),
        )
        .await
        .map_err(|_| BtcError::Sync("BTC settlement scan timed out".into()))??;
        let chain = headers.lock();
        if chain.best_hash() != Some(scan.tip_hash) {
            return Err(BtcError::Sync(
                "BTC tip changed after settlement scan".into(),
            ));
        }
        scan.invalidated_anchor = previous
            .iter()
            .any(|anchor| !chain.is_active_anchor(&anchor.block_hash, anchor.height));
        Ok(scan)
    }

    /// Add a header to the chain.
    pub fn add_header(&self, raw: &[u8], height: u32) -> Result<()> {
        self.headers.lock().add_header(raw, height)
    }

    /// Add a UTXO.
    pub fn add_utxo(&self, utxo: Utxo) {
        if self.rescan_on_sync.load(Ordering::Acquire) {
            return;
        }
        self.utxos.lock().add(utxo);
        self.save_utxos();
    }

    /// Whether the header chain has synced at least once.
    pub fn synced(&self) -> bool {
        self.synced
    }

    /// Mark the wallet as synced.
    pub fn mark_synced(&mut self) {
        self.synced = true;
    }

    /// Run a sync pass against a peer, updating headers and the synced flag.
    pub async fn sync(&mut self, peer: &mut crate::p2p::BtcPeer) -> Result<usize> {
        let previous_best = self.headers.lock().best_hash();
        let staged_headers = Arc::new(Mutex::new(self.headers.lock().clone()));
        let sync = crate::sync::BtcSync::new_with_filter_headers(
            staged_headers.clone(),
            self.utxos.clone(),
            self.filter_headers.clone(),
            self.watch_addresses(self.next_index)?,
            self.network,
        );
        let added = sync.sync_once(peer).await?;
        drop(sync);
        let staged_headers = Arc::try_unwrap(staged_headers)
            .map_err(|_| BtcError::Sync("BTC header staging is still shared".into()))?
            .into_inner();
        *self.headers.lock() = staged_headers;
        if self.reset_on_sync {
            self.reset_chain_cache();
            self.reset_on_sync = false;
            tracing::warn!(
                "BTC headers were rebuilt without persisted lineage; cleared restored chain cache for a full wallet rescan"
            );
        }
        if let Some(previous_best) = previous_best {
            let reorged = {
                let chain = self.headers.lock();
                match chain.best_hash() {
                    Some(new_best) if new_best != previous_best => {
                        !is_ancestor(&chain, previous_best, new_best)
                    }
                    _ => false,
                }
            };
            if reorged {
                self.reset_for_reorg(previous_best);
            }
        }
        if added > 0 {
            self.synced = true;
        }
        {
            let chain = self.headers.lock();
            self.filter_headers.lock().prune(&chain);
        }
        Ok(added)
    }

    /// Sync headers with a responsive peer, removing connections that fail.
    pub async fn sync_with_peers(&mut self, peers: &mut Vec<crate::p2p::BtcPeer>) -> Result<usize> {
        let mut last_error = BtcError::Sync("no BTC peers available".into());
        while !peers.is_empty() {
            match self.sync(&mut peers[0]).await {
                Ok(added) => return Ok(added),
                Err(error) => {
                    let peer = peers.remove(0);
                    tracing::warn!("BTC header peer {} failed: {}", peer.addr(), error);
                    last_error = error;
                }
            }
        }
        Err(last_error)
    }

    /// Scan blocks using BIP-158 compact block filters (the modern,
    /// privacy-preserving alternative to BIP-37, which most mainnet nodes
    /// disable). Returns the number of blocks scanned.
    pub async fn scan_utxos_bip158(
        &self,
        peer: &mut crate::p2p::BtcPeer,
        start_height: u32,
    ) -> Result<usize> {
        self.require_retained_wallet_history()?;
        let sync = crate::sync::BtcSync::new_with_filter_headers(
            self.headers.clone(),
            self.utxos.clone(),
            self.filter_headers.clone(),
            self.watch_addresses(self.next_index)?,
            self.network,
        );
        let tip = self.headers.lock().best_hash();
        let scanned = sync.scan_utxos_bip158(peer, start_height).await?;
        self.finish_scan_batch(start_height, scanned, tip)?;
        Ok(scanned)
    }

    pub async fn scan_utxos_bip158_multi(
        &self,
        peers: &mut [crate::p2p::BtcPeer],
        start_height: u32,
    ) -> Result<usize> {
        self.require_retained_wallet_history()?;
        let sync = crate::sync::BtcSync::new_with_filter_headers(
            self.headers.clone(),
            self.utxos.clone(),
            self.filter_headers.clone(),
            self.watch_addresses(self.next_index)?,
            self.network,
        );
        let tip = self.headers.lock().best_hash();
        let scanned = sync.scan_utxos_bip158_multi(peers, start_height).await?;
        self.finish_scan_batch(start_height, scanned, tip)?;
        Ok(scanned)
    }

    fn finish_scan_batch(&self, start: u32, scanned: usize, tip: Option<[u8; 32]>) -> Result<()> {
        if scanned > 0 {
            self.try_save_utxos().map_err(|error| {
                BtcError::Sync(format!("BTC scan state could not be saved: {error}"))
            })?;
        }
        self.note_completed_scan(start, scanned, tip);
        Ok(())
    }

    fn require_retained_wallet_history(&self) -> Result<()> {
        if self.journal_recovered.load(Ordering::Acquire) {
            // The covered rollback kept everything at or below the fork and the
            // scan starts at fork + 1, so no earlier history is needed — but
            // only while the retained floor has not advanced past that cursor.
            // Once it has, the skipped range can no longer be re-derived and
            // the ordinary case 2/3 logic (and alert) must decide.
            if self.recovery_exemption_active() {
                return Ok(());
            }
            self.abandon_journal_recovery();
        }
        let floor = self.headers.lock().retained_floor();
        enum Decision {
            Ready,
            Adopted,
            Blocked,
        }
        let decision = {
            let mut utxos = self.utxos.lock();
            match utxos.birthday() {
                None => {
                    // A wallet that never scanned has no earlier history to
                    // lose: the retained floor is the earliest height it can
                    // ever have received funds at.
                    utxos.set_birthday(Some(floor));
                    Decision::Adopted
                }
                Some(birthday) if birthday >= floor => Decision::Ready,
                Some(_) if !utxos.has_seen_funds() => {
                    // The floor advanced past the birthday, but this wallet has
                    // never held an output, so nothing below it can be lost.
                    utxos.set_birthday(Some(floor));
                    Decision::Adopted
                }
                Some(_) => Decision::Blocked,
            }
        };
        match decision {
            Decision::Ready => Ok(()),
            Decision::Adopted => {
                self.save_utxos();
                Ok(())
            }
            Decision::Blocked => {
                self.rescan_on_sync.store(true, Ordering::Release);
                self.utxos.lock().set_rescan_required(true);
                self.save_utxos();
                Err(BtcError::Sync(format!(
                    "wallet history before retained header floor {floor} is unavailable; restart with sufficient header retention"
                )))
            }
        }
    }

    /// Earliest height this wallet intends to scan.
    pub fn birthday(&self) -> Option<u32> {
        self.utxos.lock().birthday()
    }

    /// Record the earliest height this wallet intends to cover.
    pub fn set_birthday(&mut self, birthday: u32) -> bool {
        let mut utxos = self.utxos.lock();
        let previous = utxos.birthday();
        utxos.set_birthday(Some(birthday));
        if let Some(path) = &self.utxo_path {
            if let Err(error) = utxos.save(path) {
                utxos.set_birthday(previous);
                tracing::warn!("Failed to save BTC birthday: {}", error);
                return false;
            }
        }
        true
    }

    pub fn set_initial_birthday(&mut self, birthday: u32) -> bool {
        let mut utxos = self.utxos.lock();
        let previous = utxos.clone();
        utxos.set_birthday(Some(birthday));
        utxos.set_last_scanned_height(birthday);
        utxos.set_last_scanned_tip(None);
        if let Some(path) = &self.utxo_path {
            if let Err(error) = utxos.save(path) {
                *utxos = previous;
                tracing::warn!("Failed to save BTC initial birthday: {}", error);
                return false;
            }
        }
        self.last_scanned_height = birthday;
        true
    }

    /// True when a required rescan would start below the retained header floor.
    ///
    /// The floor advances as headers arrive, so a wallet that keeps scanning
    /// incrementally can end up with a birthday below the current floor while
    /// still holding complete history. Only a wallet that needs to rescan is
    /// affected.
    ///
    /// A journal-recovered rescan is exempt only while the resumed cursor is
    /// still at or above the retained floor: it only re-reads heights above the
    /// fork, so nothing below the floor can be lost.
    pub fn history_unavailable(&self) -> bool {
        if !self.rescan_on_sync.load(Ordering::Acquire) {
            return false;
        }
        if self.journal_recovered.load(Ordering::Acquire) {
            if self.recovery_exemption_active() {
                return false;
            }
            self.abandon_journal_recovery();
        }
        let floor = self.retained_floor();
        let utxos = self.utxos.lock();
        utxos.has_seen_funds() && utxos.birthday().is_some_and(|birthday| birthday < floor)
    }

    /// Whether the balance and spendable list are currently withheld.
    ///
    /// The status APIs report `balance()` beside `synced`, so without this a
    /// wallet mid-recovery or blocked by the history guard would render as
    /// "0 BTC / Synced" with no indication that the number is hidden.
    ///
    /// Both terms are needed: `history_unavailable` is the case-3 alert, and it
    /// short-circuits to false while the journal-recovery exemption is active —
    /// exactly the window a covered rollback hides the balance in.
    pub fn balance_hidden(&self) -> bool {
        self.rescan_on_sync.load(Ordering::Acquire) || self.history_unavailable()
    }

    /// Whether the journal-recovery exemption is still sound.
    ///
    /// The covered rollback resumes at `fork + 1`; if the retained floor has
    /// since advanced past that cursor, the scan would start above the range the
    /// journal undid and could not re-derive it. The exemption then has to be
    /// withdrawn so the regular history guard decides.
    fn recovery_exemption_active(&self) -> bool {
        self.journal_recovered.load(Ordering::Acquire)
            && self.last_scanned_height >= self.retained_floor()
    }

    /// Withdraw a journal recovery whose resumed cursor fell below the retained
    /// floor.
    ///
    /// Clears the journal and tip and sets `rescan_required` so the ordinary
    /// case 2/3 path (including the critical alert) decides what happens next.
    /// Returns true if a recovery was actually abandoned.
    pub fn abandon_journal_recovery(&self) -> bool {
        if !self.journal_recovered.swap(false, Ordering::AcqRel) {
            return false;
        }
        {
            let mut utxos = self.utxos.lock();
            utxos.clear_journal();
            utxos.set_last_scanned_tip(None);
            utxos.set_rescan_required(true);
        }
        // The requirement now outlives the recovery, so a later completion
        // must not clear it.
        self.recovery_rescan_required.store(true, Ordering::Release);
        tracing::warn!(
            "BTC journal recovery abandoned: the retained header floor advanced past the resumed scan cursor; cleared the journal so the history guard decides"
        );
        self.save_utxos();
        true
    }

    /// The next block height to scan.
    pub fn last_scanned_height(&self) -> u32 {
        self.last_scanned_height
    }

    fn note_completed_scan(&self, start: u32, scanned: usize, tip: Option<[u8; 32]>) {
        if !self.rescan_on_sync.load(Ordering::Acquire) || self.reset_on_sync || scanned == 0 {
            return;
        }
        let chain = self.headers.lock();
        let Some(tip) = tip else { return };
        let end = start.saturating_add(scanned as u32);
        if chain.best_hash() == Some(tip)
            && start <= self.last_scanned_height.max(chain.retained_floor())
            && end > chain.best_height()
        {
            *self.completed_scan.lock() = Some((end, tip));
        }
    }

    /// The header tip recorded alongside the cursor, when known.
    pub fn last_scanned_tip(&self) -> Option<[u8; 32]> {
        self.utxos.lock().last_scanned_tip()
    }

    /// Set the next block height to scan and persist it with the UTXO set.
    ///
    /// Clears the recorded header tip: the tip belongs to the journal pair, and
    /// a cursor written without one must not claim a lineage it cannot prove.
    pub fn set_last_scanned_height(&mut self, height: u32) -> bool {
        self.persist_scan_progress(height, None)
    }

    /// Set the next block height and the header tip it was scanned against,
    /// persisted together with the UTXO set in a single save.
    pub fn set_scan_progress(&mut self, next_height: u32, tip: Option<[u8; 32]>) -> bool {
        self.persist_scan_progress(next_height, tip)
    }

    fn persist_scan_progress(&mut self, height: u32, tip: Option<[u8; 32]>) -> bool {
        let chain = self.headers.lock();
        let completed_scan = self.completed_scan.lock().take();
        let completed = completed_scan.is_some_and(|(end, tip_hash)| {
            end == height && chain.best_hash() == Some(tip_hash) && height > chain.best_height()
        });
        let mut utxos = self.utxos.lock();
        let previous = utxos.clone();
        utxos.set_last_scanned_height(height);
        utxos.set_last_scanned_tip(tip);
        utxos.prune_undo(chain.retained_floor(), MAX_UNDO_ENTRIES);
        let rescan_still_owed = completed && self.recovery_rescan_required.load(Ordering::Acquire);
        if completed && !rescan_still_owed {
            utxos.set_rescan_required(false);
        }
        let persisted = match &self.utxo_path {
            Some(path) => match utxos.save(path) {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!("Failed to save UTXO set: {}", error);
                    *utxos = previous;
                    *self.completed_scan.lock() = completed_scan;
                    false
                }
            },
            None => true,
        };
        drop(utxos);
        if !persisted {
            return false;
        }
        self.last_scanned_height = height;
        if completed && persisted {
            // A rescan the wallet owed before the rollback is not satisfied by
            // re-deriving the abandoned branch: keep the balance hidden and the
            // guard armed so the critical alert stays up.
            if !rescan_still_owed {
                self.rescan_on_sync.store(false, Ordering::Release);
            }
            self.journal_recovered.store(false, Ordering::Release);
        }
        true
    }

    /// Complete a journal-recovered rescan that has nothing left to scan.
    ///
    /// A covered rollback resumes at `fork + 1`; when the tip never moved past
    /// the fork (or the scan finds no blocks) no `set_scan_progress` call runs,
    /// so without this the recovery would leave the balance hidden and the
    /// history guard short-circuited indefinitely. The journal already restored
    /// everything at or below the fork, so recovery ends here: the exemption is
    /// dropped, the balance becomes visible, and the rescan requirement clears.
    /// A no-op for any wallet that is not journal-recovered.
    pub fn finish_recovered_scan(&mut self) -> bool {
        if !self.journal_recovered.load(Ordering::Acquire) {
            return true;
        }
        let rescan_owed = self.recovery_rescan_required.load(Ordering::Acquire);
        let mut utxos = self.utxos.lock();
        let previous = utxos.rescan_required();
        if !rescan_owed {
            utxos.set_rescan_required(false);
        }
        if let Some(path) = &self.utxo_path {
            if let Err(error) = utxos.save(path) {
                utxos.set_rescan_required(previous);
                tracing::warn!("Failed to save BTC recovery completion: {}", error);
                return false;
            }
        }
        drop(utxos);
        self.journal_recovered.store(false, Ordering::Release);
        if !rescan_owed {
            self.rescan_on_sync.store(false, Ordering::Release);
        }
        true
    }

    /// Whether new transactions signal RBF.
    pub fn rbf_enabled(&self) -> bool {
        self.rbf_enabled
    }

    /// Enable or disable RBF signaling for new transactions.
    pub fn set_rbf_enabled(&mut self, enabled: bool) {
        self.rbf_enabled = enabled;
    }

    /// Send BTC to `to_address`, selecting UTXOs, signing, and removing
    /// spent UTXOs from the in-memory set.
    ///
    /// `fee_sats` is a flat fee in satoshis (default 1 000).
    /// Returns `(txid_hex, raw_tx_bytes)` — the caller should broadcast
    /// `raw_tx_bytes` to the network.
    ///
    /// Fails, leaving the in-memory set untouched, when the removal cannot be
    /// persisted: an unpersisted removal is lost on restart, and the rescan
    /// would offer the same outpoints for a second spend.
    ///
    /// Only works when all selected UTXOs belong to the same derived address.
    pub fn send_to(
        &mut self,
        to_address: &str,
        amount_sats: u64,
        fee_sats: u64,
    ) -> Result<(String, Vec<u8>, Vec<Utxo>)> {
        if self.rescan_on_sync.load(Ordering::Acquire) {
            return Err(crate::error::BtcError::NotSynced);
        }
        use crate::keys::derive_wif;
        use crate::tx::{build_and_sign, txid_of};

        let selected = {
            let u = self.utxos.lock();
            match u.select(amount_sats, fee_sats) {
                Some(s) => s,
                None => {
                    let available = u.total();
                    return Err(crate::error::BtcError::InsufficientFunds {
                        available,
                        required: amount_sats.saturating_add(fee_sats),
                    });
                }
            }
        };

        let change_address = self.current_address()?;

        // Find the WIF whose derived address matches the selected UTXOs.
        let mut wif: Option<zeroize::Zeroizing<String>> = None;
        for idx in 0..=self.next_index {
            let addr = derive_address(&self.seed, idx, self.network)?;
            if selected.iter().any(|u| u.address == addr) {
                if wif.is_some() {
                    return Err(crate::error::BtcError::InvalidAddress(
                        "send_to requires all UTXOs to belong to the same address index".into(),
                    ));
                }
                wif = Some(zeroize::Zeroizing::new(derive_wif(
                    &self.seed,
                    idx,
                    self.network,
                )?));
            }
        }
        let wif = wif.ok_or_else(|| {
            crate::error::BtcError::InvalidAddress("no matching address for selected UTXOs".into())
        })?;

        let raw = build_and_sign(
            &selected,
            to_address,
            amount_sats,
            fee_sats,
            &change_address,
            wif.as_str(),
            self.network,
            self.rbf_enabled,
        )?;

        let txid_hex = txid_of(&raw)?.to_string();

        // Hold the selected inputs and persist the signed send before any
        // broadcast. A broadcast error does not prove the transaction failed
        // to propagate, so it must not release the inputs.
        //
        // The removal is tracked as a pending removal, not as a journal entry at
        // the scan cursor: the spend can only confirm at or after that cursor,
        // so a reorg with the fork at or above it would keep the entry and never
        // replay it. The pending record is moved into the confirming height's
        // journal entry when the scan sees the spend, and restored by any
        // covered rollback until then.
        //
        // One guard covers the mutation, the persist, and the rollback: the
        // persisted set is what protects the inputs after a restart, so a
        // failure must undo the removal before another writer can observe or
        // extend the half-applied state.
        {
            let mut set = self.utxos.lock();
            let previous = set.clone();
            let cursor = self.last_scanned_height;
            let removed: Vec<Utxo> = selected
                .iter()
                .filter(|utxo| set.outpoint(&utxo.txid, utxo.vout).is_some())
                .cloned()
                .collect();
            if set.pending_removals().len().saturating_add(removed.len()) > MAX_UNDO_ENTRIES {
                return Err(crate::error::BtcError::Bitcoin(
                    "BTC pending-send capacity reached; reconcile existing sends before sending again".into(),
                ));
            }
            for u in &selected {
                set.remove(&u.txid, u.vout);
            }
            set.record_pending_removals(&removed, &txid_hex, cursor);
            set.record_pending_send_raw(&txid_hex, &raw);
            if let Some(path) = &self.utxo_path {
                if let Err(error) = set.save(path) {
                    // The removal only protects the inputs once it is on disk:
                    // after a restart the scan would find them spendable again.
                    // Building a send on top of an unpersisted removal would
                    // license spending the same outpoints twice, so undo it and
                    // report the failure instead.
                    if !crate::utxo::save_may_have_committed(&error) {
                        *set = previous;
                    }
                    return Err(crate::error::BtcError::Bitcoin(format!(
                        "Could not persist BTC send: {error}"
                    )));
                }
            }
        }

        tracing::info!(
            "BTC built: {} sats to {} (txid: {}, fee: {} sats)",
            amount_sats,
            to_address,
            txid_hex,
            fee_sats,
        );

        Ok((txid_hex, raw, selected))
    }

    /// Re-add previously spent UTXOs (e.g. when a broadcast failed) and
    /// persist the restored set.
    ///
    /// This cancels the pending removal `send_to` recorded, because the send
    /// never happened: undoing a later reorg must not restore an outpoint twice
    /// or drop one that was never actually spent. A removal a scan already
    /// journalled is cancelled too.
    ///
    /// The restore is only useful if it reaches disk — otherwise a restart
    /// rescan would still see the send's removal and hide the funds — so a
    /// failed write rolls the in-memory set back and reports the error.
    ///
    /// If the rename completed but the directory sync failed, the disk may hold
    /// either version. The restored inputs stay in memory and the error reports
    /// the uncertainty instead of claiming the rollback took effect.
    pub fn restore_utxos(&self, utxos: &[Utxo]) -> Result<()> {
        let mut set = self.utxos.lock();
        let previous = set.clone();
        let mut added = Vec::new();
        for u in utxos {
            if set.add(u.clone()) {
                added.push(u.clone());
            }
        }
        set.cancel_local_removals(&added);
        if let Some(path) = &self.utxo_path {
            if let Err(error) = set.save(path) {
                if !crate::utxo::save_may_have_committed(&error) {
                    *set = previous;
                }
                return Err(crate::error::BtcError::Bitcoin(format!(
                    "Could not persist restored BTC inputs: {error}"
                )));
            }
        }
        Ok(())
    }

    /// Broadcast a raw transaction to the Bitcoin network via DNS seeds.
    pub async fn broadcast_raw(raw: &[u8]) -> Result<[u8; 32]> {
        crate::sync::broadcast_tx(raw).await
    }

    /// Estimate the fee in satoshis for a transaction with the given number
    /// of inputs and outputs, targeting `target_blocks` confirmation.
    ///
    /// Uses a simple heuristic: the peer's feefilter as a floor, then
    /// applies a multiplier based on how urgently the user wants confirmation.
    ///
    /// - `target_blocks = 1` → high priority (2× feefilter)
    /// - `target_blocks = 3` → medium priority (1× feefilter)
    /// - `target_blocks = 6` → low priority (0.5× feefilter, min 1 sat/vB)
    pub fn estimate_fee(
        input_count: usize,
        output_count: usize,
        feefilter_sats_per_kb: i64,
        target_blocks: u32,
    ) -> u64 {
        // Peer-supplied feefilter is untrusted: clamp to a sane range so a
        // hostile value (e.g. i64::MAX) cannot overflow the fee computation.
        let base_rate = if (1..=10_000_000).contains(&feefilter_sats_per_kb) {
            feefilter_sats_per_kb as u64
        } else {
            1_000 // 1 sat/byte default
        };

        let multiplier = match target_blocks {
            0..=1 => 2000, // urgent: 2×
            2..=3 => 1000, // standard: 1×
            _ => 500,      // economy: 0.5×
        };

        let vsize = crate::tx::estimate_vsize(input_count, output_count);
        // fee = rate × multiplier/1000 × vsize / 1000
        let fee = (base_rate * multiplier * vsize).div_ceil(1_000_000);
        fee.max(1)
    }
}

#[cfg(test)]
mod tests;
