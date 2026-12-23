//! Piece scheduler: rarest-first selection, block pipelining, resume.

use crate::metainfo::{FilePriority, TorrentFile};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// How long a block request stays "in flight" without a response before the
/// lease expires and the block becomes requestable again. Covers peers that
/// choke, disconnect, or stall with requests outstanding.
pub const BLOCK_LEASE_TIMEOUT: Duration = Duration::from_secs(90);

/// Tracks piece availability across peers and our own download progress.
#[derive(Debug, Default)]
pub struct PieceTracker {
    /// Number of pieces in the torrent.
    piece_count: u32,
    /// Pieces we already have (index -> true).
    have: Vec<bool>,
    /// Pieces currently requested/in-flight (index -> true).
    requested: Vec<bool>,
    /// Per-peer bitfields as packed bits: peer_id -> pieces the peer has.
    ///
    /// Packed, not one byte per piece: 200 peers on a 1M-piece torrent would
    /// otherwise cost 200 MB just for availability.
    peer_pieces: HashMap<[u8; 20], Vec<u8>>,
    /// Cached count of peers advertising each piece, so rarest-first selection
    /// does not rescan every peer bitfield for every candidate piece.
    peer_counts: Vec<u32>,
    /// Cached number of pieces advertised by each peer, for sparse/dense
    /// selection path choice.
    peer_piece_totals: HashMap<[u8; 20], usize>,
}

impl PieceTracker {
    pub fn new(piece_count: u32) -> Self {
        Self {
            piece_count,
            have: vec![false; piece_count as usize],
            requested: vec![false; piece_count as usize],
            peer_pieces: HashMap::new(),
            peer_counts: vec![0; piece_count as usize],
            peer_piece_totals: HashMap::new(),
        }
    }

    /// Mark a piece as downloaded.
    pub fn mark_have(&mut self, index: u32) {
        if (index as usize) < self.have.len() {
            self.have[index as usize] = true;
            self.requested[index as usize] = false;
        }
    }

    /// Clear the have flag for a piece (e.g. resume bitfield turned out to be
    /// invalid for that piece), making it eligible for download again.
    pub fn mark_not_have(&mut self, index: u32) {
        if (index as usize) < self.have.len() {
            self.have[index as usize] = false;
        }
    }

    /// Whether we hold the given piece (used to serve uploads).
    pub fn has_piece(&self, index: u32) -> bool {
        (index as usize) < self.have.len() && self.have[index as usize]
    }

    /// Mark a piece as requested (in flight).
    pub fn mark_requested(&mut self, index: u32) {
        if (index as usize) < self.requested.len() {
            self.requested[index as usize] = true;
        }
    }

    /// Clear the requested flag (e.g. on cancel or completion).
    pub fn clear_requested(&mut self, index: u32) {
        if (index as usize) < self.requested.len() {
            self.requested[index as usize] = false;
        }
    }

    fn bitfield_len(&self) -> usize {
        (self.piece_count as usize).div_ceil(8)
    }

    fn bits_have(bits: &[u8], index: u32, piece_count: u32) -> bool {
        let index = index as usize;
        if index >= piece_count as usize {
            return false;
        }
        bits.get(index / 8)
            .is_some_and(|byte| byte & (0x80 >> (index % 8)) != 0)
    }

    /// Record a peer's bitfield.
    pub fn set_peer_bitfield(&mut self, peer_id: [u8; 20], bits: &[u8]) {
        let len = self.bitfield_len();
        let mut have = vec![0u8; len];
        for (dst, src) in have.iter_mut().zip(bits.iter()) {
            *dst = *src;
        }
        let old = self.peer_pieces.remove(&peer_id);
        let mut total = 0usize;
        for index in 0..self.piece_count {
            let had = old
                .as_deref()
                .is_some_and(|old| Self::bits_have(old, index, self.piece_count));
            let has = Self::bits_have(&have, index, self.piece_count);
            if has {
                total += 1;
            }
            if had == has {
                continue;
            }
            let count = &mut self.peer_counts[index as usize];
            if has {
                *count = count.saturating_add(1);
            } else {
                *count = count.saturating_sub(1);
            }
        }
        self.peer_pieces.insert(peer_id, have);
        self.peer_piece_totals.insert(peer_id, total);
    }

    /// Record a peer's `Have` message. Returns true when this newly marked
    /// an in-range piece as available.
    pub fn set_peer_have(&mut self, peer_id: [u8; 20], index: u32) -> bool {
        if index >= self.piece_count {
            return false;
        }
        let len = self.bitfield_len();
        let newly_set = {
            let entry = self
                .peer_pieces
                .entry(peer_id)
                .or_insert_with(|| vec![0u8; len]);
            let mask = 0x80 >> (index % 8);
            let byte = &mut entry[index as usize / 8];
            if *byte & mask != 0 {
                false
            } else {
                *byte |= mask;
                true
            }
        };
        if newly_set {
            let count = &mut self.peer_counts[index as usize];
            *count = count.saturating_add(1);
            *self.peer_piece_totals.entry(peer_id).or_insert(0) += 1;
        }
        newly_set
    }

    /// Number of pieces this peer advertised.
    pub fn peer_piece_count(&self, peer: &[u8; 20]) -> usize {
        self.peer_piece_totals.get(peer).copied().unwrap_or(0)
    }

    /// Count how many peers have a given piece.
    pub fn peer_count_for(&self, index: u32) -> usize {
        self.peer_counts.get(index as usize).copied().unwrap_or(0) as usize
    }

    /// Forget a peer's availability when its task exits.
    pub fn remove_peer(&mut self, peer: &[u8; 20]) {
        self.peer_piece_totals.remove(peer);
        let Some(bits) = self.peer_pieces.remove(peer) else {
            return;
        };
        for index in 0..self.piece_count {
            if Self::bits_have(&bits, index, self.piece_count) {
                let count = &mut self.peer_counts[index as usize];
                *count = count.saturating_sub(1);
            }
        }
    }

    /// Whether this specific peer advertised the piece.
    pub fn peer_has_piece(&self, peer: &[u8; 20], index: u32) -> bool {
        self.peer_pieces
            .get(peer)
            .is_some_and(|bits| Self::bits_have(bits, index, self.piece_count))
    }

    /// Whether any other peer advertised the piece.
    pub fn another_peer_has_piece(&self, peer: &[u8; 20], index: u32) -> bool {
        let own = usize::from(self.peer_has_piece(peer, index));
        self.peer_count_for(index) > own
    }

    pub fn piece_count(&self) -> u32 {
        self.piece_count
    }

    pub fn is_requested(&self, index: u32) -> bool {
        (index as usize) < self.requested.len() && self.requested[index as usize]
    }

    /// Whether all pieces are downloaded.
    pub fn is_complete(&self) -> bool {
        self.have.iter().all(|&h| h)
    }

    /// Number of pieces remaining.
    pub fn remaining(&self) -> usize {
        self.have.iter().filter(|&&h| !h).count()
    }

    /// Number of pieces downloaded.
    pub fn have_count(&self) -> usize {
        self.have.iter().filter(|&&h| h).count()
    }

    /// Total bytes of all downloaded pieces, summing each piece's actual length
    /// (the last piece is typically shorter than `piece_length`).
    pub fn have_bytes(&self, piece_len: &dyn Fn(u32) -> u64) -> u64 {
        let mut total = 0u64;
        for (i, &h) in self.have.iter().enumerate() {
            if h {
                total = total.saturating_add(piece_len(i as u32));
            }
        }
        total
    }

    /// Serialize the `have` bitfield to bytes (one bit per piece, MSB-first).
    pub fn serialize_have_bitfield(&self) -> Vec<u8> {
        let mut bytes = vec![0u8; self.have.len().div_ceil(8)];
        for (i, &h) in self.have.iter().enumerate() {
            if h {
                bytes[i / 8] |= 0x80 >> (i % 8);
            }
        }
        bytes
    }

    /// Load a `have` bitfield from bytes.
    pub fn load_have_bitfield(&mut self, bytes: &[u8]) {
        for (i, byte) in bytes.iter().enumerate() {
            for bit in 0..8 {
                let idx = i * 8 + bit;
                if idx < self.have.len() && (byte & (0x80 >> bit)) != 0 {
                    self.have[idx] = true;
                }
            }
        }
    }
}

