mod common;

use common::{exec_raw, raw_conn, reset_env, run_undoable, snapshot_table};
use mysql_async::prelude::*;
use whoopsql::db::stream_query;
use whoopsql::undo::restore::undo_change;

#[tokio::test]
async fn null_and_empty_string_are_different() {
    let db = "wtest_nulls";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, val VARCHAR(32) NULL) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, NULL), (2, 'abc'), (3, NULL)").await;

    let snap_init = snapshot_table(db, "t").await;

    // NULL -> 'abc' -> undo back to NULL
    let (cid1, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE t SET val = 'abc' WHERE id = 1",
    )
    .await;
    let u1 = undo_change(&session, &cid1, false).await.unwrap();
    assert!(u1.applied && u1.restored == 1 && u1.conflicts == 0);
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    // An empty string written over our NULL is a conflict
    let (cid2, _) =
        run_undoable(&session, &store, db, "UPDATE t SET val = NULL WHERE id = 2").await;
    exec_raw(db, "UPDATE t SET val = '' WHERE id = 2").await;
    let snap_empty = snapshot_table(db, "t").await;
    let u2 = undo_change(&session, &cid2, false).await.unwrap();
    assert!(!u2.applied, "NULL vs empty string must conflict");
    assert_eq!(u2.restored, 0);
    assert_eq!(u2.conflicts, 1);
    assert_eq!(snapshot_table(db, "t").await, snap_empty);

    // NULL -> NULL (no-op update) -> undo without conflict
    let (cid3, _) =
        run_undoable(&session, &store, db, "UPDATE t SET val = NULL WHERE id = 3").await;
    let u3 = undo_change(&session, &cid3, false).await.unwrap();
    assert!(u3.applied && u3.conflicts == 0);
    assert_eq!(snapshot_table(db, "t").await, snap_empty);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn emoji_and_four_byte_characters() {
    let db = "wtest_emoji";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (
            id INT PRIMARY KEY,
            txt VARCHAR(128) CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, '👨‍👩‍👧‍👦🇹🇷𠜎'), (2, '🔥🚀')").await;

    let snap_init = snapshot_table(db, "t").await;

    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE t SET txt = 'plain' WHERE id = 1",
    )
    .await;
    let u1 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u1.applied && u1.restored == 1);
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    let (cid_d, _) = run_undoable(&session, &store, db, "DELETE FROM t WHERE id = 1").await;
    let u2 = undo_change(&session, &cid_d, false).await.unwrap();
    assert!(u2.applied && u2.restored == 1);
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn binary_columns_with_null_bytes() {
    let db = "wtest_binary";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (
            id INT PRIMARY KEY,
            b BLOB,
            vb VARBINARY(32),
            fx BINARY(8)
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO t VALUES (1, UNHEX('00FFFE004100'), UNHEX('00010200FF'), \
         UNHEX('0102030000000000'))",
    )
    .await;

    let snap_init = snapshot_table(db, "t").await;

    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE t SET b = UNHEX('DEADBEEF00'), vb = UNHEX('AA00BB') WHERE id = 1",
    )
    .await;
    let u1 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u1.applied && u1.restored == 1);
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    let (cid_d, _) = run_undoable(&session, &store, db, "DELETE FROM t WHERE id = 1").await;
    let u2 = undo_change(&session, &cid_d, false).await.unwrap();
    assert!(u2.applied && u2.restored == 1);
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    // 1-byte mutation after UPDATE must trigger conflict
    let (cid_c, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE t SET b = UNHEX('00FFFE004100') WHERE id = 1",
    )
    .await;
    exec_raw(db, "UPDATE t SET b = UNHEX('00FFFE004101') WHERE id = 1").await;
    let snap_mut = snapshot_table(db, "t").await;
    let u3 = undo_change(&session, &cid_c, false).await.unwrap();
    assert!(!u3.applied && u3.conflicts == 1);
    assert_eq!(snapshot_table(db, "t").await, snap_mut);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn decimal_bigint_and_double_precision() {
    let db = "wtest_numbers";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE nums (
            id INT PRIMARY KEY,
            d DECIMAL(38,18) NOT NULL,
            bu BIGINT UNSIGNED NOT NULL,
            bs BIGINT NOT NULL,
            f DOUBLE NOT NULL
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO nums VALUES (1, 12345678901234567890.123456789012345678, \
         18446744073709551615, -9223372036854775808, 1.0000000000001)",
    )
    .await;

    let snap_init = snapshot_table(db, "nums").await;

    // Verify stream_query returns BIGINT and DECIMAL as JSON strings
    let mut conn = session.get_conn_for_db(db).await.unwrap();
    let qr = stream_query(&mut conn, "SELECT d, bu, bs FROM nums WHERE id = 1", 10)
        .await
        .unwrap();
    assert_eq!(
        qr.rows[0][0],
        serde_json::Value::String("12345678901234567890.123456789012345678".to_string())
    );
    assert_eq!(
        qr.rows[0][1],
        serde_json::Value::String("18446744073709551615".to_string())
    );
    assert_eq!(
        qr.rows[0][2],
        serde_json::Value::String("-9223372036854775808".to_string())
    );
    drop(conn);

    // UPDATE + undo must preserve all 38 digits and unsigned max
    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE nums SET d = 0.000000000000000001, bu = 42, bs = -1, f = 2.5 WHERE id = 1",
    )
    .await;
    let u1 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u1.applied && u1.restored == 1);
    assert_eq!(snapshot_table(db, "nums").await, snap_init);

    // Tiny DOUBLE change after UPDATE must be caught as conflict (plain <=> on numbers)
    let (cid_f, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE nums SET f = 1.0000000000002 WHERE id = 1",
    )
    .await;
    exec_raw(db, "UPDATE nums SET f = 1.0000000000003 WHERE id = 1").await;
    let snap_f = snapshot_table(db, "nums").await;
    let u2 = undo_change(&session, &cid_f, false).await.unwrap();
    assert!(!u2.applied && u2.conflicts == 1);
    assert_eq!(snapshot_table(db, "nums").await, snap_f);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn zero_dates_and_microseconds() {
    let db = "wtest_dates";
    let (session, store) = reset_env(db).await;

    let mut c = raw_conn(Some(db)).await;
    c.query_drop("SET SESSION sql_mode = ''").await.unwrap();
    c.query_drop(
        "CREATE TABLE dates_t (
            id INT PRIMARY KEY,
            d DATE NOT NULL,
            dt DATETIME(6) NOT NULL,
            note VARCHAR(16)
        ) ENGINE=InnoDB",
    )
    .await
    .unwrap();
    c.query_drop(
        "INSERT INTO dates_t VALUES (1, '0000-00-00', '0000-00-00 00:00:00.000000', 'zero'), (2, \
         '2026-12-24', '2026-12-24 10:15:30.123456', 'micro')",
    )
    .await
    .unwrap();
    drop(c);

    let snap_init = snapshot_table(db, "dates_t").await;

    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE dates_t SET d = '2026-01-01', dt = '2026-01-01 00:00:00.000001' WHERE id IN (1, \
         2)",
    )
    .await;
    let u1 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u1.applied && u1.restored == 2 && u1.conflicts == 0);
    assert_eq!(snapshot_table(db, "dates_t").await, snap_init);

    let (cid_d, _) = run_undoable(
        &session,
        &store,
        db,
        "DELETE FROM dates_t WHERE id IN (1, 2)",
    )
    .await;
    let u2 = undo_change(&session, &cid_d, false).await.unwrap();
    assert!(u2.applied && u2.restored == 2 && u2.conflicts == 0);
    assert_eq!(snapshot_table(db, "dates_t").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn on_update_current_timestamp_is_restored() {
    let db = "wtest_on_update";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE ts_t (
            id INT PRIMARY KEY,
            name VARCHAR(32),
            updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO ts_t VALUES (1, 'old', '2020-05-01 12:00:00')",
    )
    .await;

    let snap_init = snapshot_table(db, "ts_t").await;

    // The statement does not mention updated_at, but the server changes it
    let (cid, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE ts_t SET name = 'new' WHERE id = 1",
    )
    .await;
    assert_ne!(snapshot_table(db, "ts_t").await, snap_init);

    let u = undo_change(&session, &cid, false).await.unwrap();
    assert!(u.applied && u.restored == 1 && u.conflicts == 0);
    assert_eq!(
        snapshot_table(db, "ts_t").await,
        snap_init,
        "ON UPDATE CURRENT_TIMESTAMP column must return to its original timestamp"
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn bit_enum_set_and_json() {
    let db = "wtest_bit_enum";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE misc (
            id INT PRIMARY KEY,
            flags BIT(10),
            e ENUM('alpha','beta'),
            s SET('x','y','z'),
            j JSON
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO misc VALUES (1, b'1010101010', 'alpha', 'x,z', '{\"a\":1,\"b\":2}')",
    )
    .await;

    let snap_init = snapshot_table(db, "misc").await;

    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE misc SET flags = b'0000000001', e = 'beta', s = 'y', j = '{\"a\":2}' WHERE id = 1",
    )
    .await;
    let u1 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u1.applied && u1.restored == 1);
    assert_eq!(snapshot_table(db, "misc").await, snap_init);

    let (cid_d, _) = run_undoable(&session, &store, db, "DELETE FROM misc WHERE id = 1").await;
    let u2 = undo_change(&session, &cid_d, false).await.unwrap();
    assert!(u2.applied && u2.restored == 1);
    assert_eq!(snapshot_table(db, "misc").await, snap_init);

    let _ = session.disconnect().await;
}
