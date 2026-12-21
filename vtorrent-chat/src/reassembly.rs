use std::collections::HashMap;

use crate::error::{ChatError, Result};
use crate::wire::{TransportFrame, TransportKind, MAX_MESSAGE_BODY};

const MAX_PARTIALS_PER_PEER: usize = 32;
const MAX_PARTIAL_BYTES_PER_PEER: usize = 64 * 1024;
const MAX_PARTIALS_GLOBAL: usize = 1_024;
const MAX_PARTIAL_BYTES_GLOBAL: usize = 2 * 1024 * 1024;
const PARTIAL_TTL_SECS: u64 = 30;

/// Result of feeding one transport frame into the reassembler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReassemblyOutcome {
    Partial,
    Complete {
        message_id: [u8; 16],
        body: Vec<u8>,
        flags: u8,
    },
    Duplicate,
    Conflict,
}

type PartialKey = ([u8; 16], [u8; 16]);

struct PartialMessage {
    fragment_count: u8,
    flags: u8,
    created_at: u64,
    fragments: Vec<Option<Vec<u8>>>,
    received: usize,
    total_bytes: usize,
}

struct PeerPartials {
    messages: HashMap<PartialKey, PartialMessage>,
    total_bytes: usize,
}

enum ExistingFragment {
    Conflict,
    Partial,
    NewFragment { new_total_bytes: usize },
}

/// Bounded, per-peer chat message reassembler.
pub struct Reassembler {
    peers: HashMap<[u8; 32], PeerPartials>,
    total_messages: usize,
    total_bytes: usize,
}

impl Reassembler {
    /// Create an empty reassembler.
    pub fn new(_now: u64) -> Self {
        Self {
            peers: HashMap::new(),
            total_messages: 0,
            total_bytes: 0,
        }
    }

    /// Drop partial messages that are at least 30 seconds old.
    pub fn expire(&mut self, now: u64) {
        let mut removed_messages = 0usize;
        let mut removed_bytes = 0usize;
        self.peers.retain(|_, peer| {
            let before_count = peer.messages.len();
            let before_bytes = peer.total_bytes;
            peer.messages
                .retain(|_, partial| now.saturating_sub(partial.created_at) < PARTIAL_TTL_SECS);
            removed_messages += before_count - peer.messages.len();
            let current_bytes: usize = peer.messages.values().map(|p| p.total_bytes).sum();
            peer.total_bytes = current_bytes;
            removed_bytes += before_bytes - current_bytes;
            !peer.messages.is_empty()
        });
        self.total_messages = self.total_messages.saturating_sub(removed_messages);
        self.total_bytes = self.total_bytes.saturating_sub(removed_bytes);
    }

    fn remove_partial(&mut self, peer_id: &[u8; 32], key: &PartialKey) -> Option<PartialMessage> {
        let (partial, remove_peer) = {
            let peer = self.peers.get_mut(peer_id)?;
            let partial = peer.messages.remove(key)?;
            peer.total_bytes = peer.total_bytes.saturating_sub(partial.total_bytes);
            (partial, peer.messages.is_empty())
        };
        if remove_peer {
            self.peers.remove(peer_id);
        }
        self.total_messages = self.total_messages.saturating_sub(1);
        self.total_bytes = self.total_bytes.saturating_sub(partial.total_bytes);
        Some(partial)
    }

