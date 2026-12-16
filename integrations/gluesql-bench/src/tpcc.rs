//! A TPC-C-derived workload: TPC-C's nine tables, its five transactions and their mix, run with
//! the same SQL statements on every engine.
//!
//! What differs from the specification, and why:
//!
//! - GlueSQL has no composite primary keys or composite indexes, so each composite key is packed
//!   into one integer (district = w·100 + d, and so on), and secondary lookups go through one
//!   indexed column (`c_last_key` is "district key:last name").
//! - Every engine runs the same statement sequence, one statement at a time with its values
//!   written into the SQL text. Stock-Level runs as 20 order-line lookups and one stock lookup per
//!   item, not one join, because GlueSQL plans the join with a scan.
//! - There is no keying or think time: terminals submit their next transaction at once, so the
//!   result is throughput, not a TPC-C-compliant tpmC.
//! - The scale can be shrunk ([`Scale::TINY`]) so that engines that scan where others look up
//!   can finish a run: released GlueSQL scans for every `UPDATE` and `DELETE` (GlueSQL 0.20 for
//!   sled still does; the 0.21 core here does not), and storages without secondary indexes scan
//!   for every lookup by a non-key column.

use {
    crate::conn::{Conn, Failure, Outcome, Rows},
    rand::{Rng, SeedableRng, rngs::SmallRng},
    std::time::Instant,
};

pub const DISTRICTS: i64 = 10;

#[derive(Clone, Copy, Debug)]
pub struct Scale {
    pub warehouses: i64,
    pub items: i64,
    /// Customers per district.
    pub customers: i64,
    /// Orders per district at load.
    pub orders: i64,
}

impl Scale {
    /// TPC-C's own cardinalities.
    pub const SPEC: Self = Self { warehouses: 1, items: 100_000, customers: 3_000, orders: 3_000 };
    pub const SMALL: Self = Self { warehouses: 1, items: 10_000, customers: 1_000, orders: 1_000 };
    pub const TINY: Self = Self { warehouses: 1, items: 1_000, customers: 300, orders: 300 };

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "spec" => Some(Self::SPEC),
            "small" => Some(Self::SMALL),
            "tiny" => Some(Self::TINY),
            _ => None,
        }
    }
}

fn district_key(w: i64, d: i64) -> i64 {
    w * 100 + d
}
fn customer_key(w: i64, d: i64, c: i64) -> i64 {
    district_key(w, d) * 100_000 + c
}
fn stock_key(w: i64, i: i64) -> i64 {
    w * 1_000_000 + i
}
fn order_key(w: i64, d: i64, o: i64) -> i64 {
    district_key(w, d) * 10_000_000 + o
}
fn order_line_key(order: i64, number: i64) -> i64 {
    order * 100 + number
}

const NOW: &str = "2026-12-16 12:00:00";
const SYLLABLES: [&str; 10] =
    ["BAR", "OUGHT", "ABLE", "PRI", "PRES", "ESE", "ANTI", "CALLY", "ATION", "EING"];
const C_LAST_LOAD: i64 = 157;
const C_LAST_RUN: i64 = 223;
const C_ID: i64 = 259;
const C_ITEM: i64 = 7_911;

fn last_name(n: i64) -> String {
    let n = n as usize;
    format!("{}{}{}", SYLLABLES[n / 100], SYLLABLES[(n / 10) % 10], SYLLABLES[n % 10])
}

fn nurand(rng: &mut SmallRng, a: i64, x: i64, y: i64, c: i64) -> i64 {
    (((rng.gen_range(0..=a) | rng.gen_range(x..=y)) + c) % (y - x + 1)) + x
}

fn alnum(rng: &mut SmallRng, min: usize, max: usize) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let len = rng.gen_range(min..=max);
    (0..len).map(|_| CHARS[rng.gen_range(0..CHARS.len())] as char).collect()
}

