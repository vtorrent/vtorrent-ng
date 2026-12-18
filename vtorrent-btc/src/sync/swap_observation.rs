use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapAnchor {
    pub txid: [u8; 32],
    pub block_hash: [u8; 32],
    pub height: u32,
}

/// Committed transaction evidence from a bounded, fresh compact-filter scan.
#[derive(Debug, Clone)]
pub struct SwapScan {
    pub tip_hash: [u8; 32],
    pub tip_height: u32,
    pub scan_start: u32,
    pub funding: Option<SwapAnchor>,
    pub spend: Option<SwapAnchor>,
    pub invalid_funding: bool,
    pub coinbase: bool,
    pub invalidated_anchor: bool,
    /// Refund verified from the observed spend, independent of local submissions.
    pub refund_txid: Option<[u8; 32]>,
    /// The preimage revealed by the maker's claim, if the spend of the funding
    /// output carried a valid 32-byte preimage matching the HTLC hash lock.
    ///
    /// This is how a taker on a different node learns the secret: the maker
    /// reveals it in the BTC claim witness, and the taker's own scan observes
    /// it. `None` means the spend was not a hash-lock claim (e.g. a refund).
    pub preimage: Option<[u8; 32]>,
}

pub(super) struct SwapScanTracker {
    funding_txid: [u8; 32],
    script: bitcoin::ScriptBuf,
    htlc: crate::htlc::BtcHtlc,
    funding: Option<SwapAnchor>,
    spend: Option<SwapAnchor>,
    invalid_funding: bool,
    coinbase: bool,
    refund_txid: Option<[u8; 32]>,
    preimage: Option<[u8; 32]>,
}

impl SwapScanTracker {
    pub(super) fn new(htlc: &crate::htlc::BtcHtlc, funding_txid: [u8; 32]) -> Result<Self> {
        Ok(Self {
            funding_txid,
            script: htlc.build_script()?.to_p2wsh(),
            htlc: htlc.clone(),
            funding: None,
            spend: None,
            invalid_funding: false,
            coinbase: false,
            refund_txid: None,
            preimage: None,
        })
    }

    pub(super) fn record(&mut self, tx: &bitcoin::Transaction, height: u32, block_hash: [u8; 32]) {
        let txid = tx.compute_txid().to_byte_array();
        let anchor = SwapAnchor {
            txid,
            block_hash,
            height,
        };
        if txid == self.funding_txid {
            self.invalid_funding = !tx.output.first().is_some_and(|output| {
                output.value.to_sat() == self.htlc.amount && output.script_pubkey == self.script
            });
            self.coinbase = tx.is_coinbase();
            self.funding = Some(anchor.clone());
        }
        let htlc_input = tx.input.iter().find(|input| {
            input.previous_output.txid.to_byte_array() == self.funding_txid
                && input.previous_output.vout == 0
        });
        if let Some(input) = htlc_input {
            self.spend = Some(anchor);
            self.refund_txid = self
                .htlc
                .verifies_refund(tx, self.funding_txid)
                .then_some(txid);
            // A hash-lock claim reveals the preimage in the witness as a
            // 32-byte element whose SHA-256 equals the hash lock. Identify the
            // claim by the hash match alone: the true-branch selector may be
            // any truthy value, and minimal-IF is only a relay policy rule.
            for element in input.witness.iter() {
                if let Ok(candidate) = <[u8; 32]>::try_from(element) {
                    if bitcoin::hashes::sha256::Hash::hash(&candidate).to_byte_array()
                        == self.htlc.hash_lock
                    {
                        self.preimage = Some(candidate);
                        break;
                    }
                }
            }
        }
    }
}

