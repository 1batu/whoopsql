mod common;

use common::{
    Api, exec_raw, jmap, plan_one, raw_conn, reset_env, run_undoable, snapshot_table, table_exists,
};
use mysql_async::prelude::*;
use serde_json::json;
use std::time::Duration;
use whoopsql::undo::edit::{EditBatchRequest, EditDelete, EditInsert, EditUpdate, apply_edit};
use whoopsql::undo::exec::{RunRequest, run_planned_statement};
use whoopsql::undo::list_changes;
use whoopsql::undo::restore::undo_change;

#[tokio::test]
async fn schema_change_blocks_undo() {
    let db = "wtest_schema_change";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, val VARCHAR(32) CHARACTER SET utf8mb4) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 'a')").await;

    let (cid, _) = run_undoable(&session, &store, db, "UPDATE t SET val = 'b' WHERE id = 1").await;
    exec_raw(
        db,
        "ALTER TABLE t MODIFY COLUMN val VARCHAR(64) CHARACTER SET latin1",
    )
    .await;

    let snap_after_alter = snapshot_table(db, "t").await;
    let err = undo_change(&session, &cid, false)
        .await
        .expect_err("undo must fail with schema_changed");
    assert_eq!(err.code, "schema_changed");
    assert_eq!(snapshot_table(db, "t").await, snap_after_alter);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn case_and_trailing_space_changes_are_conflicts() {
    let db = "wtest_collation";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (
            id INT PRIMARY KEY,
            val VARCHAR(32) COLLATE utf8mb4_unicode_ci
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 'ali'), (2, 'x')").await;

    // Another connection writes 'VELI' over our 'veli'
    let (cid1, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE t SET val = 'veli' WHERE id = 1",
    )
    .await;
    exec_raw(db, "UPDATE t SET val = 'VELI' WHERE id = 1").await;
    let snap_upper = snapshot_table(db, "t").await;
    let u1 = undo_change(&session, &cid1, false).await.unwrap();
    assert!(!u1.applied, "'veli' vs 'VELI' must be detected as conflict");
    assert_eq!(u1.restored, 0);
    assert_eq!(u1.conflicts, 1);
    assert_eq!(snapshot_table(db, "t").await, snap_upper);

    // Another connection writes 'a ' over our 'a', equal in a PAD SPACE collation
    let (cid2, _) = run_undoable(&session, &store, db, "UPDATE t SET val = 'a' WHERE id = 2").await;
    exec_raw(db, "UPDATE t SET val = 'a ' WHERE id = 2").await;
    let snap_space = snapshot_table(db, "t").await;
    let u2 = undo_change(&session, &cid2, false).await.unwrap();
    assert!(!u2.applied, "'a' vs 'a ' must be detected as conflict");
    assert_eq!(u2.restored, 0);
    assert_eq!(u2.conflicts, 1);
    assert_eq!(snapshot_table(db, "t").await, snap_space);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn text_key_differing_only_in_case_is_a_conflict() {
    let db = "wtest_text_key";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (
            code VARCHAR(32) COLLATE utf8mb4_unicode_ci PRIMARY KEY,
            v INT
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES ('abc', 1)").await;

    let (cid, _) = run_undoable(&session, &store, db, "DELETE FROM t WHERE code = 'abc'").await;
    exec_raw(db, "INSERT INTO t VALUES ('ABC', 999)").await;
    let snap_new = snapshot_table(db, "t").await;

    let u = undo_change(&session, &cid, false).await.unwrap();
    assert!(
        !u.applied,
        "existing 'ABC' PK must conflict with restoring 'abc'"
    );
    assert_eq!(u.conflicts, 1);
    assert_eq!(snapshot_table(db, "t").await, snap_new);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn unique_and_foreign_key_conflicts_roll_back() {
    let db = "wtest_constraints";
    let (session, store) = reset_env(db).await;

    // UNIQUE conflict on undo
    exec_raw(
        db,
        "CREATE TABLE uq (id INT PRIMARY KEY, email VARCHAR(64) UNIQUE) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO uq VALUES (1, 'a@x'), (2, 'b@x')").await;

    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE uq SET email = 'temp@x' WHERE id = 1",
    )
    .await;
    exec_raw(db, "UPDATE uq SET email = 'a@x' WHERE id = 2").await;
    let snap_before_undo = snapshot_table(db, "uq").await;

    let err = undo_change(&session, &cid_u, false)
        .await
        .expect_err("UNIQUE violation during undo must return undo_unique_conflict");
    assert_eq!(err.code, "undo_unique_conflict");
    assert_eq!(snapshot_table(db, "uq").await, snap_before_undo);

    // FK conflict on DELETE undo
    exec_raw(db, "CREATE TABLE p (id INT PRIMARY KEY) ENGINE=InnoDB").await;
    exec_raw(
        db,
        "CREATE TABLE c (id INT PRIMARY KEY, pid INT, FOREIGN KEY (pid) REFERENCES p(id)) \
         ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO p VALUES (10)").await;
    exec_raw(db, "INSERT INTO c VALUES (1, 10)").await;

    let (cid_d, _) = run_undoable(&session, &store, db, "DELETE FROM c WHERE id = 1").await;
    exec_raw(db, "DELETE FROM p WHERE id = 10").await;

    let err_fk = undo_change(&session, &cid_d, false)
        .await
        .expect_err("FK violation during DELETE undo must return undo_fk_conflict");
    assert_eq!(err_fk.code, "undo_fk_conflict");
    assert!(snapshot_table(db, "c").await.is_empty());

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn concurrent_writer_during_guarded_update() {
    let db = "wtest_writer_race";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE jobs (id INT PRIMARY KEY, status VARCHAR(16), val INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO jobs VALUES (1, 'open', 10), (2, 'open', 20), (3, 'closed', 30)",
    )
    .await;

    // Another connection locks row 1, then commits a different value
    let mut conn2 = raw_conn(Some(db)).await;
    conn2.query_drop("START TRANSACTION").await.unwrap();
    conn2
        .query_drop("UPDATE jobs SET val = 999 WHERE id = 1")
        .await
        .unwrap();

    let session_bg = session.clone();
    let plan = plan_one(
        &session,
        &store,
        db,
        "UPDATE jobs SET status = 'done' WHERE status = 'open'",
    )
    .await;
    let stmt = plan.statements[0].clone();
    assert!(stmt.undoable);

    let req = RunRequest {
        plan_id: plan.plan_id.clone(),
        statement_id: stmt.id.clone(),
        with_undo: true,
        accepted: true,
    };

    let run_handle =
        tokio::spawn(async move { run_planned_statement(&session_bg, &store, &req).await });

    tokio::time::sleep(Duration::from_millis(200)).await;
    conn2.query_drop("COMMIT").await.unwrap();
    drop(conn2);

    let resp = run_handle
        .await
        .unwrap()
        .expect("guarded UPDATE should succeed after lock release");
    let cid = resp.change_id.expect("change_id");
    assert_eq!(resp.affected, Some(2));

    // Undo must restore status='open' and keep the 999 committed by the other connection
    let u = undo_change(&session, &cid, false).await.unwrap();
    assert!(u.applied && u.restored == 2 && u.conflicts == 0);

    let mut verify = raw_conn(Some(db)).await;
    let rows: Vec<(i32, String, i32)> = verify
        .query("SELECT id, status, val FROM jobs ORDER BY id")
        .await
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (1, "open".to_string(), 999),
            (2, "open".to_string(), 20),
            (3, "closed".to_string(), 30),
        ]
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn conflicting_update_undo_rolls_back_then_skips_then_retries() {
    let db = "wtest_update_conflict";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (
            id INT PRIMARY KEY,
            val VARCHAR(32) COLLATE utf8mb4_unicode_ci NULL
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO t VALUES
         (1,'o1'),(2,'o2'),(3,'o3'),(4,'o4'),(5,'o5'),
         (6,'o6'),(7,'o7'),(8,'o8'),(9,'o9'),(10,'o10')",
    )
    .await;

    let snap_init = snapshot_table(db, "t").await;

    // Update all 10 rows
    let (cid, resp) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE t SET val = CASE WHEN id = 3 THEN NULL ELSE 'newval' END WHERE id BETWEEN 1 AND \
         10",
    )
    .await;
    assert_eq!(resp.affected, Some(10));

    // Another connection changes a value, only its case, and NULL to ''
    exec_raw(db, "UPDATE t SET val = 'other' WHERE id = 1").await;
    exec_raw(db, "UPDATE t SET val = 'NEWVAL' WHERE id = 2").await;
    exec_raw(db, "UPDATE t SET val = '' WHERE id = 3").await;

    let snap_after_conn2 = snapshot_table(db, "t").await;

    // Without skip_conflicts the undo rolls back completely
    let u1 = undo_change(&session, &cid, false).await.unwrap();
    assert!(
        !u1.applied,
        "first undo with conflicts must rollback (applied=false)"
    );
    assert_eq!(u1.restored, 0);
    assert_eq!(u1.conflicts, 3);
    assert_eq!(u1.conflict_keys.len(), 3);
    assert_eq!(
        snapshot_table(db, "t").await,
        snap_after_conn2,
        "DB must be completely untouched when applied=false"
    );

    // With skip_conflicts it restores 7 rows, leaves 3 and the state is 'partial'
    let u2 = undo_change(&session, &cid, true).await.unwrap();
    assert!(u2.applied);
    assert_eq!(u2.restored, 7);
    assert_eq!(u2.conflicts, 3);

    let changes = list_changes(&session, None, 10).await.unwrap();
    let rec = changes.iter().find(|c| c.id == cid).unwrap();
    assert_eq!(rec.state, "partial");

    // Verify 3 conflicted rows untouched and 7 restored
    let mut verify = raw_conn(Some(db)).await;
    let rows: Vec<(i32, Option<String>)> = verify
        .query("SELECT id, val FROM t ORDER BY id")
        .await
        .unwrap();
    assert_eq!(rows[0], (1, Some("other".to_string())));
    assert_eq!(rows[1], (2, Some("NEWVAL".to_string())));
    assert_eq!(rows[2], (3, Some("".to_string())));
    for i in 4..=10 {
        assert_eq!(rows[(i - 1) as usize], (i, Some(format!("o{i}"))));
    }

    // Once the 3 rows hold what our UPDATE wrote, a retry restores them
    exec_raw(db, "UPDATE t SET val = 'newval' WHERE id IN (1, 2)").await;
    exec_raw(db, "UPDATE t SET val = NULL WHERE id = 3").await;

    let u3 = undo_change(&session, &cid, false).await.unwrap();
    assert!(u3.applied && u3.restored == 3 && u3.conflicts == 0);
    assert_eq!(
        snapshot_table(db, "t").await,
        snap_init,
        "after retrying remaining rows, full table must match initial byte snapshot"
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn conflicting_delete_undo_rolls_back_then_skips() {
    let db = "wtest_delete_conflict";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(16)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO t VALUES (1,'a'),(2,'b'),(3,'c'),(4,'d'),(5,'e')",
    )
    .await;

    let (cid, _) = run_undoable(
        &session,
        &store,
        db,
        "DELETE FROM t WHERE id BETWEEN 1 AND 5",
    )
    .await;

    // Another connection takes key 3
    exec_raw(db, "INSERT INTO t VALUES (3, 'intruder')").await;
    let snap_intruder = snapshot_table(db, "t").await;

    // The first undo rolls back completely
    let u1 = undo_change(&session, &cid, false).await.unwrap();
    assert!(!u1.applied);
    assert_eq!(u1.restored, 0);
    assert_eq!(u1.conflicts, 1);
    assert_eq!(snapshot_table(db, "t").await, snap_intruder);

    // Second undo with skipConflicts=true: restores 4, keeps id=3='intruder'
    let u2 = undo_change(&session, &cid, true).await.unwrap();
    assert!(u2.applied);
    assert_eq!(u2.restored, 4);
    assert_eq!(u2.conflicts, 1);

    let mut verify = raw_conn(Some(db)).await;
    let rows: Vec<(i32, String)> = verify
        .query("SELECT id, v FROM t ORDER BY id")
        .await
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (1, "a".to_string()),
            (2, "b".to_string()),
            (3, "intruder".to_string()),
            (4, "d".to_string()),
            (5, "e".to_string()),
        ]
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn updates_must_be_undone_newest_first() {
    let db = "wtest_undo_order";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, val INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10)").await;
    let snap_init = snapshot_table(db, "t").await;

    let (cid1, _) = run_undoable(&session, &store, db, "UPDATE t SET val = 20 WHERE id = 1").await;
    let (cid2, _) = run_undoable(&session, &store, db, "UPDATE t SET val = 30 WHERE id = 1").await;
    let snap_30 = snapshot_table(db, "t").await;

    // Undoing the older change first is a conflict
    let u_wrong = undo_change(&session, &cid1, false).await.unwrap();
    assert!(!u_wrong.applied && u_wrong.conflicts == 1);
    assert_eq!(snapshot_table(db, "t").await, snap_30);

    // Newest first works
    let u2 = undo_change(&session, &cid2, false).await.unwrap();
    assert!(u2.applied && u2.restored == 1 && u2.conflicts == 0);
    let u1 = undo_change(&session, &cid1, false).await.unwrap();
    assert!(u1.applied && u1.restored == 1 && u1.conflicts == 0);
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn second_of_two_racing_undos_is_refused() {
    let db = "wtest_double_undo";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, val INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10)").await;
    let snap_init = snapshot_table(db, "t").await;

    let (cid, _) = run_undoable(&session, &store, db, "UPDATE t SET val = 99 WHERE id = 1").await;

    let (r1, r2) = tokio::join!(
        undo_change(&session, &cid, false),
        undo_change(&session, &cid, false),
    );

    let (ok_res, err_res) = match (r1, r2) {
        (Ok(o), Err(e)) | (Err(e), Ok(o)) => (o, e),
        (Ok(a), Ok(b)) => panic!("both concurrent undos succeeded: {a:?}, {b:?}"),
        (Err(a), Err(b)) => panic!("both concurrent undos failed: {a}, {b}"),
    };
    assert!(ok_res.applied && ok_res.restored == 1);
    assert_eq!(err_res.code, "already_undone");
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn concurrent_commit_during_undo_is_a_conflict() {
    let db = "wtest_undo_race";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, val VARCHAR(32)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 'old'), (2, 'keep')").await;

    // Another connection changes row 1 and commits while the undo waits for the lock
    let (cid_upd, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE t SET val = 'mid' WHERE id = 1",
    )
    .await;

    let mut conn2 = raw_conn(Some(db)).await;
    conn2.query_drop("START TRANSACTION").await.unwrap();
    conn2
        .query_drop("UPDATE t SET val = 'concurrent' WHERE id = 1")
        .await
        .unwrap();

    let session_bg = session.clone();
    let cid_bg = cid_upd.clone();
    let undo_handle = tokio::spawn(async move { undo_change(&session_bg, &cid_bg, false).await });

    // Gives the undo time to start its transaction and wait for row 1
    tokio::time::sleep(Duration::from_millis(250)).await;
    conn2.query_drop("COMMIT").await.unwrap();
    drop(conn2);

    let res = undo_handle
        .await
        .unwrap()
        .expect("undo_change should return conflict result, not panic");
    assert!(
        !res.applied,
        "concurrent commit during UPDATE undo must be caught as conflict, not silently dropped"
    );
    assert_eq!(res.restored, 0);
    assert_eq!(res.conflicts, 1);
    assert!(
        table_exists("_whoopsql", &format!("trash_{cid_upd}")).await,
        "trash table must not be deleted when conflict occurred"
    );

    let mut verify = raw_conn(Some(db)).await;
    let val: String = verify
        .query_first("SELECT val FROM t WHERE id = 1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(val, "concurrent");
    drop(verify);

    // Another connection inserts the deleted key and commits while the undo runs
    let (cid_del, _) = run_undoable(&session, &store, db, "DELETE FROM t WHERE id = 2").await;

    let mut conn3 = raw_conn(Some(db)).await;
    conn3.query_drop("START TRANSACTION").await.unwrap();
    conn3
        .query_drop("INSERT INTO t VALUES (2, 'concurrent_ins')")
        .await
        .unwrap();

    let session_bg2 = session.clone();
    let cid_bg2 = cid_del.clone();
    let undo_handle2 =
        tokio::spawn(async move { undo_change(&session_bg2, &cid_bg2, false).await });

    tokio::time::sleep(Duration::from_millis(250)).await;
    conn3.query_drop("COMMIT").await.unwrap();
    drop(conn3);

    let res2 = undo_handle2
        .await
        .unwrap()
        .expect("DELETE undo_change should return conflict result");
    assert!(
        !res2.applied,
        "concurrent insert during DELETE undo must be caught as conflict"
    );
    assert_eq!(res2.restored, 0);
    assert_eq!(res2.conflicts, 1);
    assert!(
        table_exists("_whoopsql", &format!("trash_{cid_del}")).await,
        "trash table must not be deleted when DELETE undo conflicted"
    );

    let mut verify2 = raw_conn(Some(db)).await;
    let val2: String = verify2
        .query_first("SELECT val FROM t WHERE id = 2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(val2, "concurrent_ins");

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn partial_undo_keeps_conflicting_rows_for_a_retry() {
    let db = "wtest_partial_undo";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, val VARCHAR(32)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 'o1'), (2, 'o2'), (3, 'o3')").await;
    let snap_init = snapshot_table(db, "t").await;

    // Row 3 holds its old value 'o3' again, which still conflicts with the written 'n3'
    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE t SET val = CONCAT('n', id) WHERE id IN (1, 2, 3)",
    )
    .await;
    exec_raw(db, "UPDATE t SET val = 'other2' WHERE id = 2").await;
    exec_raw(db, "UPDATE t SET val = 'o3' WHERE id = 3").await;

    let u1 = undo_change(&session, &cid_u, true).await.unwrap();
    assert!(u1.applied && u1.restored == 1 && u1.conflicts == 2);

    // With row 2 resolved, a retry restores it and row 3 still conflicts
    exec_raw(db, "UPDATE t SET val = 'n2' WHERE id = 2").await;
    let u2 = undo_change(&session, &cid_u, true).await.unwrap();
    assert!(u2.applied && u2.restored == 1 && u2.conflicts == 1);
    assert!(table_exists("_whoopsql", &format!("trash_{cid_u}")).await);

    // With row 3 resolved, the undo finishes and drops the backup
    exec_raw(db, "UPDATE t SET val = 'n3' WHERE id = 3").await;
    let u3 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u3.applied && u3.restored == 1 && u3.conflicts == 0);
    assert!(!table_exists("_whoopsql", &format!("trash_{cid_u}")).await);
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    // The same for DELETE
    let (cid_d, _) =
        run_undoable(&session, &store, db, "DELETE FROM t WHERE id IN (1, 2, 3)").await;
    exec_raw(
        db,
        "INSERT INTO t VALUES (2, 'intruder2'), (3, 'intruder3')",
    )
    .await;

    let d1 = undo_change(&session, &cid_d, true).await.unwrap();
    assert!(d1.applied && d1.restored == 1 && d1.conflicts == 2);

    exec_raw(db, "DELETE FROM t WHERE id = 2").await;
    let d2 = undo_change(&session, &cid_d, true).await.unwrap();
    assert!(d2.applied && d2.restored == 1 && d2.conflicts == 1);
    assert!(table_exists("_whoopsql", &format!("trash_{cid_d}")).await);

    exec_raw(db, "DELETE FROM t WHERE id = 3").await;
    let d3 = undo_change(&session, &cid_d, false).await.unwrap();
    assert!(d3.applied && d3.restored == 1 && d3.conflicts == 0);
    assert!(!table_exists("_whoopsql", &format!("trash_{cid_d}")).await);
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn edit_batch_conflicts_and_partial_retry() {
    let db = "wtest_edit_conflict";
    let (session, _store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, val VARCHAR(32)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 'orig1'), (2, 'orig2')").await;

    // Mixed batch: update 1, delete 2, insert 10 and 11
    let req = EditBatchRequest {
        db: db.to_string(),
        name: "t".to_string(),
        updates: vec![EditUpdate {
            key: vec![json!(1)],
            set: jmap(&[("val", json!("upd1"))]),
            original: jmap(&[("val", json!("orig1"))]),
        }],
        deletes: vec![EditDelete {
            key: vec![json!(2)],
            original: jmap(&[("val", json!("orig2"))]),
        }],
        inserts: vec![
            EditInsert {
                values: jmap(&[("id", json!(10)), ("val", json!("ins10"))]),
            },
            EditInsert {
                values: jmap(&[("id", json!(11)), ("val", json!("ins11"))]),
            },
        ],
        with_undo: true,
        accepted: true,
    };
    let res = apply_edit(&session, &req).await.unwrap();
    assert!(res.applied);
    let cid = res.change_id.unwrap();

    // Introduce 3 conflicts: inserted 10 modified, inserted 11 deleted, deleted 2 PK reused
    exec_raw(db, "UPDATE t SET val = 'mutated10' WHERE id = 10").await;
    exec_raw(db, "DELETE FROM t WHERE id = 11").await;
    exec_raw(db, "INSERT INTO t VALUES (2, 'intruder2')").await;
    let snap_conflicted = snapshot_table(db, "t").await;

    // First undo without skipConflicts: rolls back everything
    let u1 = undo_change(&session, &cid, false).await.unwrap();
    assert!(!u1.applied);
    assert_eq!(u1.restored, 0);
    assert_eq!(u1.conflicts, 3);
    assert_eq!(snapshot_table(db, "t").await, snap_conflicted);

    // Partial undo with skipConflicts=true: restores row 1 only, state='partial'
    let u2 = undo_change(&session, &cid, true).await.unwrap();
    assert!(u2.applied);
    assert_eq!(u2.restored, 1);
    assert_eq!(u2.conflicts, 3);
    let rec = list_changes(&session, None, 10)
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.id == cid)
        .unwrap();
    assert_eq!(rec.state, "partial");

    // Resolve conflicts on 10 and 2, then retry partial undo
    exec_raw(db, "UPDATE t SET val = 'ins10' WHERE id = 10").await;
    exec_raw(db, "DELETE FROM t WHERE id = 2").await;

    let u3 = undo_change(&session, &cid, true).await.unwrap();
    assert!(u3.applied);
    assert_eq!(u3.restored, 2);
    assert_eq!(u3.conflicts, 1);

    let mut verify = raw_conn(Some(db)).await;
    let rows: Vec<(i32, String)> = verify
        .query("SELECT id, val FROM t ORDER BY id")
        .await
        .unwrap();
    assert_eq!(
        rows,
        vec![(1, "orig1".to_string()), (2, "orig2".to_string())]
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn truncate_undo_refuses_a_changed_table() {
    let db = "wtest_truncate_changed";
    let (session, store) = reset_env(db).await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10), (2, 20)").await;
    let before = snapshot_table(db, "t").await;

    let (cid, _) = run_undoable(&session, &store, db, "TRUNCATE TABLE t").await;
    exec_raw(db, "ALTER TABLE t ADD COLUMN added INT").await;
    let err = undo_change(&session, &cid, false)
        .await
        .expect_err("the new column would be lost");
    assert_eq!(err.code, "schema_changed");
    let mut c = raw_conn(Some(db)).await;
    c.query_drop("SELECT added FROM t")
        .await
        .expect("new column must survive");

    exec_raw(db, "ALTER TABLE t DROP COLUMN added").await;
    assert!(undo_change(&session, &cid, false).await.unwrap().applied);
    assert_eq!(snapshot_table(db, "t").await, before);
    let _ = session.disconnect().await;
}

#[tokio::test]
async fn undo_asks_before_running_triggers_added_later() {
    let db = "wtest_late_triggers";
    let (session, _) = reset_env(db).await;
    let _ = session.disconnect().await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "CREATE TABLE fired (n INT) ENGINE=InnoDB").await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10), (2, 20)").await;
    let before = snapshot_table(db, "t").await;
    let api = Api::connect(db).await;
    let insert = json!({
        "db": db, "name": "t", "withUndo": true, "accepted": true,
        "inserts": [{"values": {"id": "9", "v": "90"}}]
    });

    // (change, event its undo runs, event its undo never runs)
    for (sql, event, other) in [
        ("DELETE FROM t WHERE id = 1", "INSERT", "DELETE"),
        ("UPDATE t SET v = 0 WHERE id = 1", "UPDATE", "INSERT"),
        ("", "DELETE", "INSERT"),
    ] {
        let id = if sql.is_empty() {
            let r = api.post("/api/edit/apply", insert.clone()).await;
            assert_eq!(r.json()["applied"], json!(true), "{}", r.body);
            r.json()["changeId"].as_str().unwrap().to_string()
        } else {
            api.run(db, sql).await
        };
        let label = format!("undo that runs {event}");
        let changed = snapshot_table(db, "t").await;
        exec_raw(db, "DELETE FROM fired").await;
        exec_raw(
            db,
            &format!(
                "CREATE TRIGGER trg_late AFTER {event} ON t FOR EACH ROW INSERT \
             INTO fired VALUES (1)"
            ),
        )
        .await;

        let r = api.undo(&id, false).await;
        assert_eq!(r.status, 409, "{label}: {}", r.body);
        assert_eq!(r.json()["error"]["code"], "triggers_added", "{label}");
        assert_eq!(
            snapshot_table(db, "t").await,
            changed,
            "{label}: refusal must write nothing"
        );
        assert!(snapshot_table(db, "fired").await.is_empty(), "{label}");

        let r = api
            .post(
                &format!("/api/changes/{id}/undo"),
                json!({"acceptTriggers": true}),
            )
            .await;
        assert_eq!(r.json()["applied"], json!(true), "{label}: {}", r.body);
        assert_eq!(snapshot_table(db, "t").await, before, "{label}");
        assert_eq!(
            snapshot_table(db, "fired").await.len(),
            1,
            "{label}: accepted trigger runs"
        );
        exec_raw(db, "DROP TRIGGER trg_late").await;

        // A trigger the undo never fires is no reason to stop
        if !sql.is_empty() {
            let id = api.run(db, sql).await;
            exec_raw(
                db,
                &format!(
                    "CREATE TRIGGER trg_late AFTER {other} ON t FOR EACH ROW \
                 INSERT INTO fired VALUES (1)"
                ),
            )
            .await;
            let r = api.undo(&id, false).await;
            assert_eq!(
                r.json()["applied"],
                json!(true),
                "{label}, unrelated {other}: {}",
                r.body
            );
            exec_raw(db, "DROP TRIGGER trg_late").await;
        }
    }
}
