//! An index lookup compares its bound as the WHERE clause it came from does (a change to the
//! vendored GlueSQL core, vendor/README.md), and Decimal keys sort by value (this storage's own
//! encoding, src/keys.rs). Each query here runs on an indexed table and on the same rows in a
//! table without indexes, which GlueSQL reads in full, and the two must agree.

use {
    gluesql_core::prelude::{Glue, Payload},
    varaq_gluesql::{Database, Options, VaraqStorage},
};

const COLUMNS: &str = "(id INTEGER PRIMARY KEY, i INT32, u UINT8, d DATE, n DECIMAL, s TEXT)";

const DECIMALS: &[&str] =
    &["-1.5", "-0.5", "-0.25", "0", "0.25", "0.5", "0.50", "1.01", "1.1", "1.10", "2"];

/// Twenty-two rows: every column repeats values, and every seventh row is NULL throughout.
fn rows() -> String {
    (1..=22)
        .map(|id: i32| {
            if id % 7 == 0 {
                return format!("({id}, NULL, NULL, NULL, NULL, NULL)");
            }
            let n = DECIMALS[id as usize % DECIMALS.len()];
            format!(
                "({id}, {}, {}, '2024-01-{:02}', {n}, '{}')",
                id % 9 - 4,
                id % 5 * 60,
                id % 6 + 1,
                (b'a' + (id % 4) as u8) as char,
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn setup(db: &Database) -> Glue<VaraqStorage<'_>> {
    let mut glue = db.glue().unwrap();
    let rows = rows();
    glue.execute(format!(
        "CREATE TABLE indexed {COLUMNS};
         CREATE INDEX indexed_i ON indexed (i);
         CREATE INDEX indexed_u ON indexed (u);
         CREATE INDEX indexed_d ON indexed (d);
         CREATE INDEX indexed_n ON indexed (n);
         CREATE INDEX indexed_s ON indexed (s);
         CREATE TABLE plain {COLUMNS};
         INSERT INTO indexed VALUES {rows};
         INSERT INTO plain VALUES {rows};"
    ))
    .unwrap();
    glue
}

/// The outcome of a statement, with an error reduced to the fact that there was one: the two
/// tables differ in name, so their messages can too.
fn outcome(result: gluesql_core::error::Result<Vec<Payload>>) -> Result<Vec<Payload>, ()> {
    result.map_err(|_| ())
}

fn reads_an_index(glue: &mut Glue<VaraqStorage<'_>>, sql: &str) -> bool {
    format!("{:?}", glue.plan(sql).unwrap()).contains("Index {")
}

/// Each WHERE clause, and the column whose NULL rows an index lookup returns as well.
///
/// Storages order `NULL` after every value, so a range from a value up (`>`, `>=`) read through
/// an index ends with the rows whose column is `NULL`, though no comparison with a value holds
/// for them. GlueSQL's own suite expects those rows (`index/null.sql`). A bound that does not
/// convert to the column's type is compared row by row as the WHERE clause compares it, so it
/// returns no `NULL`.
const WHERES: &[(&str, Option<&str>)] = &[
    // INT32: integer bounds convert; fractions, text and values out of range do not.
    ("i = 2", None),
    ("i > 2", Some("i")),
    ("i >= -2", Some("i")),
    ("i < 0", None),
    ("i <= -3", None),
    ("2 < i", Some("i")),
    ("i = 2.0", None),
    ("i = 2.5", None),
    ("i > 2.5", None),
    ("i < -2.5", None),
    ("i >= 3000000000", None),
    ("i > -3000000000", None),
    ("i = '2'", None),
    ("i > CAST(1 AS INTEGER)", None),
    ("i IS NULL", None),
    ("i IS NOT NULL", None),
    // UINT8: a negative bound or one over 255 does not convert.
    ("u = 120", None),
    ("u > 60", Some("u")),
    ("u > -1", None),
    ("u < 300", None),
    ("u <= 59.5", None),
    // DATE: a text bound converts; a malformed one does not.
    ("d = '2024-01-03'", None),
    ("d > '2024-01-03'", Some("d")),
    ("d <= DATE '2024-01-03'", None),
    ("d < 'not a date'", None),
    ("d IS NULL", None),
    // DECIMAL: equal values of different scales are one value.
    ("n = 0.5", None),
    ("n = 0.50", None),
    ("n = 1.1", None),
    ("n = 1.10", None),
    ("n = 1.01", None),
    ("n > 0.25", Some("n")),
    ("n >= 1.01", Some("n")),
    ("n < 1.1", None),
    ("n <= -0.25", None),
    ("n > -0.5", Some("n")),
    ("n < 0", None),
    ("n = 1", None),
    ("n = 2", None),
    ("n IS NOT NULL", None),
    // TEXT
    ("s = 'b'", None),
    ("s > 'b'", Some("s")),
    ("s = 2", None),
];

#[test]
fn an_index_lookup_reads_the_rows_a_scan_would() {
    let db = Database::in_memory(Options::default()).unwrap();
    let mut glue = setup(&db);

    for (where_, nulls_of) in WHERES {
        let indexed = format!("SELECT * FROM indexed WHERE {where_}");
        assert!(reads_an_index(&mut glue, &indexed), "{indexed} is planned as an index lookup");

        let scanned = match nulls_of {
            Some(column) => format!("({where_}) OR {column} IS NULL"),
            None => (*where_).to_owned(),
        };
        let indexed = outcome(glue.execute(format!("{indexed} ORDER BY id")));
        let plain =
            outcome(glue.execute(format!("SELECT * FROM plain WHERE {scanned} ORDER BY id")));
        assert_eq!(indexed, plain, "WHERE {where_}");
    }
}

#[test]
fn an_index_lookup_deletes_the_rows_a_scan_would() {
    for (where_, _) in WHERES {
        let db = Database::in_memory(Options::default()).unwrap();
        let mut glue = setup(&db);
        let indexed = outcome(glue.execute(format!("DELETE FROM indexed WHERE {where_}")));
        let plain = outcome(glue.execute(format!("DELETE FROM plain WHERE {where_}")));
        assert_eq!(indexed, plain, "DELETE ... WHERE {where_}");

        let indexed = glue.execute("SELECT * FROM indexed ORDER BY id").unwrap();
        let plain = glue.execute("SELECT * FROM plain ORDER BY id").unwrap();
        assert_eq!(indexed, plain, "after DELETE ... WHERE {where_}");
    }
}

#[test]
fn an_index_reads_its_column_in_order() {
    let db = Database::in_memory(Options::default()).unwrap();
    let mut glue = setup(&db);

    for column in ["i", "u", "d", "n", "s"] {
        for order in ["ASC", "DESC"] {
            let indexed = format!("SELECT {column} FROM indexed ORDER BY {column} {order}");
            assert!(reads_an_index(&mut glue, &indexed), "{indexed} reads an index");

            let indexed = glue.execute(&indexed).unwrap();
            let plain = glue
                .execute(format!("SELECT {column} FROM plain ORDER BY {column} {order}"))
                .unwrap();
            assert_eq!(indexed, plain, "ORDER BY {column} {order}");
        }
    }
}

#[test]
fn decimal_primary_keys_are_distinct_and_ordered_by_value() {
    let db = Database::in_memory(Options::default()).unwrap();
    let mut glue = db.glue().unwrap();
    let values = "(1.1), (1.01), (0.5), (0.25), (-0.5), (-1.5), (-0.25), (0)";
    glue.execute(format!(
        "CREATE TABLE keyed (n DECIMAL PRIMARY KEY);
         CREATE TABLE plain (n DECIMAL);
         INSERT INTO keyed VALUES {values};
         INSERT INTO plain VALUES {values};"
    ))
    .unwrap();

    assert!(
        glue.execute("INSERT INTO keyed VALUES (1.10)").is_err(),
        "1.10 is the key 1.1 already holds"
    );
    assert_eq!(
        glue.execute("SELECT n FROM keyed").unwrap(),
        glue.execute("SELECT n FROM plain ORDER BY n").unwrap(),
        "a scan reads keys in order of value"
    );
    for where_ in ["n = 1.10", "n = 0.25", "n = 2"] {
        assert_eq!(
            glue.execute(format!("SELECT n FROM keyed WHERE {where_}")).unwrap(),
            glue.execute(format!("SELECT n FROM plain WHERE {where_}")).unwrap(),
            "WHERE {where_}"
        );
    }
}