impl BtcSync {
    pub(super) fn finish_swap_scan(
        &self,
        start: u32,
        tip_hash: [u8; 32],
        scanned: usize,
    ) -> Result<SwapScan> {
        let chain = self.headers.lock();
        let tip = chain.best_height();
        if chain.best_hash() != Some(tip_hash)
            || tip.checked_sub(start).map(|n| u64::from(n) + 1) != Some(scanned as u64)
        {
            return Err(BtcError::Sync(
                "BTC contract scan is incomplete or its tip changed".into(),
            ));
        }
        let guard = self.swap_scan.lock();
        let scan = guard
            .as_ref()
            .ok_or_else(|| BtcError::Sync("Missing BTC scan tracker".into()))?;
        Ok(SwapScan {
            tip_hash,
            tip_height: tip,
            scan_start: start,
            funding: scan.funding.clone(),
            spend: scan.spend.clone(),
            invalid_funding: scan.invalid_funding,
            coinbase: scan.coinbase,
            invalidated_anchor: false,
            refund_txid: scan.refund_txid,
            preimage: scan.preimage,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracker_with_hash_lock(hash_lock: [u8; 32]) -> SwapScanTracker {
        let htlc = crate::htlc::BtcHtlc {
            hash_lock,
            recipient: crate::keys::derive_address(&[1; 64], 0, bitcoin::Network::Regtest).unwrap(),
            refund_address: crate::keys::derive_address(&[2; 64], 0, bitcoin::Network::Regtest)
                .unwrap(),
            expiry: 1_800_086_400,
            amount: 100_000,
            network: bitcoin::Network::Regtest,
        };
        SwapScanTracker::new(&htlc, [9u8; 32]).unwrap()
    }

    fn spend_tx(witness_items: Vec<Vec<u8>>) -> bitcoin::Transaction {
        use bitcoin::hashes::Hash;
        let mut witness = bitcoin::Witness::new();
        for item in witness_items {
            witness.push(item);
        }
        bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![bitcoin::TxIn {
                previous_output: bitcoin::OutPoint::new(
                    bitcoin::Txid::from_byte_array([9u8; 32]),
                    0,
                ),
                witness,
                ..Default::default()
            }],
            output: vec![],
        }
    }

    #[test]
    fn recognizes_only_signed_refunds_to_the_contract_address() {
        let network = bitcoin::Network::Regtest;
        let htlc = crate::htlc::BtcHtlc {
            hash_lock: [3; 32],
            recipient: crate::keys::derive_address(&[1; 64], 0, network).unwrap(),
            refund_address: crate::keys::derive_address(&[2; 64], 0, network).unwrap(),
            expiry: 1_797_580_605,
            amount: 50_000,
            network,
        };
        let key = crate::keys::derive_wif(&[2; 64], 0, network).unwrap();
        let unsigned = htlc
            .build_refund_tx_at([9; 32], 5_000, htlc.expiry)
            .unwrap();
        let refund = htlc.sign_refund_tx(unsigned.clone(), &key).unwrap();
        let mut tracker = SwapScanTracker::new(&htlc, [9; 32]).unwrap();
        tracker.record(&refund, 775, [1; 32]);
        assert_eq!(
            tracker.refund_txid,
            Some(refund.compute_txid().to_byte_array())
        );
        let mut redirected = unsigned.clone();
        redirected.output[0].script_pubkey = bitcoin::ScriptBuf::new();
        let other = crate::keys::derive_wif(&[1; 64], 0, network).unwrap();
        let mut tampered = refund.clone();
        tampered.output[0].value = bitcoin::Amount::from_sat(44_000);
        let mut wrong_branch = refund.clone();
        let mut stack = refund.input[0].witness.to_vec();
        stack[2] = vec![1];
        wrong_branch.input[0].witness = bitcoin::Witness::from_slice(&stack);
        assert_eq!(wrong_branch.compute_txid(), refund.compute_txid());
        for tx in [
            wrong_branch,
            htlc.sign_refund_tx(redirected, &key).unwrap(),
            htlc.sign_refund_tx(unsigned.clone(), &other).unwrap(),
            tampered,
            unsigned,
        ] {
            tracker.record(&tx, 776, [2; 32]);
            assert_eq!(tracker.refund_txid, None);
        }
    }

    #[test]
    fn records_preimage_from_a_valid_claim_witness() {
        use bitcoin::hashes::Hash;
        let preimage = [7u8; 32];
        let hash_lock = bitcoin::hashes::sha256::Hash::hash(&preimage).to_byte_array();
        let mut tracker = tracker_with_hash_lock(hash_lock);
        // Witness shape of a claim: <sig> <pubkey> <preimage> <true> <script>.
        let tx = spend_tx(vec![
            vec![0x30; 71],
            vec![0x02; 33],
            preimage.to_vec(),
            vec![1],
            vec![0x63],
        ]);
        tracker.record(&tx, 100, [3u8; 32]);
        assert_eq!(tracker.preimage, Some(preimage));
        assert!(tracker.spend.is_some());
    }

    #[test]
    fn does_not_record_a_preimage_that_mismatches_the_hash_lock() {
        use bitcoin::hashes::Hash;
        let hash_lock = bitcoin::hashes::sha256::Hash::hash(&[7u8; 32]).to_byte_array();
        let mut tracker = tracker_with_hash_lock(hash_lock);
        // A 32-byte witness element that is not the preimage must be ignored.
        let tx = spend_tx(vec![vec![0x30; 71], vec![0x02; 33], vec![8u8; 32], vec![1]]);
        tracker.record(&tx, 100, [3u8; 32]);
        assert_eq!(tracker.preimage, None);
    }

    #[test]
    fn records_preimage_from_a_nonstandard_true_branch_witness() {
        use bitcoin::hashes::Hash;
        let preimage = [7u8; 32];
        let hash_lock = bitcoin::hashes::sha256::Hash::hash(&preimage).to_byte_array();
        let mut tracker = tracker_with_hash_lock(hash_lock);
        // Another client may add an extra element or reorder the witness; the
        // true selector and the hash-lock match are what identify a claim.
        let tx = spend_tx(vec![
            vec![0x30; 71],
            vec![0x02; 33],
            vec![0xaa; 10],
            preimage.to_vec(),
            vec![1],
            vec![0x63],
        ]);
        tracker.record(&tx, 100, [3u8; 32]);
        assert_eq!(tracker.preimage, Some(preimage));
    }

    #[test]
    fn records_preimage_from_a_non_minimal_true_selector() {
        use bitcoin::hashes::Hash;
        let preimage = [9u8; 32];
        let hash_lock = bitcoin::hashes::sha256::Hash::hash(&preimage).to_byte_array();
        let mut tracker = tracker_with_hash_lock(hash_lock);
        // 0x02 is truthy for P2WSH; minimal-IF is only a relay policy rule.
        let tx = spend_tx(vec![
            vec![0x30; 71],
            vec![0x02; 33],
            preimage.to_vec(),
            vec![0x02],
        ]);
        tracker.record(&tx, 100, [3u8; 32]);
        assert_eq!(tracker.preimage, Some(preimage));
    }

    #[test]
    fn refund_witness_reveals_no_preimage() {
        use bitcoin::hashes::Hash;
        let hash_lock = bitcoin::hashes::sha256::Hash::hash(&[7u8; 32]).to_byte_array();
        let mut tracker = tracker_with_hash_lock(hash_lock);
        // Refund witness: <sig> <pubkey> <empty> <script> — no 32-byte element.
        let tx = spend_tx(vec![vec![0x30; 71], vec![0x02; 33], vec![], vec![0x63]]);
        tracker.record(&tx, 100, [3u8; 32]);
        assert_eq!(tracker.preimage, None);
        assert!(tracker.spend.is_some());
    }
}
