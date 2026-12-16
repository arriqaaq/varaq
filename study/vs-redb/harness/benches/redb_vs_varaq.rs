//! redb's comparison benchmark (`crates/redb-bench-compare/benches/lmdb_benchmark.rs` at the
//! pinned commit), with varaq in place of the other engines. redb is set up exactly as there;
//! the workload is `redb_bench::benchmark`, unchanged.
//!
//! `VS_REDB_ENGINES` picks the engines and their order (default `redb,varaq`), so each can run
//! in its own process. `REDB_BENCHMARK_DIR` is where the files go, as in redb's harness.
//! Besides redb's table, each engine's results are printed as `result<TAB>engine<TAB>row<TAB>
//! value` lines, with rates in units per second, latencies in seconds and sizes in bytes.

use redb_bench::{BenchDatabase, RedbBenchDatabase, RedbBenchDatabaseConnection};
use redb_bench::{CACHE_SIZE, ResultType, benchmark, benchmark_dir, print_results_table};
use std::fs;
use std::path::PathBuf;
use tempfile::{NamedTempFile, TempDir};
use vs_redb_bench::{VaraqBenchDatabase, print_file_sizes};

/// redb's adapter, unchanged, except that just before it compacts (right after the harness
/// measures the uncompacted size) the file's length and allocated bytes are printed.
struct SizedRedb<'a> {
    inner: RedbBenchDatabase<'a>,
    path: PathBuf,
}

impl BenchDatabase for SizedRedb<'_> {
    type C<'db>
        = RedbBenchDatabaseConnection<'db>
    where
        Self: 'db;

    fn db_type_name() -> &'static str {
        RedbBenchDatabase::db_type_name()
    }

    fn connect(&self) -> Self::C<'_> {
        self.inner.connect()
    }

    fn compact(&mut self) -> bool {
        print_file_sizes("redb", &self.path);
        let compacted = self.inner.compact();
        print_file_sizes("redb (compacted)", &self.path);
        compacted
    }
}

/// A connection per thread of the 32-thread read phase, plus the one the harness keeps open.
const VARAQ_WORKERS: usize = 33;
const PAGE_SIZE: usize = 4096;

fn raw(result: &ResultType) -> String {
    match result {
        ResultType::Throughput { count, duration, .. } => {
            format!("{:.3}", *count as f64 / duration.as_secs_f64())
        }
        ResultType::Latency(d) => format!("{:.6}", d.as_secs_f64()),
        ResultType::SizeInBytes(b) => b.to_string(),
        ResultType::NA => "NA".to_string(),
    }
}

fn main() {
    let engines = std::env::var("VS_REDB_ENGINES").unwrap_or_else(|_| "redb,varaq".to_string());
    let tmpdir = benchmark_dir().join(".benchmark");
    fs::create_dir(&tmpdir).unwrap();

    let mut all: Vec<(&str, Vec<(String, ResultType)>)> = Vec::new();
    for engine in engines.split(',') {
        match engine {
            "redb" => {
                let results = {
                    let tmpfile: NamedTempFile = NamedTempFile::new_in(&tmpdir).unwrap();
                    let mut db = redb::Database::builder()
                        .set_cache_size(CACHE_SIZE)
                        .create(tmpfile.path())
                        .unwrap();
                    let table = SizedRedb {
                        inner: RedbBenchDatabase::new(&mut db),
                        path: tmpfile.path().to_path_buf(),
                    };
                    benchmark(table, tmpfile.path())
                };
                all.push(("redb", results));
            }
            "varaq" => {
                let results = {
                    let dir: TempDir = tempfile::tempdir_in(&tmpdir).unwrap();
                    let db = VaraqBenchDatabase::create(
                        dir.path(),
                        VARAQ_WORKERS,
                        CACHE_SIZE / PAGE_SIZE,
                    );
                    benchmark(db, dir.path())
                };
                all.push(("varaq", results));
            }
            other => panic!("unknown engine {other}"),
        }
    }
    fs::remove_dir_all(&tmpdir).unwrap();

    for (engine, results) in &all {
        for (row, result) in results {
            println!("result\t{engine}\t{row}\t{}", raw(result));
        }
    }
    print_results_table(&all);
}