fn digits(rng: &mut SmallRng, len: usize) -> String {
    (0..len).map(|_| char::from(b'0' + rng.gen_range(0..10u8))).collect()
}

fn data(rng: &mut SmallRng) -> String {
    let mut data = alnum(rng, 26, 50);
    if rng.gen_ratio(1, 10) {
        let at = rng.gen_range(0..data.len() - 8);
        data.replace_range(at..at + 8, "ORIGINAL");
    }
    data
}

pub const SCHEMA: &[&str] = &[
    "CREATE TABLE warehouse (w_id INTEGER PRIMARY KEY, w_name TEXT, w_street_1 TEXT, \
     w_street_2 TEXT, w_city TEXT, w_state TEXT, w_zip TEXT, w_tax FLOAT, w_ytd FLOAT)",
    "CREATE TABLE district (d_key INTEGER PRIMARY KEY, d_w_id INTEGER, d_id INTEGER, \
     d_name TEXT, d_street_1 TEXT, d_street_2 TEXT, d_city TEXT, d_state TEXT, d_zip TEXT, \
     d_tax FLOAT, d_ytd FLOAT, d_next_o_id INTEGER)",
    "CREATE TABLE customer (c_key INTEGER PRIMARY KEY, c_d_key INTEGER, c_id INTEGER, \
     c_first TEXT, c_middle TEXT, c_last TEXT, c_last_key TEXT, c_street_1 TEXT, c_city TEXT, \
     c_state TEXT, c_zip TEXT, c_phone TEXT, c_since TEXT, c_credit TEXT, c_credit_lim FLOAT, \
     c_discount FLOAT, c_balance FLOAT, c_ytd_payment FLOAT, c_payment_cnt INTEGER, \
     c_delivery_cnt INTEGER, c_data TEXT)",
    "CREATE TABLE history (h_c_key INTEGER, h_d_key INTEGER, h_w_id INTEGER, h_date TEXT, \
     h_amount FLOAT, h_data TEXT)",
    "CREATE TABLE item (i_id INTEGER PRIMARY KEY, i_im_id INTEGER, i_name TEXT, i_price FLOAT, \
     i_data TEXT)",
    "CREATE TABLE stock (s_key INTEGER PRIMARY KEY, s_w_id INTEGER, s_i_id INTEGER, \
     s_quantity INTEGER, s_dist TEXT, s_ytd INTEGER, s_order_cnt INTEGER, s_remote_cnt INTEGER, \
     s_data TEXT)",
    "CREATE TABLE orders (o_key INTEGER PRIMARY KEY, o_d_key INTEGER, o_id INTEGER, \
     o_c_key INTEGER, o_entry_d TEXT, o_carrier_id INTEGER, o_ol_cnt INTEGER, \
     o_all_local INTEGER)",
    "CREATE TABLE new_order (no_key INTEGER PRIMARY KEY, no_d_key INTEGER)",
    "CREATE TABLE order_line (ol_key INTEGER PRIMARY KEY, ol_o_key INTEGER, ol_number INTEGER, \
     ol_i_id INTEGER, ol_supply_w_id INTEGER, ol_delivery_d TEXT, ol_quantity INTEGER, \
     ol_amount FLOAT, ol_dist_info TEXT)",
];

pub const INDEXES: &[&str] = &[
    "CREATE INDEX customer_last ON customer (c_last_key)",
    "CREATE INDEX orders_customer ON orders (o_c_key)",
    "CREATE INDEX new_order_district ON new_order (no_d_key)",
    "CREATE INDEX order_line_order ON order_line (ol_o_key)",
];

fn fatal<T>(outcome: Outcome<T>, what: &str) -> T {
    match outcome {
        Ok(value) => value,
        Err(Failure::Retry(e) | Failure::Fatal(e)) => panic!("{what}: {e}"),
    }
}

