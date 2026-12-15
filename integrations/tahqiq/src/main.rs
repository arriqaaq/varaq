use driver::wire::{
    Bytes, Capabilities, Certainty, ControlKind, FileClassSpec, Hello, Init, OpKind, Refusal, Role,
    Value,
};
use driver::{
    Backend, Context, OpenError, Page, Refusals, ScanRequest, Session, Store, VerifyRequest,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use types::{
    Contract, Damage, FaultClass, FileClass, Model, Response, Scope, SessionId, Survival,
    SurvivalClause, TimestampOrder,
};
use varaq::io::FileStore;
use varaq::store::PageStore;
use varaq::tree::scan::Step;
use varaq::txn::WorkerId;
use varaq::txn::db::{Ack, Db, Durability, Stores, Transaction};
use varaq::{PageId, catalog};
fn main() {
    driver::serve(VaraqDriver);
}
const MODE: &str = "rw";
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Answered {
    Durable,
    Eventual,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Options {
    workers: usize,
    pool_pages: usize,
    log_ring_mib: Option<usize>,
    checkpointer: bool,
    durability: Answered,
    unsynced: bool,
    unpersisted: bool,
}
impl Default for Options {
    fn default() -> Options {
        Options {
            workers: 8,
            pool_pages: 256,
            log_ring_mib: Some(32),
            checkpointer: true,
            durability: Answered::Durable,
            unsynced: false,
            unpersisted: false,
        }
    }
}
impl Options {
    fn from_engine(engine: &Value) -> Result<Options, String> {
        let o: Options = if engine.is_null() {
            Options::default()
        } else {
            engine.deserialized().map_err(|e| format!("varaq options: {e}"))?
        };
        if o.workers < 2 {
            return Err("varaq options: workers must be at least 2".into());
        }
        Ok(o)
    }
    fn contract(&self) -> Contract {
        let clause = |fault, level| SurvivalClause {
            fault,
            scope: Scope::One,
            level,
            may_refuse_open: false,
        };
        let durable = self.durability == Answered::Durable || self.unsynced || self.unpersisted;
        let unsynced_level = if durable { Survival::Synced } else { Survival::Atomic };
        Contract {
            consistency: vec![(MODE.into(), Model::StrongSnapshotIsolation)],
            survival: vec![
                clause(FaultClass::Kill, Survival::Synced),
                clause(FaultClass::PowerLoss, unsynced_level),
                clause(FaultClass::IoError, unsynced_level),
                clause(FaultClass::DiskFull, Survival::Synced),
            ],
            damage: vec![
                (Damage::BitFlip, Response::Undefined),
                (Damage::Torn, Response::Undefined),
                (Damage::Misdirected, Response::Undefined),
                (Damage::Stale, Response::Undefined),
                (Damage::Unreadable, Response::Undefined),
                (Damage::Metadata, Response::Undefined),
            ],
            timestamps: TimestampOrder::None,
            progress: Some(Duration::from_secs(60)),
        }
    }
    fn hello(&self) -> Hello {
        let data = [OpKind::Get, OpKind::GetMany, OpKind::Put, OpKind::Delete, OpKind::Scan];
        let txn = [OpKind::Begin, OpKind::Commit, OpKind::Abort, OpKind::Publish, OpKind::AwaitAck];
        let class = |class: &str, glob: &str| FileClassSpec {
            class: FileClass(class.into()),
            glob: glob.into(),
        };
        Hello {
            product: "varaq".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            capabilities: Capabilities {
                ops: data.into_iter().chain(txn).collect(),
                autocommit: Default::default(),
                modes: [MODE.to_string()].into_iter().collect(),
                controls: [ControlKind::Verify, ControlKind::Maintain].into_iter().collect(),
            },
            contract: self.contract(),
            options: Value::serialized(self).unwrap_or(Value::Null),
            refusals: refusals().specs(),
            file_classes: vec![
                class("data", "store/data"),
                class("versions", "store/versions"),
                class("log", "store/log"),
                class("catalog", "store/catalog"),
                class("staging", "new-*/**"),
            ],
            maintenance: vec!["checkpoint".into()],
            can_abandon: true,
            ..Hello::default()
        }
    }
}
fn refusals() -> Refusals {
    Refusals::new()
        .definite("Conflict")
        .definite("WorkerBusy")
        .definite("LogFull")
        .definite("Full")
        .definite("StoreFull")
        .definite("EntryTooLarge")
        .definite("Device")
        .restarting("LogPoisoned", Certainty::Definite)
        .restarting("InDoubt", Certainty::Indefinite)
}
fn refuse(e: &varaq::Error) -> Refusal {
    let debug = format!("{e:?}");
    let name: String = debug.chars().take_while(char::is_ascii_alphanumeric).collect();
    refusals().refuse(&name, e)
}
struct Unsynced(FileStore);
impl PageStore for Unsynced {
    fn read(&self, page: PageId, into: &mut [u8]) -> Result<(), varaq::Error> {
        self.0.read(page, into)
    }
    fn read_raw(&self, page: PageId, into: &mut [u8]) -> Result<(), varaq::Error> {
        self.0.read_raw(page, into)
    }
    fn read_raw_run(&self, first: PageId, into: &mut [u8]) -> Result<(), varaq::Error> {
        self.0.read_raw_run(first, into)
    }
    fn read_run(&self, first: PageId, into: &mut [u8]) -> Result<(), varaq::Error> {
        self.0.read_run(first, into)
    }
    fn write(&self, page: PageId, from: &[u8]) -> Result<(), varaq::Error> {
        self.0.write(page, from)
    }
    fn write_run(&self, first: PageId, from: &[u8]) -> Result<(), varaq::Error> {
        self.0.write_run(first, from)
    }
    fn allocate(&self) -> Result<PageId, varaq::Error> {
        self.0.allocate()
    }
    fn allocate_run(&self, pages: u64) -> Result<PageId, varaq::Error> {
        self.0.allocate_run(pages)
    }
    fn resume_issued(&self, issued: u64) -> Result<(), varaq::Error> {
        self.0.resume_issued(issued)
    }
    fn barrier(&self) -> Result<(), varaq::Error> {
        Ok(())
    }
    fn len(&self) -> usize {
        self.0.len()
    }
}
fn open_err(what: &str) -> impl FnOnce(varaq::Error) -> OpenError + '_ {
    move |e| {
        let r = refuse(&e);
        OpenError::Refused { name: r.name, detail: format!("{what}: {e}") }
    }
}
fn io_err(what: &str) -> impl FnOnce(std::io::Error) -> OpenError + '_ {
    move |e| OpenError::Failed(format!("{what}: {e}"))
}
fn stores(dir: &Path, sync: bool) -> Result<Stores, OpenError> {
    let open = |name: &str| FileStore::open(&dir.join(name)).map_err(open_err("opening a file"));
    let log = open("log")?;
    let log: Box<dyn PageStore> = if sync { Box::new(log) } else { Box::new(Unsynced(log)) };
    Ok(Stores {
        data: Some(Box::new(open("data")?)),
        versions: Some(Box::new(open("versions")?)),
        log: Some(log),
        catalog: Some(Box::new(open("catalog")?)),
        reads: None,
    })
}
fn create(o: &Options, dir: &Path, store: &Path) -> Result<Db, OpenError> {
    let new = dir.join(format!("new-{}", std::process::id()));
    std::fs::create_dir_all(&new).map_err(io_err("creating the store's directory"))?;
    let cat = FileStore::open(&new.join("catalog")).map_err(open_err("opening the catalog"))?;
    for _ in 0..catalog::SECOND_SLOT {
        cat.allocate().map_err(open_err("allocating the catalog"))?;
    }
    drop(cat);
    let stores = stores(&new, !o.unsynced)?;
    let db = match o.log_ring_mib {
        None => Db::with_stores(o.workers, o.pool_pages, stores),
        Some(mib) => {
            let device = mib << 20;
            let memory = device.min(varaq::txn::db::LOG_BYTES);
            Db::with_log_sizes(o.workers, o.pool_pages, memory, device, stores)
        }
    }
    .map_err(open_err("creating the store"))?;
    std::fs::rename(&new, store).map_err(io_err("renaming the new store"))?;
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(io_err("syncing the data directory"))?;
    Ok(db)
}
struct VaraqDriver;
impl Backend for VaraqDriver {
    type Store = VaraqStore;
    fn hello(&mut self, init: &Init) -> Result<Hello, String> {
        Ok(Options::from_engine(&init.engine)?.hello())
    }
    fn open(&mut self, init: &Init, ctx: &Context) -> Result<VaraqStore, OpenError> {
        let o = Options::from_engine(&init.engine).map_err(OpenError::Failed)?;
        if init.role != Role::Embedded {
            return Err(OpenError::Failed("varaq is embedded: role must be embedded".into()));
        }
        let dir = init.data_dir.as_ref().ok_or_else(|| OpenError::Failed("no data_dir".into()))?;
        let store = dir.join("store");
        let fresh = !store.exists();
        let db = if o.unpersisted {
            Db::with_capacity(o.workers, o.pool_pages).map_err(open_err("creating the store"))?
        } else if fresh {
            create(&o, dir, &store)?
        } else {
            Db::open(o.workers, o.pool_pages, stores(&store, !o.unsynced)?)
                .map_err(open_err("recovering the store"))?
        };
        let durability = match o.durability {
            Answered::Durable => Durability::Durable,
            Answered::Eventual => Durability::Eventual,
        };
        let db = Arc::new(db.with_durability(durability));
        if o.checkpointer && !o.unpersisted {
            db.start_checkpointer().map_err(open_err("starting the checkpointer"))?;
        }
        ctx.note("opened", Value::Map(vec![(Value::Text("fresh".into()), Value::Bool(fresh))]));
        Ok(VaraqStore { db, free: Mutex::new((0..o.workers).rev().collect()) })
    }
}
struct VaraqStore {
    db: Arc<Db>,
    free: Mutex<Vec<usize>>,
}
impl VaraqStore {
    fn take(&self) -> Result<usize, Refusal> {
        self.free.lock().unwrap().pop().ok_or_else(|| {
            refusals().refuse("WorkerBusy", "every varaq worker is held by an open transaction")
        })
    }
    fn give(&self, worker: usize) {
        self.free.lock().unwrap().push(worker);
    }
    fn begin(&self) -> Result<Held<'_>, Refusal> {
        let worker = self.take()?;
        match self.db.begin(WorkerId(worker)) {
            Ok(txn) => Ok(Held { txn: Some(txn), worker, store: self }),
            Err(e) => {
                self.give(worker);
                Err(refuse(&e))
            }
        }
    }
}
struct Held<'s> {
    txn: Option<Transaction<'s>>,
    worker: usize,
    store: &'s VaraqStore,
}
impl<'s> Held<'s> {
    fn txn(&mut self) -> &mut Transaction<'s> {
        self.txn.as_mut().expect("open until ended")
    }
    fn end(&mut self) -> Transaction<'s> {
        self.txn.take().expect("open until ended")
    }
}
impl Drop for Held<'_> {
    fn drop(&mut self) {
        drop(self.txn.take());
        self.store.give(self.worker);
    }
}
fn rows(
    txn: &Transaction<'_>,
    (lo, hi): (Bound<&[u8]>, Bound<&[u8]>),
    limit: usize,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>, Refusal> {
    let mut out = Vec::new();
    if limit == 0 {
        return Ok(out);
    }
    let (from, skip): (Vec<u8>, Option<Vec<u8>>) = match lo {
        Bound::Included(k) => (k.to_vec(), None),
        Bound::Excluded(k) => (k.to_vec(), Some(k.to_vec())),
        Bound::Unbounded => (Vec::new(), None),
    };
    txn.scan_limit(&from, usize::MAX, |k, v| {
        if skip.as_deref() == Some(k) {
            return Step::Continue;
        }
        let past = match hi {
            Bound::Excluded(h) => k >= h,
            Bound::Included(h) => k > h,
            Bound::Unbounded => false,
        };
        if past {
            return Step::Stop;
        }
        out.push((k.to_vec(), v.to_vec()));
        if out.len() >= limit { Step::Stop } else { Step::Continue }
    })
    .map_err(|e| refuse(&e))?;
    for pair in out.windows(2) {
        assert!(pair[0].0 < pair[1].0, "varaq scanned keys out of order: {pair:?}");
    }
    Ok(out)
}
impl Store for VaraqStore {
    type Session<'s> = VaraqSession<'s>;
    fn session(&self, _id: SessionId) -> VaraqSession<'_> {
        VaraqSession { store: self, held: None, acks: BTreeMap::new(), next: 0 }
    }
    fn verify(&self, req: &VerifyRequest) -> Result<Page, Refusal> {
        let held = self.begin()?;
        let txn = held.txn.as_ref().expect("open");
        let page = req.page(rows(txn, req.bounds(), req.page.max(1) as usize + 1)?);
        driver::cross_check(&page, |k| txn.get(k).map_err(|e| refuse(&e)))?;
        Ok(page)
    }
    fn maintain(&self, name: &str) -> Result<(), Refusal> {
        match name {
            "checkpoint" => self.db.checkpoint().map_err(|e| refuse(&e)),
            _ => Err(Refusal::not_supported(format!("maintain {name:?}"))),
        }
    }
    fn shutdown(self) -> Result<(), Refusal> {
        self.db.stop_checkpointer();
        self.db.checkpoint().map_err(|e| refuse(&e))
    }
}
struct VaraqSession<'s> {
    store: &'s VaraqStore,
    held: Option<Held<'s>>,
    acks: BTreeMap<u64, Ack<'s>>,
    next: u64,
}
impl<'s> VaraqSession<'s> {
    fn held(&mut self) -> Result<&mut Held<'s>, Refusal> {
        self.held.as_mut().ok_or_else(|| Refusal::bad_call("no transaction open"))
    }
}
impl Session for VaraqSession<'_> {
    fn begin(&mut self, _write: bool, mode: &str) -> Result<(), Refusal> {
        if mode != MODE {
            return Err(Refusal::not_supported(format!("mode {mode:?}")));
        }
        self.held = Some(self.store.begin()?);
        Ok(())
    }
    fn commit(&mut self) -> Result<Option<u64>, Refusal> {
        let mut held =
            self.held.take().ok_or_else(|| Refusal::bad_call("commit outside a transaction"))?;
        let txn = held.end();
        let outcome = txn.commit();
        drop(held);
        outcome.map(|()| None).map_err(|e| refuse(&e))
    }
    fn abort(&mut self) -> Result<(), Refusal> {
        let Some(mut held) = self.held.take() else { return Ok(()) };
        let outcome = held.txn().abort();
        drop(held);
        outcome.map_err(|e| refuse(&e))
    }
    fn publish(&mut self) -> Result<u64, Refusal> {
        let mut held =
            self.held.take().ok_or_else(|| Refusal::bad_call("publish outside a transaction"))?;
        let txn = held.end();
        let ack = txn.precommit();
        drop(held);
        let ack = ack.map_err(|e| refuse(&e))?;
        let ticket = self.next;
        self.next += 1;
        self.acks.insert(ticket, ack);
        Ok(ticket)
    }
    fn await_ack(&mut self, ticket: u64) -> Result<Option<u64>, Refusal> {
        let ack = self
            .acks
            .remove(&ticket)
            .ok_or_else(|| Refusal::bad_call(format!("no published transaction {ticket}")))?;
        ack.wait().map(|()| None).map_err(|e| refuse(&e))
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
        self.held()?.txn().get(key).map_err(|e| refuse(&e))
    }
    fn get_many(&mut self, keys: &[Bytes]) -> Result<Vec<Option<Vec<u8>>>, Refusal> {
        let txn = self.held()?.txn();
        keys.iter().map(|k| txn.get(k).map_err(|e| refuse(&e))).collect()
    }
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<Option<u64>, Refusal> {
        self.held()?.txn().insert(key, value).map(|()| None).map_err(|e| refuse(&e))
    }
    fn delete(&mut self, key: &[u8]) -> Result<Option<u64>, Refusal> {
        self.held()?.txn().remove(key).map(|_| None).map_err(|e| refuse(&e))
    }
    fn scan(&mut self, req: &ScanRequest) -> Result<Page, Refusal> {
        let txn = self.held()?.txn();
        let Some(bounds) = req.bounds() else { return Ok(Page::default()) };
        if req.reverse {
            let all = rows(txn, bounds, usize::MAX)?;
            Ok(req.page(all.into_iter().rev()))
        } else {
            Ok(req.page(rows(txn, bounds, req.take() + 1)?))
        }
    }
}