    /// Feed a fragment, honoring duplicate, conflict, size, count, and byte bounds.
    pub fn push(&mut self, frame: &TransportFrame, now: u64) -> Result<ReassemblyOutcome> {
        self.expire(now);
        frame.validate()?;
        if frame.kind != TransportKind::Message {
            return Err(ChatError::Serialization(
                "only chat message frames can be reassembled".into(),
            ));
        }

        let peer_id = frame.from_overlay_id;
        let message_id = frame.message_id;
        let key = (frame.session_id, message_id);
        let index = frame.fragment_index as usize;
        let count = frame.fragment_count as usize;
        let body_len = frame.body.len();

        if count == 1 {
            if self.remove_partial(&peer_id, &key).is_some() {
                return Ok(ReassemblyOutcome::Conflict);
            }
            if body_len > MAX_MESSAGE_BODY {
                return Err(ChatError::Serialization(
                    "chat message body exceeds maximum size".into(),
                ));
            }
            if std::str::from_utf8(&frame.body).is_err() {
                return Err(ChatError::Serialization(
                    "chat message body is not valid UTF-8".into(),
                ));
            }
            return Ok(ReassemblyOutcome::Complete {
                message_id,
                body: frame.body.clone(),
                flags: frame.flags,
            });
        }

        let existing = match self
            .peers
            .get(&peer_id)
            .and_then(|peer| peer.messages.get(&key))
        {
            None => None,
            Some(partial) => {
                if partial.fragment_count != frame.fragment_count || partial.flags != frame.flags {
                    Some(ExistingFragment::Conflict)
                } else if let Some(existing_body) = partial
                    .fragments
                    .get(index)
                    .and_then(|fragment| fragment.as_ref())
                {
                    if existing_body == &frame.body {
                        Some(ExistingFragment::Partial)
                    } else {
                        Some(ExistingFragment::Conflict)
                    }
                } else {
                    Some(ExistingFragment::NewFragment {
                        new_total_bytes: partial.total_bytes.saturating_add(body_len),
                    })
                }
            }
        };

        match existing {
            Some(ExistingFragment::Conflict) => {
                self.remove_partial(&peer_id, &key);
                Ok(ReassemblyOutcome::Conflict)
            }
            Some(ExistingFragment::Partial) => Ok(ReassemblyOutcome::Partial),
            Some(ExistingFragment::NewFragment { new_total_bytes }) => {
                if new_total_bytes > MAX_MESSAGE_BODY {
                    self.remove_partial(&peer_id, &key);
                    return Err(ChatError::Serialization(
                        "chat message body exceeds maximum size".into(),
                    ));
                }
                let peer_bytes = self.peers.get(&peer_id).map_or(0, |peer| peer.total_bytes);
                if peer_bytes.saturating_add(body_len) > MAX_PARTIAL_BYTES_PER_PEER
                    || self.total_bytes.saturating_add(body_len) > MAX_PARTIAL_BYTES_GLOBAL
                {
                    return Err(ChatError::Serialization(
                        "chat reassembly byte limit reached".into(),
                    ));
                }
                let completed = {
                    let peer = self
                        .peers
                        .get_mut(&peer_id)
                        .ok_or_else(|| ChatError::Serialization("missing chat peer".into()))?;
                    let partial = peer.messages.get_mut(&key).ok_or_else(|| {
                        ChatError::Serialization("missing chat partial message".into())
                    })?;
                    partial.fragments[index] = Some(frame.body.clone());
                    partial.received += 1;
                    partial.total_bytes = new_total_bytes;
                    peer.total_bytes = peer.total_bytes.saturating_add(body_len);
                    partial.received == partial.fragment_count as usize
                };
                self.total_bytes = self.total_bytes.saturating_add(body_len);
                if completed {
                    let partial = self.remove_partial(&peer_id, &key).ok_or_else(|| {
                        ChatError::Serialization("missing chat partial message".into())
                    })?;
                    let body = assemble_body(partial)?;
                    Ok(ReassemblyOutcome::Complete {
                        message_id,
                        body,
                        flags: frame.flags,
                    })
                } else {
                    Ok(ReassemblyOutcome::Partial)
                }
            }
            None => {
                let (peer_count, peer_bytes) = self
                    .peers
                    .get(&peer_id)
                    .map_or((0, 0), |peer| (peer.messages.len(), peer.total_bytes));
                if peer_count >= MAX_PARTIALS_PER_PEER || self.total_messages >= MAX_PARTIALS_GLOBAL
                {
                    return Err(ChatError::Serialization(
                        "chat reassembly partial message limit reached".into(),
                    ));
                }
                if peer_bytes.saturating_add(body_len) > MAX_PARTIAL_BYTES_PER_PEER
                    || self.total_bytes.saturating_add(body_len) > MAX_PARTIAL_BYTES_GLOBAL
                    || body_len > MAX_MESSAGE_BODY
                {
                    return Err(ChatError::Serialization(
                        "chat reassembly byte limit reached".into(),
                    ));
                }
                let mut fragments: Vec<Option<Vec<u8>>> = Vec::with_capacity(count);
                fragments.resize(count, None);
                fragments[index] = Some(frame.body.clone());
                let partial = PartialMessage {
                    fragment_count: frame.fragment_count,
                    flags: frame.flags,
                    created_at: now,
                    fragments,
                    received: 1,
                    total_bytes: body_len,
                };
                let peer = self.peers.entry(peer_id).or_insert_with(|| PeerPartials {
                    messages: HashMap::new(),
                    total_bytes: 0,
                });
                peer.messages.insert(key, partial);
                peer.total_bytes = peer.total_bytes.saturating_add(body_len);
                self.total_messages += 1;
                self.total_bytes = self.total_bytes.saturating_add(body_len);
                Ok(ReassemblyOutcome::Partial)
            }
        }
    }
}