/// Inserts `rows` (each a parenthesized tuple) in batches, a transaction per batch.
fn insert_all(conn: &mut dyn Conn, table: &str, rows: impl Iterator<Item = String>) {
    const BATCH: usize = 200;
    let mut batch = Vec::with_capacity(BATCH);
    let flush = |conn: &mut dyn Conn, batch: &mut Vec<String>| {
        if batch.is_empty() {
            return;
        }
        let sql = format!("INSERT INTO {table} VALUES {}", batch.join(", "));
        fatal(conn.begin(true), "begin load");
        fatal(conn.exec(&sql), table);
        fatal(conn.commit(), "commit load");
        batch.clear();
    };
    for row in rows {
        batch.push(row);
        if batch.len() == BATCH {
            flush(conn, &mut batch);
        }
    }
    flush(conn, &mut batch);
}

/// Creates the tables and loads them. Returns whether the engine took the indexes.
pub fn load(conn: &mut dyn Conn, scale: Scale, seed: u64) -> bool {
    for ddl in SCHEMA {
        fatal(conn.exec(ddl), ddl);
    }
    // Some storages have no secondary indexes; they answer those lookups with scans.
    let indexed = INDEXES.iter().all(|ddl| conn.exec(ddl).is_ok());
    let rng = &mut SmallRng::seed_from_u64(seed);
    insert_all(
        conn,
        "item",
        (1..=scale.items)
            .map(|i| {
                format!(
                    "({i}, {}, '{}', {:.2}, '{}')",
                    rng.gen_range(1..=10_000),
                    alnum(rng, 14, 24),
                    rng.gen_range(100..=10_000) as f64 / 100.0,
                    data(rng)
                )
            })
            .collect::<Vec<_>>()
            .into_iter(),
    );
    for w in 1..=scale.warehouses {
        let row = format!(
            "({w}, '{}', '{}', '{}', '{}', '{}', '{}11111', {:.4}, 300000.0)",
            alnum(rng, 6, 10),
            alnum(rng, 10, 20),
            alnum(rng, 10, 20),
            alnum(rng, 10, 20),
            alnum(rng, 2, 2),
            digits(rng, 4),
            rng.gen_range(0..=2000) as f64 / 10_000.0
        );
        insert_all(conn, "warehouse", std::iter::once(row));
        let stock: Vec<String> = (1..=scale.items)
            .map(|i| {
                format!(
                    "({}, {w}, {i}, {}, '{}', 0, 0, 0, '{}')",
                    stock_key(w, i),
                    rng.gen_range(10..=100),
                    alnum(rng, 240, 240),
                    data(rng)
                )
            })
            .collect();
        insert_all(conn, "stock", stock.into_iter());
        for d in 1..=DISTRICTS {
            let dk = district_key(w, d);
            let row = format!(
                "({dk}, {w}, {d}, '{}', '{}', '{}', '{}', '{}', '{}11111', {:.4}, 30000.0, {})",
                alnum(rng, 6, 10),
                alnum(rng, 10, 20),
                alnum(rng, 10, 20),
                alnum(rng, 10, 20),
                alnum(rng, 2, 2),
                digits(rng, 4),
                rng.gen_range(0..=2000) as f64 / 10_000.0,
                scale.orders + 1
            );
            insert_all(conn, "district", std::iter::once(row));
            let customers: Vec<String> = (1..=scale.customers)
                .map(|c| {
                    let last = if c <= 1000 {
                        last_name(c - 1)
                    } else {
                        last_name(nurand(rng, 255, 0, 999, C_LAST_LOAD))
                    };
                    let credit = if rng.gen_ratio(1, 10) { "BC" } else { "GC" };
                    format!(
                        "({}, {dk}, {c}, '{}', 'OE', '{last}', '{dk}:{last}', '{}', '{}', '{}', \
                         '{}11111', '{}', '{NOW}', '{credit}', 50000.0, {:.4}, -10.0, 10.0, 1, 0, \
                         '{}')",
                        customer_key(w, d, c),
                        alnum(rng, 8, 16),
                        alnum(rng, 10, 20),
                        alnum(rng, 10, 20),
                        alnum(rng, 2, 2),
                        digits(rng, 4),
                        digits(rng, 16),
                        rng.gen_range(0..=5000) as f64 / 10_000.0,
                        alnum(rng, 300, 500)
                    )
                })
                .collect();
            insert_all(conn, "customer", customers.into_iter());
            let history: Vec<String> = (1..=scale.customers)
                .map(|c| {
                    format!(
                        "({}, {dk}, {w}, '{NOW}', 10.0, '{}')",
                        customer_key(w, d, c),
                        alnum(rng, 12, 24)
                    )
                })
                .collect();
            insert_all(conn, "history", history.into_iter());
            // Orders go to customers in a random permutation, as the specification asks.
            let mut owners: Vec<i64> = (1..=scale.customers).collect();
            for i in (1..owners.len()).rev() {
                owners.swap(i, rng.gen_range(0..=i));
            }
            let first_new = scale.orders - scale.orders * 3 / 10 + 1;
            let mut orders = Vec::new();
            let mut new_orders = Vec::new();
            let mut lines = Vec::new();
            for o in 1..=scale.orders {
                let ok = order_key(w, d, o);
                let owner = owners[((o - 1) % scale.customers) as usize];
                let ol_cnt = rng.gen_range(5..=15);
                let delivered = o < first_new;
                let carrier =
                    if delivered { rng.gen_range(1..=10).to_string() } else { "NULL".into() };
                orders.push(format!(
                    "({ok}, {dk}, {o}, {}, '{NOW}', {carrier}, {ol_cnt}, 1)",
                    customer_key(w, d, owner)
                ));
                if !delivered {
                    new_orders.push(format!("({ok}, {dk})"));
                }
                for n in 1..=ol_cnt {
                    let (delivery, amount) = if delivered {
                        (format!("'{NOW}'"), 0.0)
                    } else {
                        ("NULL".into(), rng.gen_range(1..=999_999) as f64 / 100.0)
                    };
                    lines.push(format!(
                        "({}, {ok}, {n}, {}, {w}, {delivery}, 5, {amount:.2}, '{}')",
                        order_line_key(ok, n),
                        rng.gen_range(1..=scale.items),
                        alnum(rng, 24, 24)
                    ));
                }
            }
            insert_all(conn, "orders", orders.into_iter());
            insert_all(conn, "new_order", new_orders.into_iter());
            insert_all(conn, "order_line", lines.into_iter());
        }
    }
    indexed
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    NewOrder,
    Payment,
    OrderStatus,
    Delivery,
    StockLevel,
}

