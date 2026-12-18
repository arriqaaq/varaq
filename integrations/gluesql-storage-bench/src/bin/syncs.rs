//! Runs `insert_one`'s statement N times on one storage, to count its sync calls under strace:
//! `strace -f -c -e trace=fsync,fdatasync,sync_file_range,msync syncs <backend> <n>`.

use {
    gluesql_storage_bench::{Backend, with_backend},
    std::path::Path,
};

fn main() {
    let mut args = std::env::args().skip(1);
    let backend = Backend::parse(&args.next().unwrap()).unwrap();
    let n: u32 = args.next().unwrap().parse().unwrap();
    with_backend(backend, Path::new("data/syncs"), |glue| {
        glue.exec(
            "CREATE TABLE Testing (id INTEGER, field_one TEXT, field_two TEXT, field_three TEXT);",
        );
        eprintln!("setup done");
        for id in 0..n {
            glue.exec(&format!(
                "INSERT INTO Testing VALUES ({id}, 'Testing 1', 'Testing 2', 'Testing 3');"
            ));
        }
    });
}
