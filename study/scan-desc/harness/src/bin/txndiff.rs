//! Differential test of `Transaction::scan_desc` under MVCC.
//!
//! Phase 1 (one thread, a model): a transaction on worker 0 takes its snapshot, then
//! - writes keys of its own (tag `A`, and the empty key), which it must see;
//! - watches worker 1 commit writes (tag `B`) after its snapshot, which it must not see: their
//!   rows carry heads newer than the snapshot, so the scan resolves them through the version chain;
//! - watches worker 2 hold writes uncommitted (tag `C`), commit them or abort them, none of
//!   which it may see.
//!
//! One value in eight is kept out of line (300–900 bytes), so the scan also takes the path that
//! reads such values whole by a lookup. Each descending scan, from a random key or from the end,
//! with a random limit, is compared with the model of what the transaction sees.
//!
//! Phase 2 (three threads, no model): workers 1 and 2 commit random writes, over about 1,400 keys
//! each and with a 200 µs pause between transactions, while
//! worker 0's transactions compare, within one snapshot, each descending scan with the reverse of
//! a forward scan: the snapshot does not change, so the two must agree however the tree splits,
//! merges and evicts underneath.
//!
//! Usage: txndiff <seed> <rounds> <dir>
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use varaq::WorkerId;
use varaq::io::devices::Devices;
use varaq::tree::scan::Step;
use varaq::txn::db::{Db, Durability, Transaction, log_device_ring_for};

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

fn xs(s: &mut u64) -> u64 {
    let mut x = *s;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *s = x;
    x
}
fn key(s: &mut u64, tag: u8) -> Vec<u8> {
    key_upto(s, tag, 12)
}
/// A key of `tag` with up to `most - 1` letters after the prefix and the tag.
fn key_upto(s: &mut u64, tag: u8, most: u64) -> Vec<u8> {
    let prefixes: [&[u8]; 4] = [b"", b"user:", b"user:0000000000:", b"zz"];
    let mut k = prefixes[(xs(s) % 4) as usize].to_vec();
    k.push(tag);
    for _ in 0..(xs(s) % most) {
        k.push(b"abcd"[(xs(s) % 4) as usize]);
    }
    k
}
fn value(s: &mut u64) -> Vec<u8> {
    let len = if xs(s) % 8 == 0 { 300 + (xs(s) % 600) as usize } else { (xs(s) % 40) as usize };
    let b = xs(s) as u8;
    (0..len).map(|i| b.wrapping_add(i as u8)).collect()
}
fn open(dir: &Path, workers: usize, pool: usize) -> Arc<Db> {
    let file = |name: &str| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(dir.join(name))
            .expect("open a store file")
    };
    let ring = log_device_ring_for(workers).expect("ring");
    let db = Devices::new(file("catalog"), file("log"), file("data"), file("versions"))
        .create(workers, pool, ring)
        .expect("create");
    let db = Arc::new(db);
    db.start_checkpointer().expect("checkpointer");
    db
}
fn begin(db: &Db, w: usize) -> Transaction<'_> {
    let mut t = db.begin(WorkerId(w)).expect("begin");
    t.set_durability(Durability::Eventual);
    t
}
/// One random write of `tag`'s keys, applied to the transaction and recorded in `pending`
/// (None: removed).
fn write(
    t: &mut Transaction<'_>,
    s: &mut u64,
    tag: u8,
    pending: &mut BTreeMap<Vec<u8>, Option<Vec<u8>>>,
) {
    write_upto(t, s, tag, 12, pending);
}
fn write_upto(
    t: &mut Transaction<'_>,
    s: &mut u64,
    tag: u8,
    most: u64,
    pending: &mut BTreeMap<Vec<u8>, Option<Vec<u8>>>,
) {
    let k = if tag == b'A' && xs(s) % 64 == 0 { Vec::new() } else { key_upto(s, tag, most) };
    if xs(s) % 3 == 0 {
        t.remove(&k).expect("remove");
        pending.insert(k, None);
    } else {
        let v = value(s);
        t.insert(&k, &v).expect("insert");
        pending.insert(k, Some(v));
    }
}
fn apply(m: &mut Model, pending: &BTreeMap<Vec<u8>, Option<Vec<u8>>>) {
    for (k, v) in pending {
        match v {
            Some(v) => m.insert(k.clone(), v.clone()),
            None => m.remove(k),
        };
    }
}
fn desc(t: &Transaction<'_>, from: Option<&[u8]>, limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    t.scan_desc_limit(from, limit, |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        Step::Continue
    })
    .expect("scan_desc");
    out
}
fn forward_all(t: &Transaction<'_>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    t.scan(b"", |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        Step::Continue
    })
    .expect("scan");
    out
}
fn model_desc(m: &Model, from: Option<&[u8]>, limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
    let it: Box<dyn DoubleEndedIterator<Item = (&Vec<u8>, &Vec<u8>)>> = match from {
        Some(k) => Box::new(m.range(..=k.to_vec())),
        None => Box::new(m.iter()),
    };
    it.rev().take(limit).map(|(a, b)| (a.clone(), b.clone())).collect()
}

