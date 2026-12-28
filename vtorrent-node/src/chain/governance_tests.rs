use super::*;
use crate::{
    block::{TxInput, TxOutput, TxType},
    consensus::{compute_stake_modifier, COIN, MIN_STAKE_AGE},
    deployments::Deployment,
    governance::{
        proposal_id_of, ParamId, Proposal, SignedVote, Vote, VoteChoice, MIN_ACTIVATION_DELAY,
        MIN_PROPOSAL_DEPOSIT, MIN_VOTING_BLOCKS,
    },
    staking::StakingEngine,
};
use secp256k1::{Message, PublicKey, Secp256k1, SecretKey};

const FUNDING_TIME: u32 = 1_700_000_001;

fn key(byte: u8) -> SecretKey {
    SecretKey::from_slice(&[byte; 32]).unwrap()
}
fn address(byte: u8) -> String {
    let pk = PublicKey::from_secret_key(&Secp256k1::new(), &key(byte));
    vtorrent_core::address::Address::from_pubkey(&pk, true, 70).to_string()
}
fn output(byte: u8, value: u64) -> TxOutput {
    TxOutput {
        value,
        script_pubkey: vtorrent_core::address::Address::parse(&address(byte))
            .unwrap()
            .p2pkh_script_pubkey(),
    }
}
fn transaction(kind: TxType, outputs: Vec<TxOutput>, height: u32) -> Transaction {
    Transaction {
        version: 1,
        tx_type: kind,
        inputs: vec![],
        outputs,
        lock_time: height,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    }
}
fn spend(u: &Utxo, byte: u8, outputs: Vec<TxOutput>) -> Transaction {
    let mut tx = transaction(TxType::Standard, outputs, 0);
    tx.inputs.push(TxInput {
        prev_txid: u.txid,
        prev_vout: u.vout,
        script_sig: vec![],
        sequence: u32::MAX,
    });
    sign_input(&mut tx, u, byte);
    tx
}

fn sign_input(tx: &mut Transaction, u: &Utxo, byte: u8) {
    let secp = Secp256k1::new();
    let mut sig = secp
        .sign_ecdsa(
            &Message::from_digest(tx.sighash(0, &u.script_pubkey)),
            &key(byte),
        )
        .serialize_der()
        .to_vec();
    sig.push(1);
    let mut script = vtorrent_script::Script::new();
    script.push_data(&sig).unwrap();
    script
        .push_data(&PublicKey::from_secret_key(&secp, &key(byte)).serialize())
        .unwrap();
    tx.inputs[0].script_sig = script.as_bytes().to_vec();
}
fn block(
    chain: &Chain,
    parent: [u8; 32],
    height: u32,
    timestamp: u32,
    nonce: u32,
    extra: Vec<Transaction>,
) -> Block {
    let mut coinbase = transaction(TxType::Coinbase, vec![output(3, 1)], height);
    coinbase.inputs.push(TxInput {
        prev_txid: [0; 32],
        prev_vout: u32::MAX,
        script_sig: vec![1],
        sequence: u32::MAX,
    });
    let mut transactions = vec![coinbase];
    transactions.extend(extra);
    let mut b = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: parent,
            merkle_root: [0; 32],
            utxo_root: [0; 32],
            timestamp,
            bits: crate::genesis::GENESIS_BITS,
            nonce,
            stake_modifier: compute_stake_modifier(chain.headers[&parent].stake_modifier, &parent),
        },
        transactions,
    };
    b.header.merkle_root = b.compute_merkle_root();
    b
}
fn fixture(active: bool) -> (Chain, Utxo, [u8; 8], Vec<Block>) {
    let mut chain = Chain::new_regtest().unwrap();
    if active {
        chain.governance_test_activation = Some(2);
    }
    let mut funding = block(
        &chain,
        chain.best_hash().unwrap(),
        1,
        FUNDING_TIME,
        1,
        vec![],
    );
    funding.transactions[0].outputs = vec![output(1, 1000 * COIN), output(2, 1000 * COIN)];
    funding.header.merkle_root = funding.compute_merkle_root();
    chain.add_block(funding.clone()).unwrap();
    let owner = chain.get_utxos_for_address(&address(1))[0].clone();
    let payer = chain.get_utxos_for_address(&address(2))[0].clone();
    let proposal = Proposal {
        param: ParamId::PosAnnualRateBps,
        new_value: 300,
        voting_end: 2 + MIN_VOTING_BLOCKS,
        activation_height: 2 + MIN_VOTING_BLOCKS + MIN_ACTIVATION_DELAY,
        deposit: MIN_PROPOSAL_DEPOSIT,
    };
    let mut script = vtorrent_script::Script::new();
    script.push_opcode(0x6a);
    script.push_data(&proposal.encode()).unwrap();
    let proposal_tx = spend(
        &payer,
        2,
        vec![
            TxOutput {
                value: proposal.deposit,
                script_pubkey: script.as_bytes().to_vec(),
            },
            output(2, 899 * COIN),
        ],
    );
    let proposed = block(
        &chain,
        chain.best_hash().unwrap(),
        2,
        FUNDING_TIME + 1,
        2,
        vec![proposal_tx],
    );
    chain.add_block(proposed.clone()).unwrap();
    let id = proposal_id_of(&proposal, 2);
    (chain, owner, id, vec![funding, proposed])
}
fn vote_transaction(chain: &Chain, owner: &Utxo, id: [u8; 8]) -> Transaction {
    let vote = SignedVote::sign(
        Vote {
            proposal_id: id,
            choice: VoteChoice::Yes,
        },
        (owner.txid, owner.vout),
        chain.height_index[0],
        &key(1),
    );
    let payer = chain.get_utxos_for_address(&address(2))[0].clone();
    spend(
        &payer,
        2,
        vec![
            TxOutput {
                value: 1,
                script_pubkey: vote.script().unwrap(),
            },
            output(2, payer.value - COIN),
        ],
    )
}
fn voted_fixture() -> (Chain, Utxo, [u8; 8], Vec<Block>) {
    let (mut chain, owner, id, mut blocks) = fixture(true);
    let vote = vote_transaction(&chain, &owner, id);
    let voted = block(
        &chain,
        chain.best_hash().unwrap(),
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 1,
        3,
        vec![vote],
    );
    chain.add_block(voted.clone()).unwrap();
    blocks.push(voted);
    (chain, owner, id, blocks)
}

