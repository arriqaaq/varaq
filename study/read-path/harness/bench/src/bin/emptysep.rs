//! A leaf split can choose the empty key as its separator: the leaf holds the empty key and one
//! large key, and a second large key is appended after them. Usage: emptysep <key bytes> <empty-key value bytes>
use varaq::Tree;
use varaq::tree::scan::Step;

fn main() {
    let n: usize = std::env::args().nth(1).map_or(1880, |v| v.parse().unwrap());
    let ev: usize = std::env::args().nth(2).map_or(200, |v| v.parse().unwrap());
    let t = Tree::with_capacity(64).expect("tree");
    t.insert(b"", &vec![b'e'; ev]).expect("insert empty");
    t.insert(&vec![b'a'; n], b"1").expect("insert a");
    t.insert(&vec![b'b'; n], b"2").expect("insert b");
    let mut fwd = Vec::new();
    t.scan(b"", |k, _| {
        fwd.push(k.first().copied());
        Step::Continue
    })
    .expect("scan");
    println!("forward from the empty key: {fwd:?}");
    let mut desc = Vec::new();
    t.scan_desc(None, |k, _| {
        desc.push(k.first().copied());
        Step::Continue
    })
    .expect("scan_desc");
    println!("descending from the end:    {desc:?}");
    for k in [b"".to_vec(), vec![b'a'; n], vec![b'b'; n]] {
        println!("get {:?}: {:?}", k.first(), t.get(&k).expect("get").map(|v| v.len()));
    }
}