/// A block currently requested from one peer task.
#[derive(Debug, Clone, Copy)]
struct BlockLease {
    begin: u32,
    length: u32,
    /// The scheduler task id, never the remote's self-reported peer id.
    owner: [u8; 20],
    leased_at: Instant,
    /// A block that arrived is held in that task's assembler. It must keep its
    /// lease (so it is not re-requested) but no longer counts as in flight.
    received: bool,
}

/// One task's ownership of a partially assembled piece.
#[derive(Debug, Clone, Copy)]
struct PieceOwner {
    task: [u8; 20],
    /// Last time a block for this piece was accepted into the owner's
    /// assembler. An owner that stops making progress is reclaimed.
    last_progress: Instant,
    /// When this piece was first leased. A peer that drips one block just
    /// inside the stall window would otherwise keep resetting `last_progress`
    /// and hold the piece forever, so a hard deadline reclaims it regardless.
    first_leased: Instant,
    /// The owner sent `Choke` while still holding a partial piece and was the
    /// only known source. If another peer advertises the piece later, the
    /// piece can be handed off without waiting for the stall timeout. Cleared
    /// on `Unchoke` or accepted progress.
    choked: bool,
}

/// Per-piece view of a per-file selection. A piece is wanted when at least one
/// selected file owns bytes in it. `selected_bytes` counts only bytes that
/// belong to selected files, so progress ignores skipped files even when a
/// shared piece contains their data.
#[derive(Debug, Clone)]
pub struct PieceSelection {
    wanted: Vec<bool>,
    priority: Vec<u8>,
    selected_bytes: Vec<u64>,
    selected_total: u64,
}

impl PieceSelection {
    pub fn new(
        files: &[TorrentFile],
        piece_length: u64,
        piece_count: u32,
        priorities: &[FilePriority],
    ) -> Option<Self> {
        if piece_length == 0
            || piece_count == 0
            || files.len() != priorities.len()
            || !priorities.iter().any(|priority| priority.is_selected())
        {
            return None;
        }
        let declared_total = piece_length.checked_mul(u64::from(piece_count))?;
        let count = piece_count as usize;
        let mut wanted = vec![false; count];
        let mut priority = vec![0u8; count];
        let mut selected_bytes = vec![0u64; count];
        let mut selected_total = 0u64;
        let mut offset = 0u64;
        for (file, file_priority) in files.iter().zip(priorities) {
            let start = offset;
            let end = start.checked_add(file.length)?;
            offset = end;
            if end > declared_total {
                return None;
            }
            if !file_priority.is_selected() || file.length == 0 {
                continue;
            }
            selected_total = selected_total.checked_add(file.length)?;
            let first = start / piece_length;
            let last = (end - 1) / piece_length;
            for piece in first..=last {
                let index = piece as usize;
                let piece_start = piece.checked_mul(piece_length)?;
                let piece_end = piece_start.checked_add(piece_length)?;
                let overlap_start = piece_start.max(start);
                let overlap_end = piece_end.min(end);
                if overlap_end > overlap_start {
                    selected_bytes[index] =
                        selected_bytes[index].checked_add(overlap_end - overlap_start)?;
                    wanted[index] = true;
                    priority[index] = priority[index].max(file_priority.rank());
                }
            }
        }
        if selected_total == 0 {
            return None;
        }
        Some(Self {
            wanted,
            priority,
            selected_bytes,
            selected_total,
        })
    }

    pub fn wanted(&self, index: u32) -> bool {
        self.wanted.get(index as usize).copied().unwrap_or(false)
    }

    pub fn priority(&self, index: u32) -> u8 {
        self.priority.get(index as usize).copied().unwrap_or(0)
    }

    pub fn selected_total(&self) -> u64 {
        self.selected_total
    }

    pub fn selected_bytes_for_piece(&self, index: u32) -> u64 {
        self.selected_bytes
            .get(index as usize)
            .copied()
            .unwrap_or(0)
    }

    pub fn selected_bytes_done(&self, tracker: &PieceTracker) -> u64 {
        (0..self.wanted.len())
            .filter(|&index| self.wanted[index] && tracker.has_piece(index as u32))
            .map(|index| self.selected_bytes[index])
            .sum()
    }

    pub fn all_wanted_complete(&self, tracker: &PieceTracker) -> bool {
        (0..self.wanted.len()).all(|index| !self.wanted[index] || tracker.has_piece(index as u32))
    }

    pub fn selected_remaining(&self, tracker: &PieceTracker) -> u64 {
        self.selected_total
            .saturating_sub(self.selected_bytes_done(tracker))
    }
}

/// Shared scheduler state, coordinated across per-peer tasks.
#[derive(Debug)]
pub struct SchedulerState {
    pub tracker: PieceTracker,
    /// Block size for requests (16 KiB).
    pub block_size: u32,
    /// Maximum blocks in flight per peer (pipelining).
    pub max_pipelined_blocks: usize,
    /// Endgame threshold: when this many pieces remain, request from all peers.
    pub endgame_threshold: usize,
    /// Request pieces in ascending index order instead of rarest-first.
    pub sequential: bool,
    /// Optional per-file selection. `None` means every piece is wanted.
    selection: Option<PieceSelection>,
    /// Blocks currently in flight, keyed by piece index. Each lease expires
    /// after `BLOCK_LEASE_TIMEOUT` so a block lost to a choked, disconnected,
    /// or stalled peer is automatically re-requestable.
    requested_blocks: HashMap<u32, Vec<BlockLease>>,
    /// The task assembling each partially downloaded piece.
    ///
    /// Piece blocks live in that task's local assembler, so exactly one task
    /// may own a piece. Leasing blocks of one piece to two tasks would leave
    /// each assembler with a subset and the piece would never complete.
    piece_owner: HashMap<u32, PieceOwner>,
    /// Whether each piece currently has an owner, for O(1) selection checks.
    owned_pieces: Vec<bool>,
    /// Pieces reclaimed from a stalled owner. The owning task drains its own
    /// entries so it drops the local assembler and releases the assembly
    /// budget; otherwise a choked peer could pin both forever.
    reclaimed: Vec<(u32, [u8; 20])>,
    /// (piece, peer) pairs a peer stalled, with the time it may retry them.
    stalled: HashMap<(u32, [u8; 20]), Instant>,
    pub(crate) writing_pieces: std::collections::HashSet<u32>,
    /// Bytes currently held by per-peer piece assemblers across all peer
    /// tasks. Piece data is only verified once the whole piece arrives, so an
    /// attacker could otherwise make every peer task hold a maximum-size
    /// partial piece at the same time.
    assembling_bytes: usize,
    /// Full piece length committed by every active assembler. Reserving the
    /// entire piece when its first block is accepted guarantees the remaining
    /// blocks always fit in the accepted-byte budget, so saturation cannot
    /// strand incomplete pieces.
    committed_assembler_bytes: usize,
    assembling_limit: usize,
    /// Monotonic version incremented whenever work may have become available
    /// for an idle peer task, such as a released lease, an exited owner or a
    /// newly advertised piece. Peer tasks wait on this instead of only polling
    /// at the end of their receive timeout.
    work: watch::Sender<u64>,
}

/// Aggregate in-flight assembly budget shared by every peer task.
pub const MAX_ASSEMBLING_BYTES: usize = 64 * 1024 * 1024;

/// An owned piece that accepts no block for this long is reclaimed from its
/// task, so a choking or silent peer cannot pin it indefinitely.
pub const PIECE_STALL_TIMEOUT: Duration = Duration::from_secs(180);
/// Absolute cap on how long one task may hold a piece, even while dribbling
/// blocks. Without it a slow-loris peer resets `last_progress` forever.
pub const PIECE_HARD_DEADLINE: Duration = Duration::from_secs(900);
/// A peer that stalled a piece is not offered it again for this long.
const PIECE_STALL_COOLDOWN: Duration = Duration::from_secs(60);

impl SchedulerState {
    pub fn new(piece_count: u32) -> Self {
        Self {
            tracker: PieceTracker::new(piece_count),
            block_size: 16 * 1024,
            max_pipelined_blocks: 5,
            endgame_threshold: 3,
            sequential: false,
            selection: None,
            requested_blocks: HashMap::new(),
            piece_owner: HashMap::new(),
            owned_pieces: vec![false; piece_count as usize],
            reclaimed: Vec::new(),
            stalled: HashMap::new(),
            writing_pieces: std::collections::HashSet::new(),
            assembling_bytes: 0,
            committed_assembler_bytes: 0,
            assembling_limit: MAX_ASSEMBLING_BYTES,
            work: watch::channel(0).0,
        }
    }