/// A chain at height 1 (voter, proposal payer, and vote payer funded) plus a
/// proposal transaction and a vote for it, neither yet in a block.
fn same_block_setup() -> (Chain, Transaction, Transaction, u32) {
    let mut chain = Chain::new_regtest().unwrap();
    chain.governance_test_activation = Some(2);
    let mut funding = block(
        &chain,
        chain.best_hash().unwrap(),
        1,
        FUNDING_TIME,
        1,
        vec![],
    );
    funding.transactions[0].outputs = vec![
        output(1, 1000 * COIN),
        output(2, 1000 * COIN),
        output(4, 1000 * COIN),
    ];
    funding.header.merkle_root = funding.compute_merkle_root();
    chain.add_block(funding).unwrap();
    let voter = chain.get_utxos_for_address(&address(1))[0].clone();
    let proposal_payer = chain.get_utxos_for_address(&address(2))[0].clone();
    let vote_payer = chain.get_utxos_for_address(&address(4))[0].clone();

    let proposal = Proposal {
        param: ParamId::PosAnnualRateBps,
        new_value: 300,
        voting_end: 2 + MIN_VOTING_BLOCKS,
        activation_height: 2 + MIN_VOTING_BLOCKS + MIN_ACTIVATION_DELAY,
        deposit: MIN_PROPOSAL_DEPOSIT,
    };
    let mut script = vtorrent_script::Script::new();
    script.push_opcode(0x6a);
    script.push_data(&proposal.encode()).unwrap();
    let proposal_tx = spend(
        &proposal_payer,
        2,
        vec![
            TxOutput {
                value: proposal.deposit,
                script_pubkey: script.as_bytes().to_vec(),
            },
            output(2, 899 * COIN),
        ],
    );
    let id = proposal_id_of(&proposal, 2);
    let vote = SignedVote::sign(
        Vote {
            proposal_id: id,
            choice: VoteChoice::Yes,
        },
        (voter.txid, voter.vout),
        chain.height_index[0],
        &key(1),
    );
    let vote_tx = spend(
        &vote_payer,
        4,
        vec![
            TxOutput {
                value: 1,
                script_pubkey: vote.script().unwrap(),
            },
            output(4, vote_payer.value - COIN),
        ],
    );
    (
        chain,
        proposal_tx,
        vote_tx,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 1,
    )
}

#[test]
fn vote_with_stake_acquired_after_proposal_is_rejected() {
    let (mut chain, _owner, id, _blocks) = fixture(true);

    // Create a new stakeable UTXO after the proposal block (height 2).
    let mut funding = block(
        &chain,
        chain.best_hash().unwrap(),
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 1,
        3,
        vec![],
    );
    funding.transactions[0].outputs = vec![output(3, 1000 * COIN)];
    funding.header.merkle_root = funding.compute_merkle_root();
    chain.add_block(funding).unwrap();

    let new_owner = chain.get_utxos_for_address(&address(3))[0].clone();
    let vote = SignedVote::sign(
        Vote {
            proposal_id: id,
            choice: VoteChoice::Yes,
        },
        (new_owner.txid, new_owner.vout),
        chain.height_index[0],
        &key(3),
    );
    let payer = chain.get_utxos_for_address(&address(2))[0].clone();
    let vote_tx = spend(
        &payer,
        2,
        vec![
            TxOutput {
                value: 1,
                script_pubkey: vote.script().unwrap(),
            },
            output(2, payer.value - COIN),
        ],
    );
    let voted = block(
        &chain,
        chain.best_hash().unwrap(),
        4,
        FUNDING_TIME + 2 * MIN_STAKE_AGE as u32 + 2,
        4,
        vec![vote_tx],
    );
    let err = chain
        .add_block(voted)
        .expect_err("stake acquired after the proposal must not vote");
    assert!(
        err.to_string()
            .contains("did not exist at proposal creation"),
        "unexpected error: {err}"
    );
    assert_eq!(chain.best_height(), 3);
}

#[test]
fn same_block_proposal_and_vote_is_rejected() {
    // Hazard: a vote requires `height > proposal.created_height`, so a block
    // containing both a proposal and its vote is invalid in either order.
    // Block assembly must defer the vote until the proposal confirms.
    let (mut chain, proposal_tx, vote_tx, ts) = same_block_setup();
    let parent = chain.best_hash().unwrap();
    let proposal_first = block(&chain, parent, 2, ts, 5, vec![proposal_tx, vote_tx]);
    assert!(
        chain.add_block(proposal_first).is_err(),
        "proposal and vote in one block must be rejected"
    );

    let (mut chain, proposal_tx, vote_tx, ts) = same_block_setup();
    let parent = chain.best_hash().unwrap();
    let vote_first = block(&chain, parent, 2, ts, 6, vec![vote_tx, proposal_tx]);
    assert!(
        chain.add_block(vote_first).is_err(),
        "vote before its proposal must be rejected"
    );
}

