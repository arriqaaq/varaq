//! Runs the TPC-C-derived workload (see `varaq_gluesql_bench::tpcc`) on one or more engines.
//!
//! ```sh
//! cargo run --release --bin tpcc -- --engines varaq-file,sqlite-wal-full --scale tiny \
//!     --warehouses 1 --threads 1 --seconds 30
//! ```

use {
    rand::{SeedableRng, rngs::SmallRng},
    std::{
        path::{Path, PathBuf},
        time::{Duration, Instant},
    },
    varaq_gluesql::{Durability, Isolation},
    varaq_gluesql_bench::{
        conn::{Conn, Glue20Sled, Glue21, LOG_RING_BYTES, NativeSqlite, Timed, VaraqConfig, varaq},
        scratch,
        tpcc::{self, Kind, Scale, Stats, Terminal},
    },
};

const ENGINES: &[&str] = &[
    "sqlite-memory",
    "sqlite-wal-full",
    "sqlite-wal-normal",
    "gluesql-memory",
    "gluesql-sqlite-memory",
    "gluesql-sqlite-file",
    "gluesql-redb",
    "gluesql-sled",
    "varaq-memory",
    "varaq-file",
    "varaq-file-eventual",
    "varaq-memory-si",
    "varaq-file-si",
];

/// Engines one connection at a time can use; the rest take one connection per terminal.
fn single_connection(engine: &str) -> bool {
    !(engine.starts_with("varaq") || engine.starts_with("sqlite-wal"))
}

struct Args {
    engines: Vec<String>,
    scale: Scale,
    threads: usize,
    seconds: u64,
    pool_pages: usize,
    /// Varaq's workers; as many as there are terminals unless given.
    workers: Option<usize>,
    checkpointer: bool,
    seed: u64,
    profile: bool,
}

impl Args {
    fn varaq(&self) -> VaraqConfig {
        VaraqConfig {
            workers: self.workers.unwrap_or(self.threads).max(1),
            pool_pages: self.pool_pages,
            checkpointer: self.checkpointer,
        }
    }
}

fn args() -> Args {
    let mut args = Args {
        engines: ENGINES.iter().map(|e| (*e).to_owned()).collect(),
        scale: Scale::TINY,
        threads: 1,
        seconds: 30,
        pool_pages: 65_536,
        workers: None,
        checkpointer: true,
        seed: 42,
        profile: false,
    };
    let mut warehouses = None;
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let value = it.next().unwrap_or_else(|| panic!("{flag} needs a value"));
        match flag.as_str() {
            "--engines" => args.engines = value.split(',').map(str::to_owned).collect(),
            "--scale" => args.scale = Scale::parse(&value).expect("scale: spec, small or tiny"),
            "--warehouses" => warehouses = Some(value.parse().expect("warehouses")),
            "--threads" => args.threads = value.parse().expect("threads"),
            "--seconds" => args.seconds = value.parse().expect("seconds"),
            "--pool-pages" => args.pool_pages = value.parse().expect("pool pages"),
            "--workers" => args.workers = Some(value.parse().expect("workers")),
            "--checkpointer" => args.checkpointer = value == "on",
            "--seed" => args.seed = value.parse().expect("seed"),
            "--profile" => args.profile = value == "on",
            other => panic!("unknown flag {other}"),
        }
    }
    if let Some(warehouses) = warehouses {
        args.scale.warehouses = warehouses;
    }
    // Each terminal holds a connection, and each connection holds a worker.
    assert!(
        args.workers.is_none_or(|workers| workers >= args.threads),
        "--workers must be at least --threads: each terminal needs a worker of its own"
    );
    for engine in &args.engines {
        assert!(ENGINES.contains(&engine.as_str()), "unknown engine {engine}");
    }
    args
}

struct Report {
    load: Duration,
    indexed: bool,
    stats: Stats,
    elapsed: Duration,
    check: Result<(), String>,
}

