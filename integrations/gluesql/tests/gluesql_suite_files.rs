//! GlueSQL's storage test suite again, on a store over files: every commit is forced to the log.

use {
    gluesql_core::prelude::Glue,
    std::path::PathBuf,
    test_suite::*,
    varaq_gluesql::{Database, Options, VaraqStorage},
};

struct FileTester {
    glue: Glue<VaraqStorage<'static>>,
    dir: PathBuf,
}

impl Drop for FileTester {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn dir(namespace: &str) -> PathBuf {
    std::env::temp_dir().join(format!("varaq-gluesql-suite-{}", std::process::id())).join(namespace)
}

impl Tester<VaraqStorage<'static>> for FileTester {
    fn new(namespace: &str) -> Self {
        let dir = dir(namespace);
        let _ = std::fs::remove_dir_all(&dir);
        let options =
            Options { workers: 1, pool_pages: 256, log_ring_bytes: 1 << 20, ..Options::default() };
        let database = Box::leak(Box::new(Database::open(&dir, options).expect("store on files")));
        Self { glue: database.glue().expect("a free connection"), dir }
    }

    fn get_glue(&mut self) -> &mut Glue<VaraqStorage<'static>> {
        &mut self.glue
    }
}

generate_store_tests!(test, FileTester);
generate_transaction_tests!(test, FileTester);
generate_index_tests!(test, FileTester);
generate_alter_table_tests!(test, FileTester);
generate_transaction_index_tests!(test, FileTester);