#[test]
fn block_assembly_defers_votes_for_unrecorded_proposals() {
    // The filter that block assembly applies must drop a vote whose proposal is
    // not yet recorded, and the resulting block must be accepted.
    let (mut chain, proposal_tx, vote_tx, ts) = same_block_setup();
    let proposal_txid = proposal_tx.txid();
    let kept = select_for_pow(&mut chain, vec![vote_tx, proposal_tx], 2, ts);
    assert_eq!(
        kept.len(),
        1,
        "the vote must be deferred until the proposal confirms"
    );
    assert_eq!(kept[0].txid(), proposal_txid);
    let parent = chain.best_hash().unwrap();
    let b = block(&chain, parent, 2, ts, 7, vec![kept[0].clone()]);
    assert!(
        chain.add_block(b).is_ok(),
        "the filtered block must be accepted"
    );
    assert_eq!(chain.governance.proposals.len(), 1);
    assert!(chain.governance.locked_utxos.is_empty());
}

fn select_for_pow(
    chain: &mut Chain,
    candidates: Vec<Transaction>,
    height: u32,
    timestamp: u32,
) -> Vec<Transaction> {
    let prefix = block(
        chain,
        chain.best_hash().unwrap(),
        height,
        timestamp,
        1,
        vec![],
    )
    .transactions[0]
        .clone();
    let before_utxos = chain.utxo_set.clone();
    let before_governance = chain.governance.clone();
    let before_params = chain.params;
    let before_supply = chain.total_supply;
    let before_staked = chain.total_staked;
    let before_claims = chain.claimed_addresses.clone();
    let before_tip = chain.best_hash();
    let before_journals = chain.journals.len();
    let selected = chain
        .select_block_transactions(&prefix, candidates, height, timestamp)
        .unwrap();
    assert_eq!(chain.utxo_set, before_utxos);
    assert_eq!(chain.governance, before_governance);
    assert_eq!(chain.params, before_params);
    assert_eq!(chain.total_supply, before_supply);
    assert_eq!(chain.total_staked, before_staked);
    assert_eq!(chain.claimed_addresses, before_claims);
    assert_eq!(chain.best_hash(), before_tip);
    assert_eq!(chain.journals.len(), before_journals);
    selected
}

#[test]
fn governance_is_inert_without_active_deployment() {
    let (mut chain, owner, id, _) = fixture(false);
    assert!(!chain.governance_active(3));
    let vote = vote_transaction(&chain, &owner, id);
    let b = block(
        &chain,
        chain.best_hash().unwrap(),
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 1,
        3,
        vec![vote],
    );
    chain.add_block(b).unwrap();
    assert!(chain.governance.proposals.is_empty());
    assert!(chain.governance.locked_utxos.is_empty());
    assert_eq!(chain.params(), crate::consensus::ConsensusParams::default());
}

#[test]
fn template_selection_rejected_batch_does_not_poison_later_vote() {
    let (mut chain, owner, id, _) = fixture(true);
    let valid = vote_transaction(&chain, &owner, id);
    let mut rejected = valid.clone();
    let mut unsigned = vtorrent_script::Script::new();
    unsigned.push_opcode(0x6a);
    unsigned
        .push_data(
            &Vote {
                proposal_id: id,
                choice: VoteChoice::Yes,
            }
            .encode(),
        )
        .unwrap();
    rejected.outputs.push(TxOutput {
        value: 1,
        script_pubkey: unsigned.as_bytes().to_vec(),
    });
    let payer = chain.get_utxos_for_address(&address(2))[0].clone();
    sign_input(&mut rejected, &payer, 2);
    let kept = select_for_pow(
        &mut chain,
        vec![rejected, valid.clone()],
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 50,
    );
    assert_eq!(
        kept.iter().map(Transaction::txid).collect::<Vec<_>>(),
        vec![valid.txid()]
    );
    let candidate = block(
        &chain,
        chain.best_hash().unwrap(),
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 50,
        80,
        kept,
    );
    chain.add_block(candidate).unwrap();
    assert_eq!(chain.governance.proposals[&id].yes, owner.value);
}

#[test]
fn template_selection_uses_activation_height_parameters() {
    let (mut chain, _, id, _) = fixture(true);
    let mut activation = chain.governance.proposals[&id].clone();
    activation.proposal.param = ParamId::MinStakeAmount;
    activation.proposal.new_value = 900 * COIN;
    activation.proposal.activation_height = 3;
    activation.decided = true;
    activation.passed = true;
    chain.governance.proposals.insert([55; 8], activation);
    let voter = chain.get_utxos_for_address(&address(2))[0].clone();
    let payer = chain.get_utxos_for_address(&address(1))[0].clone();
    let vote = SignedVote::sign(
        Vote {
            proposal_id: id,
            choice: VoteChoice::Yes,
        },
        (voter.txid, voter.vout),
        chain.height_index[0],
        &key(2),
    );
    let tx = spend(
        &payer,
        1,
        vec![
            TxOutput {
                value: 1,
                script_pubkey: vote.script().unwrap(),
            },
            output(1, payer.value - COIN),
        ],
    );
    let timestamp = FUNDING_TIME + MIN_STAKE_AGE as u32 + 50;
    assert_eq!(
        chain.next_block_params(timestamp).min_stake_amount,
        900 * COIN
    );
    assert!(
        select_for_pow(&mut chain, vec![tx], 3, timestamp).is_empty(),
        "a vote below the newly activated minimum must not enter the template"
    );
    let candidate = block(&chain, chain.best_hash().unwrap(), 3, timestamp, 81, vec![]);
    chain.add_block(candidate).unwrap();
    assert_eq!(chain.params.min_stake_amount, 900 * COIN);
    assert_eq!(chain.governance.proposals[&id].yes, 0);
}