fn modelled(dir: &Path, seed: u64, rounds: usize) {
    let db = open(dir, 3, 1024);
    let mut s = seed;
    let mut committed = Model::new();
    let mut checks = 0u64;
    let (resolved_before, _) = (db.scan_rows().1, ());
    for round in 0..rounds {
        // Worker 2 holds writes uncommitted from before worker 0's snapshot.
        let mut tc = Some(begin(&db, 2));
        let mut pending_c = BTreeMap::new();
        for _ in 0..(xs(&mut s) % 40) {
            write(tc.as_mut().unwrap(), &mut s, b'C', &mut pending_c);
        }
        let mut ta = begin(&db, 0);
        let seen_at_begin = committed.clone();
        let mut pending_a = BTreeMap::new();
        let mut tb = begin(&db, 1);
        let mut pending_b = BTreeMap::new();
        for j in 0..200 {
            match xs(&mut s) % 10 {
                0..=2 => write(&mut ta, &mut s, b'A', &mut pending_a),
                3..=4 => write(&mut tb, &mut s, b'B', &mut pending_b),
                5 => {
                    // Worker 1 commits after worker 0's snapshot, and begins again.
                    tb.commit().expect("commit b");
                    apply(&mut committed, &pending_b);
                    pending_b.clear();
                    tb = begin(&db, 1);
                }
                6 => {
                    // Worker 2 commits or aborts, and begins again; worker 0 sees neither.
                    let mut t = tc.take().unwrap();
                    if xs(&mut s) % 2 == 0 {
                        t.commit().expect("commit c");
                        apply(&mut committed, &pending_c);
                    } else {
                        t.abort().expect("abort c");
                    }
                    pending_c.clear();
                    tc = Some(begin(&db, 2));
                    for _ in 0..(xs(&mut s) % 20) {
                        write(tc.as_mut().unwrap(), &mut s, b'C', &mut pending_c);
                    }
                }
                _ => {
                    let mut sees = seen_at_begin.clone();
                    apply(&mut sees, &pending_a);
                    let from = match xs(&mut s) % 6 {
                        0 => None,
                        1 => Some(Vec::new()),
                        2 => sees.keys().nth((xs(&mut s) as usize) % sees.len().max(1)).cloned(),
                        _ => {
                            let tag = b"ABC"[(xs(&mut s) % 3) as usize];
                            Some(key(&mut s, tag))
                        }
                    };
                    let limit = if xs(&mut s) % 4 == 0 {
                        usize::MAX
                    } else {
                        1 + (xs(&mut s) % 64) as usize
                    };
                    let got = desc(&ta, from.as_deref(), limit);
                    let want = model_desc(&sees, from.as_deref(), limit);
                    assert_eq!(
                        got, want,
                        "round {round} step {j}: scan_desc from {from:?} limit {limit}"
                    );
                    checks += 1;
                }
            }
        }
        let mut all = forward_all(&ta);
        all.reverse();
        assert_eq!(
            desc(&ta, None, usize::MAX),
            all,
            "round {round}: scan_desc against the reversed scan"
        );
        ta.commit().expect("commit a");
        apply(&mut committed, &pending_a);
        tb.commit().expect("commit b");
        apply(&mut committed, &pending_b);
        let mut t = tc.take().unwrap();
        t.abort().expect("abort c");
        let tz = begin(&db, 0);
        let mut want: Vec<_> = committed.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
        want.reverse();
        assert_eq!(desc(&tz, None, usize::MAX), want, "round {round}: everything committed");
        tz.commit().expect("commit z");
    }
    let resolved = db.scan_rows().1 - resolved_before;
    println!(
        "modelled: seed={seed} rounds={rounds} keys={} checks={checks} rows resolved by lookup={resolved} OK",
        committed.len()
    );
    assert!(resolved > 0, "the version-chain path was never taken");
    db.stop_checkpointer();
}

