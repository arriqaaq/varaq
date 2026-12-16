//! The adapter against a BTreeMap: ranges, len, pops, retain and extract_if.

use redb_bench::{
    BenchDatabase, BenchDatabaseConnection, BenchInserter, BenchIterator, BenchReadTransaction,
    BenchReader, BenchWriteTransaction,
};
use std::collections::BTreeMap;
use std::ops::Bound;
use vs_redb_bench::VaraqBenchDatabase;

fn rng(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

fn key(seed: &mut u64) -> Vec<u8> {
    // Mixed lengths and shared prefixes, so the last-key search meets both.
    let len = 1 + (rng(seed) % 12) as usize;
    let mut k: Vec<u8> = (0..len).map(|_| (rng(seed) % 4) as u8 * 60).collect();
    if rng(seed) % 3 == 0 {
        k.push(0);
    }
    k
}

#[test]
fn adapter_matches_a_btreemap() {
    let dir = tempfile::tempdir().unwrap();
    let db = VaraqBenchDatabase::create(dir.path(), 3, 4096);
    let conn = db.connect();
    let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut seed = 0x1234_5678_9abc_def1u64;

    let mut txn = conn.write_transaction();
    let mut ins = txn.get_inserter();
    for i in 0..3000u32 {
        let k = key(&mut seed);
        let v = format!("value-{i}").into_bytes();
        ins.insert(&k, &v).unwrap();
        model.insert(k, v);
    }
    drop(ins);
    txn.commit().unwrap();

    let check = |model: &BTreeMap<Vec<u8>, Vec<u8>>, seed: &mut u64| {
        let rtxn = conn.read_transaction();
        let mut reader = rtxn.get_reader();
        assert_eq!(reader.len(), model.len() as u64);
        for _ in 0..200 {
            let start = key(seed);
            let take = (rng(seed) % 70) as usize;
            let want: Vec<_> = model.range(start.clone()..).take(take).collect();
            let mut it = reader.range_from(&start);
            for (wk, wv) in want {
                let (k, v) = it.next().expect("an entry");
                assert_eq!((k, v), (wk.as_slice(), wv.as_slice()));
            }
            drop(it);
            let k = key(seed);
            assert_eq!(reader.get(&k).map(<[u8]>::to_vec), model.get(&k).cloned());
        }
        // A whole range, past several refills.
        let mut it = reader.range_from(b"");
        let mut n = 0;
        while let Some((k, _)) = it.next() {
            assert!(model.contains_key(k));
            n += 1;
        }
        assert_eq!(n, model.len());
    };
    check(&model, &mut seed);

    // Pops, alternating, in one transaction.
    let mut txn = conn.write_transaction();
    let mut ins = txn.get_inserter();
    for i in 0..400 {
        let (got, want) = if i % 2 == 0 {
            let got = ins.pop_first().unwrap().map(|(k, v)| (k.clone(), v.clone()));
            (got, model.pop_first())
        } else {
            let got = ins.pop_last().unwrap().map(|(k, v)| (k.clone(), v.clone()));
            (got, model.pop_last())
        };
        assert_eq!(got, want, "pop {i}");
    }
    drop(ins);
    txn.commit().unwrap();
    check(&model, &mut seed);

    // Retain every other entry.
    let mut txn = conn.write_transaction();
    let mut ins = txn.get_inserter();
    let mut c = 0u64;
    let removed = ins
        .retain(|_, _| {
            c += 1;
            !c.is_multiple_of(2)
        })
        .unwrap();
    drop(ins);
    txn.commit().unwrap();
    let mut c = 0u64;
    let before = model.len();
    model.retain(|_, _| {
        c += 1;
        !c.is_multiple_of(2)
    });
    assert_eq!(removed as usize, before - model.len());
    check(&model, &mut seed);

    // extract_if over a range, every other entry.
    let (lo, hi) = (vec![60u8], vec![180u8]);
    let mut txn = conn.write_transaction();
    let mut ins = txn.get_inserter();
    let mut c = 0u64;
    let mut it = ins
        .extract_if((Bound::Included(&lo[..]), Bound::Excluded(&hi[..])), |_, _| {
            c += 1;
            c.is_multiple_of(2)
        })
        .unwrap();
    let mut got = Vec::new();
    while let Some((k, _)) = it.next() {
        got.push(k.clone());
    }
    drop(it);
    drop(ins);
    txn.commit().unwrap();
    let want: Vec<Vec<u8>> =
        model.range(lo.clone()..hi.clone()).map(|(k, _)| k.clone()).skip(1).step_by(2).collect();
    assert_eq!(got, want);
    for k in &want {
        model.remove(k);
    }
    check(&model, &mut seed);
}