#[test]
fn template_selection_tracks_spends_before_votes() {
    let (mut chain, owner, id, _) = fixture(true);
    let payment = spend(&owner, 1, vec![output(1, owner.value - COIN)]);
    let vote = vote_transaction(&chain, &owner, id);
    let kept = select_for_pow(
        &mut chain,
        vec![payment.clone(), vote],
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 50,
    );
    assert_eq!(
        kept.iter().map(Transaction::txid).collect::<Vec<_>>(),
        vec![payment.txid()]
    );
    let candidate = block(
        &chain,
        chain.best_hash().unwrap(),
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 50,
        82,
        kept,
    );
    chain.add_block(candidate).unwrap();
    assert_eq!(chain.governance.proposals[&id].yes, 0);
}

#[test]
fn template_selection_rejected_script_restores_vote_and_inputs() {
    let (mut chain, owner, id, _) = fixture(true);
    let valid = vote_transaction(&chain, &owner, id);
    let mut bad_script = valid.clone();
    bad_script.inputs[0].script_sig.clear();
    let timestamp = FUNDING_TIME + MIN_STAKE_AGE as u32 + 50;
    let kept = select_for_pow(&mut chain, vec![bad_script, valid.clone()], 3, timestamp);
    assert_eq!(
        kept.iter().map(Transaction::txid).collect::<Vec<_>>(),
        vec![valid.txid()]
    );
    let candidate = block(&chain, chain.best_hash().unwrap(), 3, timestamp, 83, kept);
    chain.add_block(candidate).unwrap();
    assert_eq!(chain.governance.proposals[&id].yes, owner.value);
}

#[test]
fn template_selection_tracks_vote_locks_before_spends() {
    let (mut chain, owner, id, _) = fixture(true);
    let vote = vote_transaction(&chain, &owner, id);
    let payment = spend(&owner, 1, vec![output(1, owner.value - COIN)]);
    let timestamp = FUNDING_TIME + MIN_STAKE_AGE as u32 + 50;
    let kept = select_for_pow(&mut chain, vec![vote.clone(), payment], 3, timestamp);
    assert_eq!(
        kept.iter().map(Transaction::txid).collect::<Vec<_>>(),
        vec![vote.txid()]
    );
    let candidate = block(&chain, chain.best_hash().unwrap(), 3, timestamp, 84, kept);
    chain.add_block(candidate).unwrap();
    assert!(chain.is_vote_locked(&owner.txid, owner.vout, 3));
}

#[test]
fn template_selection_size_rejection_does_not_reserve_vote_or_input() {
    let (mut chain, owner, id, _) = fixture(true);
    let valid = vote_transaction(&chain, &owner, id);
    let mut oversized = valid.clone();
    oversized.inputs[0].script_sig = vec![0; crate::consensus::MAX_BLOCK_SIZE];
    let kept = select_for_pow(
        &mut chain,
        vec![oversized, valid.clone()],
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 50,
    );
    assert_eq!(
        kept.iter().map(Transaction::txid).collect::<Vec<_>>(),
        vec![valid.txid()]
    );
}

#[test]
fn template_selection_supports_parent_child_outputs_when_governance_inactive() {
    let (mut chain, owner, _, _) = fixture(false);
    let parent = spend(&owner, 1, vec![output(4, owner.value - COIN)]);
    let timestamp = FUNDING_TIME + MIN_STAKE_AGE as u32 + 50;
    let child_input = Utxo {
        txid: parent.txid(),
        vout: 0,
        value: parent.outputs[0].value,
        script_pubkey: parent.outputs[0].script_pubkey.clone(),
        height: 3,
        timestamp,
    };
    let child = spend(&child_input, 4, vec![output(5, child_input.value - COIN)]);
    let kept = select_for_pow(
        &mut chain,
        vec![parent.clone(), child.clone()],
        3,
        timestamp,
    );
    assert_eq!(
        kept.iter().map(Transaction::txid).collect::<Vec<_>>(),
        vec![parent.txid(), child.txid()]
    );
    let candidate = block(&chain, chain.best_hash().unwrap(), 3, timestamp, 85, kept);
    chain.add_block(candidate).unwrap();
    assert!(!chain.utxo_set.contains_key(&(parent.txid(), 0)));
    assert!(chain.utxo_set.contains_key(&(child.txid(), 0)));
}

