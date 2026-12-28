//! Forward-only offline replay. Prefix indexes have no rollback journals.
use super::{Block, BlockAcceptance, Chain, NodeError, Result, Utxo, DEFAULT_BLOCK_BODY_CACHE};
use crate::consensus::ConsensusParams;
use crate::governance::{OutPoint, ProposalRecord, VoteLock};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplayMode {
    Normal,
    Regtest,
    FastRegtest,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayState {
    pub height: u32,
    pub hash: [u8; 32],
    pub(super) root: [u8; 32],
    pub(super) utxos: Vec<Utxo>,
    claims: Vec<String>,
    supply: u64,
    staked: u64,
    params: ConsensusParams,
    proposals: Vec<([u8; 8], ProposalRecord)>,
    locks: Vec<(OutPoint, VoteLock)>,
}

#[derive(PartialEq)]
enum Phase {
    Fresh,
    Indexing,
    Ready,
    Failed,
}

pub struct Replay {
    pub(super) chain: Chain,
    phase: Phase,
}

impl Replay {
    pub fn new(mode: ReplayMode) -> Result<Self> {
        let chain = match mode {
            ReplayMode::Normal => Chain::new()?,
            ReplayMode::Regtest => Chain::new_regtest()?,
            ReplayMode::FastRegtest => Chain::new_regtest_fast()?,
        };
        Ok(Self::from_chain(chain))
    }

    pub(super) fn from_chain(mut chain: Chain) -> Self {
        chain.set_block_body_cache(DEFAULT_BLOCK_BODY_CACHE);
        Self {
            chain,
            phase: Phase::Fresh,
        }
    }

    fn check_next(&self, b: &Block) -> Result<()> {
        if Some(b.header.prev_block_hash) != self.chain.best_hash()
            || Some(b.height()) != self.chain.best_height().checked_add(1)
            || self.chain.headers.contains_key(&b.hash())
        {
            return Err(NodeError::Chain(
                "expected a direct extension of the replay tip".into(),
            ));
        }
        Ok(())
    }

    /// Index a prefix whose contents the store checks against the checkpoint.
    pub fn index_prefix(&mut self, block: Block) -> Result<()> {
        if !matches!(self.phase, Phase::Fresh | Phase::Indexing) {
            return Err(NodeError::Chain("prefix already closed".into()));
        }
        self.check_next(&block)?;
        self.phase = Phase::Indexing;
        let c = &mut self.chain;
        let hash = block.hash();
        let h = block.height();
        c.cumulative_work.insert(hash, u64::from(h) + 1);
        c.parent_map.insert(hash, block.header.prev_block_hash);
        c.block_heights.insert(hash, h);
        c.index_block_transactions(hash, &block);
        c.headers.insert(hash, block.header.clone());
        c.blocks.insert(hash, block);
        c.height_index.push(hash);
        c.tip_generation += 1;
        c.prune_bodies();
        Ok(())
    }

    fn checked_root(&mut self) -> Result<[u8; 32]> {
        let c = &mut self.chain;
        let root = c.recompute_utxo_root();
        let tip = c
            .get_header_at_height(c.best_height())
            .ok_or_else(|| NodeError::Chain("missing replay tip".into()))?;
        if (c.best_height() == 0 || tip.is_pos()) && tip.utxo_root != root {
            return Err(NodeError::Chain("replay commitment mismatch".into()));
        }
        Ok(root)
    }

    pub fn snapshot(&mut self) -> Result<ReplayState> {
        if !matches!(self.phase, Phase::Fresh | Phase::Ready) {
            return Err(NodeError::Chain("incomplete replay state".into()));
        }
        let root = self.checked_root()?;
        let c = &self.chain;
        let mut claims: Vec<_> = c.claimed_addresses.iter().cloned().collect();
        claims.sort_unstable();
        Ok(ReplayState {
            height: c.best_height(),
            hash: c.height_index[c.best_height() as usize],
            root,
            utxos: c.utxo_set.values().cloned().collect(),
            claims,
            supply: c.total_supply,
            staked: c.total_staked,
            params: c.params,
            proposals: c
                .governance
                .proposals
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
            locks: c
                .governance
                .locked_utxos
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
        })
    }

    pub fn restore(&mut self, state: ReplayState) -> Result<()> {
        let c = &mut self.chain;
        if !matches!(self.phase, Phase::Fresh | Phase::Indexing)
            || c.best_height() != state.height
            || c.best_hash() != Some(state.hash)
            || !state
                .utxos
                .iter()
                .map(|u| (u.txid, u.vout))
                .is_sorted_by(|a, b| a < b)
            || !state.claims.is_sorted_by(|a, b| a < b)
            || !state.proposals.is_sorted_by(|a, b| a.0 < b.0)
            || !state.locks.is_sorted_by(|a, b| a.0 < b.0)
        {
            return Err(NodeError::Chain(
                "mismatched or unordered checkpoint state".into(),
            ));
        }
        self.phase = Phase::Failed;
        c.utxo_set = state
            .utxos
            .into_iter()
            .map(|u| ((u.txid, u.vout), u))
            .collect();
        c.claimed_addresses = state.claims.into_iter().collect();
        c.total_supply = state.supply;
        c.total_staked = state.staked;
        c.params = state.params;
        c.governance.proposals = state.proposals.into_iter().collect();
        c.governance.locked_utxos = state.locks.into_iter().collect();
        if self.checked_root()? != state.root {
            return Err(NodeError::Chain("checkpoint root mismatch".into()));
        }
        self.phase = Phase::Ready;
        Ok(())
    }

    pub fn extend(&mut self, block: Block) -> Result<BlockAcceptance> {
        if !matches!(self.phase, Phase::Fresh | Phase::Ready) {
            return Err(NodeError::Chain("restore checkpoint before replay".into()));
        }
        self.check_next(&block)?;
        self.phase = Phase::Ready;
        match self.chain.add_block(block)? {
            a @ BlockAcceptance::MainChain { .. } => Ok(a),
            _ => Err(NodeError::Chain("unexpected replay acceptance".into())),
        }
    }
}
