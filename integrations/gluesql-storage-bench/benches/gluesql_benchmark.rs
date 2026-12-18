//! GlueSQL's benchmark (storages/sled-storage/benches/sled_benchmark.rs, removed with the sled
//! storage in #2066), run on each storage. Its statements, table and criterion's default
//! settings are kept; only the storage changes. The `_pk` benchmarks are additions: the same
//! statements on a table whose `id` is the primary key.
//!
//! `BACKENDS=redb,varaq-file cargo bench` runs some of the storages.

use {
    criterion::{Criterion, criterion_group, criterion_main},
    gluesql_storage_bench::{Backend, Sql, with_backend},
    std::path::PathBuf,
};

const ITEM_SIZE: u32 = 5000;

fn backends() -> Vec<Backend> {
    match std::env::var("BACKENDS") {
        Ok(names) => names.split(',').filter_map(Backend::parse).collect(),
        Err(_) => Backend::ALL.to_vec(),
    }
}

fn dir(name: &str, backend: Backend) -> PathBuf {
    PathBuf::from("data").join(format!("{name}-{}", backend.name()))
}

fn table(name: &str, primary_key: bool) -> String {
    let id = if primary_key { "id INTEGER PRIMARY KEY" } else { "id INTEGER" };
    format!(
        "
        CREATE TABLE {name} (
            {id},
            field_one TEXT,
            field_two TEXT,
            field_three TEXT
        );"
    )
}

fn bench_insert(c: &mut Criterion, primary_key: bool) {
    let name = if primary_key { "insert_one_pk" } else { "insert_one" };
    for backend in backends() {
        with_backend(backend, &dir(name, backend), |glue: &mut dyn Sql| {
            glue.exec(&table("Testing", primary_key));
            let mut id = 0;
            c.bench_function(&format!("{name}/{}", backend.name()), |b| {
                b.iter(|| {
                    let query_str = format!(
                        "INSERT INTO Testing
                 VALUES ({:#}, 'Testing 1', 'Testing 2', 'Testing 3');",
                        &id
                    );
                    id += 1;

                    glue.exec(&query_str);
                });
            });
        });
    }
}

fn selects(c: &mut Criterion, glue: &mut dyn Sql, backend: Backend, suffix: &str) {
    let mut id = 0;
    c.bench_function(&format!("select_one{suffix}/{}", backend.name()), |b| {
        b.iter(|| {
            let query_str = format!("SELECT * FROM Testing WHERE id = {id}");

            id += 1;
            if id >= ITEM_SIZE {
                id = 1;
            }

            glue.exec(&query_str);
        });
    });
    c.bench_function(&format!("select_many{suffix}/{}", backend.name()), |b| {
        b.iter(|| {
            let query_str = format!(
                "SELECT * FROM Testing WHERE id > {} AND id < {}",
                id,
                id + 50
            );

            id += 1;
            if id >= ITEM_SIZE {
                id = 1;
            }

            glue.exec(&query_str);
        });
    });
}

fn bench_select(c: &mut Criterion, primary_key: bool) {
    let suffix = if primary_key { "_pk" } else { "" };
    for backend in backends() {
        with_backend(backend, &dir(&format!("select{suffix}"), backend), |glue: &mut dyn Sql| {
            let mut sqls = table("Testing", primary_key);
            for i in 0..ITEM_SIZE {
                sqls += &*format!(
                    "INSERT INTO Testing
                 VALUES ({:#}, 'Testing 1', 'Testing 2', 'Testing 3');",
                    &i
                );
            }
            glue.exec(&sqls);
            selects(c, glue, backend, suffix);
        });
    }
}

fn bench_select_tainted(c: &mut Criterion) {
    for backend in backends() {
        with_backend(backend, &dir("select_tainted", backend), |glue: &mut dyn Sql| {
            let mut sqls = table("Testing", false) + &table("TestingTainted", false);
            for i in 0..ITEM_SIZE {
                sqls += &*format!(
                    "INSERT INTO Testing
                 VALUES ({0:#}, 'Testing 1', 'Testing 2', 'Testing 3');
                 INSERT INTO TestingTainted
                 VALUES ({0:#}, 'Testing_tainted 1', 'Testing_tainted 2', 'Testing_tainted 3');",
                    &i
                );
            }
            glue.exec(&sqls);
            selects(c, glue, backend, "_tainted");
        });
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