#[test]
fn template_selection_invalid_prefix_rolls_back_activation() {
    let (mut chain, _, id, _) = fixture(true);
    let record = chain.governance.proposals.get_mut(&id).unwrap();
    record.proposal.activation_height = 3;
    record.decided = true;
    record.passed = true;
    let before_governance = chain.governance.clone();
    let before_utxos = chain.utxo_set.clone();
    let before_params = chain.params;
    let before_staked = chain.total_staked;
    let timestamp = FUNDING_TIME + MIN_STAKE_AGE as u32 + 50;
    assert_eq!(chain.next_block_params(timestamp).pos_annual_rate_bps, 300);
    let mut prefix =
        block(&chain, chain.best_hash().unwrap(), 3, timestamp, 1, vec![]).transactions[0].clone();
    prefix.outputs[0].value = 0;
    assert!(chain
        .select_block_transactions(&prefix, vec![], 3, timestamp)
        .is_err());
    assert_eq!(chain.governance, before_governance);
    assert_eq!(chain.utxo_set, before_utxos);
    assert_eq!(chain.params, before_params);
    assert_eq!(chain.total_staked, before_staked);
}

#[test]
fn template_selection_accounts_for_the_selected_coinstake() {
    let (mut chain, owner, id, _) = fixture(true);
    let mut engine = StakingEngine::with_wif(
        address(1),
        vtorrent_core::keys::PrivateKey::from_bytes([1; 32], true)
            .unwrap()
            .to_wif(198),
    );
    let parent = chain.best_hash().unwrap();
    let modifier = chain.headers[&parent].stake_modifier;
    let (timestamp, kernel) = (FUNDING_TIME + MIN_STAKE_AGE as u32 + 50..)
        .take(1000)
        .find_map(|timestamp| {
            engine.set_consensus_params(chain.next_block_params(timestamp));
            engine
                .find_stake_kernel(
                    modifier,
                    3,
                    timestamp,
                    chain.total_staked(),
                    std::iter::once(&owner),
                )
                .map(|kernel| (timestamp, kernel))
        })
        .unwrap();
    let vote = vote_transaction(&chain, &owner, id);
    let kept = chain
        .select_block_transactions(&kernel.1, vec![vote], 3, timestamp)
        .unwrap();
    let (candidate, _) = engine
        .build_from_kernel_with_proof(
            parent,
            modifier,
            3,
            timestamp,
            chain.get_utxo_set(),
            kept,
            kernel,
        )
        .unwrap();
    chain
        .add_block(candidate)
        .expect("the selected template must validate after its coinstake");
}

#[test]
fn checkpoint_governance_continuation() {
    use super::replay::{Replay, ReplayMode};
    let (mut chain, owner, _, blocks) = voted_fixture();
    chain.params.pos_annual_rate_bps = 301;
    chain.claimed_addresses.insert("claimed".into());
    let mut original = Replay::from_chain(chain);
    let state = original.snapshot().unwrap();
    let indexed = || {
        let mut c = Chain::new_regtest().unwrap();
        c.governance_test_activation = Some(2);
        let mut r = Replay::from_chain(c);
        for b in &blocks {
            r.index_prefix(b.clone()).unwrap();
        }
        r
    };
    let mut restored = indexed();
    assert!(Replay::new(ReplayMode::Regtest)
        .unwrap()
        .index_prefix(blocks[1].clone())
        .is_err());
    let make = |txs| {
        block(
            &original.chain,
            state.hash,
            4,
            FUNDING_TIME + MIN_STAKE_AGE as u32 + 2,
            4,
            txs,
        )
    };
    let good = make(vec![]);
    let bad = make(vec![spend(&owner, 1, vec![output(1, owner.value - COIN)])]);
    assert!(restored.extend(good.clone()).is_err());
    let mut corrupt = state.clone();
    corrupt.root[0] ^= 1;
    assert!(indexed().restore(corrupt).is_err());
    let mut duplicate = state.clone();
    duplicate.utxos.push(state.utxos[0].clone());
    assert!(indexed().restore(duplicate).is_err());
    restored
        .restore(serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap())
        .unwrap();
    assert_eq!(restored.chain.governance, original.chain.governance);
    assert_eq!(restored.chain.tx_index, original.chain.tx_index);
    for r in [&mut original, &mut restored] {
        assert!(r
            .extend(bad.clone())
            .unwrap_err()
            .to_string()
            .contains("locked"));
        r.extend(good.clone()).unwrap();
    }
    assert_eq!(restored.snapshot().unwrap(), original.snapshot().unwrap());
}

#[test]
fn locked_spend_rejection_is_atomic_and_replay_restores_state() {
    let (mut chain, owner, id, blocks) = voted_fixture();
    let before = chain.governance.clone();
    let utxos = chain.utxo_set.clone();
    let tx = spend(&owner, 1, vec![output(1, owner.value - COIN)]);
    let rejected = block(
        &chain,
        chain.best_hash().unwrap(),
        4,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 2,
        4,
        vec![tx],
    );
    assert!(chain
        .add_block(rejected)
        .unwrap_err()
        .to_string()
        .contains("locked"));
    assert_eq!(chain.governance, before);
    assert_eq!(chain.utxo_set, utxos);
    assert_eq!(chain.governance.proposals[&id].yes, owner.value);
    let mut replay = Chain::new_regtest().unwrap();
    replay.governance_test_activation = Some(2);
    for b in blocks {
        replay.add_block(b).unwrap();
    }
    assert_eq!(replay.governance, chain.governance);
    assert_eq!(replay.utxo_set, chain.utxo_set);
    assert_eq!(replay.params, chain.params);
}

