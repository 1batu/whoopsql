mod common;

use common::{exec_raw, plan_one, raw_conn, reset_env, run_undoable, snapshot_table, table_exists};
use mysql_async::prelude::*;
use serde_json::json;
use whoopsql::undo::list_changes;
use whoopsql::undo::restore::undo_change;

#[tokio::test]
async fn composite_key_update_and_delete() {
    let db = "wtest_composite_key";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE items (
            tenant_id INT NOT NULL,
            code VARCHAR(32) NOT NULL,
            val VARCHAR(64),
            PRIMARY KEY (tenant_id, code)
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO items VALUES (1, 'a', 'orig_1a'), (1, 'b', 'orig_1b'), (2, 'a', 'orig_2a')",
    )
    .await;

    let snap_init = snapshot_table(db, "items").await;

    // UPDATE single row in composite PK
    let (cid_upd, resp_upd) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE items SET val = 'changed_1a' WHERE tenant_id = 1 AND code = 'a'",
    )
    .await;
    assert_eq!(resp_upd.affected, Some(1));
    assert_ne!(snapshot_table(db, "items").await, snap_init);

    let u1 = undo_change(&session, &cid_upd, false).await.unwrap();
    assert!(u1.applied);
    assert_eq!(u1.restored, 1);
    assert_eq!(u1.conflicts, 0);
    assert_eq!(
        snapshot_table(db, "items").await,
        snap_init,
        "byte snapshot must match after composite PK UPDATE undo"
    );

    // A complete undo removes its backup at once
    let trash_name = format!("trash_{cid_upd}");
    assert!(!table_exists("_whoopsql", &trash_name).await);

    // DELETE single row in composite PK
    let (cid_del, resp_del) = run_undoable(
        &session,
        &store,
        db,
        "DELETE FROM items WHERE tenant_id = 1 AND code = 'a'",
    )
    .await;
    assert_eq!(resp_del.affected, Some(1));
    assert_eq!(snapshot_table(db, "items").await.len(), 2);

    let u2 = undo_change(&session, &cid_del, false).await.unwrap();
    assert!(u2.applied);
    assert_eq!(u2.restored, 1);
    assert_eq!(u2.conflicts, 0);
    assert_eq!(
        snapshot_table(db, "items").await,
        snap_init,
        "byte snapshot must match after composite PK DELETE undo"
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn generated_columns_update_and_delete() {
    let db = "wtest_generated";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE orders (
            id INT PRIMARY KEY,
            price DECIMAL(10,2) NOT NULL,
            qty INT NOT NULL,
            total DECIMAL(12,2) AS (price * qty) STORED,
            double_qty INT AS (qty * 2) VIRTUAL
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO orders (id, price, qty) VALUES (1, 12.50, 4), (2, 3.00, 10)",
    )
    .await;

    let snap_init = snapshot_table(db, "orders").await;

    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE orders SET qty = 9 WHERE id = 1",
    )
    .await;
    let u1 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u1.applied && u1.restored == 1 && u1.conflicts == 0);
    assert_eq!(snapshot_table(db, "orders").await, snap_init);

    let (cid_d, _) = run_undoable(&session, &store, db, "DELETE FROM orders WHERE id = 1").await;
    let u2 = undo_change(&session, &cid_d, false).await.unwrap();
    assert!(u2.applied && u2.restored == 1 && u2.conflicts == 0);
    assert_eq!(snapshot_table(db, "orders").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn identifiers_that_need_quoting() {
    let db = "wtest_identifiers";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE `select ``weird`` tbl` (
            `order` INT PRIMARY KEY,
            `user name` VARCHAR(64),
            `a-b` VARCHAR(64)
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO `select ``weird`` tbl` VALUES (1, 'ali', 'x'), (2, 'veli', 'y')",
    )
    .await;

    let tbl = "select `weird` tbl";
    let snap_init = snapshot_table(db, tbl).await;

    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE `select ``weird`` tbl` SET `user name` = 'changed' WHERE `order` = 1",
    )
    .await;
    let u1 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u1.applied && u1.restored == 1);
    assert_eq!(snapshot_table(db, tbl).await, snap_init);

    let (cid_d, _) = run_undoable(
        &session,
        &store,
        db,
        "DELETE FROM `select ``weird`` tbl` WHERE `order` = 2",
    )
    .await;
    let u2 = undo_change(&session, &cid_d, false).await.unwrap();
    assert!(u2.applied && u2.restored == 1);
    assert_eq!(snapshot_table(db, tbl).await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn auto_increment_and_id_zero() {
    let db = "wtest_auto_increment";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE seq_t (
            id INT AUTO_INCREMENT PRIMARY KEY,
            label VARCHAR(32)
        ) ENGINE=InnoDB",
    )
    .await;
    let mut c = raw_conn(Some(db)).await;
    c.query_drop("SET SESSION sql_mode = 'NO_AUTO_VALUE_ON_ZERO'")
        .await
        .unwrap();
    c.query_drop("INSERT INTO seq_t (id, label) VALUES (0, 'zero'), (1, 'one'), (2, 'two')")
        .await
        .unwrap();
    drop(c);

    let snap_init = snapshot_table(db, "seq_t").await;

    let (cid, _) = run_undoable(&session, &store, db, "DELETE FROM seq_t WHERE id IN (0, 2)").await;
    exec_raw(db, "INSERT INTO seq_t (label) VALUES ('three')").await;

    let u = undo_change(&session, &cid, false).await.unwrap();
    assert!(u.applied && u.restored == 2 && u.conflicts == 0);

    // Without the new row 3 the table must equal its first state
    exec_raw(db, "DELETE FROM seq_t WHERE label = 'three'").await;
    assert_eq!(
        snapshot_table(db, "seq_t").await,
        snap_init,
        "id=0 row must be restored with id=0 (NO_AUTO_VALUE_ON_ZERO), not a new auto_increment id"
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn drop_and_truncate_with_collisions() {
    let db = "wtest_drop_truncate";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE docs (id INT PRIMARY KEY, body VARCHAR(64)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO docs VALUES (1, 'hello'), (2, 'world')").await;
    let snap_init = snapshot_table(db, "docs").await;

    // Clean DROP + undo
    let (cid_drop, _) = run_undoable(&session, &store, db, "DROP TABLE docs").await;
    assert!(!table_exists(db, "docs").await);
    let u_drop = undo_change(&session, &cid_drop, false).await.unwrap();
    assert!(u_drop.applied);
    assert_eq!(snapshot_table(db, "docs").await, snap_init);

    // DROP + name collision
    let (cid_drop2, _) = run_undoable(&session, &store, db, "DROP TABLE docs").await;
    exec_raw(
        db,
        "CREATE TABLE docs (id INT PRIMARY KEY, body VARCHAR(64)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO docs VALUES (99, 'new_table')").await;
    let snap_new = snapshot_table(db, "docs").await;
    let err = undo_change(&session, &cid_drop2, false)
        .await
        .expect_err("DROP undo with existing table name must fail");
    assert_eq!(snapshot_table(db, "docs").await, snap_new);
    assert_eq!(err.code, "table_exists");

    // Clean TRUNCATE + undo
    exec_raw(db, "TRUNCATE TABLE docs").await;
    exec_raw(db, "INSERT INTO docs VALUES (1, 'hello'), (2, 'world')").await;
    let (cid_tr, _) = run_undoable(&session, &store, db, "TRUNCATE TABLE docs").await;
    assert!(snapshot_table(db, "docs").await.is_empty());
    let u_tr = undo_change(&session, &cid_tr, false).await.unwrap();
    assert!(u_tr.applied);
    assert_eq!(snapshot_table(db, "docs").await, snap_init);

    // TRUNCATE + new row inserted -> not_empty
    let (cid_tr2, _) = run_undoable(&session, &store, db, "TRUNCATE TABLE docs").await;
    exec_raw(db, "INSERT INTO docs VALUES (50, 'fresh')").await;
    let snap_fresh = snapshot_table(db, "docs").await;
    let err_tr = undo_change(&session, &cid_tr2, false)
        .await
        .expect_err("TRUNCATE undo on non-empty table must fail");
    assert_eq!(err_tr.code, "not_empty");
    assert_eq!(snapshot_table(db, "docs").await, snap_fresh);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn limit_order_by_and_set_functions() {
    let db = "wtest_limit_order";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE items (
            id INT PRIMARY KEY,
            status VARCHAR(16),
            token VARCHAR(64),
            updated_at DATETIME
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO items VALUES
         (1, 'a', 't1', '2020-01-01 00:00:00'),
         (2, 'a', 't2', '2020-01-01 00:00:00'),
         (3, 'b', 't3', '2020-01-01 00:00:00'),
         (4, 'b', 't4', '2020-01-01 00:00:00')",
    )
    .await;

    // Non-unique ORDER BY + LIMIT -> undoable=false
    let p_bad = plan_one(
        &session,
        &store,
        db,
        "DELETE FROM items ORDER BY status LIMIT 2",
    )
    .await;
    assert!(!p_bad.statements[0].undoable);

    // Composite PK incomplete ORDER BY + LIMIT -> undoable=false
    exec_raw(
        db,
        "CREATE TABLE comp (a INT, b INT, v INT, PRIMARY KEY (a, b)) ENGINE=InnoDB",
    )
    .await;
    let p_comp_bad = plan_one(&session, &store, db, "DELETE FROM comp ORDER BY a LIMIT 2").await;
    assert!(!p_comp_bad.statements[0].undoable);

    // Deterministic ORDER BY with PK + LIMIT on DELETE
    let snap_init = snapshot_table(db, "items").await;
    let (cid_del, resp_del) = run_undoable(
        &session,
        &store,
        db,
        "DELETE FROM items ORDER BY status DESC, id ASC LIMIT 2",
    )
    .await;
    assert_eq!(resp_del.affected, Some(2));
    assert_eq!(snapshot_table(db, "items").await.len(), 2);

    let u1 = undo_change(&session, &cid_del, false).await.unwrap();
    assert!(u1.applied && u1.restored == 2 && u1.conflicts == 0);
    assert_eq!(snapshot_table(db, "items").await, snap_init);

    // SET NOW(), UUID() is undoable and restores exact old values
    let (cid_set, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE items SET token = UUID(), updated_at = NOW() WHERE id = 1",
    )
    .await;
    let u2 = undo_change(&session, &cid_set, false).await.unwrap();
    assert!(u2.applied && u2.restored == 1 && u2.conflicts == 0);
    assert_eq!(snapshot_table(db, "items").await, snap_init);

    // Verify history records exist and actor is set
    let changes = list_changes(&session, None, 50).await.unwrap();
    assert!(!changes.is_empty());
    assert!(changes[0].actor.contains('@'));

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn escaped_literals_back_up_the_matching_row() {
    let db = "wtest_escaping";
    let (session, store) = reset_env(db).await;
    exec_raw(
        db,
        "CREATE TABLE p (id INT PRIMARY KEY, `we``ird` VARCHAR(40), v INT) ENGINE=InnoDB",
    )
    .await;
    // Row 2 is what the same literal means once one level of escaping is lost
    exec_raw(
        db,
        r"INSERT INTO p VALUES (1, 'C:\\new', 1), (2, 'C:\new', 1),
          (3, 'a\'b', 1), (4, 'a\\\'b', 1)",
    )
    .await;
    let before = snapshot_table(db, "p").await;

    for (cond, id) in [(r"'C:\\new'", 1), (r"'a\'b'", 3)] {
        for sql in [
            format!("UPDATE p SET v = 9 WHERE `we``ird` = {cond}"),
            format!("UPDATE p SET `we``ird` = 'x' WHERE `we``ird` = {cond}"),
            format!("DELETE FROM p WHERE `we``ird` = {cond}"),
        ] {
            let (cid, _) = run_undoable(&session, &store, db, &sql).await;
            let mut c = raw_conn(Some(db)).await;
            let untouched: Vec<i64> = c
                .query("SELECT id FROM p WHERE v = 1 AND `we``ird` <> 'x' ORDER BY id")
                .await
                .unwrap();
            let want: Vec<i64> = (1..=4).filter(|n| *n != id).collect();
            assert_eq!(untouched, want, "{sql}");
            let u = undo_change(&session, &cid, false)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
            assert!(u.applied && u.conflicts == 0, "{sql}: {u:?}");
            assert_eq!(snapshot_table(db, "p").await, before, "{sql}");
        }
    }
    let _ = session.disconnect().await;
}

#[tokio::test]
async fn aliased_statements_back_up_and_undo() {
    let db = "wtest_alias";
    let (session, store) = reset_env(db).await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30), (4, 40)",
    )
    .await;
    let before = snapshot_table(db, "t").await;

    for (sql, rows) in [
        ("UPDATE t AS x SET x.v = 0 WHERE x.id = 1", 1),
        ("UPDATE t x SET v = x.v + 1 WHERE x.id > 2", 2),
        (
            "UPDATE t AS x SET x.v = 0 WHERE x.v > 10 ORDER BY x.id DESC LIMIT 2",
            2,
        ),
        ("DELETE FROM t AS x WHERE x.id IN (1, 4)", 2),
    ] {
        let (cid, resp) = run_undoable(&session, &store, db, sql).await;
        assert_eq!(
            serde_json::to_value(&resp).unwrap()["affected"],
            json!(rows),
            "{sql}"
        );
        assert_ne!(snapshot_table(db, "t").await, before, "{sql}");
        let u = undo_change(&session, &cid, false)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert!(u.applied && u.conflicts == 0, "{sql}: {u:?}");
        assert_eq!(snapshot_table(db, "t").await, before, "{sql}");
    }
    let _ = session.disconnect().await;
}

/// Holds every pooled connection at once, so none can hide a changed setting.
async fn assert_fk_checks_on(session: &whoopsql::db::DbSession, when: &str) {
    let mut held = Vec::new();
    for _ in 0..3 {
        let mut c = session.get_conn().await.unwrap();
        let on: Option<i64> = c
            .query_first("SELECT @@SESSION.foreign_key_checks")
            .await
            .unwrap();
        assert_eq!(on, Some(1), "foreign_key_checks {when}");
        held.push(c);
    }
}

#[tokio::test]
async fn self_referencing_rows_come_back_without_orphans() {
    let db = "wtest_self_reference";
    let (session, store) = reset_env(db).await;
    exec_raw(
        db,
        "CREATE TABLE tree (id INT PRIMARY KEY, parent INT NULL,
         CONSTRAINT fk_tree FOREIGN KEY (parent) REFERENCES tree(id)) ENGINE=InnoDB",
    )
    .await;
    // Children sort before their parents, so restoring in key order meets the child first
    exec_raw(
        db,
        "INSERT INTO tree VALUES (4, NULL), (3, 4), (2, 3), (1, 2)",
    )
    .await;
    let before = snapshot_table(db, "tree").await;

    let (cid, _) = run_undoable(&session, &store, db, "DELETE FROM tree WHERE id <= 4").await;
    assert!(undo_change(&session, &cid, false).await.unwrap().applied);
    assert_eq!(snapshot_table(db, "tree").await, before);
    assert_fk_checks_on(&session, "after a successful undo").await;

    let (cid, _) = run_undoable(&session, &store, db, "DELETE FROM tree WHERE id <= 2").await;
    exec_raw(db, "DELETE FROM tree WHERE id = 3").await;
    let without_parent = snapshot_table(db, "tree").await;
    let err = undo_change(&session, &cid, false)
        .await
        .expect_err("row 2 has no parent any more");
    assert_eq!(err.code, "undo_fk_conflict");
    assert_eq!(
        snapshot_table(db, "tree").await,
        without_parent,
        "a refused undo writes nothing"
    );
    assert_fk_checks_on(&session, "after a refused undo").await;

    exec_raw(db, "INSERT INTO tree VALUES (3, 4)").await;
    assert!(undo_change(&session, &cid, false).await.unwrap().applied);
    assert_eq!(snapshot_table(db, "tree").await, before);
    let _ = session.disconnect().await;
}
