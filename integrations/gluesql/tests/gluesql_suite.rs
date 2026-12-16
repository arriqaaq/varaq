//! GlueSQL's own storage test suite, run against a Varaq store in memory.

use {
    gluesql_core::prelude::Glue,
    test_suite::*,
    varaq_gluesql::{Database, Options, VaraqStorage},
};

struct VaraqTester {
    glue: Glue<VaraqStorage<'static>>,
}

impl Tester<VaraqStorage<'static>> for VaraqTester {
    fn new(_namespace: &str) -> Self {
        // A connection borrows its database, and a tester must own both: each test's small
        // in-memory store is leaked for the life of the test process.
        let options = Options { workers: 1, pool_pages: 256, ..Options::default() };
        let database = Box::leak(Box::new(Database::in_memory(options).expect("in-memory store")));
        Self { glue: database.glue().expect("a free connection") }
    }

    fn get_glue(&mut self) -> &mut Glue<VaraqStorage<'static>> {
        &mut self.glue
    }
}

generate_store_tests!(test, VaraqTester);
generate_transaction_tests!(test, VaraqTester);
generate_index_tests!(test, VaraqTester);
generate_alter_table_tests!(test, VaraqTester);
generate_alter_table_index_tests!(test, VaraqTester);
generate_transaction_alter_table_tests!(test, VaraqTester);
generate_transaction_index_tests!(test, VaraqTester);
generate_metadata_index_tests!(test, VaraqTester);
