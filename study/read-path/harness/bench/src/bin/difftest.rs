//! Differential test for read-path changes: varaq `Tree` vs `std::collections::BTreeMap`.
//! Phase 1: one thread, random insert/remove/get/scan, every result compared with the model.
//! Phase 2: 4 threads, each owning keys tagged with its id, racing with the others'
//! splits/merges/evictions; each checks its own keys through gets and scans, and every
//! scan must come back in strictly increasing order (descending scans: strictly decreasing).
//! Phase 3: one thread with keys up to 1,200 bytes and the empty key, so leaves hold a few
//! entries and splits land next to the first and last keys.
//! Usage: difftest <seed> <ops per phase> <pool pages>
use std::collections::BTreeMap;
use std::sync::Arc;
use varaq::Tree;
use varaq::tree::scan::Step;

fn xs(s: &mut u64) -> u64 {
    let mut x = *s;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *s = x;
    x
}
/// Keys from a 4-letter alphabet with a few long shared prefixes, lengths 0..40,
/// so that prefix truncation, 4-byte head ties and short keys are all common.
fn key(s: &mut u64, tag: Option<u8>) -> Vec<u8> {
    let prefixes: [&[u8]; 4] = [b"", b"user:", b"user:0000000000:", b"zz"];
    let mut k = prefixes[(xs(s) % 4) as usize].to_vec();
    if let Some(t) = tag {
        k.push(t);
    }
    let len = (xs(s) % 24) as usize;
    for _ in 0..len {
        k.push(b"abcd"[(xs(s) % 4) as usize]);
    }
    if xs(s) % 8 == 0 {
        k.push(0);
    }
    k
}
fn value(s: &mut u64) -> Vec<u8> {
    let len = match xs(s) % 16 {
        0 => 300 + (xs(s) % 200) as usize,
        _ => (xs(s) % 40) as usize,
    };
    (0..len).map(|_| xs(s) as u8).collect()
}
fn scan_n(t: &Tree, from: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    t.scan(from, |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        if out.len() >= n { Step::Stop } else { Step::Continue }
    })
    .expect("scan");
    out
}

fn scan_desc_n(t: &Tree, from: Option<&[u8]>, n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    t.scan_desc(from, |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        if out.len() >= n { Step::Stop } else { Step::Continue }
    })
    .expect("scan_desc");
    out
}
fn model_desc(m: &BTreeMap<Vec<u8>, Vec<u8>>, from: Option<&[u8]>, n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
    let it: Box<dyn DoubleEndedIterator<Item = (&Vec<u8>, &Vec<u8>)>> = match from {
        Some(k) => Box::new(m.range(..=k.to_vec())),
        None => Box::new(m.iter()),
    };
    it.rev().take(n).map(|(a, b)| (a.clone(), b.clone())).collect()
}
/// Compares both scan directions with the model from `k`, from the ends and from the empty key.
fn check_scans(t: &Tree, m: &BTreeMap<Vec<u8>, Vec<u8>>, k: &[u8], n: usize, at: usize) {
    let want: Vec<_> = m.range(k.to_vec()..).take(n).map(|(a, b)| (a.clone(), b.clone())).collect();
    assert_eq!(scan_n(t, k, n), want, "scan from {k:?} n={n} at op {at}");
    assert_eq!(scan_desc_n(t, Some(k), n), model_desc(m, Some(k), n), "scan_desc from {k:?} n={n} at op {at}");
    assert_eq!(scan_desc_n(t, None, n), model_desc(m, None, n), "scan_desc from the end n={n} at op {at}");
    assert_eq!(scan_desc_n(t, Some(b""), n), model_desc(m, Some(b""), n), "scan_desc from the empty key at op {at}");
}

fn single(seed: u64, ops: usize, pool: usize) -> u64 {
    let t = Tree::with_capacity(pool).expect("tree");
    let mut m: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut s = seed;
    let mut checks = 0u64;
    for i in 0..ops {
        let k = key(&mut s, None);
        match xs(&mut s) % 10 {
            0..=3 => {
                let v = value(&mut s);
                t.insert(&k, &v).expect("insert");
                m.insert(k, v);
            }
            4..=5 => {
                let got = t.remove(&k).expect("remove");
                assert_eq!(got, m.remove(&k).is_some(), "remove {k:?} at op {i}");
            }
            6..=8 => {
                assert_eq!(t.get(&k).expect("get"), m.get(&k).cloned(), "get {k:?} at op {i}");
                checks += 1;
            }
            _ => {
                let n = 1 + (xs(&mut s) % 64) as usize;
                check_scans(&t, &m, &k, n, i);
                checks += 4 * n as u64;
            }
        }
    }
    let all: Vec<_> = m.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
    assert_eq!(scan_n(&t, b"", usize::MAX), all, "final full scan");
    let mut rev = all.clone();
    rev.reverse();
    assert_eq!(scan_desc_n(&t, None, usize::MAX), rev, "final full descending scan");
    println!("single: seed={seed} ops={ops} pool={pool} keys={} checks={checks} OK", m.len());
    checks
}

