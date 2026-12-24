mod common;

use common::{Api, TEST_HOST, exec_raw, plan_one, raw_conn, reset_env, snapshot_table, test_port};
use mysql_async::prelude::*;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use whoopsql::db::{ConnectConfig, DbSession};
use whoopsql::error::SecretString;
use whoopsql::undo::exec::{RunRequest, run_planned_statement};
use whoopsql::undo::list_changes;
use whoopsql::undo::plan::PlanStore;
use whoopsql::undo::restore::undo_change;

#[tokio::test]
async fn running_query_can_be_cancelled() {
    let db = "wtest_cancel";
    let (session, store) = reset_env(db).await;

    let plan = plan_one(&session, &store, db, "SELECT SLEEP(10)").await;
    let plan_id = plan.plan_id.clone();
    let stmt_id = plan.statements[0].id.clone();

    let session_run = session.clone();
    let req = RunRequest {
        plan_id: plan_id.clone(),
        statement_id: stmt_id.clone(),
        with_undo: false,
        accepted: true,
    };

    let run_handle =
        tokio::spawn(async move { run_planned_statement(&session_run, &store, &req).await });

    tokio::time::sleep(Duration::from_millis(250)).await;
    let cancelled = session.cancel_query(&plan_id, &stmt_id).await.unwrap();
    assert!(
        cancelled,
        "cancel_query should find and kill the running query"
    );

    let _ = tokio::time::timeout(Duration::from_secs(3), run_handle)
        .await
        .expect("query should abort promptly after KILL QUERY");

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn sql_error_rolls_back_and_leaves_no_backup() {
    let db = "wtest_run_error";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE uq (id INT PRIMARY KEY, code VARCHAR(16) UNIQUE) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO uq VALUES (1, 'a'), (2, 'b')").await;
    let snap_init = snapshot_table(db, "uq").await;

    // Causes duplicate key error during UPDATE
    let plan = plan_one(
        &session,
        &store,
        db,
        "UPDATE uq SET code = 'b' WHERE id = 1",
    )
    .await;
    let err = run_planned_statement(
        &session,
        &store,
        &RunRequest {
            plan_id: plan.plan_id,
            statement_id: plan.statements[0].id.clone(),
            with_undo: true,
            accepted: true,
        },
    )
    .await
    .expect_err("duplicate key UPDATE must fail");
    assert_eq!(err.code, "sql");
    assert_eq!(snapshot_table(db, "uq").await, snap_init);

    // No changes record and no leftover trash tables
    let changes = list_changes(&session, None, 10).await.unwrap();
    assert!(changes.is_empty());

    let mut conn = raw_conn(None).await;
    let trash_count: u64 = conn
        .query_first(
            "SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = \
             '_whoopsql' AND TABLE_NAME LIKE 'trash_%'",
        )
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(
        trash_count, 0,
        "failed UPDATE must clean up its trash table"
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn update_without_where_needs_confirmation() {
    let db = "wtest_confirmation";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10)").await;
    let snap_init = snapshot_table(db, "t").await;

    // UPDATE without WHERE requires accepted=true
    let plan = plan_one(&session, &store, db, "UPDATE t SET v = 99").await;
    assert!(plan.statements[0].no_where);

    let err = run_planned_statement(
        &session,
        &store,
        &RunRequest {
            plan_id: plan.plan_id,
            statement_id: plan.statements[0].id.clone(),
            with_undo: true,
            accepted: false,
        },
    )
    .await
    .expect_err("no-WHERE UPDATE without accepted=true must fail");
    assert_eq!(err.code, "confirmation_required");
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn statement_runs_in_the_planned_database() {
    let db_a = "wtest_planned_a";
    let db_b = "wtest_planned_b";

    // Create two databases with identical table schemas and row counts
    let mut conn = raw_conn(None).await;
    conn.query_drop("DROP DATABASE IF EXISTS `_whoopsql`")
        .await
        .unwrap();
    for db in [db_a, db_b] {
        conn.query_drop(format!("DROP DATABASE IF EXISTS `{db}`"))
            .await
            .unwrap();
        conn.query_drop(format!(
            "CREATE DATABASE `{db}` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
        ))
        .await
        .unwrap();
    }
    drop(conn);

    exec_raw(
        db_a,
        "CREATE TABLE t (id INT PRIMARY KEY, val VARCHAR(32)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db_a, "INSERT INTO t VALUES (1, 'orig_a')").await;
    exec_raw(
        db_b,
        "CREATE TABLE t (id INT PRIMARY KEY, val VARCHAR(32)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db_b, "INSERT INTO t VALUES (1, 'orig_b')").await;

    let snap_a_init = snapshot_table(db_a, "t").await;
    let snap_b_init = snapshot_table(db_b, "t").await;

    // The session has db_b selected, but the plan is for db_a
    let session = DbSession::connect(ConnectConfig {
        host: TEST_HOST.to_string(),
        port: test_port(),
        user: "root".to_string(),
        password: SecretString::new(String::new()),
        database: Some(db_b.to_string()),
    })
    .await
    .unwrap();
    let store = PlanStore::new();

    let plan = plan_one(
        &session,
        &store,
        db_a,
        "UPDATE t SET val = 'changed' WHERE id = 1",
    )
    .await;
    let stmt_id = plan.statements[0].id.clone();

    // A stray "db" field in the request must not change the database
    let payload = serde_json::json!({
        "db": db_b,
        "planId": plan.plan_id,
        "statementId": stmt_id,
        "withUndo": true,
        "accepted": true
    });
    let req: RunRequest = serde_json::from_value(payload).unwrap();
    let resp = run_planned_statement(&session, &store, &req).await.unwrap();
    let cid = resp.change_id.expect("change_id");

    // db_b must be completely untouched, db_a must be updated
    assert_eq!(
        snapshot_table(db_b, "t").await,
        snap_b_init,
        "unplanned database db_b must not be modified"
    );
    assert_ne!(snapshot_table(db_a, "t").await, snap_a_init);

    // Undo must restore db_a byte-for-byte and keep db_b untouched
    let u = undo_change(&session, &cid, false).await.unwrap();
    assert!(u.applied && u.restored == 1 && u.conflicts == 0);
    assert_eq!(snapshot_table(db_a, "t").await, snap_a_init);
    assert_eq!(snapshot_table(db_b, "t").await, snap_b_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn select_calling_a_writing_function_is_rejected() {
    let db = "wtest_writing_function";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE audit_target (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "CREATE FUNCTION sneaky_write() RETURNS INT DETERMINISTIC MODIFIES SQL DATA
         BEGIN
             INSERT INTO audit_target VALUES (1, 999);
             RETURN 1;
         END",
    )
    .await;

    let snap_init = snapshot_table(db, "audit_target").await;
    assert!(snap_init.is_empty());

    // A SELECT that calls a writing function looks like a read
    let plan = plan_one(&session, &store, db, "SELECT sneaky_write()").await;
    assert_eq!(
        plan.statements[0].kind,
        whoopsql::guard::StatementKind::Read
    );

    // Reads run in a READ ONLY transaction, so the server rejects the write
    let err = run_planned_statement(
        &session,
        &store,
        &RunRequest {
            plan_id: plan.plan_id,
            statement_id: plan.statements[0].id.clone(),
            with_undo: false,
            accepted: true,
        },
    )
    .await
    .expect_err(
        "writing stored function inside Read SELECT must be rejected by MariaDB READ ONLY tx",
    );
    assert_eq!(err.code, "sql");

    // The table must stay empty
    assert_eq!(snapshot_table(db, "audit_target").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn row_count_mismatch_rolls_back() {
    let db = "wtest_row_mismatch";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10), (2, 20)").await;
    let snap_init = snapshot_table(db, "t").await;

    // The backup matches 1 row but the statement updates 2
    let plan = plan_one(&session, &store, db, "UPDATE t SET v = 99 WHERE id = 1").await;
    let mut stored = store
        .get_statement(&plan.plan_id, &plan.statements[0].id)
        .unwrap();
    stored.guarded.original_sql = "UPDATE t SET v = 99 WHERE id IN (1, 2)".to_string();
    store
        .insert("crafted_upd".to_string(), vec![stored])
        .unwrap();

    let err_upd = run_planned_statement(
        &session,
        &store,
        &RunRequest {
            plan_id: "crafted_upd".to_string(),
            statement_id: plan.statements[0].id.clone(),
            with_undo: true,
            accepted: true,
        },
    )
    .await
    .expect_err("UPDATE row count mismatch must roll back with undo_mismatch");
    assert_eq!(err_upd.code, "undo_mismatch");
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    // The backup matches 1 row but the statement deletes 2
    let plan_d = plan_one(&session, &store, db, "DELETE FROM t WHERE id = 1").await;
    let mut stored_d = store
        .get_statement(&plan_d.plan_id, &plan_d.statements[0].id)
        .unwrap();
    stored_d.guarded.original_sql = "DELETE FROM t WHERE id IN (1, 2)".to_string();
    store
        .insert("crafted_del".to_string(), vec![stored_d])
        .unwrap();

    let err_del = run_planned_statement(
        &session,
        &store,
        &RunRequest {
            plan_id: "crafted_del".to_string(),
            statement_id: plan_d.statements[0].id.clone(),
            with_undo: true,
            accepted: true,
        },
    )
    .await
    .expect_err("DELETE row count mismatch must roll back with undo_mismatch");
    assert_eq!(err_del.code, "undo_mismatch");
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn dropped_client_still_leaves_write_and_history_together() {
    let db = "wtest_dropped_client";
    let (session, _) = reset_env(db).await;
    let _ = session.disconnect().await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 0)").await;
    let api = Api::connect(db).await;

    for (n, with_undo) in [(1i64, false), (2, true)] {
        let sql = format!("UPDATE t SET v = {n} WHERE id = 1");
        let body = api.plan(db, &sql, with_undo).await.to_string();

        // A row lock keeps the write waiting while the client goes away
        let mut lock = raw_conn(Some(db)).await;
        lock.query_drop("START TRANSACTION").await.unwrap();
        lock.query_drop("SELECT * FROM t WHERE id = 1 FOR UPDATE")
            .await
            .unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", api.port)).await.unwrap();
        let req = format!(
            "POST /api/run HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\nX-Whoopsql: 1\r\nContent-Type: \
             application/json\r\nContent-Length: {}\r\n\r\n{body}",
            api.host,
            api.cookie,
            body.len()
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        drop(stream);
        tokio::time::sleep(Duration::from_millis(300)).await;
        lock.query_drop("ROLLBACK").await.unwrap();

        let mut state = (None, None);
        for _ in 0..100 {
            state = (
                lock.query_first::<i64, _>("SELECT v FROM t WHERE id = 1")
                    .await
                    .unwrap(),
                lock.query_first::<i64, _>(
                    "SELECT COUNT(*) FROM _whoopsql.changes WHERE state <> 'pending'",
                )
                .await
                .unwrap(),
            );
            if state == (Some(n), Some(n)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            state,
            (Some(n), Some(n)),
            "(value, history rows), withUndo={with_undo}"
        );
    }

    let id = api.get("/api/changes").await.json()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let u = api.undo(&id, false).await;
    assert_eq!(u.json()["applied"], json!(true), "{}", u.body);
}

#[tokio::test]
async fn a_planned_statement_runs_once() {
    let db = "wtest_run_once";
    let (session, _) = reset_env(db).await;
    let _ = session.disconnect().await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 0)").await;
    let api = Arc::new(Api::connect(db).await);
    let body = api
        .plan(db, "UPDATE t SET v = v + 1 WHERE id = 1", true)
        .await;

    let mut runs = Vec::new();
    for _ in 0..5 {
        let (api, body) = (api.clone(), body.clone());
        runs.push(tokio::spawn(
            async move { api.post("/api/run", body).await },
        ));
    }
    let mut codes = Vec::new();
    for r in runs {
        let r = r.await.unwrap();
        if r.status != 200 {
            assert_eq!(r.json()["error"]["code"], "plan_used", "{}", r.body);
        }
        codes.push(r.status);
    }
    codes.push(api.post("/api/run", body).await.status);
    codes.sort_unstable();
    assert_eq!(codes, [200, 409, 409, 409, 409, 409]);

    let mut c = raw_conn(Some(db)).await;
    assert_eq!(
        c.query_first::<i64, _>("SELECT v FROM t").await.unwrap(),
        Some(1)
    );
    assert_eq!(
        api.get("/api/changes")
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
