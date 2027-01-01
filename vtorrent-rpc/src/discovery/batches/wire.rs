use super::super::Link;
use tokio::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    pub block: [u8; 32],
    pub tx: [u8; 32],
    pub raw: Vec<u8>,
}

const CHUNK: usize = 1024;
pub(crate) const MAX_BYTES: usize = 256 * 1024;
pub(crate) const TAG: &[u8; 4] = b"BMT1";
const HEADER: usize = 4 + 8 + 2 + 32 + 32 + 4 + 1;

#[cfg(all(feature = "discovery-lab", target_os = "linux"))]
pub(crate) fn matches_slot(packet: &[u8], keys: &[super::Key]) -> bool {
    (HEADER + 1..=HEADER + CHUNK).contains(&packet.len())
        && packet.starts_with(TAG)
        && packet[12] as usize == keys.len()
        && keys
            .get(packet[13] as usize)
            .is_some_and(|key| packet[14..46] == key.block && packet[46..78] == key.tx)
}

#[cfg(feature = "discovery-lab")]
pub(crate) fn fits(budget: &mut usize, len: usize) -> bool {
    if !(1..=65536).contains(&len) {
        return false;
    }
    let cost = len + len.div_ceil(CHUNK) * HEADER;
    if cost > *budget {
        return false;
    }
    *budget -= cost;
    true
}

pub(crate) fn frames(round: u64, records: &[Record]) -> Vec<Vec<u8>> {
    if records.len() > 16
        || records
            .iter()
            .any(|r| r.raw.is_empty() || r.raw.len() > 65536)
        || records.iter().map(|r| r.raw.len()).sum::<usize>() > MAX_BYTES
    {
        return vec![];
    }
    let mut packets = Vec::new();
    for (slot, r) in records.iter().enumerate() {
        for (index, chunk) in r.raw.chunks(CHUNK).enumerate() {
            let mut p = TAG.to_vec();
            p.extend(round.to_be_bytes());
            p.extend([records.len() as u8, slot as u8]);
            p.extend(r.block);
            p.extend(r.tx);
            p.extend((r.raw.len() as u32).to_be_bytes());
            p.push(index as u8);
            p.extend(chunk);
            packets.push(p);
        }
    }
    packets
}

#[test]
fn ordered_or_reversed_once() {
    let link = Link([1; 32], vtorrent_overlay::ConnectionId::fresh());
    let other = Link(link.0, vtorrent_overlay::ConnectionId::fresh());
    let now = Instant::now();
    let r = Record {
        block: [1; 32],
        tx: [2; 32],
        raw: vec![3; 2047],
    };
    let p = frames(9, std::slice::from_ref(&r));
    let mut rx = Receiver::new(link, 9, now);
    rx.push(link, now, &p[1]);
    rx.push(link, now, &p[1]);
    rx.push(other, now, &p[0]);
    assert!(!rx.done());
    rx.push(link, now, &p[0]);
    assert!(rx.done());
    assert_eq!(rx.finish(), vec![r]);
    for mut bad in [p[0].clone(), vec![0; 1201], vec![]] {
        bad.push(0);
        let mut rx = Receiver::new(link, 9, now);
        rx.push(link, now, &bad);
        rx.push(link, now, &p[1]);
        rx.push(link, now + Duration::from_secs(5), &p[0]);
        assert!(rx.finish().is_empty());
    }
    for offset in [0, 11, 12, 13, 14, 46, 81, 82, 83] {
        let mut rx = Receiver::new(link, 9, now);
        let mut bad = p[0].clone();
        bad[offset] ^= 1;
        rx.push(link, now, &p[0]);
        rx.push(link, now, &bad);
        if offset >= 14 && offset != 82 {
            rx.push(link, now, &p[1]);
        }
        assert!(rx.finish().is_empty(), "{offset}");
    }
    let mut rx = Receiver::new(link, 9, now);
    for _ in 0..320 {
        rx.push(link, now, &p[0]);
    }
    rx.push(link, now, &p[1]);
    assert!(rx.finish().is_empty());
}

