mod common;

use common::{
    Api, drop_account, exec_raw, jmap, limited_user, raw_conn, reset_env, run_undoable,
    snapshot_table, table_exists,
};
use mysql_async::prelude::*;
use serde_json::{Value as JsonValue, json};
use whoopsql::undo::edit::{EditBatchRequest, EditUpdate, apply_edit};
use whoopsql::undo::plan::PlanStore;
use whoopsql::undo::restore::undo_change;
use whoopsql::undo::{
    cleanup_expired_backups, delete_backup, list_changes, reconcile_pending, scan_orphans,
};

async fn check_history_time_zones() {
    for tz in ["+03:00", "-05:00"] {
        let mut admin = raw_conn(None).await;
        admin
            .query_drop(format!("SET GLOBAL time_zone = '{tz}'"))
            .await
            .unwrap();
        drop(admin);

        let db = "wtest_history_time_zone";
        let (session, _store) = reset_env(db).await;
        let store = PlanStore::new();

        exec_raw(
            db,
            "CREATE TABLE tz_t (id INT PRIMARY KEY, v INT, dt DATETIME NULL) ENGINE=InnoDB",
        )
        .await;
        exec_raw(db, "INSERT INTO tz_t VALUES (1, 10, NULL), (2, 20, NULL)").await;

        // A statement, edits and an undo must be listed newest first
        let (cid_sql, _) = run_undoable(
            &session,
            &store,
            db,
            "UPDATE tz_t SET dt = NOW() WHERE id = 1",
        )
        .await;

        // NOW() must use the server's time zone, not UTC
        let mut c = raw_conn(Some(db)).await;
        let diff_secs: i64 = c
            .query_first("SELECT ABS(TIMESTAMPDIFF(SECOND, dt, NOW())) FROM tz_t WHERE id = 1")
            .await
            .unwrap()
            .unwrap();
        assert!(
            diff_secs <= 5,
            "NOW() under tz={tz} drifted from server NOW() by {diff_secs}s"
        );
        drop(c);

        let r_edit = apply_edit(
            &session,
            &EditBatchRequest {
                db: db.to_string(),
                name: "tz_t".to_string(),
                updates: vec![EditUpdate {
                    key: vec![json!(2)],
                    set: jmap(&[("v", json!(21))]),
                    original: jmap(&[("v", json!(20))]),
                }],
                inserts: vec![],
                deletes: vec![],
                with_undo: true,
                accepted: true,
            },
        )
        .await
        .unwrap();
        let cid_edit = r_edit.change_id.unwrap();

        let u = undo_change(&session, &cid_edit, false).await.unwrap();
        assert!(u.applied);

        let r_edit2 = apply_edit(
            &session,
            &EditBatchRequest {
                db: db.to_string(),
                name: "tz_t".to_string(),
                updates: vec![EditUpdate {
                    key: vec![json!(2)],
                    set: jmap(&[("v", json!(22))]),
                    original: jmap(&[("v", json!(20))]),
                }],
                inserts: vec![],
                deletes: vec![],
                with_undo: true,
                accepted: true,
            },
        )
        .await
        .unwrap();
        let cid_edit2 = r_edit2.change_id.unwrap();

        let changes = list_changes(&session, None, 10).await.unwrap();
        assert_eq!(changes.len(), 4, "expected 4 history rows under tz={tz}");
        assert_eq!(
            changes[0].id, cid_edit2,
            "newest edit must be first under tz={tz}"
        );
        assert_eq!(changes[1].kind, "undo", "undo must be second under tz={tz}");
        assert_eq!(
            changes[2].id, cid_edit,
            "first edit must be third under tz={tz}"
        );
        assert_eq!(
            changes[3].id, cid_sql,
            "initial SQL update must be fourth under tz={tz}"
        );

        // Expiry is compared in UTC, so only the backdated backup is expired
        let mut c2 = raw_conn(None).await;
        c2.exec_drop(
            "UPDATE `_whoopsql`.`changes` SET expires_at = DATE_SUB(UTC_TIMESTAMP(6), INTERVAL 1 \
             MINUTE) WHERE id = ?",
            (&cid_sql,),
        )
        .await
        .unwrap();
        // A pending row belongs to a running DROP for as long as its lock is held
        c2.query_drop("DO GET_LOCK('whoopsql_undo_pend_tz_fresh', 0)")
            .await
            .unwrap();
        c2.query_drop(
            "INSERT INTO `_whoopsql`.`changes`
             (`id`, `at`, `actor`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, \
             `state`, `trash_table`)
             VALUES ('pend_tz_fresh', UTC_TIMESTAMP(6), 'root@127.0.0.1', 'drop_table', \
             'wtest_history_time_zone', 'tz_t', 'DROP TABLE tz_t', 0, 'pending', \
             'trash_pend_tz_fresh')",
        )
        .await
        .unwrap();

        let cleaned = cleanup_expired_backups(&session).await.unwrap();
        assert_eq!(
            cleaned, 1,
            "only backdated backup should expire under tz={tz}"
        );
        assert!(
            table_exists("_whoopsql", &format!("trash_{cid_edit2}")).await,
            "fresh backup must not prematurely expire under tz={tz}"
        );

        assert_eq!(
            reconcile_pending(&session).await.unwrap(),
            0,
            "running DROP under tz={tz}"
        );
        c2.query_drop("DO RELEASE_LOCK('whoopsql_undo_pend_tz_fresh')")
            .await
            .unwrap();
        assert_eq!(
            reconcile_pending(&session).await.unwrap(),
            1,
            "abandoned DROP under tz={tz}"
        );

        let _ = session.disconnect().await;
    }
}

