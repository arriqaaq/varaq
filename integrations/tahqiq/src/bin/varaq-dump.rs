use std::path::Path;
use varaq::io::FileStore;
use varaq::store::PageStore;
use varaq::tree::scan::Step;
use varaq::txn::WorkerId;
use varaq::txn::db::{Db, Stores};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = Path::new(&a[1]);
    let workers = a.get(2).map_or(8, |w| w.parse().unwrap());
    let pool = a.get(3).map_or(256, |w| w.parse().unwrap());
    let open = |n: &str| -> Box<dyn PageStore> { Box::new(FileStore::open(&dir.join(n)).unwrap()) };
    let stores = Stores {
        data: Some(open("data")),
        versions: Some(open("versions")),
        log: Some(open("log")),
        catalog: Some(open("catalog")),
        reads: None,
    };
    let db = match Db::open(workers, pool, stores) {
        Ok(db) => db,
        Err(e) => {
            println!("open refused: {e:?}");
            return;
        }
    };
    let txn = db.begin(WorkerId(0)).unwrap();
    let r = txn.scan(&[], |k, v| {
        println!("{} = {}", String::from_utf8_lossy(k), hex(v));
        Step::Continue
    });
    println!("scan: {r:?}");
}
fn hex(v: &[u8]) -> String {
    let s: String = v.iter().take(64).map(|b| format!("{b:02x}")).collect();
    format!("{s} ({} bytes)", v.len())
}
