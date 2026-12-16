//! GlueSQL's own benchmark, run against every storage.
//!
//! `insert_one`, `select_one`, `select_many` and the `_tainted` pair are GlueSQL's
//! benchmark (gluesql_sled_storage 0.20, benches/sled_benchmark.rs) as written: tables without a
//! primary key, so `WHERE id = n` reads the whole table. The `_pk` benchmarks are additions:
//! the same statements on tables whose `id` is the primary key.
//!
//! `BACKENDS=redb,varaq-file cargo bench` runs some of the storages.

use {
    criterion::{
        BenchmarkGroup, Criterion, criterion_group, criterion_main, measurement::WallTime,
    },
    std::time::Duration,
    varaq_gluesql_bench::{Backend, Sql, scratch, with_backend},
};

const ITEM_SIZE: u32 = 5000;
const POOL_PAGES: usize = 16_384;

fn backends() -> Vec<Backend> {
    match std::env::var("BACKENDS") {
        Ok(names) => names.split(',').filter_map(Backend::parse).collect(),
        Err(_) => Backend::ALL.to_vec(),
    }
}

fn group<'c>(c: &'c mut Criterion, name: &str) -> BenchmarkGroup<'c, WallTime> {
    let mut group = c.benchmark_group(name);
    group
        .sample_size(20)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3));
    group
}

fn table(name: &str, primary_key: bool) -> String {
    let id = if primary_key { "id INTEGER PRIMARY KEY" } else { "id INTEGER" };
    format!("CREATE TABLE {name} ({id}, field_one TEXT, field_two TEXT, field_three TEXT);")
}

fn bench_insert(c: &mut Criterion, primary_key: bool) {
    let name = if primary_key { "insert_one_pk" } else { "insert_one" };
    for backend in backends() {
        let dir = scratch(&format!("{name}-{}", backend.name()));
        with_backend(backend, &dir, POOL_PAGES, |sql: &mut dyn Sql| {
            sql.exec(&table("Testing", primary_key));
            let mut id = 0;
            group(c, name).bench_function(backend.name(), |b| {
                b.iter(|| {
                    let query = format!(
                        "INSERT INTO Testing VALUES ({id:#}, 'Testing 1', 'Testing 2', 'Testing 3');"
                    );
                    id += 1;
                    sql.exec(&query);
                });
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn selects(c: &mut Criterion, sql: &mut dyn Sql, backend: Backend, suffix: &str) {
    let mut id = 0;
    group(c, &format!("select_one{suffix}")).bench_function(backend.name(), |b| {
        b.iter(|| {
            let query = format!("SELECT * FROM Testing WHERE id = {id}");
            id += 1;
            if id >= ITEM_SIZE {
                id = 1;
            }
            sql.exec(&query);
        });
    });
    group(c, &format!("select_many{suffix}")).bench_function(backend.name(), |b| {
        b.iter(|| {
            let query = format!("SELECT * FROM Testing WHERE id > {} AND id < {}", id, id + 50);
            id += 1;
            if id >= ITEM_SIZE {
                id = 1;
            }
            sql.exec(&query);
        });
    });
}

fn bench_select(c: &mut Criterion, primary_key: bool) {
    let suffix = if primary_key { "_pk" } else { "" };
    for backend in backends() {
        let dir = scratch(&format!("select{suffix}-{}", backend.name()));
        with_backend(backend, &dir, POOL_PAGES, |sql: &mut dyn Sql| {
            let mut sqls = table("Testing", primary_key);
            for i in 0..ITEM_SIZE {
                sqls += &format!(
                    "INSERT INTO Testing VALUES ({i:#}, 'Testing 1', 'Testing 2', 'Testing 3');"
                );
            }
            sql.exec(&sqls);
            selects(c, sql, backend, suffix);
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn bench_select_tainted(c: &mut Criterion) {
    for backend in backends() {
        let dir = scratch(&format!("select-tainted-{}", backend.name()));
        with_backend(backend, &dir, POOL_PAGES, |sql: &mut dyn Sql| {
            let mut sqls = table("Testing", false) + &table("TestingTainted", false);
            for i in 0..ITEM_SIZE {
                sqls += &format!(
                    "INSERT INTO Testing VALUES ({i:#}, 'Testing 1', 'Testing 2', 'Testing 3');
                     INSERT INTO TestingTainted
                     VALUES ({i:#}, 'Testing_tainted 1', 'Testing_tainted 2', 'Testing_tainted 3');"
                );
            }
            sql.exec(&sqls);
            selects(c, sql, backend, "_tainted");
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn gluesql(c: &mut Criterion) {
    bench_insert(c, false);
    bench_select(c, false);
    bench_select_tainted(c);
    bench_insert(c, true);
    bench_select(c, true);
}

criterion_group!(benches, gluesql);
criterion_main!(benches);