impl Kind {
    pub const ALL: [Self; 5] =
        [Self::NewOrder, Self::Payment, Self::OrderStatus, Self::Delivery, Self::StockLevel];

    fn pick(rng: &mut SmallRng) -> Self {
        match rng.gen_range(1..=100) {
            1..=45 => Self::NewOrder,
            46..=88 => Self::Payment,
            89..=92 => Self::OrderStatus,
            93..=96 => Self::Delivery,
            _ => Self::StockLevel,
        }
    }

    fn writes(self) -> bool {
        matches!(self, Self::NewOrder | Self::Payment | Self::Delivery)
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// One terminal's view: its home warehouse and random stream.
pub struct Terminal {
    pub scale: Scale,
    pub home: i64,
    pub rng: SmallRng,
}

fn one(rows: &Rows, what: &str) -> Outcome<Vec<crate::conn::Val>> {
    rows.first().cloned().ok_or_else(|| Failure::Fatal(format!("{what}: no row")))
}

impl Terminal {
    fn customer_by_name(&mut self, conn: &mut dyn Conn, w: i64, d: i64) -> Outcome<i64> {
        let dk = district_key(w, d);
        let highest = (self.scale.customers - 1).min(999);
        let last = last_name(nurand(&mut self.rng, 255, 0, highest, C_LAST_RUN));
        let rows = conn.query(&format!(
            "SELECT c_key, c_first FROM customer WHERE c_last_key = '{dk}:{last}' ORDER BY c_first"
        ))?;
        if rows.is_empty() {
            // Small scales have fewer names than the run draws from; fall back to an id.
            return Ok(self.customer_by_id(w, d));
        }
        Ok(rows[(rows.len() - 1) / 2][0].int())
    }

    fn customer_by_id(&mut self, w: i64, d: i64) -> i64 {
        let a = if self.scale.customers >= 3_000 { 1023 } else { 255 };
        customer_key(w, d, nurand(&mut self.rng, a, 1, self.scale.customers, C_ID))
    }

    fn customer(&mut self, conn: &mut dyn Conn, w: i64, d: i64) -> Outcome<i64> {
        if self.rng.gen_range(1..=100) <= 60 {
            self.customer_by_name(conn, w, d)
        } else {
            Ok(self.customer_by_id(w, d))
        }
    }

    /// Returns false when the transaction rolled back by design (1% of New-Orders).
    fn new_order(&mut self, conn: &mut dyn Conn) -> Outcome<bool> {
        let w = self.home;
        let d = self.rng.gen_range(1..=DISTRICTS);
        let dk = district_key(w, d);
        let ck = self.customer_by_id(w, d);
        let ol_cnt = self.rng.gen_range(5..=15);
        let rollback = self.rng.gen_range(1..=100) == 1;
        let mut lines = Vec::with_capacity(ol_cnt);
        for n in 0..ol_cnt {
            let item = if rollback && n == ol_cnt - 1 {
                self.scale.items + 1
            } else {
                nurand(&mut self.rng, 8191, 1, self.scale.items, C_ITEM)
            };
            let supply = if self.scale.warehouses > 1 && self.rng.gen_range(1..=100) == 1 {
                let other = self.rng.gen_range(1..self.scale.warehouses);
                if other >= w { other + 1 } else { other }
            } else {
                w
            };
            lines.push((item, supply, self.rng.gen_range(1..=10)));
        }
        let all_local = i64::from(lines.iter().all(|&(_, supply, _)| supply == w));

        let w_tax = one(
            &conn.query(&format!("SELECT w_tax FROM warehouse WHERE w_id = {w}"))?,
            "warehouse",
        )?[0]
            .float();
        let district = one(
            &conn.query(&format!("SELECT d_tax, d_next_o_id FROM district WHERE d_key = {dk}"))?,
            "district",
        )?;
        let (d_tax, o) = (district[0].float(), district[1].int());
        conn.exec(&format!("UPDATE district SET d_next_o_id = {} WHERE d_key = {dk}", o + 1))?;
        let customer = one(
            &conn.query(&format!(
                "SELECT c_discount, c_last, c_credit FROM customer WHERE c_key = {ck}"
            ))?,
            "customer",
        )?;
        let discount = customer[0].float();
        let ok = order_key(w, d, o);
        conn.exec(&format!(
            "INSERT INTO orders VALUES ({ok}, {dk}, {o}, {ck}, '{NOW}', NULL, {ol_cnt}, {all_local})"
        ))?;
        conn.exec(&format!("INSERT INTO new_order VALUES ({ok}, {dk})"))?;
        let mut total = 0.0;
        for (n, (item, supply, quantity)) in lines.into_iter().enumerate() {
            let number = n as i64 + 1;
            let rows = conn
                .query(&format!("SELECT i_price, i_name, i_data FROM item WHERE i_id = {item}"))?;
            let Some(item_row) = rows.first() else {
                // An unused item number: the specification's deliberate rollback.
                return Ok(false);
            };
            let price = item_row[0].float();
            let sk = stock_key(supply, item);
            let stock = one(
                &conn.query(&format!(
                    "SELECT s_quantity, s_dist, s_ytd, s_order_cnt, s_remote_cnt, s_data \
                     FROM stock WHERE s_key = {sk}"
                ))?,
                "stock",
            )?;
            let s_quantity = stock[0].int();
            let new_quantity = if s_quantity >= quantity + 10 {
                s_quantity - quantity
            } else {
                s_quantity - quantity + 91
            };
            let remote = i64::from(supply != w);
            conn.exec(&format!(
                "UPDATE stock SET s_quantity = {new_quantity}, s_ytd = {}, s_order_cnt = {}, \
                 s_remote_cnt = {} WHERE s_key = {sk}",
                stock[2].int() + quantity,
                stock[3].int() + 1,
                stock[4].int() + remote
            ))?;
            let dist = stock[1].text();
            let at = ((d - 1) * 24) as usize;
            let dist_info = dist.get(at..at + 24).unwrap_or("");
            let amount = quantity as f64 * price;
            total += amount;
            conn.exec(&format!(
                "INSERT INTO order_line VALUES ({}, {ok}, {number}, {item}, {supply}, NULL, \
                 {quantity}, {amount:.2}, '{dist_info}')",
                order_line_key(ok, number)
            ))?;
        }
        let _ = total * (1.0 - discount) * (1.0 + w_tax + d_tax);
        Ok(true)
    }

    fn payment(&mut self, conn: &mut dyn Conn) -> Outcome<bool> {
        let w = self.home;
        let d = self.rng.gen_range(1..=DISTRICTS);
        let (cw, cd) = if self.scale.warehouses > 1 && self.rng.gen_range(1..=100) > 85 {
            let other = self.rng.gen_range(1..self.scale.warehouses);
            (if other >= w { other + 1 } else { other }, self.rng.gen_range(1..=DISTRICTS))
        } else {
            (w, d)
        };
        let amount = self.rng.gen_range(100..=500_000) as f64 / 100.0;
        let dk = district_key(w, d);

        let warehouse = one(
            &conn.query(&format!("SELECT w_name, w_ytd FROM warehouse WHERE w_id = {w}"))?,
            "warehouse",
        )?;
        conn.exec(&format!(
            "UPDATE warehouse SET w_ytd = {:.2} WHERE w_id = {w}",
            warehouse[1].float() + amount
        ))?;
        let district = one(
            &conn.query(&format!("SELECT d_name, d_ytd FROM district WHERE d_key = {dk}"))?,
            "district",
        )?;
        conn.exec(&format!(
            "UPDATE district SET d_ytd = {:.2} WHERE d_key = {dk}",
            district[1].float() + amount
        ))?;
        let ck = self.customer(conn, cw, cd)?;
        let customer = one(
            &conn.query(&format!(
                "SELECT c_balance, c_ytd_payment, c_payment_cnt, c_credit, c_data \
                 FROM customer WHERE c_key = {ck}"
            ))?,
            "customer",
        )?;
        let balance = customer[0].float() - amount;
        let ytd = customer[1].float() + amount;
        let count = customer[2].int() + 1;
        if customer[3].text() == "BC" {
            let mut data = format!("{ck} {dk} {w} {amount:.2} {}", customer[4].text());
            data.truncate(500);
            conn.exec(&format!(
                "UPDATE customer SET c_balance = {balance:.2}, c_ytd_payment = {ytd:.2}, \
                 c_payment_cnt = {count}, c_data = '{data}' WHERE c_key = {ck}"
            ))?;
        } else {
            conn.exec(&format!(
                "UPDATE customer SET c_balance = {balance:.2}, c_ytd_payment = {ytd:.2}, \
                 c_payment_cnt = {count} WHERE c_key = {ck}"
            ))?;
        }
        let h_data = format!("{}    {}", warehouse[0].text(), district[0].text());
        conn.exec(&format!(
            "INSERT INTO history VALUES ({ck}, {dk}, {w}, '{NOW}', {amount:.2}, '{h_data}')"
        ))?;
        Ok(true)
    }

    fn order_status(&mut self, conn: &mut dyn Conn) -> Outcome<bool> {
        let w = self.home;
        let d = self.rng.gen_range(1..=DISTRICTS);
        let ck = self.customer(conn, w, d)?;
        one(
            &conn.query(&format!(
                "SELECT c_balance, c_first, c_middle, c_last FROM customer WHERE c_key = {ck}"
            ))?,
            "customer",
        )?;
        let orders = conn.query(&format!(
            "SELECT o_key, o_entry_d, o_carrier_id FROM orders WHERE o_c_key = {ck} \
             ORDER BY o_key DESC LIMIT 1"
        ))?;
        if let Some(order) = orders.first() {
            conn.query(&format!(
                "SELECT ol_i_id, ol_supply_w_id, ol_quantity, ol_amount, ol_delivery_d \
                 FROM order_line WHERE ol_o_key = {}",
                order[0].int()
            ))?;
        }
        Ok(true)
    }

    fn delivery(&mut self, conn: &mut dyn Conn) -> Outcome<bool> {
        let w = self.home;
        let carrier = self.rng.gen_range(1..=10);
        for d in 1..=DISTRICTS {
            let dk = district_key(w, d);
            let oldest = conn.query(&format!(
                "SELECT no_key FROM new_order WHERE no_d_key = {dk} ORDER BY no_key LIMIT 1"
            ))?;
            let Some(oldest) = oldest.first() else { continue };
            let ok = oldest[0].int();
            conn.exec(&format!("DELETE FROM new_order WHERE no_key = {ok}"))?;
            let order = one(
                &conn.query(&format!("SELECT o_c_key FROM orders WHERE o_key = {ok}"))?,
                "order",
            )?;
            let ck = order[0].int();
            conn.exec(&format!("UPDATE orders SET o_carrier_id = {carrier} WHERE o_key = {ok}"))?;
            conn.exec(&format!(
                "UPDATE order_line SET ol_delivery_d = '{NOW}' WHERE ol_o_key = {ok}"
            ))?;
            let total = conn
                .query(&format!("SELECT SUM(ol_amount) FROM order_line WHERE ol_o_key = {ok}"))?;
            let total = total.first().map_or(0.0, |row| row[0].float());
            let customer = one(
                &conn.query(&format!(
                    "SELECT c_balance, c_delivery_cnt FROM customer WHERE c_key = {ck}"
                ))?,
                "customer",
            )?;
            conn.exec(&format!(
                "UPDATE customer SET c_balance = {:.2}, c_delivery_cnt = {} WHERE c_key = {ck}",
                customer[0].float() + total,
                customer[1].int() + 1
            ))?;
        }
        Ok(true)
    }

    fn stock_level(&mut self, conn: &mut dyn Conn) -> Outcome<bool> {
        let w = self.home;
        let d = self.rng.gen_range(1..=DISTRICTS);
        let threshold = self.rng.gen_range(10..=20);
        let dk = district_key(w, d);
        let next = one(
            &conn.query(&format!("SELECT d_next_o_id FROM district WHERE d_key = {dk}"))?,
            "district",
        )?[0]
            .int();
        let mut items = std::collections::BTreeSet::new();
        for o in (next - 20).max(1)..next {
            for row in conn.query(&format!(
                "SELECT ol_i_id FROM order_line WHERE ol_o_key = {}",
                order_key(w, d, o)
            ))? {
                items.insert(row[0].int());
            }
        }
        let mut low = 0;
        for item in items {
            let rows = conn.query(&format!(
                "SELECT s_quantity FROM stock WHERE s_key = {}",
                stock_key(w, item)
            ))?;
            if rows.first().is_some_and(|row| row[0].int() < threshold) {
                low += 1;
            }
        }
        let _ = low;
        Ok(true)
    }

    fn attempt(&mut self, conn: &mut dyn Conn, kind: Kind) -> Outcome<bool> {
        conn.begin(kind.writes())?;
        let result = match kind {
            Kind::NewOrder => self.new_order(conn),
            Kind::Payment => self.payment(conn),
            Kind::OrderStatus => self.order_status(conn),
            Kind::Delivery => self.delivery(conn),
            Kind::StockLevel => self.stock_level(conn),
        };
        match result {
            Ok(true) => conn.commit().map(|()| true),
            Ok(false) => {
                conn.rollback();
                Ok(false)
            }
            Err(e) => {
                conn.rollback();
                Err(e)
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub committed: [u64; 5],
    pub rolled_back: u64,
    pub retries: u64,
    pub new_order_micros: Vec<u32>,
}

impl Stats {
    pub fn merge(&mut self, other: Self) {
        for (a, b) in self.committed.iter_mut().zip(other.committed) {
            *a += b;
        }
        self.rolled_back += other.rolled_back;
        self.retries += other.retries;
        self.new_order_micros.extend(other.new_order_micros);
    }

    pub fn total(&self) -> u64 {
        self.committed.iter().sum()
    }

    pub fn percentile(&mut self, p: f64) -> f64 {
        if self.new_order_micros.is_empty() {
            return 0.0;
        }
        self.new_order_micros.sort_unstable();
        let at = ((self.new_order_micros.len() - 1) as f64 * p).round() as usize;
        f64::from(self.new_order_micros[at]) / 1000.0
    }
}

/// Runs the mix on `conn` until `deadline`.
pub fn drive(conn: &mut dyn Conn, terminal: &mut Terminal, deadline: Instant) -> Stats {
    let mut stats = Stats::default();
    while Instant::now() < deadline {
        let kind = Kind::pick(&mut terminal.rng);
        let started = Instant::now();
        loop {
            match terminal.attempt(conn, kind) {
                Ok(true) => {
                    stats.committed[kind.index()] += 1;
                    if kind == Kind::NewOrder {
                        let micros = started.elapsed().as_micros();
                        stats.new_order_micros.push(u32::try_from(micros).unwrap_or(u32::MAX));
                    }
                    break;
                }
                Ok(false) => {
                    stats.rolled_back += 1;
                    break;
                }
                Err(Failure::Retry(_)) => {
                    stats.retries += 1;
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                Err(Failure::Fatal(e)) => panic!("{kind:?}: {e}"),
            }
        }
    }
    stats
}

/// TPC-C's first two consistency conditions, checked after a run: each warehouse's YTD is the
/// sum of its districts', and each district's next order id is one past its newest order.
pub fn check(conn: &mut dyn Conn, scale: Scale) -> Result<(), String> {
    let query = |conn: &mut dyn Conn, sql: &str| match conn.query(sql) {
        Ok(rows) => Ok(rows),
        Err(Failure::Retry(e) | Failure::Fatal(e)) => Err(e),
    };
    for w in 1..=scale.warehouses {
        let w_ytd =
            query(conn, &format!("SELECT w_ytd FROM warehouse WHERE w_id = {w}"))?[0][0].float();
        let d_ytd = query(conn, &format!("SELECT SUM(d_ytd) FROM district WHERE d_w_id = {w}"))?[0]
            [0]
        .float();
        if (w_ytd - 300_000.0 - (d_ytd - 300_000.0)).abs() > 0.01 * w_ytd.abs().max(1.0) {
            return Err(format!("warehouse {w}: w_ytd {w_ytd} but districts sum to {d_ytd}"));
        }
        for d in 1..=DISTRICTS {
            let dk = district_key(w, d);
            let next =
                query(conn, &format!("SELECT d_next_o_id FROM district WHERE d_key = {dk}"))?[0][0]
                    .int();
            let max = query(conn, &format!("SELECT MAX(o_id) FROM orders WHERE o_d_key = {dk}"))?
                [0][0]
                .int();
            if next - 1 != max {
                return Err(format!("district {dk}: next order id {next}, newest order {max}"));
            }
        }
    }
    Ok(())
}
