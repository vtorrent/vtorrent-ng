use super::*;

#[test]
fn history_restart() {
    let mut chain = crate::chain::Chain::new_regtest_fast().unwrap();
    for _ in 0..9 {
        chain
            .mint_to_address("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k", 100_000)
            .unwrap();
    }
    let mut original = sample(18, 3);
    original.history.tip = Some((9, chain.best_hash().unwrap()));
    original.history.record([31; 32], 7);
    original.history.record([32; 32], 7);
    original.history.removed(&[32; 32]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history");
    assert!(original
        .history_snapshot()
        .save(dir.path(), "local")
        .is_err());
    original.history_snapshot().save(&path, "local").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(path.metadata().unwrap().mode() & 0o077, 0);
    }
    let mut restored = Mempool::new(100);
    restored.restore_history(&path, "local", &chain);
    assert_eq!(restored.advisory_fees(), original.advisory_fees());
    assert_eq!(restored.history.pending.len(), 1);
    assert!(restored.history.pending.contains_key(&[32; 32]));
    restored.restore_history(&path, "other", &chain);
    assert_eq!(restored.history.outcomes(), (0, 0));
    let good = std::fs::read(&path).unwrap();
    for bad in [b"{".to_vec(), vec![0; 4 * 1024 * 1024 + 1]] {
        std::fs::write(&path, bad).unwrap();
        restored.restore_history(&path, "local", &chain);
        assert_eq!(restored.history.outcomes(), (0, 0));
    }
    let mut corrupt = original.clone();
    corrupt
        .history
        .completed
        .get_mut(&6)
        .unwrap()
        .insert(8, [257; 7]);
    corrupt.history_snapshot().save(&path, "local").unwrap();
    restored.restore_history(&path, "local", &chain);
    assert_eq!(restored.history.outcomes(), (0, 0));
    std::fs::write(&path, good).unwrap();
    chain
        .mint_to_address("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k", 1)
        .unwrap();
    restored.restore_history(&path, "local", &chain);
    assert_eq!(restored.history.outcomes(), (0, 0));
}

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