fn concurrent(seed: u64, ops: usize, pool: usize) {
    let t = Arc::new(Tree::with_capacity(pool).expect("tree"));
    let threads: Vec<_> = (0..4u8)
        .map(|id| {
            let t = Arc::clone(&t);
            std::thread::spawn(move || {
                let mut s = seed ^ (u64::from(id) + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                let mut m: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
                let tag = 0xF0 + id;
                let mine = |k: &[u8]| k.contains(&tag);
                for i in 0..ops {
                    let k = key(&mut s, Some(tag));
                    match xs(&mut s) % 10 {
                        0..=3 => {
                            let v = value(&mut s);
                            t.insert(&k, &v).expect("insert");
                            m.insert(k, v);
                        }
                        4..=5 => {
                            assert_eq!(t.remove(&k).expect("remove"), m.remove(&k).is_some(), "t{id} remove at {i}");
                        }
                        6..=8 => {
                            assert_eq!(t.get(&k).expect("get"), m.get(&k).cloned(), "t{id} get {k:?} at {i}");
                        }
                        9 if xs(&mut s) % 2 == 0 => {
                            let from = if xs(&mut s) % 8 == 0 { None } else { Some(k.as_slice()) };
                            let got = scan_desc_n(&t, from, 200);
                            for w in got.windows(2) {
                                assert!(w[0].0 > w[1].0, "t{id} scan_desc out of order at {i}");
                            }
                            if let Some(k) = from {
                                assert!(got.first().is_none_or(|f| f.0.as_slice() <= k), "t{id} scan_desc past its start at {i}");
                            }
                            // Within the scanned span this thread's own keys must match the model.
                            if let Some(last) = got.last() {
                                let own: Vec<_> = got.iter().filter(|(a, _)| mine(a)).cloned().collect();
                                let want: Vec<_> = match from {
                                    Some(k) => m.range(last.0.clone()..=k.to_vec()).rev(),
                                    None => m.range(last.0.clone()..).rev(),
                                }
                                .map(|(a, b)| (a.clone(), b.clone()))
                                .collect();
                                assert_eq!(own, want, "t{id} scan_desc own keys at {i}");
                            }
                        }
                        _ => {
                            let got = scan_n(&t, &k, 200);
                            for w in got.windows(2) {
                                assert!(w[0].0 < w[1].0, "t{id} scan out of order at {i}");
                            }
                            // Keys carrying only this thread's tag change only here, so within the
                            // scanned span they must match the model exactly.
                            if let Some(last) = got.last() {
                                let own: Vec<_> = got.iter().filter(|(a, _)| mine(a)).cloned().collect();
                                let want: Vec<_> = m
                                    .range(k.clone()..=last.0.clone())
                                    .map(|(a, b)| (a.clone(), b.clone()))
                                    .collect();
                                assert_eq!(own, want, "t{id} scan own keys at {i}");
                            }
                        }
                    }
                }
                m.len()
            })
        })
        .collect();
    let sizes: Vec<_> = threads.into_iter().map(|h| h.join().expect("thread panicked")).collect();
    println!("concurrent: seed={seed} ops/thread={ops} pool={pool} keys/thread={sizes:?} OK");
}

/// Keys up to 1,200 bytes (and the empty key) with values up to 1,500 bytes: a leaf holds a
/// handful of entries, so splits put the first and last keys of a leaf into separators.
fn large(seed: u64, ops: usize, pool: usize) {
    // The store holds 16 pages per frame; these entries need about four times the room.
    let t = Tree::with_capacity(4 * pool).expect("tree");
    let mut m: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut s = seed ^ 0x5DEE_CE66;
    for i in 0..ops {
        let k = match xs(&mut s) % 6 {
            0 => Vec::new(),
            1 => vec![b'a'; 1 + (xs(&mut s) % 1200) as usize],
            _ => {
                let mut k = key(&mut s, None);
                k.resize(k.len() + (xs(&mut s) % 1100) as usize, b'm');
                k
            }
        };
        match xs(&mut s) % 10 {
            0..=4 => {
                let v = vec![(i % 251) as u8; (xs(&mut s) % 1500) as usize];
                match t.insert(&k, &v) {
                    Ok(_) => {
                        m.insert(k, v);
                    }
                    // A key too long to share a page with the fences and a neighbour is refused,
                    // and the tree must be left as it was.
                    Err(varaq::Error::EntryTooLarge) => {}
                    Err(e) => panic!("insert at op {i}: {e:?}"),
                }
            }
            5..=6 => {
                assert_eq!(t.remove(&k).expect("remove"), m.remove(&k).is_some(), "large remove at op {i}");
            }
            _ => {
                let n = 1 + (xs(&mut s) % 16) as usize;
                check_scans(&t, &m, &k, n, i);
            }
        }
    }
    let all: Vec<_> = m.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
    assert_eq!(scan_n(&t, b"", usize::MAX), all, "large final full scan");
    let mut rev = all;
    rev.reverse();
    assert_eq!(scan_desc_n(&t, None, usize::MAX), rev, "large final full descending scan");
    println!("large: seed={seed} ops={ops} pool={} keys={} OK", 4 * pool, m.len());
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let seed: u64 = a.get(1).map_or(1, |v| v.parse().expect("seed"));
    let ops: usize = a.get(2).map_or(200_000, |v| v.parse().expect("ops"));
    let pool: usize = a.get(3).map_or(256, |v| v.parse().expect("pool"));
    single(seed, ops, pool);
    concurrent(seed, ops, pool);
    large(seed, ops / 4, pool);
}
