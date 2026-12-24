mod common;

use common::{
    TEST_HOST, exec_raw, jmap, plan_one, raw_conn, reset_env, run_undoable, snapshot_table,
    test_port,
};
use mysql_async::prelude::*;
use serde_json::{Value as JsonValue, json};
use std::collections::HashSet;
use std::time::Duration;
use whoopsql::db::meta::fetch_cell;
use whoopsql::db::query::{CountQueryRequest, RowsQueryRequest, SortItem, count_rows, query_rows};
use whoopsql::db::{ConnectConfig, DbSession};
use whoopsql::error::SecretString;
use whoopsql::undo::edit::{EditBatchRequest, EditUpdate, apply_edit};
use whoopsql::undo::exec::{RunRequest, run_planned_statement};
use whoopsql::undo::restore::undo_change;

fn is_mysql(session: &DbSession) -> bool {
    session.info().server.eq_ignore_ascii_case("MySQL")
}

#[tokio::test]
async fn caching_sha2_password_valid_and_invalid() {
    let db = "wtest_mysql_login";
    let (root, _store) = reset_env(db).await;
    if !is_mysql(&root) {
        let _ = root.disconnect().await;
        return;
    }

    let pw = "Sha2Secret_4242!";
    let mut c = raw_conn(None).await;
    c.query_drop("DROP USER IF EXISTS 'sha2_user'@'%'")
        .await
        .unwrap();
    c.query_drop(format!(
        "CREATE USER 'sha2_user'@'%' IDENTIFIED WITH caching_sha2_password BY '{pw}'"
    ))
    .await
    .unwrap();
    c.query_drop(format!(
        "GRANT ALL PRIVILEGES ON `{db}`.* TO 'sha2_user'@'%'"
    ))
    .await
    .unwrap();
    c.query_drop("GRANT ALL PRIVILEGES ON `_whoopsql`.* TO 'sha2_user'@'%'")
        .await
        .unwrap();
    c.query_drop("FLUSH PRIVILEGES").await.unwrap();
    drop(c);

    // Correct password must connect
    let ok_sess = DbSession::connect(ConnectConfig {
        host: TEST_HOST.to_string(),
        port: test_port(),
        user: "sha2_user".to_string(),
        password: SecretString::new(pw.to_string()),
        database: Some(db.to_string()),
    })
    .await
    .expect("caching_sha2_password valid login must succeed");
    assert_eq!(ok_sess.info().server, "MySQL");
    let _ = ok_sess.disconnect().await;

    // Wrong password must fail without leaking password in error message
    let bad_pw = "WrongSha2Pass_9999!";
    let err = DbSession::connect(ConnectConfig {
        host: TEST_HOST.to_string(),
        port: test_port(),
        user: "sha2_user".to_string(),
        password: SecretString::new(bad_pw.to_string()),
        database: Some(db.to_string()),
    })
    .await
    .err()
    .expect("wrong password must fail");
    assert!(
        !err.message.contains(bad_pw),
        "password leaked in error message: {}",
        err.message
    );

    let mut c = raw_conn(None).await;
    let _ = c.query_drop("DROP USER IF EXISTS 'sha2_user'@'%'").await;
    let _ = root.disconnect().await;
}