#[test]
fn forged_identity_and_duplicate_vote_blocks_are_rejected_atomically() {
    let (mut chain, owner, id, _) = fixture(true);
    let before = chain.governance.clone();
    let before_utxos = chain.utxo_set.clone();
    let payer = chain.get_utxos_for_address(&address(2))[0].clone();
    let forged = SignedVote::sign(
        Vote {
            proposal_id: id,
            choice: VoteChoice::Yes,
        },
        (owner.txid, owner.vout),
        chain.height_index[0],
        &key(2),
    );
    let mut tx = spend(
        &payer,
        2,
        vec![
            TxOutput {
                value: 1,
                script_pubkey: forged.script().unwrap(),
            },
            output(2, payer.value - COIN),
        ],
    );
    tx.claim_address = Some(address(1));
    sign_input(&mut tx, &payer, 2);
    let b = block(
        &chain,
        chain.best_hash().unwrap(),
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 1,
        60,
        vec![tx],
    );
    assert!(chain
        .add_block(b)
        .unwrap_err()
        .to_string()
        .contains("does not authorize"));
    assert_eq!(chain.governance, before);
    assert_eq!(chain.utxo_set, before_utxos);
    let vote = SignedVote::sign(
        Vote {
            proposal_id: id,
            choice: VoteChoice::Yes,
        },
        (owner.txid, owner.vout),
        chain.height_index[0],
        &key(1),
    );
    let carrier = TxOutput {
        value: 1,
        script_pubkey: vote.script().unwrap(),
    };
    let duplicate = spend(
        &payer,
        2,
        vec![carrier.clone(), carrier, output(2, payer.value - COIN)],
    );
    let b = block(
        &chain,
        chain.best_hash().unwrap(),
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 1,
        61,
        vec![duplicate],
    );
    assert!(chain
        .add_block(b)
        .unwrap_err()
        .to_string()
        .contains("already counted"));
    assert_eq!(chain.governance, before);
    assert_eq!(chain.utxo_set, before_utxos);
}

#[test]
fn stake_amount_activation_recounts_denominator_and_rollback_restores_it() {
    let (mut chain, _, id, _) = fixture(true);
    let record = chain.governance.proposals.get_mut(&id).unwrap();
    record.proposal.param = ParamId::MinStakeAmount;
    record.proposal.new_value = 900 * COIN;
    record.proposal.activation_height = 3;
    record.decided = true;
    record.passed = true;
    let before = chain.governance.clone();
    let before_staked = chain.total_staked;
    let b = block(
        &chain,
        chain.best_hash().unwrap(),
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 60,
        62,
        vec![],
    );
    chain.add_block(b).unwrap();
    assert_eq!(chain.params.min_stake_amount, 900 * COIN);
    assert_eq!(chain.total_staked, 1000 * COIN);
    chain.rollback_one_block().unwrap();
    assert_eq!(chain.params.min_stake_amount, COIN);
    assert_eq!(chain.total_staked, before_staked);
    assert_eq!(chain.governance, before);
}

#[test]
fn activation_cannot_remove_every_eligible_stake() {
    for (param, value) in [
        (ParamId::MinStakeAmount, 1200 * COIN),
        (ParamId::MaxStakeAge, MIN_STAKE_AGE),
        (ParamId::MinStakeAge, MIN_STAKE_AGE * 2),
    ] {
        let (mut chain, _, id, _) = fixture(true);
        let record = chain.governance.proposals.get_mut(&id).unwrap();
        record.proposal.param = param;
        record.proposal.new_value = value;
        record.proposal.activation_height = 3;
        record.decided = true;
        record.passed = true;
        let before = chain.params();
        let timestamp = FUNDING_TIME + MIN_STAKE_AGE as u32 + 60;
        assert_eq!(
            chain.next_block_params(timestamp),
            before,
            "producer must predict the same rejected activation as the validator"
        );
        let b = block(&chain, chain.best_hash().unwrap(), 3, timestamp, 70, vec![]);
        chain.add_block(b).unwrap();
        assert_eq!(
            chain.params(),
            before,
            "{param:?} must not eliminate all eligible stake"
        );
        let record = &chain.governance.proposals[&id];
        assert!(record.applied && record.activation_failed);
    }
}

#[test]
fn successful_reorg_keeps_common_proposal_and_removes_abandoned_vote() {
    let (mut chain, owner, id, blocks) = voted_fixture();
    let parent = blocks[1].hash();
    let current_tip = chain.best_hash().unwrap();
    let mut fork3 = block(
        &chain,
        parent,
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 1,
        30,
        vec![],
    );
    // Keep the equal-work fork above the current tip: the lower hash wins the
    // tie-break, so this keeps fork3 a fork until fork4 makes it longer.
    while fork3.hash() <= current_tip {
        fork3.header.nonce = fork3.header.nonce.wrapping_add(1);
    }
    let fork_hash = fork3.hash();
    chain.add_block(fork3).unwrap();
    let fork4 = block(
        &chain,
        fork_hash,
        4,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 2,
        40,
        vec![],
    );
    assert!(matches!(
        chain.add_block(fork4).unwrap(),
        BlockAcceptance::Reorg { .. }
    ));
    assert_eq!(chain.governance.proposals[&id].yes, 0);
    assert!(!chain.is_vote_locked(&owner.txid, owner.vout, 4));
    assert!(chain.utxo_set.contains_key(&(owner.txid, owner.vout)));
}

