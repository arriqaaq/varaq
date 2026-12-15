//! Differential test for read-path changes: varaq `Tree` vs `std::collections::BTreeMap`.
//! Phase 1: one thread, random insert/remove/get/scan, every result compared with the model.
//! Phase 2: 4 threads, each owning keys tagged with its id, racing with the others'
//! splits/merges/evictions; each checks its own keys through gets and scans, and every
//! scan must come back in strictly increasing order.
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
                let want: Vec<_> = m.range(k.clone()..).take(n).map(|(a, b)| (a.clone(), b.clone())).collect();
                assert_eq!(scan_n(&t, &k, n), want, "scan from {k:?} n={n} at op {i}");
                checks += n as u64;
            }
        }
    }
    let all: Vec<_> = m.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
    assert_eq!(scan_n(&t, b"", usize::MAX), all, "final full scan");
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

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let seed: u64 = a.get(1).map_or(1, |v| v.parse().expect("seed"));
    let ops: usize = a.get(2).map_or(200_000, |v| v.parse().expect("ops"));
    let pool: usize = a.get(3).map_or(256, |v| v.parse().expect("pool"));
    single(seed, ops, pool);
    concurrent(seed, ops, pool);
}