    /// Subscribe to scheduler work-availability changes.
    pub fn subscribe_work(&self) -> watch::Receiver<u64> {
        self.work.subscribe()
    }

    pub(crate) fn signal_work(&self) {
        self.work
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    pub fn set_selection(&mut self, selection: PieceSelection) {
        self.selection = Some(selection);
    }

    pub fn selection(&self) -> Option<&PieceSelection> {
        self.selection.as_ref()
    }

    fn insert_piece_owner(&mut self, piece: u32, owner: PieceOwner) {
        if let Some(owned) = self.owned_pieces.get_mut(piece as usize) {
            *owned = true;
        }
        self.piece_owner.insert(piece, owner);
    }

    fn remove_piece_owner(&mut self, piece: u32) {
        self.piece_owner.remove(&piece);
        if let Some(owned) = self.owned_pieces.get_mut(piece as usize) {
            *owned = false;
        }
    }

    fn is_wanted(&self, index: u32) -> bool {
        self.selection
            .as_ref()
            .is_none_or(|selection| selection.wanted(index))
    }

    fn piece_priority(&self, index: u32) -> u8 {
        self.selection
            .as_ref()
            .map_or(0, |selection| selection.priority(index))
    }

    /// Whether every wanted piece is present. Downloads finish with skipped
    /// files still absent.
    pub fn all_wanted_complete(&self) -> bool {
        match &self.selection {
            Some(selection) => selection.all_wanted_complete(&self.tracker),
            None => self.tracker.is_complete(),
        }
    }

    pub fn selected_bytes_done(&self) -> u64 {
        self.selection
            .as_ref()
            .map_or(0, |selection| selection.selected_bytes_done(&self.tracker))
    }

    pub fn selected_bytes_total(&self) -> u64 {
        self.selection
            .as_ref()
            .map_or(0, |selection| selection.selected_total())
    }

    pub fn selected_bytes_for_piece(&self, index: u32) -> u64 {
        self.selection
            .as_ref()
            .map_or(0, |selection| selection.selected_bytes_for_piece(index))
    }

    /// Bytes still needed from the selected files, used by progress and the
    /// tracker `left` value. A wanted piece counts only its selected bytes.
    pub fn selected_remaining_bytes(&self, piece_len: &dyn Fn(u32) -> u64) -> u64 {
        match &self.selection {
            Some(selection) => selection.selected_remaining(&self.tracker),
            None => (0..self.tracker.piece_count())
                .filter(|&index| !self.tracker.has_piece(index))
                .map(piece_len)
                .sum(),
        }
    }

    /// Full bytes needed on disk for every wanted piece that is still absent.
    /// A shared piece is written in full, so the disk check must use this
    /// value, not the selected-byte count.
    pub fn wanted_remaining_bytes(&self, piece_len: &dyn Fn(u32) -> u64) -> u64 {
        (0..self.tracker.piece_count())
            .filter(|&index| self.is_wanted(index) && !self.tracker.has_piece(index))
            .map(piece_len)
            .sum()
    }

    fn wanted_remaining_pieces(&self) -> usize {
        (0..self.tracker.piece_count())
            .filter(|&index| self.is_wanted(index) && !self.tracker.has_piece(index))
            .count()
    }

    /// Whether a new partial piece of this length fits in the committed
    /// assembly budget.
    pub fn can_reserve_assembler_capacity(&self, piece_len: u64) -> bool {
        self.committed_assembler_bytes
            .saturating_add(piece_len as usize)
            <= self.assembling_limit
    }

    /// Commit full-piece capacity when a new partial piece starts.
    pub fn reserve_assembler_capacity(&mut self, piece_len: u64) -> bool {
        let piece_len = piece_len as usize;
        if !self.can_reserve_assembler_capacity(piece_len as u64) {
            return false;
        }
        self.committed_assembler_bytes += piece_len;
        true
    }

    /// Release the committed capacity of a dropped partial piece.
    pub fn release_assembler_capacity(&mut self, piece_len: u64) {
        let piece_len = piece_len as usize;
        if piece_len == 0 {
            return;
        }
        self.committed_assembler_bytes = self.committed_assembler_bytes.saturating_sub(piece_len);
        self.signal_work();
    }

    /// Charge bytes actually retained by an accepted block.
    pub fn reserve_assembler(&mut self, bytes: u64) -> bool {
        let bytes = bytes as usize;
        let next = self.assembling_bytes.saturating_add(bytes);
        if next > self.assembling_limit || next > self.committed_assembler_bytes {
            return false;
        }
        self.assembling_bytes = next;
        true
    }

    /// Release bytes charged for a rejected or discarded block.
    pub fn release_assembler(&mut self, bytes: u64) {
        self.assembling_bytes = self.assembling_bytes.saturating_sub(bytes as usize);
    }

    #[cfg(test)]
    pub(crate) fn set_assembling_limit(&mut self, limit: usize) {
        self.assembling_limit = limit;
    }

    #[cfg(test)]
    pub(crate) fn expire_piece_owner_for_test(&mut self, piece: u32) {
        if let Some(owner) = self.piece_owner.get_mut(&piece) {
            owner.last_progress = Instant::now() - PIECE_STALL_TIMEOUT - Duration::from_secs(1);
        }
    }

    /// Whether endgame mode is active (few wanted pieces remain).
    pub fn in_endgame(&self) -> bool {
        self.wanted_remaining_pieces() <= self.endgame_threshold
    }

    /// Drop expired leases and unmark their pieces so they can be re-picked.
    fn purge_expired_leases(&mut self) {
        let now = Instant::now();
        let mut released_pieces: Vec<u32> = Vec::new();
        let mut lease_expired = false;
        for (piece, leases) in self.requested_blocks.iter_mut() {
            let before = leases.len();
            leases.retain(|lease| {
                // A received block is in the owner's assembler and must keep
                // its lease so it is never re-requested. Only a block that
                // never arrived becomes requestable again.
                lease.received || now.duration_since(lease.leased_at) < BLOCK_LEASE_TIMEOUT
            });
            if leases.len() < before {
                lease_expired = true;
            }
            if leases.is_empty() {
                released_pieces.push(*piece);
            }
        }
        self.requested_blocks.retain(|_, leases| !leases.is_empty());
        let released_work = !released_pieces.is_empty();
        for piece in released_pieces {
            self.remove_piece_owner(piece);
            self.tracker.clear_requested(piece);
        }

        // A received block keeps its lease forever, which is correct for
        // avoiding re-requests but lets a peer that delivers one block and
        // then chokes pin the piece to its task. Reclaim pieces with no
        // accepted block for the stall window, a choked piece another peer
        // now advertises, or a piece past the hard deadline. Cool the peer
        // down so it is not immediately handed the same piece again.
        let stalled: Vec<(u32, [u8; 20])> = self
            .piece_owner
            .iter()
            .filter(|(piece, owner)| {
                now.duration_since(owner.last_progress) >= PIECE_STALL_TIMEOUT
                    || now.duration_since(owner.first_leased) >= PIECE_HARD_DEADLINE
                    || (owner.choked && self.tracker.another_peer_has_piece(&owner.task, **piece))
            })
            .map(|(piece, owner)| (*piece, owner.task))
            .collect();
        let stalled_work = !stalled.is_empty();
        for (piece, task) in stalled {
            self.remove_piece_owner(piece);
            self.requested_blocks.remove(&piece);
            self.tracker.clear_requested(piece);
            self.reclaimed.push((piece, task));
            self.stalled
                .insert((piece, task), now + PIECE_STALL_COOLDOWN);
            tracing::debug!(piece, "Reclaiming an unavailable piece from its peer task");
        }
        let stalled_before = self.stalled.len();
        self.stalled.retain(|_, until| *until > now);
        let cooldown_expired = self.stalled.len() < stalled_before;
        if released_work || stalled_work || lease_expired || cooldown_expired {
            self.signal_work();
        }
    }

    /// Visit advertised piece indices in ascending order until `visit` returns
    /// false.
    fn for_each_peer_piece(bits: &[u8], piece_count: u32, mut visit: impl FnMut(u32) -> bool) {
        for (byte_index, &byte) in bits.iter().enumerate() {
            let mut remaining = byte;
            while remaining != 0 {
                let bit = remaining.leading_zeros() as usize;
                remaining &= !(0x80 >> bit);
                let index = byte_index * 8 + bit;
                if index >= piece_count as usize {
                    return;
                }
                if !visit(index as u32) {
                    return;
                }
            }
        }
    }

    fn consider_available(&self, index: u32, best: &mut Option<(u8, usize, u32)>) {
        let count = self.tracker.peer_count_for(index);
        if count == 0 {
            return;
        }
        let priority = self.piece_priority(index);
        match *best {
            None => *best = Some((priority, count, index)),
            Some((best_priority, best_count, _))
                if priority > best_priority
                    || (priority == best_priority && count < best_count) =>
            {
                *best = Some((priority, count, index))
            }
            _ => {}
        }
    }

    /// Pick a piece this peer can make progress on.
    ///
    /// Prefer a piece the peer already owns, so its assembler can finish.
    /// Otherwise choose the rarest unowned, unrequested piece this peer
    /// advertised. Never lease a block of a piece the calling peer did not
    /// advertise: a well-behaved peer would ignore it and the block would be
    /// stuck until its lease expired.
    fn select_piece(&self, peer: &[u8; 20]) -> Option<u32> {
        let mut owned: Option<(usize, u32)> = None;
        for (index, owner) in &self.piece_owner {
            if owner.task != *peer || self.tracker.has_piece(*index) || !self.is_wanted(*index) {
                continue;
            }
            let count = self.tracker.peer_count_for(*index);
            if owned.is_none_or(|(best, _)| count < best) {
                owned = Some((count, *index));
            }
        }
        if let Some((_, index)) = owned {
            return Some(index);
        }

        let peer_bits = self.tracker.peer_pieces.get(peer)?;
        let piece_count = self.tracker.piece_count();
        let peer_has_count = self.tracker.peer_piece_count(peer);
        if peer_has_count == 0 {
            return None;
        }
        let now = Instant::now();
        let has_stalled = !self.stalled.is_empty();
        let available = |index: u32| {
            let byte = peer_bits.get(index as usize / 8);
            if byte.is_none_or(|byte| byte & (0x80 >> (index % 8)) == 0) {
                return false;
            }
            !self.tracker.has_piece(index)
                && !self.tracker.is_requested(index)
                && !self
                    .owned_pieces
                    .get(index as usize)
                    .copied()
                    .unwrap_or(false)
                && self.is_wanted(index)
                && (!has_stalled
                    || self
                        .stalled
                        .get(&(index, *peer))
                        .is_none_or(|until| *until <= now))
        };

        if self.sequential {
            let mut found = None;
            Self::for_each_peer_piece(peer_bits, piece_count, |index| {
                if available(index) {
                    found = Some(index);
                    false
                } else {
                    true
                }
            });
            return found;
        }

        let mut best: Option<(u8, usize, u32)> = None;
        if peer_has_count.saturating_mul(4) < piece_count as usize {
            Self::for_each_peer_piece(peer_bits, piece_count, |index| {
                if available(index) {
                    self.consider_available(index, &mut best);
                }
                true
            });
        } else {
            for index in 0..piece_count {
                if available(index) {
                    self.consider_available(index, &mut best);
                }
            }
        }
        best.map(|(_, _, index)| index)
    }

    /// Select the next block to request: (piece, begin, length).
    ///
    /// Picks a piece this peer can serve, then the next unrequested block
    /// within that piece. `piece_len` maps a piece index to its byte length.
    /// Returns `None` when no block is available.
    pub fn next_block(
        &mut self,
        piece_len: &dyn Fn(u32) -> u64,
        peer: [u8; 20],
    ) -> Option<(u32, u32, u32)> {
        self.purge_expired_leases();
        let piece = self.select_piece(&peer)?;
        let owned = self
            .owned_pieces
            .get(piece as usize)
            .copied()
            .unwrap_or(false);
        let len = piece_len(piece);
        if !owned && !self.can_reserve_assembler_capacity(len) {
            return None;
        }
        if !owned {
            self.insert_piece_owner(
                piece,
                PieceOwner {
                    task: peer,
                    last_progress: Instant::now(),
                    first_leased: Instant::now(),
                    choked: false,
                },
            );
        }
        let block_size = self.block_size as u64;
        let total_blocks = len.div_ceil(block_size);
        let requested = self.requested_blocks.entry(piece).or_default();
        for block in 0..total_blocks {
            let begin = (block * block_size) as u32;
            if requested.iter().any(|lease| lease.begin == begin) {
                continue;
            }
            let block_len = (len - block * block_size).min(block_size) as u32;
            requested.push(BlockLease {
                begin,
                length: block_len,
                owner: peer,
                leased_at: Instant::now(),
                received: false,
            });
            self.tracker.mark_requested(piece);
            return Some((piece, begin, block_len));
        }
        // All blocks of this piece are already leased or received.
        self.tracker.mark_requested(piece);
        None
    }

    /// Mark that a leased block actually arrived and is held by the owner.
    pub fn mark_received(&mut self, piece: u32, begin: u32, peer: [u8; 20]) -> bool {
        if let Some(leases) = self.requested_blocks.get_mut(&piece) {
            if let Some(lease) = leases
                .iter_mut()
                .find(|lease| lease.begin == begin && lease.owner == peer)
            {
                lease.received = true;
                if let Some(owner) = self.piece_owner.get_mut(&piece) {
                    owner.last_progress = Instant::now();
                    owner.choked = false;
                }
                return true;
            }
        }
        false
    }

    /// Unreceived blocks leased to one task, i.e. its real pipeline depth.
    pub fn outstanding_for(&self, peer: [u8; 20]) -> usize {
        self.requested_blocks
            .values()
            .flatten()
            .filter(|lease| lease.owner == peer && !lease.received)
            .count()
    }

    /// Expire stale leases, then return this task's real pipeline depth and
    /// any of its pieces the scheduler reclaimed from a stall.
    pub fn refresh_outstanding(&mut self, peer: [u8; 20]) -> (usize, Vec<u32>) {
        self.purge_expired_leases();
        let reclaimed: Vec<u32> = self
            .reclaimed
            .iter()
            .filter(|(_, task)| *task == peer)
            .map(|(piece, _)| *piece)
            .collect();
        self.reclaimed.retain(|(_, task)| *task != peer);
        (self.outstanding_for(peer), reclaimed)
    }

    /// Release unreceived block leases owned by one peer, for example when it
    /// chokes us. A completely unreceived piece is released back to the
    /// scheduler immediately. A partially received piece keeps its received
    /// leases and owner when the choking peer is the only known source, so its
    /// assembler can resume after an Unchoke. When another peer advertises the
    /// piece, ownership is handed off immediately instead of waiting for the
    /// stall timeout; the former owner drains its reclaimed assembler and
    /// releases its assembly budget.
    pub fn release_in_flight(&mut self, peer: [u8; 20]) {
        let mut released_pieces = Vec::new();
        let mut reclaimed_pieces = Vec::new();
        for (piece, leases) in self.requested_blocks.iter_mut() {
            leases.retain(|lease| lease.owner != peer || lease.received);
            if leases.is_empty() {
                released_pieces.push(*piece);
            } else if self
                .piece_owner
                .get(piece)
                .is_some_and(|owner| owner.task == peer)
            {
                if self.tracker.another_peer_has_piece(&peer, *piece) {
                    reclaimed_pieces.push(*piece);
                } else if let Some(owner) = self.piece_owner.get_mut(piece) {
                    owner.choked = true;
                }
            }
        }
        let work_changed = !released_pieces.is_empty() || !reclaimed_pieces.is_empty();
        for piece in released_pieces {
            self.requested_blocks.remove(&piece);
            if self
                .piece_owner
                .get(&piece)
                .is_some_and(|owner| owner.task == peer)
            {
                self.remove_piece_owner(piece);
            }
            self.tracker.clear_requested(piece);
        }
        let now = Instant::now();
        for piece in reclaimed_pieces {
            self.requested_blocks.remove(&piece);
            self.remove_piece_owner(piece);
            self.tracker.clear_requested(piece);
            self.reclaimed.push((piece, peer));
            self.stalled
                .insert((piece, peer), now + PIECE_STALL_COOLDOWN);
            tracing::debug!(piece, "Handing a choked partial piece to another peer task");
        }
        if work_changed {
            self.signal_work();
        }
    }

    /// Clear the choked marker after a peer unchokes us. Its partial pieces
    /// remain owned until completion, stall timeout or task exit.
    pub fn mark_owner_unchoked(&mut self, peer: [u8; 20]) {
        for owner in self.piece_owner.values_mut() {
            if owner.task == peer {
                owner.choked = false;
            }
        }
    }

    /// Release every piece a task was assembling, making its blocks requestable
    /// by another task. Called when the task exits.
    pub fn release_owned(&mut self, peer: [u8; 20]) {
        self.tracker.remove_peer(&peer);
        self.reclaimed.retain(|(_, task)| *task != peer);
        self.stalled.retain(|(_, task), _| *task != peer);
        let owned: Vec<u32> = self
            .piece_owner
            .iter()
            .filter(|(_, owner)| owner.task == peer)
            .map(|(piece, _)| *piece)
            .collect();
        let work_changed = !owned.is_empty();
        for piece in owned {
            self.requested_blocks.remove(&piece);
            self.remove_piece_owner(piece);
            self.tracker.clear_requested(piece);
        }
        if work_changed {
            self.signal_work();
        }
    }

    /// Drop all tracking for one piece so it can be fetched again after a
    /// verification or disk-write failure.
    pub fn clear_piece(&mut self, piece: u32, task: [u8; 20]) {
        if self
            .piece_owner
            .get(&piece)
            .is_none_or(|owner| owner.task != task)
        {
            return;
        }
        self.requested_blocks.remove(&piece);
        self.remove_piece_owner(piece);
        self.tracker.clear_requested(piece);
        self.stalled.retain(|(index, _), _| *index != piece);
        self.signal_work();
    }

    /// Mark a block as no longer in flight (e.g. on cancel).
    pub fn clear_block(&mut self, piece: u32, begin: u32, peer: [u8; 20]) {
        let mut work_changed = false;
        let mut remove_piece = false;
        if let Some(leases) = self.requested_blocks.get_mut(&piece) {
            // A received block is already in the owner's assembler. A remote
            // Cancel must not orphan it or let another task re-lease the
            // piece while that data is still held.
            let before = leases.len();
            leases.retain(|lease| lease.begin != begin || lease.owner != peer || lease.received);
            work_changed = leases.len() < before;
            remove_piece = leases.is_empty();
        }
        if remove_piece {
            self.requested_blocks.remove(&piece);
            self.remove_piece_owner(piece);
            self.tracker.clear_requested(piece);
        }
        if work_changed {
            self.signal_work();
        }
    }

    /// Length of a block currently leased to `peer`, if any.
    ///
    /// The owner check is the security boundary: a peer may only satisfy a
    /// block it was actually asked for, with the exact length requested.
    pub fn requested_block_length(&self, piece: u32, begin: u32, peer: [u8; 20]) -> Option<u32> {
        self.requested_blocks.get(&piece).and_then(|leases| {
            leases
                .iter()
                .find(|lease| lease.begin == begin && lease.owner == peer)
                .map(|lease| lease.length)
        })
    }

    /// Mark a piece as fully downloaded, clearing any in-flight block tracking
    /// for it so `requested_blocks` does not leak stale offsets.
    pub fn mark_have(&mut self, index: u32) {
        let was_have = self.tracker.has_piece(index);
        self.tracker.mark_have(index);
        self.requested_blocks.remove(&index);
        self.remove_piece_owner(index);
        self.stalled.retain(|(piece, _), _| *piece != index);
        if !was_have {
            self.signal_work();
        }
    }

    /// Whether the piece is already on disk.
    pub fn has_piece(&self, index: u32) -> bool {
        self.tracker.has_piece(index)
    }

    /// Undo a provisional `mark_have` when the disk write fails.
    pub fn mark_not_have(&mut self, index: u32) {
        let was_have = self.tracker.has_piece(index);
        self.tracker.mark_not_have(index);
        if was_have {
            self.signal_work();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assembler_capacity_blocks_new_pieces_until_capacity_is_released() {
        let mut state = SchedulerState::new(3);
        state.set_assembling_limit(64 * 1024);
        let len = |_: u32| 32 * 1024u64;
        let peers = [[1u8; 20], [2u8; 20], [3u8; 20]];
        for peer in peers {
            for index in 0..3 {
                state.tracker.set_peer_have(peer, index);
            }
        }
        let work = state.subscribe_work();
        assert_eq!(state.next_block(&len, peers[0]).unwrap().0, 0);
        assert!(state.reserve_assembler_capacity(32 * 1024));
        assert_eq!(state.next_block(&len, peers[1]).unwrap().0, 1);
        assert!(state.reserve_assembler_capacity(32 * 1024));

        assert_eq!(state.next_block(&len, peers[2]), None);
        let (owned_piece, owned_begin, _) = state.next_block(&len, peers[0]).unwrap();
        assert_eq!(owned_piece, 0);
        assert_eq!(owned_begin, 16 * 1024);

        state.release_assembler_capacity(32 * 1024);
        assert!(work.has_changed().unwrap());
        assert_eq!(state.next_block(&len, peers[2]).unwrap().0, 2);
    }

    #[test]
    fn test_bitfield_merge() {
        let mut tracker = PieceTracker::new(16);
        // Peer A has pieces 0 and 1 (bits 0x80, 0x40 in first byte).
        tracker.set_peer_bitfield([1u8; 20], &[0xC0, 0x00]);
        assert_eq!(tracker.peer_count_for(0), 1);
        assert_eq!(tracker.peer_count_for(1), 1);
        assert_eq!(tracker.peer_count_for(2), 0);
    }

    #[test]
    fn availability_counts_stay_in_sync_with_peer_updates() {
        let mut tracker = PieceTracker::new(4);
        let first = [1u8; 20];
        let second = [2u8; 20];
        tracker.set_peer_bitfield(first, &[0xC0]);
        tracker.set_peer_bitfield(second, &[0x60]);
        assert_eq!(tracker.peer_count_for(0), 1);
        assert_eq!(tracker.peer_count_for(1), 2);
        assert_eq!(tracker.peer_count_for(2), 1);
        assert_eq!(tracker.peer_count_for(3), 0);
        assert_eq!(tracker.peer_piece_count(&first), 2);
        assert_eq!(tracker.peer_piece_count(&second), 2);

        assert!(tracker.set_peer_have(first, 2));
        assert!(!tracker.set_peer_have(first, 2));
        assert!(!tracker.set_peer_have(first, 4));
        assert_eq!(tracker.peer_count_for(2), 2);
        assert_eq!(tracker.peer_piece_count(&first), 3);

        tracker.set_peer_bitfield(first, &[0x80]);
        assert_eq!(tracker.peer_count_for(0), 1);
        assert_eq!(tracker.peer_count_for(1), 1);
        assert_eq!(tracker.peer_count_for(2), 1);
        assert_eq!(tracker.peer_piece_count(&first), 1);
        tracker.set_peer_bitfield(second, &[0x60]);
        assert_eq!(tracker.peer_count_for(1), 1);
        assert_eq!(tracker.peer_count_for(2), 1);
        assert_eq!(tracker.peer_piece_count(&second), 2);

        tracker.remove_peer(&second);
        tracker.remove_peer(&second);
        assert_eq!(tracker.peer_piece_count(&second), 0);
        assert_eq!(tracker.peer_count_for(0), 1);
        assert_eq!(tracker.peer_count_for(1), 0);
        assert_eq!(tracker.peer_count_for(2), 0);
        assert_eq!(tracker.peer_count_for(3), 0);
        assert_eq!(tracker.peer_count_for(99), 0);
    }

    #[test]
    fn availability_cache_handles_bounds_and_other_peer_lookup() {
        let mut empty = PieceTracker::new(0);
        assert_eq!(empty.peer_count_for(0), 0);
        empty.set_peer_bitfield([1u8; 20], &[0xFF]);
        empty.remove_peer(&[1u8; 20]);
        assert_eq!(empty.peer_count_for(0), 0);

        let default = PieceTracker::default();
        assert_eq!(default.peer_count_for(0), 0);

        let mut tracker = PieceTracker::new(10);
        let first = [1u8; 20];
        let second = [2u8; 20];
        tracker.set_peer_bitfield(first, &[0xC0, 0x40]);
        assert_eq!(tracker.peer_count_for(0), 1);
        assert_eq!(tracker.peer_count_for(1), 1);
        assert_eq!(tracker.peer_count_for(9), 1);
        assert_eq!(tracker.peer_count_for(10), 0);
        assert_eq!(tracker.peer_piece_count(&first), 3);
        assert!(!tracker.another_peer_has_piece(&first, 0));

        tracker.set_peer_bitfield(second, &[0x80]);
        assert_eq!(tracker.peer_piece_count(&second), 1);
        assert!(tracker.another_peer_has_piece(&first, 0));
        assert!(!tracker.another_peer_has_piece(&first, 1));
        assert!(tracker.another_peer_has_piece(&second, 0));
        assert!(tracker.another_peer_has_piece(&second, 1));
        assert!(!tracker.another_peer_has_piece(&second, 2));
    }

    #[test]
    fn test_rarest_first() {
        let mut state = SchedulerState::new(4);
        // Peer A has pieces 0,1,2,3 (all).
        state.tracker.set_peer_bitfield([1u8; 20], &[0xF0]);
        // Peer B has pieces 0,1,2 but not 3.
        state.tracker.set_peer_bitfield([2u8; 20], &[0xE0]);
        // Piece 3 is rarest (1 peer) vs pieces 0,1,2 (2 peers).
        assert_eq!(state.select_piece(&[1u8; 20]), Some(3));
    }

    #[test]
    fn sequential_selection_requests_pieces_in_order() {
        let mut state = SchedulerState::new(4);
        state.sequential = true;
        let peer = [0x77u8; 20];
        for index in 0..4 {
            state.tracker.set_peer_have(peer, index);
        }
        assert_eq!(state.select_piece(&peer), Some(0));
        state.mark_have(0);
        assert_eq!(state.select_piece(&peer), Some(1));
        state.mark_have(1);
        assert_eq!(state.select_piece(&peer), Some(2));
    }

    fn file(path: &str, length: u64) -> crate::metainfo::TorrentFile {
        crate::metainfo::TorrentFile {
            path: vec![path.into()],
            length,
            md5sum: None,
        }
    }

    #[test]
    fn piece_selection_masks_skipped_files_and_orders_priorities() {
        let files = vec![file("a", 4), file("b", 4), file("c", 4)];
        let selection = PieceSelection::new(
            &files,
            4,
            3,
            &[FilePriority::High, FilePriority::Skip, FilePriority::Low],
        )
        .unwrap();
        assert_eq!(selection.selected_total(), 8);
        assert!(selection.wanted(0));
        assert!(!selection.wanted(1));
        assert!(selection.wanted(2));
        assert_eq!(selection.priority(0), 3);
        assert_eq!(selection.selected_bytes_for_piece(0), 4);
        assert_eq!(selection.selected_bytes_for_piece(1), 0);
        let mut tracker = PieceTracker::new(3);
        tracker.mark_have(0);
        tracker.mark_have(2);
        assert!(selection.all_wanted_complete(&tracker));
        assert_eq!(selection.selected_bytes_done(&tracker), 8);
        assert!(!tracker.is_complete(), "the skipped piece is still absent");
    }

    #[test]
    fn a_piece_shared_with_a_skipped_file_is_still_needed() {
        let files = vec![file("a", 3), file("b", 5)];
        let selection =
            PieceSelection::new(&files, 4, 2, &[FilePriority::Normal, FilePriority::Skip]).unwrap();
        assert!(
            selection.wanted(0),
            "the selected file owns bytes in piece 0"
        );
        assert!(
            !selection.wanted(1),
            "piece 1 belongs only to the skipped file"
        );
        assert_eq!(selection.selected_bytes_for_piece(0), 3);
        assert_eq!(selection.selected_total(), 3);
        let mut state = SchedulerState::new(2);
        state.set_selection(selection);
        let piece_len = |_: u32| 4;
        assert_eq!(state.selected_remaining_bytes(&piece_len), 3);
        assert_eq!(
            state.wanted_remaining_bytes(&piece_len),
            4,
            "the whole shared piece must fit on disk"
        );
    }

    #[test]
    fn high_priority_beats_a_rarer_normal_piece() {
        let files = vec![file("a", 4), file("b", 4), file("c", 4)];
        let selection = PieceSelection::new(
            &files,
            4,
            3,
            &[FilePriority::Skip, FilePriority::High, FilePriority::Normal],
        )
        .unwrap();
        let mut state = SchedulerState::new(3);
        state.set_selection(selection);
        // Peer 1 has every piece; peer 2 has only the High piece 1.
        // Piece 2 is rarer but Normal, so priority must win.
        state.tracker.set_peer_bitfield([1u8; 20], &[0xE0]);
        state.tracker.set_peer_bitfield([2u8; 20], &[0x40]);
        assert_eq!(state.select_piece(&[1u8; 20]), Some(1));
    }

    #[test]
    fn completion_ignores_skipped_pieces() {
        let files = vec![file("a", 4), file("b", 4), file("c", 4)];
        let selection = PieceSelection::new(
            &files,
            4,
            3,
            &[
                FilePriority::Normal,
                FilePriority::Skip,
                FilePriority::Normal,
            ],
        )
        .unwrap();
        let mut state = SchedulerState::new(3);
        state.set_selection(selection);
        state.tracker.mark_have(0);
        state.tracker.mark_have(2);
        assert!(state.all_wanted_complete());
        assert!(!state.tracker.is_complete());
    }

    #[test]
    fn test_skips_have_and_requested() {
        let mut state = SchedulerState::new(4);
        state.tracker.set_peer_bitfield([1u8; 20], &[0xF0]);
        state.tracker.mark_have(0);
        state.tracker.mark_requested(1);
        // Pieces 0 (have) and 1 (requested) are skipped; 2 and 3 are tied.
        let next = state.select_piece(&[1u8; 20]).unwrap();
        assert!(next == 2 || next == 3);
    }

    #[test]
    fn a_piece_is_owned_by_one_peer_until_released() {
        let mut state = SchedulerState::new(2);
        state.tracker.set_peer_bitfield([1u8; 20], &[0xC0]);
        state.tracker.set_peer_bitfield([2u8; 20], &[0xC0]);
        let len = |_: u32| 32 * 1024u64;

        // Peer 1 takes piece 0 and leases its first block.
        let (piece, _, _) = state.next_block(&len, [1u8; 20]).unwrap();
        assert_eq!(piece, 0);
        // Peer 2 must not lease a block of peer 1's piece; it takes piece 1.
        let (other, _, _) = state.next_block(&len, [2u8; 20]).unwrap();
        assert_eq!(other, 1);

        // Releasing peer 1's ownership lets peer 2 take the piece.
        state.release_owned([1u8; 20]);
        assert!(!state.piece_owner.contains_key(&0));
    }

    #[test]
    fn owned_pieces_tracks_piece_owner_changes() {
        let mut state = SchedulerState::new(1);
        let peer = [7u8; 20];
        state.tracker.set_peer_bitfield(peer, &[0x80]);
        let len = |_: u32| 32 * 1024u64;
        let (piece, _, _) = state.next_block(&len, peer).unwrap();
        assert!(state.owned_pieces[piece as usize]);
        assert!(state.piece_owner.contains_key(&piece));

        state.release_owned(peer);
        assert!(!state.owned_pieces[piece as usize]);
        assert!(!state.piece_owner.contains_key(&piece));
    }

    #[test]
    fn sparse_peer_selection_uses_only_advertised_pieces() {
        let mut state = SchedulerState::new(20);
        let peer = [0x33u8; 20];
        let mut bits = [0u8; 3];
        bits[0] = 0x08;
        bits[2] = 0x40;
        state.tracker.set_peer_bitfield(peer, &bits);
        let len = |_: u32| 16 * 1024u64;
        let (piece, _, _) = state.next_block(&len, peer).unwrap();
        assert_eq!(piece, 4);
        state.mark_have(piece);
        let (next, _, _) = state.next_block(&len, peer).unwrap();
        assert_eq!(next, 17);
    }

    #[test]
    fn a_peer_is_only_leased_pieces_it_advertised() {
        let mut state = SchedulerState::new(2);
        // Peer 1 has only piece 0; peer 2 only piece 1.
        state.tracker.set_peer_bitfield([1u8; 20], &[0x80]);
        state.tracker.set_peer_bitfield([2u8; 20], &[0x40]);
        let len = |_: u32| 32 * 1024u64;
        // Ask the peer that has only piece 1. The old scheduler would pick
        // the rarest (or first) piece 0 and lease it to this peer.
        let (piece, _, _) = state.next_block(&len, [2u8; 20]).unwrap();
        assert_eq!(piece, 1, "a peer must not be asked for a piece it lacks");
    }

    #[test]
    fn a_stalled_owner_is_reclaimed_and_the_peer_is_cooled_down() {
        let mut state = SchedulerState::new(2);
        state.tracker.set_peer_bitfield([1u8; 20], &[0xC0]);
        let len = |_: u32| 32 * 1024u64;
        let peer = [1u8; 20];
        let (piece, begin, _) = state.next_block(&len, peer).unwrap();
        assert!(state.mark_received(piece, begin, peer));

        // Pretend the accepted block was long ago and the peer then choked.
        state.piece_owner.get_mut(&piece).unwrap().last_progress =
            Instant::now() - PIECE_STALL_TIMEOUT - Duration::from_secs(1);
        let (_, reclaimed) = state.refresh_outstanding(peer);
        assert!(reclaimed.contains(&piece));
        assert!(!state.piece_owner.contains_key(&piece));

        // The stalled peer is not immediately handed the same piece again.
        let next = state.select_piece(&peer);
        assert_ne!(next, Some(piece));
    }

    #[test]
    fn a_dripping_peer_is_reclaimed_at_the_hard_deadline() {
        let mut state = SchedulerState::new(2);
        state.tracker.set_peer_bitfield([1u8; 20], &[0xC0]);
        let len = |_: u32| 32 * 1024u64;
        let peer = [1u8; 20];
        let (piece, begin, _) = state.next_block(&len, peer).unwrap();
        assert!(state.mark_received(piece, begin, peer));

        // The peer keeps making just enough progress to reset the stall timer
        // but has held the piece past the hard deadline.
        {
            let owner = state.piece_owner.get_mut(&piece).unwrap();
            owner.last_progress = Instant::now();
            owner.first_leased = Instant::now() - PIECE_HARD_DEADLINE - Duration::from_secs(1);
        }
        let (_, reclaimed) = state.refresh_outstanding(peer);
        assert!(reclaimed.contains(&piece), "hard deadline must reclaim");
        assert!(!state.piece_owner.contains_key(&piece));
    }

    #[test]
    fn received_blocks_keep_their_lease_but_leave_the_pipeline() {
        let mut state = SchedulerState::new(1);
        state.tracker.set_peer_bitfield([1u8; 20], &[0x80]);
        let len = |_: u32| 32 * 1024u64;
        let (piece, begin, _) = state.next_block(&len, [1u8; 20]).unwrap();
        assert_eq!(state.outstanding_for([1u8; 20]), 1);
        assert!(state.mark_received(piece, begin, [1u8; 20]));
        assert_eq!(
            state.outstanding_for([1u8; 20]),
            0,
            "a received block must free pipeline capacity"
        );
        assert_eq!(
            state.requested_block_length(piece, begin, [1u8; 20]),
            Some(16 * 1024),
            "the lease stays so the block cannot be re-requested"
        );
        // A remote Cancel for a block already delivered must not orphan the
        // stored block or hand the piece to another task while it is held.
        state.clear_block(piece, begin, [1u8; 20]);
        assert_eq!(
            state.requested_block_length(piece, begin, [1u8; 20]),
            Some(16 * 1024),
            "a received lease cannot be cancelled by the peer"
        );
    }

    #[test]
    fn choking_preserves_partial_piece_when_the_owner_is_the_only_source() {
        let mut state = SchedulerState::new(2);
        let peer = [1u8; 20];
        let other = [2u8; 20];
        state.tracker.set_peer_bitfield(peer, &[0xC0]);
        state.tracker.set_peer_bitfield(other, &[0x40]);
        let len = |_: u32| 32 * 1024u64;

        let (piece, begin, _) = state.next_block(&len, peer).unwrap();
        assert_eq!(piece, 0);
        assert!(state.mark_received(piece, begin, peer));
        let (_, pending_begin, _) = state.next_block(&len, peer).unwrap();
        assert_eq!(state.outstanding_for(peer), 1);

        state.release_in_flight(peer);
        assert_eq!(state.outstanding_for(peer), 0);
        assert_eq!(
            state.requested_block_length(piece, begin, peer),
            Some(16 * 1024),
            "a received block must keep its lease when no other peer has the piece"
        );
        assert_eq!(
            state.requested_block_length(piece, pending_begin, peer),
            None,
            "an unanswered request must be released"
        );
        assert!(state.tracker.is_requested(piece));
        assert!(
            state.piece_owner.contains_key(&piece),
            "the only source retains ownership so it can resume after Unchoke"
        );
        assert_eq!(state.select_piece(&peer), Some(piece));
        let next = state.next_block(&len, other).unwrap();
        assert_eq!(next.0, 1, "the other peer only owns piece 1");
    }

    #[test]
    fn choking_hands_a_partial_piece_to_another_advertising_peer() {
        let mut state = SchedulerState::new(1);
        let peer = [1u8; 20];
        let other = [2u8; 20];
        state.tracker.set_peer_bitfield(peer, &[0x80]);
        state.tracker.set_peer_bitfield(other, &[0x80]);
        let len = |_: u32| 32 * 1024u64;

        let (piece, begin, _) = state.next_block(&len, peer).unwrap();
        assert_eq!(piece, 0);
        assert!(state.mark_received(piece, begin, peer));
        let (_, pending_begin, _) = state.next_block(&len, peer).unwrap();
        assert_eq!(pending_begin, 16 * 1024);
        assert_eq!(state.outstanding_for(peer), 1);

        state.release_in_flight(peer);
        assert_eq!(state.outstanding_for(peer), 0);
        assert_eq!(state.requested_block_length(piece, begin, peer), None);
        assert_eq!(
            state.requested_block_length(piece, pending_begin, peer),
            None
        );
        assert!(!state.piece_owner.contains_key(&piece));
        assert!(!state.tracker.is_requested(piece));
        let (_, reclaimed) = state.refresh_outstanding(peer);
        assert!(reclaimed.contains(&piece));
        assert_eq!(
            state.select_piece(&peer),
            None,
            "the choking peer is cooled down after handing off the piece"
        );

        let (next_piece, next_begin, _) = state.next_block(&len, other).unwrap();
        assert_eq!(next_piece, piece);
        assert_eq!(
            next_begin, 0,
            "the receiving peer fetches the handed-off piece from the first block"
        );
    }

    #[test]
    fn releasing_work_notifies_waiting_peers() {
        let mut state = SchedulerState::new(1);
        let peer = [1u8; 20];
        state.tracker.set_peer_bitfield(peer, &[0x80]);
        let mut work = state.subscribe_work();
        assert!(!work.has_changed().unwrap());
        let len = |_: u32| 32 * 1024u64;
        assert!(state.next_block(&len, peer).is_some());
        assert!(!work.has_changed().unwrap());

        state.release_in_flight(peer);
        assert!(work.has_changed().unwrap());
        work.borrow_and_update();
        assert!(!work.has_changed().unwrap());
    }

    #[test]
    fn cancel_and_completion_notify_only_on_change() {
        let mut state = SchedulerState::new(1);
        let peer = [1u8; 20];
        state.tracker.set_peer_bitfield(peer, &[0x80]);
        let len = |_: u32| 32 * 1024u64;
        let (piece, begin, _) = state.next_block(&len, peer).unwrap();
        let mut work = state.subscribe_work();

        state.clear_block(piece, begin, peer);
        assert!(work.has_changed().unwrap());
        work.borrow_and_update();
        assert!(!work.has_changed().unwrap());

        state.mark_have(piece);
        assert!(work.has_changed().unwrap());
        work.borrow_and_update();
        state.mark_have(piece);
        assert!(!work.has_changed().unwrap());
    }

    #[test]
    fn have_tracking_reports_only_new_availability() {
        let mut tracker = PieceTracker::new(1);
        let peer = [1u8; 20];
        assert!(tracker.set_peer_have(peer, 0));
        assert!(!tracker.set_peer_have(peer, 0));
        assert!(!tracker.set_peer_have(peer, 1));
    }

    #[test]
    fn a_later_advertiser_hands_off_a_choked_partial_piece() {
        let mut state = SchedulerState::new(1);
        let peer = [1u8; 20];
        let other = [2u8; 20];
        state.tracker.set_peer_bitfield(peer, &[0x80]);
        let len = |_: u32| 32 * 1024u64;
        let (piece, begin, _) = state.next_block(&len, peer).unwrap();
        assert!(state.mark_received(piece, begin, peer));
        assert_eq!(state.next_block(&len, peer).unwrap().1, 16 * 1024);
        state.release_in_flight(peer);
        assert!(state.piece_owner.get(&piece).unwrap().choked);

        assert!(state.tracker.set_peer_have(other, piece));
        let (next_piece, next_begin, _) = state.next_block(&len, other).unwrap();
        assert_eq!(next_piece, piece);
        assert_eq!(next_begin, 0);
        let owner = state.piece_owner.get(&piece).unwrap();
        assert_eq!(owner.task, other);
        assert!(!owner.choked);
        assert!(state.tracker.is_requested(piece));
        let (_, reclaimed) = state.refresh_outstanding(peer);
        assert!(reclaimed.contains(&piece));
        assert_eq!(state.select_piece(&peer), None);
    }

    #[test]
    fn unchoking_keeps_a_partial_piece_before_another_advertiser() {
        let mut state = SchedulerState::new(1);
        let peer = [1u8; 20];
        let other = [2u8; 20];
        state.tracker.set_peer_bitfield(peer, &[0x80]);
        let len = |_: u32| 32 * 1024u64;
        let (piece, begin, _) = state.next_block(&len, peer).unwrap();
        assert!(state.mark_received(piece, begin, peer));
        assert_eq!(state.next_block(&len, peer).unwrap().1, 16 * 1024);
        state.release_in_flight(peer);
        assert!(state.piece_owner.get(&piece).unwrap().choked);

        state.mark_owner_unchoked(peer);
        assert!(!state.piece_owner.get(&piece).unwrap().choked);
        assert!(state.tracker.set_peer_have(other, piece));
        assert_eq!(state.next_block(&len, other), None);
        let (next_piece, next_begin, _) = state.next_block(&len, peer).unwrap();
        assert_eq!(next_piece, piece);
        assert_eq!(next_begin, 16 * 1024);
    }

    #[test]
    fn choking_releases_an_unreceived_piece_for_another_peer() {
        let mut state = SchedulerState::new(2);
        let peer = [1u8; 20];
        let other = [2u8; 20];
        state.tracker.set_peer_bitfield(peer, &[0xC0]);
        state.tracker.set_peer_bitfield(other, &[0xC0]);
        let len = |_: u32| 32 * 1024u64;

        let (piece, _, _) = state.next_block(&len, peer).unwrap();
        assert_eq!(piece, 0);
        assert_eq!(state.outstanding_for(peer), 1);
        state.release_in_flight(peer);
        assert_eq!(state.outstanding_for(peer), 0);
        assert!(!state.tracker.is_requested(piece));
        assert_eq!(state.select_piece(&other), Some(piece));
    }

    #[test]
    fn test_complete() {
        let mut tracker = PieceTracker::new(2);
        assert!(!tracker.is_complete());
        tracker.mark_have(0);
        tracker.mark_have(1);
        assert!(tracker.is_complete());
        assert_eq!(tracker.remaining(), 0);
    }

    #[test]
    fn test_resume_bitfield_roundtrip() {
        let mut tracker = PieceTracker::new(16);
        tracker.mark_have(0);
        tracker.mark_have(5);
        tracker.mark_have(15);

        let bytes = tracker.serialize_have_bitfield();
        let mut restored = PieceTracker::new(16);
        restored.load_have_bitfield(&bytes);

        assert!(restored.have[0]);
        assert!(restored.have[5]);
        assert!(restored.have[15]);
        assert!(!restored.have[1]);
        assert_eq!(restored.remaining(), 13);
    }

    #[test]
    fn test_scheduler_state_endgame() {
        let mut state = SchedulerState::new(4);
        state.tracker.set_peer_bitfield([1u8; 20], &[0xF0]);
        state.tracker.mark_have(0);
        state.tracker.mark_have(1);
        state.tracker.mark_have(2);
        // Only piece 3 remains; endgame should be active.
        assert!(state.in_endgame());
        assert_eq!(state.tracker.remaining(), 1);
    }

    #[test]
    fn test_next_block_iterates_within_piece() {
        // A piece of 40 KiB with 16 KiB blocks has 3 blocks (0, 16384, 32768).
        let mut state = SchedulerState::new(1);
        state.tracker.set_peer_bitfield([1u8; 20], &[0x80]);
        let piece_len = |_index: u32| 40 * 1024u64;
        let (piece, begin, len) = state.next_block(&piece_len, [1u8; 20]).unwrap();
        assert_eq!(piece, 0);
        assert_eq!(begin, 0);
        assert_eq!(len, 16 * 1024);

        let (_, begin2, _) = state.next_block(&piece_len, [1u8; 20]).unwrap();
        assert_eq!(begin2, 16 * 1024);

        let (_, begin3, _) = state.next_block(&piece_len, [1u8; 20]).unwrap();
        assert_eq!(begin3, 32 * 1024);

        // All blocks requested; no more.
        assert!(state.next_block(&piece_len, [1u8; 20]).is_none());
    }

    #[test]
    fn unsolicited_blocks_are_not_considered_requested() {
        let mut state = SchedulerState::new(1);
        state.tracker.set_peer_bitfield([1u8; 20], &[0x80]);
        let piece_len = |_index: u32| 40 * 1024u64;
        let peer = [1u8; 20];
        let (piece, begin, _) = state.next_block(&piece_len, peer).unwrap();
        assert!(state.requested_block_length(piece, begin, peer).is_some());
        assert!(state
            .requested_block_length(piece, begin + 1, peer)
            .is_none());
        assert!(state
            .requested_block_length(piece + 1, begin, peer)
            .is_none());
        // Another peer's task must not be able to satisfy this lease.
        assert!(state
            .requested_block_length(piece, begin, [2u8; 20])
            .is_none());
    }

    #[test]
    fn cancel_only_clears_the_owners_lease() {
        let mut state = SchedulerState::new(2);
        state.tracker.set_peer_bitfield([1u8; 20], &[0xC0]);
        state.tracker.set_peer_bitfield([2u8; 20], &[0xC0]);
        let piece_len = |_index: u32| 40 * 1024u64;
        let peer_a = [1u8; 20];
        let peer_b = [2u8; 20];
        // Each task owns a different piece, so their assemblers cannot split
        // one piece between them.
        let (piece_a, begin_a, _) = state.next_block(&piece_len, peer_a).unwrap();
        let (piece_b, begin_b, _) = state.next_block(&piece_len, peer_b).unwrap();
        assert_ne!(piece_a, piece_b);

        // Another task cannot cancel this task's lease.
        state.clear_block(piece_a, begin_a, peer_b);
        assert!(state
            .requested_block_length(piece_a, begin_a, peer_a)
            .is_some());
        state.clear_block(piece_a, begin_a, peer_a);
        assert!(state
            .requested_block_length(piece_a, begin_a, peer_a)
            .is_none());
        assert!(state
            .requested_block_length(piece_b, begin_b, peer_b)
            .is_some());
    }

    #[test]
    fn test_have_bytes_sums_actual_piece_lengths() {
        // 3 pieces: 2 full (16 KiB) + 1 short last piece (8 KiB) = 40 KiB.
        let mut tracker = PieceTracker::new(3);
        let piece_len = |index: u32| {
            if index == 2 {
                8 * 1024u64
            } else {
                16 * 1024u64
            }
        };
        assert_eq!(tracker.have_bytes(&piece_len), 0);
        tracker.mark_have(0);
        tracker.mark_have(2);
        assert_eq!(tracker.have_bytes(&piece_len), 16 * 1024 + 8 * 1024);
        assert_eq!(tracker.have_count(), 2);
    }

    #[test]
    fn test_mark_have_clears_requested_blocks() {
        let mut state = SchedulerState::new(1);
        state.tracker.set_peer_bitfield([1u8; 20], &[0x80]);
        let piece_len = |_index: u32| 16 * 1024u64;
        let _ = state.next_block(&piece_len, [1u8; 20]).unwrap();
        assert!(!state.requested_blocks.is_empty());
        state.mark_have(0);
        assert!(state.requested_blocks.is_empty());
    }
}