struct Slot {
    record: Record,
    missing: u64,
    conflict: bool,
}

pub(crate) struct Receiver {
    link: Link,
    round: u64,
    until: Instant,
    remaining: usize,
    bytes: usize,
    slots: Vec<Option<Slot>>,
}
impl Receiver {
    pub fn new(link: Link, round: u64, now: Instant) -> Self {
        Self {
            link,
            round,
            until: now + Duration::from_secs(5),
            remaining: 320,
            bytes: 0,
            slots: vec![],
        }
    }
    pub fn push(&mut self, link: Link, now: Instant, p: &[u8]) {
        if now >= self.until || self.remaining == 0 {
            return;
        }
        self.remaining -= 1;
        if link != self.link
            || !(HEADER + 1..=HEADER + CHUNK).contains(&p.len())
            || !p.starts_with(TAG)
            || p[4..12] != self.round.to_be_bytes()
        {
            return;
        }
        let count = p[12] as usize;
        let slot = p[13] as usize;
        let len = u32::from_be_bytes(p[78..82].try_into().unwrap()) as usize;
        let index = p[82] as usize;
        let start = index * CHUNK;
        if !(1..=16).contains(&count)
            || slot >= count
            || !(1..=65536).contains(&len)
            || start >= len
            || p.len() != HEADER + CHUNK.min(len - start)
        {
            return;
        }
        if self.slots.is_empty() {
            self.slots.resize_with(count, || None);
        }
        if self.slots.len() != count {
            return;
        }
        let block = p[14..46].try_into().unwrap();
        let tx = p[46..78].try_into().unwrap();
        if self.slots[slot].is_none() {
            if self.bytes + len > MAX_BYTES {
                return;
            }
            self.bytes += len;
            self.slots[slot] = Some(Slot {
                record: Record {
                    block,
                    tx,
                    raw: vec![0; len],
                },
                missing: u64::MAX >> (64 - len.div_ceil(CHUNK)),
                conflict: false,
            });
        }
        let state = self.slots[slot].as_mut().unwrap();
        let record = &mut state.record;
        if record.block != block || record.tx != tx || record.raw.len() != len {
            state.conflict = true;
            return;
        }
        let data = &p[HEADER..];
        let dest = &mut record.raw[start..start + data.len()];
        let bit = 1u64 << index;
        if state.missing & bit == 0 {
            state.conflict |= dest != data;
            return;
        }
        dest.copy_from_slice(data);
        state.missing &= !bit;
    }
    pub fn done(&self) -> bool {
        self.remaining == 0
            || (!self.slots.is_empty()
                && self
                    .slots
                    .iter()
                    .all(|s| s.as_ref().is_some_and(|r| r.missing == 0)))
    }
    pub fn finish(self) -> Vec<Record> {
        self.slots
            .into_iter()
            .flatten()
            .filter(|s| s.missing == 0 && !s.conflict)
            .map(|s| s.record)
            .collect()
    }
}

#[test]
fn chunk_bounds() {
    let record = Record {
        block: [1; 32],
        tx: [2; 32],
        raw: vec![0; 65536],
    };
    let packets = frames(
        1,
        &[
            record.clone(),
            record.clone(),
            record.clone(),
            record.clone(),
        ],
    );
    assert_eq!(packets.len(), 256);
    assert!(packets.iter().all(|p| p.len() <= 1200));
    assert!(frames(1, &vec![record.clone(); 5]).is_empty());
    let short = Record {
        raw: vec![1],
        ..record.clone()
    };
    assert_eq!(frames(1, &vec![short.clone(); 16]).len(), 16);
    assert!(frames(1, &vec![short; 17]).is_empty());
    assert!(frames(
        1,
        &[Record {
            raw: vec![0; 65537],
            ..record
        }]
    )
    .is_empty());
}