#[test]
fn failed_reorg_restores_params_governance_and_utxos() {
    let (mut chain, owner, id, blocks) = fixture(true);
    // Place the already-counted proposal at an activation boundary to isolate rollback.
    let record = chain.governance.proposals.get_mut(&id).unwrap();
    record.proposal.voting_end = 4;
    record.proposal.activation_height = 4;
    let vote = vote_transaction(&chain, &owner, id);
    let voted = block(
        &chain,
        chain.best_hash().unwrap(),
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 1,
        3,
        vec![vote],
    );
    chain.add_block(voted).unwrap();
    let before_gov = chain.governance.clone();
    let before_params = chain.params;
    let before_utxos = chain.utxo_set.clone();
    let before_supply = chain.total_supply;
    let before_staked = chain.total_staked;
    let vote = vote_transaction_at_fork(&chain, &owner, id, &blocks[1]);
    let fork3 = block(
        &chain,
        blocks[1].hash(),
        3,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 1,
        31,
        vec![vote],
    );
    let fork_hash = fork3.hash();
    chain.add_block(fork3).unwrap();
    let mut bad_tx = transaction(TxType::Standard, vec![output(1, 1)], 0);
    bad_tx.inputs.push(TxInput {
        prev_txid: [254; 32],
        prev_vout: 0,
        script_sig: vec![],
        sequence: u32::MAX,
    });
    let fork4 = block(
        &chain,
        fork_hash,
        4,
        FUNDING_TIME + MIN_STAKE_AGE as u32 + 2,
        41,
        vec![bad_tx],
    );
    assert!(chain.add_block(fork4).is_err());
    assert_eq!(chain.params, before_params);
    assert_eq!(chain.governance, before_gov);
    assert_eq!(chain.utxo_set, before_utxos);
    assert_eq!(chain.total_supply, before_supply);
    assert_eq!(chain.total_staked, before_staked);
}

fn vote_transaction_at_fork(
    chain: &Chain,
    owner: &Utxo,
    id: [u8; 8],
    parent: &Block,
) -> Transaction {
    let tx = &parent.transactions[1];
    let payer = Utxo {
        txid: tx.txid(),
        vout: 1,
        value: tx.outputs[1].value,
        script_pubkey: tx.outputs[1].script_pubkey.clone(),
        height: 2,
        timestamp: parent.header.timestamp,
    };
    let vote = SignedVote::sign(
        Vote {
            proposal_id: id,
            choice: VoteChoice::Yes,
        },
        (owner.txid, owner.vout),
        chain.height_index[0],
        &key(1),
    );
    spend(
        &payer,
        2,
        vec![
            TxOutput {
                value: 1,
                script_pubkey: vote.script().unwrap(),
            },
            output(2, payer.value - COIN),
        ],
    )
}

#[test]
fn activation_and_stake_lock_roll_back_on_bad_root_then_accept_valid_stake() {
    let (mut chain, owner, id, _) = voted_fixture();
    let record = chain.governance.proposals.get_mut(&id).unwrap();
    record.proposal.voting_end = 4;
    record.proposal.activation_height = 4;
    let mut engine = StakingEngine::with_wif(
        address(1),
        vtorrent_core::keys::PrivateKey::from_bytes([1; 32], true)
            .unwrap()
            .to_wif(198),
    );
    engine.set_consensus_params(chain.next_block_params(FUNDING_TIME + MIN_STAKE_AGE as u32 + 10));
    let parent = chain.best_hash().unwrap();
    let modifier = chain.headers[&parent].stake_modifier;
    let candidate = (FUNDING_TIME + MIN_STAKE_AGE as u32 + 10..)
        .take(1000)
        .find_map(|timestamp| {
            engine.build_stake_block_with_proof(
                parent,
                modifier,
                4,
                timestamp,
                chain.total_staked,
                chain.utxo_set.values().cloned().collect(),
                vec![],
            )
        })
        .unwrap()
        .0;
    let before = chain.governance.clone();
    let before_utxos = chain.utxo_set.clone();
    let before_staked = chain.total_staked;
    let mut bad = candidate.clone();
    bad.header.utxo_root = [0; 32];
    assert!(chain
        .add_block(bad)
        .unwrap_err()
        .to_string()
        .contains("UTXO root"));
    assert_eq!(chain.params.pos_annual_rate_bps, 500);
    assert_eq!(chain.governance, before);
    assert_eq!(chain.utxo_set, before_utxos);
    assert_eq!(chain.total_staked, before_staked);
    let mut bad_sig = candidate.clone();
    bad_sig.transactions[0].inputs[0].script_sig.clear();
    bad_sig.header.merkle_root = bad_sig.compute_merkle_root();
    assert!(chain.add_block(bad_sig).is_err());
    assert_eq!(
        chain.utxo_set, before_utxos,
        "script failure must restore the removed input"
    );
    let successor = candidate.transactions[0].txid();
    chain.add_block(candidate).unwrap();
    assert_eq!(chain.params.pos_annual_rate_bps, 300);
    assert!(!chain.is_vote_locked(&owner.txid, owner.vout, 4));
    assert!(chain.is_vote_locked(&successor, 1, 4));
    chain.rollback_one_block().unwrap();
    assert_eq!(chain.params.pos_annual_rate_bps, 500);
    assert_eq!(chain.governance, before);
    assert_eq!(chain.utxo_set, before_utxos);
}

