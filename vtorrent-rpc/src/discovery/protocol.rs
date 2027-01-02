use bincode::Options;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, net::SocketAddr};
use tokio::time::{Duration, Instant};
use vtorrent_overlay::ConnectionId;

pub(crate) type Identity = [u8; 32];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Request {
    pub listing: [u8; 32],
    pub nonce: [u8; 16],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Message {
    Request,
    Forward(Identity),
    Candidate(Identity, SocketAddr),
    Challenge([u8; 16]),
    Confirm([u8; 16], u16),
    Recheck(u64),
    Allow([u8; 16], u16, u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Frame {
    pub request: Request,
    pub message: Message,
}

impl Frame {
    pub fn encode(self) -> Vec<u8> {
        bincode::serialize(&(*b"LAB1", self)).unwrap()
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > 512 {
            return None;
        }
        bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .reject_trailing_bytes()
            .deserialize(bytes.strip_prefix(b"LAB1")?)
            .ok()
    }
}

#[derive(Default)]
pub(crate) struct Budget(VecDeque<(Instant, Identity, Request)>);

impl Budget {
    pub fn admit(&mut self, now: Instant, peer: Identity, request: Request) -> bool {
        while self
            .0
            .front()
            .is_some_and(|(time, _, _)| now.duration_since(*time) >= Duration::from_secs(60))
        {
            self.0.pop_front();
        }
        if self.0.len() >= 64
            || self.0.iter().any(|(_, _, r)| r.nonce == request.nonce)
            || self.0.iter().filter(|(_, id, _)| *id == peer).count() >= 8
        {
            return false;
        }
        self.0.push_back((now, peer, request));
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Link(pub Identity, pub ConnectionId);

pub(crate) struct Pending {
    pub link: Link,
    pub request: Request,
    pub until: Instant,
}

impl Pending {
    pub fn matches(&self, now: Instant, link: Link, frame: Frame) -> bool {
        self.link == link && self.request == frame.request && now < self.until
    }
}

#[test]
fn recheck_and_allow_round_trip_and_limits() {
    let request = Request {
        listing: [7; 32],
        nonce: [8; 16],
    };
    for message in [Message::Recheck(1), Message::Allow([9; 16], 4242, 1)] {
        let frame = Frame { request, message };
        let mut bytes = frame.encode();
        assert_eq!(Frame::decode(&bytes), Some(frame));
        bytes.push(0);
        assert!(Frame::decode(&bytes).is_none());
        bytes.pop();
        bytes.resize(513, 0);
        assert!(Frame::decode(&bytes).is_none());
    }
    let frame = Frame {
        request,
        message: Message::Allow([9; 16], 4242, 1),
    };
    let mut changed = frame;
    changed.request.nonce[0] ^= 1;
    assert_ne!(Frame::decode(&frame.encode()), Some(changed));
}

#[test]
fn protocol_limits() {
    let frame = Frame {
        request: Request {
            listing: [1; 32],
            nonce: [2; 16],
        },
        message: Message::Request,
    };
    let mut bytes = frame.encode();
    assert_eq!(Frame::decode(&bytes), Some(frame));
    assert!(Frame::decode(&bytes[1..]).is_none());
    bytes.push(0);
    assert!(Frame::decode(&bytes).is_none());
    bytes.resize(513, 0);
    assert!(Frame::decode(&bytes).is_none());
}

#[test]
fn correlation() {
    let now = Instant::now();
    let link = Link([1; 32], ConnectionId::fresh());
    let request = Request {
        listing: [2; 32],
        nonce: [3; 16],
    };
    let pending = Pending {
        link,
        request,
        until: now + Duration::from_secs(5),
    };
    let mut frame = Frame {
        request,
        message: Message::Challenge([4; 16]),
    };
    assert!(pending.matches(now, link, frame));
    assert!(!pending.matches(pending.until, link, frame));
    assert!(!pending.matches(now, Link([5; 32], link.1), frame));
    assert!(!pending.matches(now, Link(link.0, ConnectionId::fresh()), frame));
    frame.request.nonce[0] ^= 1;
    assert!(!pending.matches(now, link, frame));
    frame.request = request;
    frame.request.listing[0] ^= 1;
    assert!(!pending.matches(now, link, frame));
}

#[test]
fn bounded_replay_window() {
    let now = Instant::now();
    let mut budget = Budget::default();
    let request = |n| Request {
        listing: [0; 32],
        nonce: [n; 16],
    };
    for n in 0..64 {
        let peer = [n / 8; 32];
        assert!(budget.admit(now, peer, request(n)));
        assert!(!budget.admit(now, peer, request(n)));
        if n % 8 == 7 {
            assert!(!budget.admit(now, peer, request(65)));
        }
    }
    assert!(!budget.admit(now, [99; 32], request(66)));
    assert!(budget.admit(now + Duration::from_secs(60), [99; 32], request(67)));
}