fn assemble_body(partial: PartialMessage) -> Result<Vec<u8>> {
    let mut body = Vec::with_capacity(partial.total_bytes);
    for fragment in partial.fragments {
        let fragment = fragment
            .ok_or_else(|| ChatError::Serialization("chat reassembly fragment missing".into()))?;
        body.extend_from_slice(&fragment);
    }
    if body.len() > MAX_MESSAGE_BODY {
        return Err(ChatError::Serialization(
            "chat message body exceeds maximum size".into(),
        ));
    }
    if std::str::from_utf8(&body).is_err() {
        return Err(ChatError::Serialization(
            "chat message body is not valid UTF-8".into(),
        ));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{
        TransportFrame, TransportKind, CHAT_WIRE_VERSION, FLAG_STRUCTURED, MAX_FRAGMENTS,
        MAX_FRAGMENT_BODY, MAX_MESSAGE_BODY,
    };

    fn message_frame_flags(
        from: [u8; 32],
        message_id: [u8; 16],
        fragment_index: u8,
        fragment_count: u8,
        body: &[u8],
        flags: u8,
    ) -> TransportFrame {
        let mut frame = message_frame(from, message_id, fragment_index, fragment_count, body);
        frame.flags = flags;
        frame
    }

    fn message_frame(
        from: [u8; 32],
        message_id: [u8; 16],
        fragment_index: u8,
        fragment_count: u8,
        body: &[u8],
    ) -> TransportFrame {
        TransportFrame {
            version: CHAT_WIRE_VERSION,
            kind: TransportKind::Message,
            flags: 0,
            fragment_index,
            fragment_count,
            session_id: [0x44; 16],
            message_id,
            timestamp: 1_700_000_000,
            from_overlay_id: from,
            to_overlay_id: [0xbb; 32],
            body: body.to_vec(),
        }
    }

    #[test]
    fn reassembles_fragments_out_of_order() {
        let peer = [0xaa; 32];
        let message_id = [0x11; 16];
        let body = "é".repeat(MAX_MESSAGE_BODY / 2).into_bytes();
        assert_eq!(body.len(), MAX_MESSAGE_BODY);
        let fragments: Vec<Vec<u8>> = body
            .chunks(MAX_FRAGMENT_BODY)
            .map(|chunk| chunk.to_vec())
            .collect();
        assert_eq!(fragments.len(), MAX_FRAGMENTS);

        let mut reassembler = Reassembler::new(1_000);
        let order = [5usize, 0, 8, 3, 1, 7, 2, 6, 4];
        for (step, &index) in order.iter().enumerate() {
            let frame = message_frame(
                peer,
                message_id,
                index as u8,
                fragments.len() as u8,
                &fragments[index],
            );
            let outcome = reassembler.push(&frame, 1_000 + step as u64).unwrap();
            if step + 1 == order.len() {
                match outcome {
                    ReassemblyOutcome::Complete {
                        message_id: completed_id,
                        body: completed,
                        ..
                    } => {
                        assert_eq!(completed_id, message_id);
                        assert_eq!(completed, body);
                        assert!(std::str::from_utf8(&completed).is_ok());
                    }
                    other => panic!("expected Complete, got {other:?}"),
                }
            } else {
                assert_eq!(outcome, ReassemblyOutcome::Partial);
            }
        }
    }

    #[test]
    fn sessions_share_limits_but_never_fragments_or_conflicts() {
        let mut r = Reassembler::new(0);
        let mut old = message_frame([1; 32], [2; 16], 0, 2, b"old");
        let mut new = message_frame([1; 32], [2; 16], 1, 2, b" end");
        new.session_id = [3; 16];
        assert_eq!(r.push(&old, 0).unwrap(), ReassemblyOutcome::Partial);
        assert_eq!(r.push(&new, 1).unwrap(), ReassemblyOutcome::Partial);
        old.fragment_count = 1;
        assert_eq!(r.push(&old, 2).unwrap(), ReassemblyOutcome::Conflict);
        new.fragment_index = 0;
        new.body = b"new".to_vec();
        assert!(
            matches!(r.push(&new, 3).unwrap(), ReassemblyOutcome::Complete { body, .. } if body == b"new end")
        );
        for session in 0..32 {
            new.session_id = [session; 16];
            assert_eq!(r.push(&new, 10).unwrap(), ReassemblyOutcome::Partial);
        }
        new.session_id = [32; 16];
        assert!(r.push(&new, 39).is_err());
        assert_eq!(r.push(&new, 40).unwrap(), ReassemblyOutcome::Partial);
    }

    #[test]
    fn partial_byte_limits_apply_across_sessions_and_expire_together() {
        let mut r = Reassembler::new(0);
        let chunk = [b'x'; 960];
        for peer in 0..32 {
            for session in 0..9 {
                let mut frame = message_frame([peer; 32], [1; 16], 0, 9, &chunk);
                frame.session_id = [session; 16];
                for index in 0..if session == 8 { 5 } else { 8 } {
                    frame.fragment_index = index;
                    if session == 8 && index == 4 {
                        frame.body.truncate(256);
                    }
                    assert_eq!(r.push(&frame, 0).unwrap(), ReassemblyOutcome::Partial);
                }
            }
            let extra = message_frame([peer; 32], [2; 16], 0, 2, b"a");
            assert!(r.push(&extra, 0).is_err());
        }
        let extra = message_frame([32; 32], [2; 16], 0, 2, b"a");
        assert!(r.push(&extra, 29).is_err());
        assert_eq!(r.push(&extra, 30).unwrap(), ReassemblyOutcome::Partial);
    }

    #[test]
    fn duplicate_fragment_is_ignored_and_conflict_drops_message() {
        let peer = [0xaa; 32];
        let now = 1_000u64;
        let mut reassembler = Reassembler::new(now);

        let message_id = [0x21; 16];
        let first = message_frame(peer, message_id, 0, 2, b"hello");
        assert_eq!(
            reassembler.push(&first, now).unwrap(),
            ReassemblyOutcome::Partial
        );
        assert_eq!(
            reassembler.push(&first, now).unwrap(),
            ReassemblyOutcome::Partial
        );
        let second = message_frame(peer, message_id, 1, 2, b" world");
        match reassembler.push(&second, now).unwrap() {
            ReassemblyOutcome::Complete {
                message_id: completed_id,
                body,
                ..
            } => {
                assert_eq!(completed_id, message_id);
                assert_eq!(body, b"hello world");
            }
            other => panic!("expected Complete, got {other:?}"),
        }

        let conflict_id = [0x22; 16];
        let original = message_frame(peer, conflict_id, 0, 2, b"abc");
        assert_eq!(
            reassembler.push(&original, now).unwrap(),
            ReassemblyOutcome::Partial
        );
        let conflicting = message_frame(peer, conflict_id, 0, 2, b"xyz");
        assert_eq!(
            reassembler.push(&conflicting, now).unwrap(),
            ReassemblyOutcome::Conflict
        );
        let next = message_frame(peer, conflict_id, 1, 2, b"def");
        assert_eq!(
            reassembler.push(&next, now).unwrap(),
            ReassemblyOutcome::Partial
        );
        match reassembler.push(&original, now).unwrap() {
            ReassemblyOutcome::Complete { body, .. } => assert_eq!(body, b"abcdef"),
            other => panic!("expected Complete, got {other:?}"),
        }

        let count_id = [0x23; 16];
        assert_eq!(
            reassembler
                .push(&message_frame(peer, count_id, 0, 2, b"a"), now)
                .unwrap(),
            ReassemblyOutcome::Partial
        );
        assert_eq!(
            reassembler
                .push(&message_frame(peer, count_id, 0, 3, b"a"), now)
                .unwrap(),
            ReassemblyOutcome::Conflict
        );
    }

    #[test]
    fn expires_and_bounds_partials() {
        let peer = [0xaa; 32];
        let mut reassembler = Reassembler::new(1_000);

        let message_id = [0x11; 16];
        let first = message_frame(peer, message_id, 0, 2, b"aa");
        let second = message_frame(peer, message_id, 1, 2, b"bb");
        assert_eq!(
            reassembler.push(&first, 1_000).unwrap(),
            ReassemblyOutcome::Partial
        );
        reassembler.expire(1_029);
        match reassembler.push(&second, 1_029).unwrap() {
            ReassemblyOutcome::Complete { body, .. } => assert_eq!(body, b"aabb"),
            other => panic!("expected Complete, got {other:?}"),
        }

        let expired_id = [0x12; 16];
        let expired_first = message_frame(peer, expired_id, 0, 2, b"cc");
        let expired_second = message_frame(peer, expired_id, 1, 2, b"dd");
        assert_eq!(
            reassembler.push(&expired_first, 2_000).unwrap(),
            ReassemblyOutcome::Partial
        );
        reassembler.expire(2_030);
        assert_eq!(
            reassembler.push(&expired_second, 2_030).unwrap(),
            ReassemblyOutcome::Partial
        );
        match reassembler.push(&expired_first, 2_030).unwrap() {
            ReassemblyOutcome::Complete { body, .. } => assert_eq!(body, b"ccdd"),
            other => panic!("expected Complete, got {other:?}"),
        }

        let mut per_peer = Reassembler::new(0);
        for index in 0..32u8 {
            let frame = message_frame(peer, [index; 16], 0, 2, b"x");
            assert_eq!(
                per_peer.push(&frame, 0).unwrap(),
                ReassemblyOutcome::Partial
            );
        }
        let extra = message_frame(peer, [32; 16], 0, 2, b"x");
        assert!(per_peer.push(&extra, 0).is_err());

        let mut global = Reassembler::new(0);
        for peer_index in 0..32u8 {
            let source = [peer_index; 32];
            for message_index in 0..32u8 {
                let frame = message_frame(source, [message_index; 16], 0, 2, b"x");
                assert_eq!(global.push(&frame, 0).unwrap(), ReassemblyOutcome::Partial);
            }
        }
        let over_global = message_frame([0x77; 32], [0x11; 16], 0, 2, b"x");
        assert!(global.push(&over_global, 0).is_err());

        let mut per_peer_bytes = Reassembler::new(0);
        let chunk = vec![b'a'; MAX_FRAGMENT_BODY];
        for message in 0..8u8 {
            for index in 0..8u8 {
                let frame = message_frame(peer, [message; 16], index, MAX_FRAGMENTS as u8, &chunk);
                assert_eq!(
                    per_peer_bytes.push(&frame, 0).unwrap(),
                    ReassemblyOutcome::Partial
                );
            }
        }
        for index in 0..4u8 {
            let frame = message_frame(peer, [8; 16], index, MAX_FRAGMENTS as u8, &chunk);
            assert_eq!(
                per_peer_bytes.push(&frame, 0).unwrap(),
                ReassemblyOutcome::Partial
            );
        }
        let overflow = message_frame(peer, [8; 16], 4, MAX_FRAGMENTS as u8, &chunk);
        assert!(per_peer_bytes.push(&overflow, 0).is_err());
    }

    #[test]
    fn rejects_invalid_utf8_and_oversized_body() {
        let peer = [0xdd; 32];
        let mut reassembler = Reassembler::new(0);

        let invalid = message_frame(peer, [1; 16], 0, 1, &[0xff, 0xfe]);
        assert!(reassembler.push(&invalid, 0).is_err());

        let first = message_frame(peer, [2; 16], 0, 2, &[0xff]);
        assert_eq!(
            reassembler.push(&first, 0).unwrap(),
            ReassemblyOutcome::Partial
        );
        let second = message_frame(peer, [2; 16], 1, 2, &[0xfe]);
        assert!(reassembler.push(&second, 0).is_err());
        assert_eq!(
            reassembler.push(&second, 0).unwrap(),
            ReassemblyOutcome::Partial
        );

        let oversized_body = vec![b'a'; MAX_FRAGMENT_BODY + 1];
        let too_big_fragment = message_frame(peer, [3; 16], 0, 1, &oversized_body);
        assert!(reassembler.push(&too_big_fragment, 0).is_err());

        let chunk = vec![b'a'; MAX_FRAGMENT_BODY];
        for index in 0..8u8 {
            let frame = message_frame(peer, [4; 16], index, MAX_FRAGMENTS as u8, &chunk);
            assert_eq!(
                reassembler.push(&frame, 0).unwrap(),
                ReassemblyOutcome::Partial
            );
        }
        let last = message_frame(peer, [4; 16], 8, MAX_FRAGMENTS as u8, &chunk);
        assert!(reassembler.push(&last, 0).is_err());
        assert_eq!(
            reassembler.push(&last, 0).unwrap(),
            ReassemblyOutcome::Partial
        );

        let bad_count = message_frame(peer, [5; 16], 0, (MAX_FRAGMENTS + 1) as u8, b"a");
        assert!(reassembler.push(&bad_count, 0).is_err());
        let zero_count = message_frame(peer, [6; 16], 0, 0, b"a");
        assert!(reassembler.push(&zero_count, 0).is_err());
        let bad_index = message_frame(peer, [7; 16], 1, 1, b"a");
        assert!(reassembler.push(&bad_index, 0).is_err());

        let mut ack = message_frame(peer, [8; 16], 0, 1, b"");
        ack.kind = TransportKind::Ack;
        assert!(reassembler.push(&ack, 0).is_err());
    }

    #[test]
    fn reassembler_preserves_structured_flags() {
        let peer = [0xaa; 32];

        let single = message_frame_flags(peer, [0x01; 16], 0, 1, b"{}", FLAG_STRUCTURED);
        match Reassembler::new(0).push(&single, 0).unwrap() {
            ReassemblyOutcome::Complete { flags, .. } => assert_eq!(flags, FLAG_STRUCTURED),
            other => panic!("expected Complete, got {other:?}"),
        }

        let body = "a".repeat(MAX_FRAGMENT_BODY * 2 + 7).into_bytes();
        let fragments: Vec<Vec<u8>> = body
            .chunks(MAX_FRAGMENT_BODY)
            .map(|chunk| chunk.to_vec())
            .collect();
        assert!(fragments.len() > 1 && fragments.len() <= MAX_FRAGMENTS);
        let mut reassembler = Reassembler::new(0);
        let message_id = [0x02; 16];
        for (index, fragment) in fragments.iter().enumerate() {
            let frame = message_frame_flags(
                peer,
                message_id,
                index as u8,
                fragments.len() as u8,
                fragment,
                FLAG_STRUCTURED,
            );
            let outcome = reassembler.push(&frame, 0).unwrap();
            if index + 1 == fragments.len() {
                match outcome {
                    ReassemblyOutcome::Complete { flags, body: b, .. } => {
                        assert_eq!(flags, FLAG_STRUCTURED);
                        assert_eq!(b, body);
                    }
                    other => panic!("expected Complete, got {other:?}"),
                }
            } else {
                assert_eq!(outcome, ReassemblyOutcome::Partial);
            }
        }

        let mut mixed = Reassembler::new(0);
        let message_id = [0x03; 16];
        let plain = message_frame_flags(peer, message_id, 0, 2, b"aa", 0);
        let structured = message_frame_flags(peer, message_id, 1, 2, b"bb", FLAG_STRUCTURED);
        assert_eq!(mixed.push(&plain, 0).unwrap(), ReassemblyOutcome::Partial);
        assert_eq!(
            mixed.push(&structured, 0).unwrap(),
            ReassemblyOutcome::Conflict
        );
    }
}