/// Build a regtest chain of coinbase blocks up to `tip`, setting version bit 3
/// on blocks where `signal` is true, optionally with a scheduled governance
/// deployment. The regtest genesis embeds the legacy snapshot, so each
/// `add_block` recomputes the UTXO root over ~59k leaves; keep `tip` small.
fn signalling_chain(
    tip: u32,
    signal: impl Fn(u32) -> bool,
    deployment: Option<(Deployment, u32)>,
) -> Chain {
    let mut chain = Chain::new_regtest().unwrap();
    if let Some((deployment, period)) = deployment {
        chain.set_governance_test_deployment(deployment, period);
    }
    let mut parent = chain.best_hash().unwrap();
    for height in 1..=tip {
        let mut b = block(
            &chain,
            parent,
            height,
            FUNDING_TIME + height,
            height,
            vec![],
        );
        if signal(height) {
            b.header.version = 1 | (1 << 3);
        }
        chain.add_block(b.clone()).unwrap();
        parent = b.hash();
    }
    chain
}

fn governance_deployment() -> Deployment {
    Deployment {
        name: "governance".into(),
        bit: 3,
        start_height: 1,
        timeout_height: 10_000,
    }
}

/// Period 2: period 1 (heights 2..=3) signals, period 2 locks in, period 3
/// (height 6) is active.
const SIGNAL: fn(u32) -> bool = |h| (2..=3).contains(&h);

#[test]
fn count_signals_counts_version_bits_per_period() {
    let chain = signalling_chain(6, SIGNAL, None);
    assert_eq!(chain.count_signals(3, 2), vec![0, 2, 0, 0]);
}

#[test]
fn governance_activates_through_a_scheduled_deployment() {
    let chain = signalling_chain(6, SIGNAL, Some((governance_deployment(), 2)));
    assert!(
        !chain.governance_active(5),
        "a locked-in deployment is not yet active"
    );
    assert!(
        chain.governance_active(6),
        "the deployment is active after the lock-in period"
    );
}

#[test]
fn governance_activation_is_deterministic_across_replay() {
    let a = signalling_chain(6, SIGNAL, Some((governance_deployment(), 2)));
    let b = signalling_chain(6, SIGNAL, Some((governance_deployment(), 2)));
    for height in 0..=6 {
        assert_eq!(
            a.governance_active(height),
            b.governance_active(height),
            "activation differs at height {height}"
        );
    }
    assert!(a.governance_active(6));
}

#[test]
fn governance_stays_inactive_without_a_deployment() {
    let chain = signalling_chain(6, SIGNAL, None);
    assert!(!chain.governance_active(6));
}

/// Build a signed legacy claim for `sk` with the given snapshot balance.
fn legacy_claim(sk: &secp256k1::SecretKey, balance: u64) -> (String, Transaction) {
    use crate::consensus::claim_message_hash_v2;
    use secp256k1::{Message, PublicKey, Secp256k1};

    let secp = Secp256k1::new();
    let pk = PublicKey::from_secret_key(&secp, sk);
    let address = vtorrent_core::address::Address::from_pubkey(&pk, true, 70).to_string();
    crate::genesis::set_test_legacy_balance(&address, balance);
    let outputs = vec![TxOutput {
        value: balance,
        script_pubkey: vtorrent_core::address::Address::parse(&address)
            .unwrap()
            .p2pkh_script_pubkey(),
    }];
    let msg = Message::from_digest(claim_message_hash_v2(&address, &outputs));
    let (rec_id, sig64) = secp.sign_ecdsa_recoverable(&msg, sk).serialize_compact();
    let mut signature = vec![27 + rec_id.to_i32() as u8 + 4];
    signature.extend_from_slice(&sig64);
    let claim = Transaction {
        version: 1,
        tx_type: TxType::LegacyClaim,
        inputs: vec![],
        outputs,
        lock_time: 1,
        claim_address: Some(address.clone()),
        claim_signature: Some(signature),
        auth: Vec::new(),
    };
    (address, claim)
}

#[test]
fn template_selection_keeps_a_valid_claim_and_rolls_back_a_failed_one() {
    // A claim at or above the stake minimum satisfies the height-1 bootstrap
    // check and is kept.
    let (address_ok, claim_ok) = legacy_claim(&key(42), COIN);
    let mut chain = Chain::new_regtest().unwrap();
    let kept = select_for_pow(&mut chain, vec![claim_ok], 1, FUNDING_TIME);
    assert_eq!(kept.len(), 1, "a valid bootstrap claim is kept");
    assert!(
        !chain.claimed_addresses.contains(&address_ok),
        "selection restores the claim set"
    );
    // The kept claim applies through real block validation.
    let candidate = block(
        &chain,
        chain.best_hash().unwrap(),
        1,
        FUNDING_TIME,
        90,
        kept,
    );
    chain.add_block(candidate).unwrap();
    assert!(
        chain.claimed_addresses.contains(&address_ok),
        "the accepted claim marks the address"
    );

    // A claim below the stake minimum fails the bootstrap check *after* the
    // address is marked claimed. The rollback must unmark it, or the funds
    // could never be claimed again.
    let (address_bad, claim_bad) = legacy_claim(&key(43), 1);
    let mut chain = Chain::new_regtest().unwrap();
    let kept = select_for_pow(&mut chain, vec![claim_bad], 1, FUNDING_TIME);
    assert!(kept.is_empty(), "a failed bootstrap claim is not kept");
    assert!(
        !chain.claimed_addresses.contains(&address_bad),
        "the failed claim address must be rolled back"
    );
}