fn terminals<'a, C: Conn + 'a>(args: &Args, connect: impl Fn() -> C + Sync) -> Stats {
    let deadline = Instant::now() + Duration::from_secs(args.seconds);
    let mut total = Stats::default();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..args.threads)
            .map(|t| {
                let connect = &connect;
                s.spawn(move || {
                    let mut conn = connect();
                    let mut terminal = Terminal {
                        scale: args.scale,
                        home: (t as i64 % args.scale.warehouses) + 1,
                        rng: SmallRng::seed_from_u64(args.seed + 1 + t as u64),
                    };
                    tpcc::drive(&mut conn, &mut terminal, deadline)
                })
            })
            .collect();
        for handle in handles {
            total.merge(handle.join().expect("terminal"));
        }
    });
    total
}

fn profile<C>(timed: &Timed<C>, elapsed: Duration) {
    for (verb, (count, spent)) in &timed.spent {
        eprintln!(
            "    {verb:<8} {count:>8} statements  {:>8.1} ms  {:>5.1}% of the run  {:>8.1} µs each",
            spent.as_secs_f64() * 1e3,
            100.0 * spent.as_secs_f64() / elapsed.as_secs_f64(),
            spent.as_secs_f64() * 1e6 / *count as f64
        );
    }
}

/// Runs one terminal on `conn`, timing its statements if asked.
fn drive_one(args: &Args, conn: &mut dyn Conn) -> (Stats, Duration) {
    let started = Instant::now();
    let mut terminal =
        Terminal { scale: args.scale, home: 1, rng: SmallRng::seed_from_u64(args.seed + 1) };
    let deadline = started + Duration::from_secs(args.seconds);
    let stats = if args.profile {
        let mut timed = Timed::new(conn);
        let stats = tpcc::drive(&mut timed, &mut terminal, deadline);
        profile(&timed, started.elapsed());
        stats
    } else {
        tpcc::drive(conn, &mut terminal, deadline)
    };
    (stats, started.elapsed())
}

/// Loads and runs on one connection, for engines that cannot open a second.
fn on_one(args: &Args, conn: &mut dyn Conn) -> Report {
    assert_eq!(args.threads, 1, "this engine takes one connection");
    let started = Instant::now();
    let indexed = tpcc::load(conn, args.scale, args.seed);
    let load = started.elapsed();
    let (stats, elapsed) = drive_one(args, conn);
    let check = tpcc::check(conn, args.scale);
    Report { load, indexed, stats, elapsed, check }
}

/// Loads on one connection, then runs a connection per terminal.
fn on_many<C: Conn>(args: &Args, connect: impl Fn() -> C + Sync) -> Report {
    let started = Instant::now();
    let indexed = tpcc::load(&mut connect(), args.scale, args.seed);
    let load = started.elapsed();
    let (stats, elapsed) = if args.threads == 1 {
        drive_one(args, &mut connect())
    } else {
        let started = Instant::now();
        (terminals(args, &connect), started.elapsed())
    };
    let check = tpcc::check(&mut connect(), args.scale);
    Report { load, indexed, stats, elapsed, check }
}