#[tokio::test]
async fn order_and_expiry_do_not_depend_on_the_time_zone() {
    common::restoring_time_zone(check_history_time_zones()).await;
}

#[tokio::test]
async fn orphan_scan_skips_backup_whose_change_still_runs() {
    let db = "wtest_orphans";
    let (session, _store) = reset_env(db).await;
    exec_raw(
        "_whoopsql",
        "CREATE TABLE `trash_lock_test` (id INT) COMMENT \
         '{\"db\":\"wtest_orphans\",\"table\":\"t\",\"kind\":\"update\"}'",
    )
    .await;

    let mut owner = raw_conn(None).await;
    let got: Option<i64> = owner
        .query_first("SELECT GET_LOCK('whoopsql_undo_lock_test', 0)")
        .await
        .unwrap();
    assert_eq!(got, Some(1));
    assert_eq!(
        scan_orphans(&session).await.unwrap(),
        0,
        "a running change is not an orphan"
    );

    // Age does not matter, only the lock does
    owner
        .query_drop("DO RELEASE_LOCK('whoopsql_undo_lock_test')")
        .await
        .unwrap();
    assert_eq!(
        scan_orphans(&session).await.unwrap(),
        1,
        "an abandoned backup is recorded at once"
    );
    assert_eq!(scan_orphans(&session).await.unwrap(), 0, "and only once");
    assert!(
        table_exists("_whoopsql", "trash_lock_test").await,
        "orphan scan must never delete trash tables"
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn expired_and_deleted_backups_are_cleaned_up() {
    let db = "wtest_expiry";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10), (2, 20)").await;

    let (cid_exp, _) = run_undoable(&session, &store, db, "UPDATE t SET v = 11 WHERE id = 1").await;
    let (cid_man, _) = run_undoable(&session, &store, db, "UPDATE t SET v = 22 WHERE id = 2").await;

    // Makes the first backup look expired
    let mut conn = raw_conn(None).await;
    conn.exec_drop(
        "UPDATE `_whoopsql`.`changes` SET expires_at = DATE_SUB(UTC_TIMESTAMP(6), INTERVAL 1 \
         DAY) WHERE id = ?",
        (&cid_exp,),
    )
    .await
    .unwrap();
    drop(conn);

    let cleaned = cleanup_expired_backups(&session).await.unwrap();
    assert_eq!(cleaned, 1);
    assert!(!table_exists("_whoopsql", &format!("trash_{cid_exp}")).await);

    let changes = list_changes(&session, None, 10).await.unwrap();
    let exp_rec = changes.iter().find(|c| c.id == cid_exp).unwrap();
    assert_eq!(exp_rec.state, "expired");
    assert!(undo_change(&session, &cid_exp, false).await.is_err());

    // Deleting a backup by hand keeps its history row
    delete_backup(&session, &cid_man).await.unwrap();
    assert!(!table_exists("_whoopsql", &format!("trash_{cid_man}")).await);
    let changes2 = list_changes(&session, None, 10).await.unwrap();
    assert!(changes2.iter().any(|c| c.id == cid_man));

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn pending_changes_are_judged_by_lock_not_by_age() {
    let db = "wtest_pending";
    let (session, _store) = reset_env(db).await;

    let mut owner = raw_conn(None).await;
    for (id, minutes) in [
        ("new_free", 0),
        ("new_held", 0),
        ("old_free", 60),
        ("old_held", 60),
    ] {
        owner
            .query_drop(format!(
                "INSERT INTO `_whoopsql`.`changes`
                 (`id`, `at`, `actor`, `kind`, `target_db`, `target_table`, `sql_text`, \
                 `row_count`, `state`, `trash_table`)
                 VALUES ('{id}', DATE_SUB(UTC_TIMESTAMP(6), INTERVAL {minutes} MINUTE), \
                 'root@127.0.0.1', 'drop_table',
                         'wtest_pending', 't', 'DROP TABLE t', 0, 'pending', 'trash_{id}')"
            ))
            .await
            .unwrap();
        if id.ends_with("held") {
            let got: Option<i64> = owner
                .query_first(format!("SELECT GET_LOCK('whoopsql_undo_{id}', 0)"))
                .await
                .unwrap();
            assert_eq!(got, Some(1));
        }
    }

    assert_eq!(reconcile_pending(&session).await.unwrap(), 2);
    let states: Vec<(String, String)> = owner
        .query("SELECT `id`, `state` FROM `_whoopsql`.`changes` ORDER BY `id`")
        .await
        .unwrap();
    let states: Vec<(&str, &str)> = states
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    assert_eq!(
        states,
        [
            ("new_free", "none"),
            ("new_held", "pending"),
            ("old_free", "none"),
            ("old_held", "pending")
        ]
    );

    let _ = session.disconnect().await;
}

fn column(resp: &JsonValue, name: &str) -> Vec<String> {
    let i = resp["columns"]
        .as_array()
        .unwrap()
        .iter()
        .position(|c| c == name)
        .unwrap();
    resp["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r[i].as_str().unwrap_or("<not text>").to_string())
        .collect()
}

#[tokio::test]
async fn rows_of_a_change_for_every_kind() {
    let db = "wtest_change_rows";
    let (session, _) = reset_env(db).await;
    let _ = session.disconnect().await;
    let api = Api::connect(db).await;
    let fill = "INSERT INTO t VALUES (1,'a',1),(2,'b',2),(3,'c',3),(4,'d',4),(5,'e',5)";
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, name VARCHAR(9), v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, fill).await;
    let before = snapshot_table(db, "t").await;
    let rows_path = |id: &str, q: &str| format!("/api/changes/{id}/rows{q}");

    for (sql, columns) in [
        ("UPDATE t SET name = 'x' WHERE id <= 5", vec!["id", "name"]),
        ("DELETE FROM t WHERE id <= 5", vec!["id", "name", "v"]),
        ("TRUNCATE TABLE t", vec!["id", "name", "v"]),
        ("DROP TABLE t", vec!["id", "name", "v"]),
    ] {
        let id = api.run(db, sql).await;
        let mut names = Vec::new();
        let mut sizes = Vec::new();
        let mut after = String::new();
        loop {
            let r = api.get(&rows_path(&id, &format!("?limit=2{after}"))).await;
            assert_eq!(r.status, 200, "{sql}: {}", r.body);
            let r = r.json();
            assert_eq!(r["columns"], json!(columns), "{sql}");
            assert_eq!(r["types"].as_array().unwrap().len(), columns.len(), "{sql}");
            assert_eq!(r["primaryKey"], json!(["id"]), "{sql}");
            let page = column(&r, "name");
            sizes.push(page.len());
            names.extend(page);
            match r["next"].as_str() {
                Some(n) if sizes.len() < 5 => after = format!("&after={n}"),
                _ => break,
            }
        }
        assert_eq!(names, ["a", "b", "c", "d", "e"], "{sql}");
        assert_eq!(sizes, [2, 2, 1], "{sql}");

        let u = api.undo(&id, false).await;
        assert_eq!(u.json()["applied"], json!(true), "{sql}: {}", u.body);
        assert_eq!(snapshot_table(db, "t").await, before, "{sql}");
        let gone = api.get(&rows_path(&id, "")).await;
        assert_eq!(gone.status, 409, "{sql}: {}", gone.body);
        assert_eq!(gone.json()["error"]["code"], "not_undoable", "{sql}");
    }

    // One edit batch holding an update, a delete and an insert
    let r = api
        .post(
            "/api/edit/apply",
            json!({
                "db": db, "name": "t", "withUndo": true, "accepted": true,
                "updates": [{"key": ["1"], "set": {"name": "z"}, "original": {"name": "a"}}],
                "deletes": [{"key": ["2"], "original": {"name": "b"}}],
                "inserts": [{"values": {"id": "9", "name": "new", "v": "9"}}]
            }),
        )
        .await;
    assert_eq!(r.json()["applied"], json!(true), "{}", r.body);
    let id = r.json()["changeId"].as_str().unwrap().to_string();
    let shown = api.get(&rows_path(&id, "")).await;
    assert_eq!(shown.status, 200, "{}", shown.body);
    assert_eq!(
        column(&shown.json(), "name"),
        ["a", "b"],
        "inserted rows have no old value"
    );
    let u = api.undo(&id, false).await;
    assert_eq!(u.json()["applied"], json!(true), "{}", u.body);
    assert_eq!(snapshot_table(db, "t").await, before);

    // Partial undo leaves only the conflicting row behind
    let id = api.run(db, "UPDATE t SET name = 'x' WHERE id <= 3").await;
    exec_raw(db, "UPDATE t SET name = 'mine' WHERE id = 2").await;
    let u = api.undo(&id, true).await;
    assert_eq!(u.json()["conflicts"], json!(1), "{}", u.body);
    let left = api.get(&rows_path(&id, "")).await;
    assert_eq!(left.status, 200, "{}", left.body);
    assert_eq!(column(&left.json(), "name"), ["b"]);

    let none = api
        .get(&rows_path("00000000000000000000000000000000", ""))
        .await;
    assert_eq!(none.status, 404, "{}", none.body);
    assert_eq!(none.json()["error"]["code"], "change_not_found");
}

#[tokio::test]
async fn history_without_warnings_column_still_works() {
    let db = "wtest_old_history";
    let (session, store) = reset_env(db).await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10)").await;
    let before = snapshot_table(db, "t").await;
    let (old_change, _) =
        run_undoable(&session, &store, db, "UPDATE t SET v = 1 WHERE id = 1").await;
    let _ = session.disconnect().await;
    exec_raw("_whoopsql", "ALTER TABLE changes DROP COLUMN warnings").await;

    // Without ALTER the column cannot be added
    limited_user(
        "lim_history",
        &[
            format!("SELECT, INSERT, UPDATE, DELETE ON `{db}`.*"),
            "SELECT, INSERT, UPDATE, DELETE, CREATE, DROP, INDEX ON `_whoopsql`.*".to_string(),
        ],
    )
    .await;
    let lim = Api::connect_as(Some(db.to_string()), "lim_history", "lim_pw").await;
    assert_eq!(
        lim.get("/api/session").await.json()["undoReady"],
        json!(true)
    );
    assert_eq!(
        lim.undo(&old_change, false).await.json()["applied"],
        json!(true)
    );
    assert_eq!(snapshot_table(db, "t").await, before);
    for sql in [
        "UPDATE t SET v = 2 WHERE id = 1",
        "DELETE FROM t WHERE id = 1",
    ] {
        let id = lim.run(db, sql).await;
        let u = lim.undo(&id, false).await;
        assert_eq!(u.json()["applied"], json!(true), "{sql}: {}", u.body);
    }
    let r = lim
        .post(
            "/api/edit/apply",
            json!({
                "db": db, "name": "t", "withUndo": true, "accepted": true,
                "deletes": [{"key": ["1"]}]
            }),
        )
        .await;
    let id = r.json()["changeId"]
        .as_str()
        .unwrap_or_else(|| panic!("{}", r.body))
        .to_string();
    assert_eq!(lim.undo(&id, false).await.json()["applied"], json!(true));
    assert_eq!(snapshot_table(db, "t").await, before);
    let history = lim.get("/api/changes").await;
    assert_eq!(history.status, 200, "{}", history.body);
    // Four changes and four undos
    let rows = history.json();
    assert_eq!(rows.as_array().unwrap().len(), 8, "{rows}");
    let last = rows[3]["id"].as_str().unwrap();
    let page = lim.get(&format!("/api/changes?before={last}")).await;
    assert_eq!(
        page.json().as_array().map(Vec::len),
        Some(4),
        "{}",
        page.body
    );

    // An account that may ALTER adds the column, and later sessions record warnings again
    drop(Api::connect(db).await);
    let lim = Api::connect_as(Some(db.to_string()), "lim_history", "lim_pw").await;
    lim.run(db, "UPDATE t SET v = 3 WHERE id = 1").await;
    assert_eq!(
        lim.get("/api/changes").await.json()[0]["warnings"],
        json!(["triggers_unverified"])
    );
    drop_account("lim_history", None).await;
}
