use super::*;

fn sample(fast: u8, heights: u8) -> Mempool {
    let mut pool = Mempool::new(100);
    let history = &mut pool.history;
    history.anchor(0, [0; 32]);
    for h in 0..=8u8 {
        for n in 0..20u8 {
            if n % heights == h {
                history.record([n; 32], 8);
                history.record([n + 20; 32], 4);
            }
        }
        let mut ids = Vec::new();
        for n in 0..20u8 {
            if n % heights == h && n < fast {
                ids.push([n; 32]);
            }
            if n % heights + 2 == h {
                ids.push([n + 20; 32]);
            }
        }
        history.advance((h + 1).into(), [h + 1; 32], [h; 32], &ids);
    }
    pool
}

#[test]
fn history_deadlines() {
    let mut pool = sample(18, 3);
    let fees = pool.advisory_fees();
    assert_eq!(
        fees.iter().map(|v| v.sat_per_byte).collect::<Vec<_>>(),
        [8, 8, 4, 4]
    );
    let evidence = fees[0].confidence.as_ref().unwrap();
    assert_eq!(
        (
            evidence.samples,
            evidence.met_target,
            evidence.distinct_heights
        ),
        (20, 18, 3)
    );
    assert_eq!(
        pool.recommended_fee_rate(),
        Mempool::new(100).recommended_fee_rate()
    );
    let slower = sample(17, 3).advisory_fees();
    assert_eq!((slower[0].source, slower[0].sat_per_byte), ("monotonic", 4));
    assert!(slower[0].confidence.is_none());
    assert!(sample(20, 2)
        .advisory_fees()
        .iter()
        .all(|v| v.source == "mempool"));
    pool.min_fee_rate = 8;
    assert!(pool
        .advisory_fees()
        .iter()
        .all(|v| v.sat_per_byte == 8 && v.confidence.is_none()));
}

#[test]
fn history_sync_discards_incomplete_samples() {
    let mut pool = Mempool::new(100);
    let genesis = crate::genesis::create_genesis_block();
    pool.observe_block(&genesis, true, &[]);
    pool.history.record([1; 32], 5);
    assert!(pool.history.pending.is_empty());
    pool.observe_block(&genesis, false, &[]);
    pool.history.record([2; 32], 5);
    assert!(
        pool.history.pending.is_empty(),
        "a duplicate must not change sync state"
    );
}

#[test]
fn history_lifecycle() {
    let mut pool = sample(20, 3);
    let h = &mut pool.history;
    for i in 0..300u32 {
        let mut id = [0; 32];
        id[..4].copy_from_slice(&i.to_le_bytes());
        h.record(id, 9);
        h.record(id, 9);
    }
    assert_eq!(h.pending.len(), 256);
    h.advance(9, [9; 32], [8; 32], &[]);
    assert_eq!(h.pending.len(), 256);
    for n in 10..15 {
        h.advance(n, [n as u8; 32], [(n - 1) as u8; 32], &[]);
    }
    assert_eq!(h.pending.len(), 256);
    h.advance(15, [15; 32], [14; 32], &[]);
    assert!(h.pending.is_empty());
    for n in 16..=150 {
        h.advance(n, [n as u8; 32], [(n - 1) as u8; 32], &[]);
    }
    assert!(pool.advisory_fees().iter().all(|v| v.source == "mempool"));
    let mut pool = sample(20, 3);
    pool.history.advance(10, [10; 32], [77; 32], &[]);
    assert!(pool.advisory_fees().iter().all(|v| v.source == "mempool"));
}