fn concurrent(dir: &Path, seed: u64, rounds: usize) {
    let db = open(dir, 3, 1024);
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Vec<_> = [1usize, 2]
        .into_iter()
        .map(|w| {
            let db = Arc::clone(&db);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut s = seed ^ (w as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                let tag = b"_BC"[w];
                let mut commits = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let mut t = begin(&db, w);
                    let mut pending = BTreeMap::new();
                    for _ in 0..(1 + xs(&mut s) % 50) {
                        write_upto(&mut t, &mut s, tag, 5, &mut pending);
                    }
                    if xs(&mut s) % 5 == 0 {
                        t.abort().expect("abort");
                    } else {
                        t.commit().expect("commit");
                        commits += 1;
                    }
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
                commits
            })
        })
        .collect();
    let mut s = seed ^ 0xD1B5_4A32_D192_ED03;
    let mut checks = 0u64;
    for round in 0..rounds {
        let t = begin(&db, 0);
        let mut all = forward_all(&t);
        all.reverse();
        for j in 0..20 {
            let from = match xs(&mut s) % 4 {
                0 => None,
                1 if !all.is_empty() => Some(all[(xs(&mut s) as usize) % all.len()].0.clone()),
                _ => {
                    let tag = b"BC"[(xs(&mut s) % 2) as usize];
                    Some(key_upto(&mut s, tag, 5))
                }
            };
            let limit =
                if xs(&mut s) % 4 == 0 { usize::MAX } else { 1 + (xs(&mut s) % 200) as usize };
            let want: Vec<_> = all
                .iter()
                .filter(|(k, _)| from.as_ref().is_none_or(|f| k <= f))
                .take(limit)
                .cloned()
                .collect();
            assert_eq!(
                desc(&t, from.as_deref(), limit),
                want,
                "round {round} step {j} from {from:?} limit {limit}"
            );
            checks += 1;
        }
        let mut again = forward_all(&t);
        again.reverse();
        assert_eq!(again, all, "round {round}: the snapshot changed under a forward scan");
        t.commit().expect("commit reader");
    }
    stop.store(true, Ordering::Relaxed);
    let commits: Vec<u64> =
        writers.into_iter().map(|h| h.join().expect("writer panicked")).collect();
    let t = begin(&db, 0);
    let n = forward_all(&t).len();
    t.commit().expect("commit");
    println!(
        "concurrent: seed={seed} rounds={rounds} checks={checks} writer commits={commits:?} keys={n} OK"
    );
    db.stop_checkpointer();
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let seed: u64 = a.get(1).map_or(1, |v| v.parse().expect("seed"));
    let rounds: usize = a.get(2).map_or(50, |v| v.parse().expect("rounds"));
    let dir = Path::new(a.get(3).map_or(".", String::as_str));
    let one = dir.join(format!("txndiff-{seed}-a"));
    let two = dir.join(format!("txndiff-{seed}-b"));
    std::fs::create_dir_all(&one).expect("dir");
    std::fs::create_dir_all(&two).expect("dir");
    modelled(&one, seed, rounds);
    concurrent(&two, seed, 40 * rounds);
    let _ = std::fs::remove_dir_all(&one);
    let _ = std::fs::remove_dir_all(&two);
}