#[tokio::test]
async fn long_json_cell_edit_and_undo() {
    let db = "wtest_mysql_json";
    let (session, _store) = reset_env(db).await;
    if !is_mysql(&session) {
        let _ = session.disconnect().await;
        return;
    }

    exec_raw(
        db,
        "CREATE TABLE docs (id INT PRIMARY KEY, payload JSON NOT NULL) ENGINE=InnoDB",
    )
    .await;
    let big_str = "x".repeat(2048);
    let orig_json = json!({ "big": big_str, "emoji": "👨‍👩‍👧‍👦🇹🇷", "n": 42 }).to_string();
    let new_json = json!({ "big": "y".repeat(2048), "updated": true }).to_string();

    let mut c = raw_conn(Some(db)).await;
    c.exec_drop("INSERT INTO docs VALUES (1, ?)", (&orig_json,))
        .await
        .unwrap();
    drop(c);

    let snap_init = snapshot_table(db, "docs").await;

    // query_rows returns a preview object that is not marked binary
    let qr = query_rows(
        &session,
        &RowsQueryRequest {
            db: db.to_string(),
            name: "docs".to_string(),
            filters: vec![],
            match_mode: "and".to_string(),
            raw_where: None,
            sort: vec![],
            limit: Some(10),
            page: None,
            after: None,
            before: None,
            last: false,
            query_id: None,
        },
    )
    .await
    .unwrap();
    let cell_preview = &qr.rows[0][1];
    assert_eq!(
        cell_preview["binary"],
        json!(false),
        "long JSON must not be flagged binary"
    );
    assert!(cell_preview["bytes"].as_u64().unwrap() > 1024);

    // fetch_cell (/cell) returns full JSON string with binary: false
    let mut conn = session.get_conn_for_db(db).await.unwrap();
    let full = fetch_cell(&mut conn, db, "docs", "[1]", "payload")
        .await
        .unwrap();
    drop(conn);
    assert!(!full.binary, "/cell for JSON must have binary=false");
    let full_str = full
        .value
        .as_str()
        .expect("JSON cell value should be string");
    let parsed_full: JsonValue = serde_json::from_str(full_str).unwrap();
    assert_eq!(parsed_full["n"], json!(42));

    // Edit long JSON via apply_edit and undo -> full byte equality
    let req = EditBatchRequest {
        db: db.to_string(),
        name: "docs".to_string(),
        updates: vec![EditUpdate {
            key: vec![json!(1)],
            set: jmap(&[("payload", json!(new_json))]),
            original: jmap(&[("payload", json!(full_str))]),
        }],
        inserts: vec![],
        deletes: vec![],
        with_undo: true,
        accepted: true,
    };
    let res = apply_edit(&session, &req).await.unwrap();
    assert!(
        res.applied,
        "editing long JSON must succeed: {:?}",
        res.conflicts
    );
    let cid = res.change_id.unwrap();

    let u = undo_change(&session, &cid, false).await.unwrap();
    assert!(u.applied && u.conflicts == 0);
    assert_eq!(snapshot_table(db, "docs").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn utf8mb4_0900_ai_ci_conflicts_and_sorting() {
    let db = "wtest_mysql_collation";
    let (session, store) = reset_env(db).await;
    if !is_mysql(&session) {
        let _ = session.disconnect().await;
        return;
    }

    exec_raw(
        db,
        "CREATE TABLE words (
            id INT PRIMARY KEY,
            w VARCHAR(32) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci NULL
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO words VALUES
         (1, 'cafe'), (2, 'café'), (3, 'CAFE'), (4, 'a'), (5, 'a '), (6, 'a  '), (7, NULL), (8, \
         NULL)",
    )
    .await;

    // Accent conflict: update 'cafe' -> 'resume', another connection writes 'résumé'
    let (cid1, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE words SET w = 'resume' WHERE id = 1",
    )
    .await;
    exec_raw(db, "UPDATE words SET w = 'résumé' WHERE id = 1").await;
    let snap_accent = snapshot_table(db, "words").await;
    let u1 = undo_change(&session, &cid1, false).await.unwrap();
    assert!(
        !u1.applied && u1.conflicts == 1,
        "'resume' vs 'résumé' must conflict under 0900_ai_ci"
    );
    assert_eq!(snapshot_table(db, "words").await, snap_accent);

    // Trailing space conflict: update id=4 -> 'x', another connection writes 'x '
    let (cid2, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE words SET w = 'x' WHERE id = 4",
    )
    .await;
    exec_raw(db, "UPDATE words SET w = 'x ' WHERE id = 4").await;
    let snap_space = snapshot_table(db, "words").await;
    let u2 = undo_change(&session, &cid2, false).await.unwrap();
    assert!(
        !u2.applied && u2.conflicts == 1,
        "'x' vs 'x ' must conflict under 0900_ai_ci"
    );
    assert_eq!(snapshot_table(db, "words").await, snap_space);

    // Forward and backward pages sorted by the 0900_ai_ci column, both directions
    for dir in ["asc", "desc"] {
        let sort = vec![SortItem {
            column: "w".to_string(),
            dir: dir.to_string(),
        }];
        let mut fwd = Vec::new();
        let mut after = None;
        loop {
            let r = query_rows(
                &session,
                &RowsQueryRequest {
                    db: db.to_string(),
                    name: "words".to_string(),
                    filters: vec![],
                    match_mode: "and".to_string(),
                    raw_where: None,
                    sort: sort.clone(),
                    limit: Some(3),
                    page: None,
                    after: after.clone(),
                    before: None,
                    last: false,
                    query_id: None,
                },
            )
            .await
            .unwrap();
            for row in &r.rows {
                let id = row[0]
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .or_else(|| row[0].as_i64())
                    .unwrap();
                fwd.push(id);
            }
            if !r.has_more {
                break;
            }
            after = r.next;
        }
        assert_eq!(
            fwd.len(),
            8,
            "0900_ai_ci forward walk must return all 8 rows ({dir})"
        );
        assert_eq!(fwd.iter().copied().collect::<HashSet<_>>().len(), 8);

        let mut bwd_pages = Vec::new();
        let mut before = None;
        let mut first = true;
        loop {
            let r = query_rows(
                &session,
                &RowsQueryRequest {
                    db: db.to_string(),
                    name: "words".to_string(),
                    filters: vec![],
                    match_mode: "and".to_string(),
                    raw_where: None,
                    sort: sort.clone(),
                    limit: Some(3),
                    page: None,
                    after: None,
                    before: before.clone(),
                    last: first,
                    query_id: None,
                },
            )
            .await
            .unwrap();
            first = false;
            bwd_pages.push(
                r.rows
                    .iter()
                    .map(|row| {
                        row[0]
                            .as_str()
                            .and_then(|s| s.parse::<i64>().ok())
                            .or_else(|| row[0].as_i64())
                            .unwrap()
                    })
                    .collect::<Vec<_>>(),
            );
            if !r.has_prev {
                break;
            }
            before = r.prev;
        }
        bwd_pages.reverse();
        let bwd: Vec<i64> = bwd_pages.into_iter().flatten().collect();
        assert_eq!(
            bwd, fwd,
            "0900_ai_ci backward walk must match forward order ({dir})"
        );
    }

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn invisible_column_survives_undo() {
    let db = "wtest_mysql_invisible";
    let (session, store) = reset_env(db).await;
    if !is_mysql(&session) {
        let _ = session.disconnect().await;
        return;
    }

    exec_raw(
        db,
        "CREATE TABLE inv_t (
            id INT PRIMARY KEY,
            secret INT INVISIBLE DEFAULT 77,
            v VARCHAR(16)
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO inv_t (id, secret, v) VALUES (1, 999, 'a'), (2, 888, 'b')",
    )
    .await;

    // Snapshot explicitly including the invisible column
    let snap_full = |db_name: String| async move {
        let mut c = raw_conn(Some(&db_name)).await;
        let rows: Vec<(i32, i32, String)> = c
            .query("SELECT id, secret, v FROM inv_t ORDER BY id")
            .await
            .unwrap();
        rows
    };
    let before = snap_full(db.to_string()).await;

    // UPDATE visible column + undo
    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE inv_t SET v = 'z' WHERE id = 1",
    )
    .await;
    let u1 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u1.applied && u1.conflicts == 0);
    assert_eq!(snap_full(db.to_string()).await, before);

    // The invisible column must keep 999 after undo, not fall back to its default 77
    let (cid_d, _) = run_undoable(&session, &store, db, "DELETE FROM inv_t WHERE id = 1").await;
    let u2 = undo_change(&session, &cid_d, false).await.unwrap();
    assert!(u2.applied && u2.conflicts == 0);
    assert_eq!(
        snap_full(db.to_string()).await,
        before,
        "DELETE undo must restore invisible column value (999), not default (77)"
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn virtual_and_stored_generated_columns() {
    let db = "wtest_mysql_generated";
    let (session, store) = reset_env(db).await;
    if !is_mysql(&session) {
        let _ = session.disconnect().await;
        return;
    }

    exec_raw(
        db,
        "CREATE TABLE gen_t (
            id INT PRIMARY KEY,
            a INT NOT NULL,
            b INT NOT NULL,
            s_sum INT GENERATED ALWAYS AS (a + b) STORED,
            v_mul INT GENERATED ALWAYS AS (a * b) VIRTUAL
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO gen_t (id, a, b) VALUES (1, 3, 4), (2, 5, 6)",
    )
    .await;
    let snap_init = snapshot_table(db, "gen_t").await;

    let (cid_u, _) =
        run_undoable(&session, &store, db, "UPDATE gen_t SET a = 10 WHERE id = 1").await;
    let u1 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u1.applied && u1.conflicts == 0);
    assert_eq!(snapshot_table(db, "gen_t").await, snap_init);

    let (cid_d, _) = run_undoable(&session, &store, db, "DELETE FROM gen_t WHERE id = 1").await;
    let u2 = undo_change(&session, &cid_d, false).await.unwrap();
    assert!(u2.applied && u2.conflicts == 0);
    assert_eq!(snapshot_table(db, "gen_t").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn generated_invisible_primary_key() {
    let db = "wtest_mysql_hidden_key";
    let (session, store) = reset_env(db).await;
    if !is_mysql(&session) {
        let _ = session.disconnect().await;
        return;
    }

    let mut c = raw_conn(Some(db)).await;
    c.query_drop("SET SESSION sql_generate_invisible_primary_key = ON")
        .await
        .unwrap();
    c.query_drop("CREATE TABLE gipk_t (a INT, b VARCHAR(16)) ENGINE=InnoDB")
        .await
        .unwrap();
    c.query_drop("INSERT INTO gipk_t (a, b) VALUES (1, 'one'), (2, 'two')")
        .await
        .unwrap();
    drop(c);

    let snap_init = snapshot_table(db, "gipk_t").await;

    // MySQL added an invisible `my_row_id` key, so UPDATE and DELETE can be undone
    let p = plan_one(
        &session,
        &store,
        db,
        "UPDATE gipk_t SET b = 'changed' WHERE a = 1",
    )
    .await;
    assert!(
        p.statements[0].undoable,
        "GIPK table has a real InnoDB PK (my_row_id), expected undoable=true, got {:?}",
        p.statements[0].reason
    );

    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE gipk_t SET b = 'changed' WHERE a = 1",
    )
    .await;
    let u1 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u1.applied && u1.conflicts == 0);
    assert_eq!(snapshot_table(db, "gipk_t").await, snap_init);

    let (cid_d, _) = run_undoable(&session, &store, db, "DELETE FROM gipk_t WHERE a = 1").await;
    let u2 = undo_change(&session, &cid_d, false).await.unwrap();
    assert!(u2.applied && u2.conflicts == 0);
    assert_eq!(snapshot_table(db, "gipk_t").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn max_execution_time_and_cancel() {
    let db = "wtest_mysql_cancel";
    let (session, store) = reset_env(db).await;
    if !is_mysql(&session) {
        let _ = session.disconnect().await;
        return;
    }

    exec_raw(db, "CREATE TABLE t (id INT PRIMARY KEY) ENGINE=InnoDB").await;
    exec_raw(db, "INSERT INTO t VALUES (1)").await;

    // query_rows sets max_execution_time, which must not fail here
    let qr = query_rows(
        &session,
        &RowsQueryRequest {
            db: db.to_string(),
            name: "t".to_string(),
            filters: vec![],
            match_mode: "and".to_string(),
            raw_where: None,
            sort: vec![],
            limit: Some(10),
            page: None,
            after: None,
            before: None,
            last: false,
            query_id: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(qr.rows.len(), 1);

    // Cancel stops SELECT SLEEP(10) promptly
    let plan = plan_one(&session, &store, db, "SELECT SLEEP(10)").await;
    let pid = plan.plan_id.clone();
    let sid = plan.statements[0].id.clone();
    let s_bg = session.clone();
    let req = RunRequest {
        plan_id: pid.clone(),
        statement_id: sid.clone(),
        with_undo: false,
        accepted: true,
    };
    let handle = tokio::spawn(async move { run_planned_statement(&s_bg, &store, &req).await });
    tokio::time::sleep(Duration::from_millis(250)).await;
    let killed = session.cancel_query(&pid, &sid).await.unwrap();
    assert!(killed, "cancel_query must kill running query on MySQL 8.4");
    let _ = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("query must abort promptly after KILL QUERY");

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn zero_dates_under_the_default_strict_mode() {
    let db = "wtest_mysql_zero_date";
    let (session, store) = reset_env(db).await;
    if !is_mysql(&session) {
        let _ = session.disconnect().await;
        return;
    }

    // The zero date is created in a relaxed mode, everything after runs in the strict default
    let mut c = raw_conn(Some(db)).await;
    c.query_drop("SET SESSION sql_mode = ''").await.unwrap();
    c.query_drop(
        "CREATE TABLE zd (id INT PRIMARY KEY, d DATE NOT NULL, dt DATETIME(6) NOT NULL) \
         ENGINE=InnoDB",
    )
    .await
    .unwrap();
    c.query_drop("INSERT INTO zd VALUES (1, '0000-00-00', '0000-00-00 00:00:00.000000')")
        .await
        .unwrap();
    drop(c);

    let snap_init = snapshot_table(db, "zd").await;

    let (cid_u, _) = run_undoable(
        &session,
        &store,
        db,
        "UPDATE zd SET d = '2026-05-01', dt = '2026-05-01 12:34:56.654321' WHERE id = 1",
    )
    .await;
    let u1 = undo_change(&session, &cid_u, false).await.unwrap();
    assert!(u1.applied && u1.conflicts == 0);
    assert_eq!(snapshot_table(db, "zd").await, snap_init);

    let (cid_d, _) = run_undoable(&session, &store, db, "DELETE FROM zd WHERE id = 1").await;
    let u2 = undo_change(&session, &cid_d, false).await.unwrap();
    assert!(u2.applied && u2.conflicts == 0);
    assert_eq!(snapshot_table(db, "zd").await, snap_init);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn row_count_ignores_stale_statistics() {
    let db = "wtest_mysql_statistics";
    let (session, store) = reset_env(db).await;
    if !is_mysql(&session) {
        let _ = session.disconnect().await;
        return;
    }

    exec_raw(
        db,
        "CREATE TABLE st (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    // Reading the empty table once fills the statistics cache, which lasts a day by default
    let mut c = raw_conn(Some(db)).await;
    let _: Option<u64> = c
        .exec_first(
            "SELECT TABLE_ROWS FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = ? AND \
             TABLE_NAME = 'st'",
            (db,),
        )
        .await
        .unwrap();
    // Without ANALYZE TABLE the cached TABLE_ROWS stays 0
    for i in 1..=25 {
        c.exec_drop("INSERT INTO st VALUES (?, ?)", (i, i))
            .await
            .unwrap();
    }
    drop(c);

    // plan_sql must count the 25 rows instead of trusting the stale 0
    let p = plan_one(&session, &store, db, "UPDATE st SET v = 0 WHERE id <= 25").await;
    assert_eq!(p.statements[0].rows, Some(25));
    assert!(p.statements[0].rows_exact);

    // count_rows must return exact 25
    let cnt = count_rows(
        &session,
        &CountQueryRequest {
            db: db.to_string(),
            name: "st".to_string(),
            filters: vec![],
            match_mode: "and".to_string(),
            raw_where: None,
            query_id: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(cnt.count, 25);

    let _ = session.disconnect().await;
}
