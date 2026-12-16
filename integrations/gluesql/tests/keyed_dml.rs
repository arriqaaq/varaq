//! UPDATE and DELETE read their rows by primary key or index where the WHERE clause allows it, a
//! change to the vendored GlueSQL core (vendor/README.md). They must change exactly the rows a
//! full scan would: each statement here runs on a keyed, indexed table and on the same rows in a
//! table with neither, and the two must agree.

use {
    gluesql_core::{
        ast::IndexOperator,
        plan::{StatementPlanKind, TableAccessPlan},
        prelude::{Glue, Payload},
    },
    varaq_gluesql::{Database, Options, VaraqStorage},
};

const TABLES: &str = "
    CREATE TABLE keyed (id INTEGER PRIMARY KEY, v INTEGER, s TEXT);
    CREATE INDEX keyed_v ON keyed (v);
    CREATE INDEX keyed_s ON keyed (s);
    CREATE TABLE plain (id INTEGER, v INTEGER, s TEXT);
";

/// Twenty rows: `v` repeats, and every fifth `s` is NULL.
fn rows() -> String {
    (1..=20)
        .map(|id| {
            let s = if id % 5 == 0 {
                "NULL".to_owned()
            } else {
                format!("'{}'", (b'a' + id % 4) as char)
            };
            format!("({id}, {}, {s})", id % 7)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn setup(db: &Database) -> Glue<VaraqStorage<'_>> {
    let mut glue = db.glue().unwrap();
    glue.execute(TABLES).unwrap();
    let rows = rows();
    glue.execute(format!("INSERT INTO keyed VALUES {rows}; INSERT INTO plain VALUES {rows};"))
        .unwrap();
    glue
}

fn contents(glue: &mut Glue<VaraqStorage<'_>>, table: &str) -> Vec<Payload> {
    glue.execute(format!("SELECT id, v, s FROM {table} ORDER BY id")).unwrap()
}

/// The outcome of a statement, with an error reduced to the fact that there was one: the two
/// tables differ in name, so their messages can too.
fn outcome(result: gluesql_core::error::Result<Vec<Payload>>) -> Result<Vec<Payload>, ()> {
    result.map_err(|_| ())
}

fn access(glue: &mut Glue<VaraqStorage<'_>>, sql: &str) -> TableAccessPlan {
    match glue.plan(sql).unwrap().pop().unwrap().kind {
        StatementPlanKind::Update { access, .. } | StatementPlanKind::Delete { access, .. } => {
            access
        }
        kind => panic!("{sql}: expected UPDATE or DELETE, got {kind:?}"),
    }
}

const WHERES: &[&str] = &[
    "id = 3",
    "3 = id",
    "(id = 3)",
    "id = 3 AND v > 0",
    "id = 3 AND v < 0",
    "v > 0 AND id = 3",
    "id = 99",
    "id = 1 + 2",
    "id = CAST('4' AS INTEGER)",
    "id = 3.0",
    "id = 3.5",
    "id = '3'",
    "id = 'x'",
    "id = NULL",
    "id = 3 OR id = 4",
    "v = 5",
    "v > 5",
    "v >= 5 AND id < 15",
    "5 < v",
    "v < 2",
    "v <= 2 AND s = 'b'",
    "v = 5.5",
    "s = 'b'",
    "s > 'b'",
    "s IS NULL",
    "s IS NOT NULL",
    "s IS NULL AND id > 10",
    "v = id",
];

#[test]
fn update_changes_the_rows_a_scan_would() {
    for where_ in WHERES {
        let db = Database::in_memory(Options::default()).unwrap();
        let mut glue = setup(&db);
        let keyed = outcome(glue.execute(format!("UPDATE keyed SET s = 'z' WHERE {where_}")));
        let plain = outcome(glue.execute(format!("UPDATE plain SET s = 'z' WHERE {where_}")));

        assert_eq!(keyed, plain, "UPDATE ... WHERE {where_}");
        assert_eq!(contents(&mut glue, "keyed"), contents(&mut glue, "plain"), "WHERE {where_}");
    }
}

#[test]
fn delete_removes_the_rows_a_scan_would() {
    for where_ in WHERES {
        let db = Database::in_memory(Options::default()).unwrap();
        let mut glue = setup(&db);
        let keyed = outcome(glue.execute(format!("DELETE FROM keyed WHERE {where_}")));
        let plain = outcome(glue.execute(format!("DELETE FROM plain WHERE {where_}")));

        assert_eq!(keyed, plain, "DELETE ... WHERE {where_}");
        assert_eq!(contents(&mut glue, "keyed"), contents(&mut glue, "plain"), "WHERE {where_}");
    }
}

/// An UPDATE that moves rows within the index it reads them through changes each once, and leaves
/// the index in step with the rows.
#[test]
fn update_through_an_index_it_changes() {
    let db = Database::in_memory(Options::default()).unwrap();
    let mut glue = setup(&db);

    for sql in ["UPDATE {} SET v = v + 10 WHERE v > 3", "UPDATE {} SET s = 'a' WHERE s IS NULL"] {
        let keyed = glue.execute(sql.replace("{}", "keyed")).unwrap();
        let plain = glue.execute(sql.replace("{}", "plain")).unwrap();
        assert_eq!(keyed, plain, "{sql}");
    }
    assert_eq!(contents(&mut glue, "keyed"), contents(&mut glue, "plain"));

    for where_ in ["v > 13", "v = 15", "v < 4", "s = 'a'", "s IS NULL"] {
        let keyed =
            glue.execute(format!("SELECT id FROM keyed WHERE {where_} ORDER BY id")).unwrap();
        let plain =
            glue.execute(format!("SELECT id FROM plain WHERE {where_} ORDER BY id")).unwrap();
        assert_eq!(keyed, plain, "SELECT ... WHERE {where_}");
    }
}

#[test]
fn keyed_statements_are_planned_as_lookups() {
    let db = Database::in_memory(Options::default()).unwrap();
    let mut glue = setup(&db);

    let lookup = |access: TableAccessPlan| matches!(access, TableAccessPlan::PrimaryKey { .. });
    let index = |access: TableAccessPlan, name: &str, op: IndexOperator| {
        matches!(access, TableAccessPlan::Index { name: n, predicate: Some(p), .. }
            if n == name && p.operator == op)
    };

    assert!(lookup(access(&mut glue, "UPDATE keyed SET s = 'z' WHERE id = 3")));
    assert!(lookup(access(&mut glue, "DELETE FROM keyed WHERE v = 1 AND id = 3")));
    assert!(index(
        access(&mut glue, "UPDATE keyed SET s = 'z' WHERE v = 1"),
        "keyed_v",
        IndexOperator::Eq
    ));
    assert!(index(
        access(&mut glue, "DELETE FROM keyed WHERE v > 1"),
        "keyed_v",
        IndexOperator::Gt
    ));
    assert!(index(
        access(&mut glue, "DELETE FROM keyed WHERE s IS NULL"),
        "keyed_s",
        IndexOperator::Eq
    ));

    for sql in [
        "UPDATE keyed SET s = 'z'",
        "UPDATE keyed SET s = 'z' WHERE id = 3 OR id = 4",
        "DELETE FROM keyed WHERE v = id",
        "DELETE FROM plain WHERE id = 3",
    ] {
        assert_eq!(access(&mut glue, sql), TableAccessPlan::FullScan, "{sql}");
    }
}

/// The lookups run: a row a scan would read, and a lookup skips, fails the clause (`v` is 0 on
/// it), so the statement succeeds only if the rows are read by key or through the index. Where
/// the bound does not fit the index, the statement scans and fails as the plain table's does.
#[test]
fn lookups_read_only_their_rows() {
    for (where_, by_lookup) in [
        ("10 / v > 0 AND id = 3", true),
        ("id = 3 AND 10 / v > 0", true),
        ("10 / v > 0 AND v = 5", true),
        ("10 / v > 0 AND v >= 5", true),
        ("10 / v > 0 AND s IS NULL AND id = 5", true),
        ("10 / v > 0 AND v = 5.5", false),
        ("10 / v > 0 AND id = 3.5", false),
        ("10 / v > 0 AND id > 3", false),
    ] {
        let db = Database::in_memory(Options::default()).unwrap();
        let mut glue = setup(&db);
        let keyed = glue.execute(format!("UPDATE keyed SET s = 'z' WHERE {where_}"));
        let plain = glue.execute(format!("UPDATE plain SET s = 'z' WHERE {where_}"));

        assert!(plain.is_err(), "a scan of the plain table fails: {where_}");
        assert_eq!(keyed.is_ok(), by_lookup, "WHERE {where_}: {keyed:?}");

        let keyed = glue.execute(format!("DELETE FROM keyed WHERE {where_}"));
        assert_eq!(keyed.is_ok(), by_lookup, "DELETE ... WHERE {where_}: {keyed:?}");
    }
}
