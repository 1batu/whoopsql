mod common;

use common::{Rng, raw_conn, reset_env, run_undoable, snapshot_table};
use mysql_async::prelude::*;
use std::time::Instant;
use whoopsql::undo::restore::undo_change;

const SEED: u64 = 0x5748_4F4F_5053_514C;

const ITERATIONS: usize = 200;

fn rand_txt(rng: &mut Rng) -> &'static str {
    const POOL: &[&str] = &[
        "NULL",
        "''",
        "'a'",
        "'A'",
        "'a '",
        "'hello'",
        "'HELLO '",
        "'👨‍👩‍👧‍👦🇹🇷𠜎'",
        "'it\\'s \"quoted\"'",
        "'line1\\nline2'",
    ];
    POOL[rng.range(POOL.len())]
}

fn rand_dec(rng: &mut Rng) -> &'static str {
    const POOL: &[&str] = &[
        "NULL",
        "0.00000000",
        "-0.00000001",
        "1234567890123456.12345678",
        "-9999999999999999.99999999",
        "42.50000000",
    ];
    POOL[rng.range(POOL.len())]
}

fn rand_big(rng: &mut Rng) -> &'static str {
    const POOL: &[&str] = &["0", "1", "42", "9007199254740993", "18446744073709551615"];
    POOL[rng.range(POOL.len())]
}

fn rand_bin(rng: &mut Rng) -> &'static str {
    const POOL: &[&str] = &[
        "NULL",
        "UNHEX('')",
        "UNHEX('00')",
        "UNHEX('00FFFE004100')",
        "UNHEX('DEADBEEF0001')",
    ];
    POOL[rng.range(POOL.len())]
}

fn rand_dt(rng: &mut Rng) -> &'static str {
    const POOL: &[&str] = &[
        "NULL",
        "'0000-00-00 00:00:00.000000'",
        "'2026-12-24 10:15:30.123456'",
        "'1999-12-31 23:59:59.999999'",
    ];
    POOL[rng.range(POOL.len())]
}

#[tokio::test]
async fn random_updates_and_deletes_undo_every_byte() {
    println!("random_updates_and_deletes_undo_every_byte seed = 0x{SEED:016x}");
    let started = Instant::now();

    let db = "wtest_random_undo";
    let (session, store) = reset_env(db).await;

    let mut c = raw_conn(Some(db)).await;
    c.query_drop("SET SESSION sql_mode = ''").await.unwrap();
    c.query_drop(
        "CREATE TABLE fuzz_t (
            grp TINYINT NOT NULL,
            id INT NOT NULL,
            txt VARCHAR(64) COLLATE utf8mb4_unicode_ci NULL,
            num DECIMAL(24,8) NULL,
            big BIGINT UNSIGNED NOT NULL,
            bin VARBINARY(32) NULL,
            dt DATETIME(6) NULL,
            ts TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,
            PRIMARY KEY (grp, id)
        ) ENGINE=InnoDB",
    )
    .await
    .unwrap();

    let mut rng = Rng(SEED);
    for grp in 1..=4 {
        for id in 1..=5 {
            let sql = format!(
                "INSERT INTO fuzz_t (grp, id, txt, num, big, bin, dt, ts) VALUES ({grp}, {id}, \
                 {}, {}, {}, {}, {}, '2021-01-01 00:00:00')",
                rand_txt(&mut rng),
                rand_dec(&mut rng),
                rand_big(&mut rng),
                rand_bin(&mut rng),
                rand_dt(&mut rng),
            );
            c.query_drop(sql).await.unwrap();
        }
    }
    drop(c);

    let snap_base = snapshot_table(db, "fuzz_t").await;

    for iter in 0..ITERATIONS {
        let before = snapshot_table(db, "fuzz_t").await;
        assert_eq!(before, snap_base, "drift detected before iter {iter}");

        let is_delete = rng.range(3) == 0;
        let grp = (rng.range(4) + 1) as i32;
        let id = (rng.range(5) + 1) as i32;

        let sql = if is_delete {
            match rng.range(3) {
                0 => format!("DELETE FROM fuzz_t WHERE grp = {grp} AND id = {id}"),
                1 => format!("DELETE FROM fuzz_t WHERE grp = {grp}"),
                _ => {
                    let lim = rng.range(4) + 1;
                    format!("DELETE FROM fuzz_t ORDER BY grp DESC, id ASC LIMIT {lim}")
                }
            }
        } else {
            let mut sets = Vec::new();
            let mask = (rng.next_u64() % 31) + 1;
            if mask & 1 != 0 {
                sets.push(format!("txt = {}", rand_txt(&mut rng)));
            }
            if mask & 2 != 0 {
                sets.push(format!("num = {}", rand_dec(&mut rng)));
            }
            if mask & 4 != 0 {
                sets.push(format!("big = {}", rand_big(&mut rng)));
            }
            if mask & 8 != 0 {
                sets.push(format!("bin = {}", rand_bin(&mut rng)));
            }
            if mask & 16 != 0 {
                sets.push(format!("dt = {}", rand_dt(&mut rng)));
            }
            let set_clause = sets.join(", ");
            match rng.range(3) {
                0 => format!("UPDATE fuzz_t SET {set_clause} WHERE grp = {grp} AND id = {id}"),
                1 => format!("UPDATE fuzz_t SET {set_clause} WHERE grp = {grp}"),
                _ => format!("UPDATE fuzz_t SET {set_clause} WHERE id <= {id}"),
            }
        };

        let (cid, _) = run_undoable(&session, &store, db, &sql).await;
        let u = undo_change(&session, &cid, false)
            .await
            .unwrap_or_else(|e| {
                panic!("undo failed at iter {iter} (seed=0x{SEED:016x}) sql=`{sql}`: {e}")
            });
        assert!(
            u.applied && u.conflicts == 0,
            "unexpected conflict at iter {iter} (seed=0x{SEED:016x}) sql=`{sql}`: {u:?}"
        );

        let after = snapshot_table(db, "fuzz_t").await;
        assert_eq!(
            after, before,
            "byte mismatch after undo at iter {iter} (seed=0x{SEED:016x}) sql=`{sql}`"
        );
    }

    let elapsed = started.elapsed();
    println!(
        "random_updates_and_deletes_undo_every_byte finished in {:.2}s",
        elapsed.as_secs_f64()
    );
    assert!(
        elapsed.as_secs() < 60,
        "random 200-op test exceeded 60s budget: {:?}",
        elapsed
    );

    let _ = session.disconnect().await;
}