fn run(engine: &str, args: &Args, dir: &Path) -> Report {
    use gluesql_redb_storage::RedbStorage;
    use gluesql_sqlite_storage::SqliteStorage;
    let config = args.varaq();
    match engine {
        "sqlite-memory" => on_one(args, &mut NativeSqlite::open(None, "FULL")),
        "sqlite-wal-full" => {
            on_many(args, || NativeSqlite::open(Some(&dir.join("db.sqlite")), "FULL"))
        }
        "sqlite-wal-normal" => {
            on_many(args, || NativeSqlite::open(Some(&dir.join("db.sqlite")), "NORMAL"))
        }
        "gluesql-memory" => {
            on_one(args, &mut Glue21::new(gluesql_memory_storage::MemoryStorage::default(), false))
        }
        "gluesql-sqlite-memory" => {
            on_one(args, &mut Glue21::new(SqliteStorage::in_memory().expect("sqlite"), true))
        }
        "gluesql-sqlite-file" => on_one(
            args,
            &mut Glue21::new(SqliteStorage::new(dir.join("db.sqlite")).expect("sqlite"), true),
        ),
        "gluesql-redb" => on_one(
            args,
            &mut Glue21::new(RedbStorage::new(dir.join("db.redb")).expect("redb"), true),
        ),
        "gluesql-sled" => {
            #[allow(deprecated)]
            let storage = gluesql_sled_storage::SledStorage::try_from(
                sled::Config::default().path(dir.join("sled")).mode(sled::Mode::HighThroughput),
            )
            .expect("sled");
            on_one(
                args,
                &mut Glue20Sled {
                    glue: gluesql_core_020::prelude::Glue::new(storage),
                    transactions: true,
                },
            )
        }
        "varaq-memory" | "varaq-memory-si" => {
            let isolation = isolation_of(engine);
            let db = varaq(None, config, Durability::Durable, isolation);
            on_many(args, || Glue21::new(db.connect().expect("connection"), true))
        }
        "varaq-file" | "varaq-file-eventual" | "varaq-file-si" => {
            let durability = if engine == "varaq-file-eventual" {
                Durability::Eventual
            } else {
                Durability::Durable
            };
            let db = varaq(
                Some(&dir.join("varaq")),
                config,
                durability,
                isolation_of(engine),
            );
            on_many(args, || Glue21::new(db.connect().expect("connection"), true))
        }
        other => panic!("unknown engine {other}"),
    }
}

/// The `-si` engines let writers run at once (Varaq's snapshot isolation); the others serialize
/// them, as SQLite does.
fn isolation_of(engine: &str) -> Isolation {
    if engine.ends_with("-si") { Isolation::Snapshot } else { Isolation::Serializable }
}

fn main() {
    let args = args();
    let scale = args.scale;
    println!(
        "TPC-C-derived mix: {} warehouse(s), {} items, {} customers and {} orders per district; \
         {} terminal(s), {} s",
        scale.warehouses, scale.items, scale.customers, scale.orders, args.threads, args.seconds
    );
    if args.engines.iter().any(|engine| engine.starts_with("varaq")) {
        let config = args.varaq();
        println!(
            "Varaq: {} worker(s), a pool of {} pages ({} MiB), a {} MiB log ring per worker, \
             checkpointer {} (stores on files)",
            config.workers,
            config.pool_pages,
            config.pool_pages * 4 / 1024,
            LOG_RING_BYTES >> 20,
            if config.checkpointer { "on" } else { "off" },
        );
    }
    println!(
        "| engine | load s | indexes | tx/s | New-Order/min | NO p50 ms | NO p99 ms | retries | \
         rollbacks | consistent |"
    );
    println!("|---|---:|---|---:|---:|---:|---:|---:|---:|---|");
    for engine in &args.engines {
        if args.threads > 1 && single_connection(engine) {
            println!("| {engine} | | | one connection only | | | | | | |");
            continue;
        }
        let dir: PathBuf = scratch(&format!("tpcc-{engine}"));
        let mut report = run(engine, &args, &dir);
        let seconds = report.elapsed.as_secs_f64();
        let new_orders = report.stats.committed[Kind::NewOrder.index()] as f64;
        println!(
            "| {engine} | {:.1} | {} | {:.0} | {:.0} | {:.2} | {:.2} | {} | {} | {} |",
            report.load.as_secs_f64(),
            if report.indexed { "yes" } else { "no" },
            report.stats.total() as f64 / seconds,
            new_orders * 60.0 / seconds,
            report.stats.percentile(0.5),
            report.stats.percentile(0.99),
            report.stats.retries,
            report.stats.rolled_back,
            match &report.check {
                Ok(()) => "yes".to_owned(),
                Err(e) => format!("NO: {e}"),
            }
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
