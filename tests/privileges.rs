mod common;

use common::{
    Api, TEST_HOST, drop_account, exec_raw, grant_role, limited_user, raw_conn, reset_env,
    send_http, snapshot_table, test_port,
};
use mysql_async::prelude::*;
use serde_json::{Value as JsonValue, json};
use whoopsql::db::{ConnectConfig, DbSession};
use whoopsql::error::SecretString;
use whoopsql::undo::exec::{RunRequest, run_planned_statement};
use whoopsql::undo::plan::{PlanStore, plan_sql};

#[tokio::test]
async fn select_only_user_cannot_write() {
    let db = "wtest_select_only";
    let (root_session, _store) = reset_env(db).await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10)").await;

    let mut conn = raw_conn(None).await;
    conn.query_drop("DROP USER IF EXISTS 'ro_user'@'%'")
        .await
        .unwrap();
    conn.query_drop("CREATE USER 'ro_user'@'%' IDENTIFIED BY 'ro_pass'")
        .await
        .unwrap();
    conn.query_drop(format!("GRANT SELECT ON `{db}`.* TO 'ro_user'@'%'"))
        .await
        .unwrap();
    conn.query_drop("FLUSH PRIVILEGES").await.unwrap();
    drop(conn);

    let ro_session = DbSession::connect(ConnectConfig {
        host: TEST_HOST.to_string(),
        port: test_port(),
        user: "ro_user".to_string(),
        password: SecretString::new("ro_pass".to_string()),
        database: common::session_db(db).await.filter(|d| d == db),
    })
    .await
    .expect("ro_user should connect");
    assert!(ro_session.is_read_only());
    assert!(!ro_session.info().undo_ready);

    let ro_store = PlanStore::new();
    let plan = plan_sql(
        &ro_session,
        &ro_store,
        Some(db),
        "UPDATE t SET v = 20 WHERE id = 1",
    )
    .await
    .unwrap();
    assert!(!plan.statements[0].undoable);

    let err = run_planned_statement(
        &ro_session,
        &ro_store,
        &RunRequest {
            plan_id: plan.plan_id,
            statement_id: plan.statements[0].id.clone(),
            with_undo: false,
            accepted: true,
        },
    )
    .await
    .expect_err("read-only user must not be allowed to write");
    assert_eq!(err.code, "read_only");

    // Clean up test user
    let _ = ro_session.disconnect().await;
    let mut conn = raw_conn(None).await;
    let _ = conn.query_drop("DROP USER IF EXISTS 'ro_user'@'%'").await;
    let _ = root_session.disconnect().await;
}

#[tokio::test]
async fn warnings_follow_what_the_account_can_see() {
    let db = "wtest_warnings";
    let (session, _) = reset_env(db).await;
    let _ = session.disconnect().await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, code INT, v INT, KEY (code)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 1, 10), (2, 2, 20)").await;
    exec_raw(db, "CREATE TABLE p (id INT PRIMARY KEY) ENGINE=InnoDB").await;
    exec_raw(
        db,
        "CREATE TABLE c (id INT PRIMARY KEY, pid INT, FOREIGN KEY (pid) REFERENCES p(id) ON \
         DELETE CASCADE) ENGINE=InnoDB",
    )
    .await;
    let before = snapshot_table(db, "t").await;
    let side = "ALL PRIVILEGES ON `_whoopsql`.*".to_string();
    let dml = "SELECT, INSERT, UPDATE, DELETE";
    let (trg, fks, hidden) = (
        "triggers_unverified",
        "foreign_keys_unverified",
        "other_databases_hidden",
    );

    // (account, grants, role grants, hidden flag, plan warnings, history warnings, warnings for
    // an unindexed UPDATE)
    let cases = vec![
        (
            "server wide",
            vec![format!("{dml}, TRIGGER ON *.*")],
            vec![],
            false,
            vec![],
            vec![],
            vec![],
        ),
        (
            "whole database",
            vec![format!("{dml} ON `{db}`.*")],
            vec![],
            true,
            vec![trg],
            vec![trg, hidden],
            vec![trg],
        ),
        (
            "database with TRIGGER",
            vec![format!("{dml}, TRIGGER ON `{db}`.*")],
            vec![],
            true,
            vec![],
            vec![hidden],
            vec![],
        ),
        (
            "single table",
            vec![format!("{dml} ON `{db}`.`t`")],
            vec![],
            true,
            vec![trg, fks],
            vec![trg, fks, hidden],
            vec![trg],
        ),
        (
            "table with TRIGGER",
            vec![format!("{dml}, TRIGGER ON `{db}`.`t`")],
            vec![],
            true,
            vec![fks],
            vec![fks, hidden],
            vec![],
        ),
        (
            "server wide by role",
            vec![format!("{dml} ON `{db}`.*")],
            vec!["TRIGGER, REFERENCES ON *.*".to_string()],
            false,
            vec![],
            vec![],
            vec![],
        ),
    ];
    let list = |v: &JsonValue| -> Vec<String> {
        // An empty list may be left out of the answer, but null or another type is wrong
        v.get("warnings").map_or(Vec::new(), |w| {
            w.as_array()
                .unwrap_or_else(|| panic!("{v}"))
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect()
        })
    };
    let edit = json!({
        "db": db, "name": "t", "withUndo": true, "accepted": true,
        "deletes": [{"key": ["1"]}]
    });

    for (label, mut grants, role, is_hidden, in_plan, in_history, unindexed) in cases {
        grants.push(side.clone());
        limited_user("lim_warnings", &grants).await;
        if !role.is_empty() {
            grant_role("role_warnings", "lim_warnings", &role).await;
        }
        let api = Api::connect_as(Some(db.to_string()), "lim_warnings", "lim_pw").await;
        let info = api.get("/api/session").await.json();
        let want = if is_hidden {
            json!(true)
        } else {
            JsonValue::Null
        };
        assert_eq!(info["otherDatabasesHidden"], want, "{label}: {info}");

        for (sql, plan_want, history_want) in [
            ("DELETE FROM t WHERE id = 1", &in_plan, &in_history),
            ("UPDATE t SET code = 7 WHERE id = 1", &in_plan, &in_history),
            // No key can point at an unindexed column
            ("UPDATE t SET v = 0 WHERE id = 1", &unindexed, &unindexed),
        ] {
            // Repeated because a pooled connection must see the same grants
            for _ in 0..3 {
                let r = api
                    .post("/api/plan", json!({"db": db, "sql": sql}))
                    .await
                    .json();
                assert_eq!(
                    list(&r["statements"][0]),
                    *plan_want,
                    "{label}, plan: {sql}"
                );
            }
            let id = api.run(db, sql).await;
            let history = api.get("/api/changes").await.json();
            assert_eq!(list(&history[0]), *history_want, "{label}, history: {sql}");
            let u = api.undo(&id, false).await;
            assert_eq!(u.json()["applied"], json!(true), "{label}: {}", u.body);
        }

        assert_eq!(
            list(&api.post("/api/edit/plan", edit.clone()).await.json()),
            in_plan,
            "{label}, edit plan"
        );
        let r = api.post("/api/edit/apply", edit.clone()).await;
        let id = r.json()["changeId"]
            .as_str()
            .unwrap_or_else(|| panic!("{label}: {}", r.body))
            .to_string();
        assert_eq!(
            list(&api.get("/api/changes").await.json()[0]),
            in_history,
            "{label}, edit history"
        );
        assert_eq!(
            api.undo(&id, false).await.json()["applied"],
            json!(true),
            "{label}"
        );
        assert_eq!(snapshot_table(db, "t").await, before, "{label}");
    }

    // Rights on the whole database are enough to see a cascade inside it
    limited_user("lim_warnings", &[format!("{dml} ON `{db}`.*"), side]).await;
    let api = Api::connect_as(Some(db.to_string()), "lim_warnings", "lim_pw").await;
    let r = api
        .post(
            "/api/plan",
            json!({"db": db, "sql": "DELETE FROM p WHERE id = 1"}),
        )
        .await
        .json();
    assert_eq!(r["statements"][0]["undoable"], json!(false), "{r}");
    assert_eq!(r["statements"][0]["reason"], json!("cascade"), "{r}");
    drop_account("lim_warnings", Some("role_warnings")).await;
}

#[tokio::test]
async fn write_rights_from_a_role_are_not_read_only() {
    let db = "wtest_role_rights";
    let (session, _) = reset_env(db).await;
    let _ = session.disconnect().await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10)").await;
    let before = snapshot_table(db, "t").await;
    limited_user("lim_role", &[]).await;
    grant_role(
        "role_writer",
        "lim_role",
        &[
            format!("ALL PRIVILEGES ON `{db}`.*"),
            "ALL PRIVILEGES ON `_whoopsql`.*".to_string(),
        ],
    )
    .await;

    let api = Api::connect_as(None, "lim_role", "lim_pw").await;
    let info = api.get("/api/session").await;
    assert_eq!(info.json()["undoReady"], json!(true), "{}", info.body);
    let id = api.run(db, "UPDATE t SET v = 0 WHERE id = 1").await;
    let u = api.undo(&id, false).await;
    assert_eq!(u.json()["applied"], json!(true), "{}", u.body);
    assert_eq!(snapshot_table(db, "t").await, before);
    drop_account("lim_role", Some("role_writer")).await;
}

#[tokio::test]
async fn moving_a_table_needs_four_rights_on_both_sides() {
    let db = "wtest_move_rights";
    let (session, _) = reset_env(db).await;
    let _ = session.disconnect().await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10), (2, 20)").await;
    let before = snapshot_table(db, "t").await;
    const MOVE: [&str; 4] = ["ALTER", "DROP", "CREATE", "INSERT"];
    let without = |p: &str| {
        MOVE.iter()
            .filter(|m| **m != p)
            .copied()
            .collect::<Vec<_>>()
            .join(", ")
    };
    let grants = |on_table: &str, on_side: &str| {
        vec![
            format!("SELECT, UPDATE, DELETE, {on_table} ON `{db}`.*"),
            format!("SELECT, UPDATE, DELETE, {on_side} ON `_whoopsql`.*"),
        ]
    };
    let plan = |api: &Api, sql: &str| {
        let (port, host, cookie) = (api.port, api.host.clone(), api.cookie.clone());
        let body = json!({"db": db, "sql": sql}).to_string();
        async move {
            let r = send_http(
                port,
                "POST",
                "/api/plan",
                Some(&host),
                Some(&cookie),
                true,
                Some(&body),
            )
            .await;
            assert_eq!(r.status, 200, "{}", r.body);
            r.json()
        }
    };

    let mut wrong = Vec::new();
    for missing in MOVE {
        for side in [false, true] {
            let g = if side {
                grants(&without(""), &without(missing))
            } else {
                grants(&without(missing), &without(""))
            };
            limited_user("lim_move", &g).await;
            let api = Api::connect_as(None, "lim_move", "lim_pw").await;
            let place = if side { "_whoopsql" } else { "table" };
            for sql in ["TRUNCATE TABLE t", "DROP TABLE t"] {
                let p = plan(&api, sql).await;
                let st = &p["statements"][0];
                if st["undoable"] != json!(false) || st["reason"] != json!("no_privilege") {
                    wrong.push(format!(
                        "{missing} missing on {place}, {sql}: {} {}",
                        st["undoable"], st["reason"]
                    ));
                }
                let r = api
                    .post(
                        "/api/run",
                        json!({
                            "planId": p["planId"], "statementId": st["id"],
                            "withUndo": true, "accepted": true
                        }),
                    )
                    .await;
                assert_ne!(
                    r.status, 200,
                    "{missing} missing on {place}, {sql}: {}",
                    r.body
                );
                assert_eq!(
                    snapshot_table(db, "t").await,
                    before,
                    "{missing} missing on {place}, {sql}"
                );
            }
            if !side {
                let p = plan(&api, "UPDATE t SET v = 0 WHERE id = 1").await;
                assert_eq!(
                    p["statements"][0]["undoable"],
                    json!(true),
                    "UPDATE without {missing}: {p}"
                );
            }
        }
    }

    limited_user("lim_move", &grants(&without(""), &without(""))).await;
    let api = Api::connect_as(None, "lim_move", "lim_pw").await;
    for sql in ["TRUNCATE TABLE t", "DROP TABLE t"] {
        let id = api.run(db, sql).await;
        let u = api.undo(&id, false).await;
        assert_eq!(u.json()["applied"], json!(true), "{sql}: {}", u.body);
        assert_eq!(snapshot_table(db, "t").await, before, "{sql}");
    }
    drop_account("lim_move", None).await;
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn accounts_that_can_only_read_are_read_only() {
    let db = "wtest_read_only";
    let (session, _) = reset_env(db).await;
    let _ = session.disconnect().await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10)").await;
    let before = snapshot_table(db, "t").await;
    let read = vec![format!("SELECT ON `{db}`.*")];

    // The word UPDATE or INSERT in a name is not a right
    for (user, role) in [("update_bot", None), ("lim_reader", Some("insert_role"))] {
        limited_user(user, if role.is_some() { &[] } else { &read }).await;
        if let Some(role) = role {
            grant_role(role, user, &read).await;
        }
        let api = Api::connect_as(None, user, "lim_pw").await;
        let info = api.get("/api/session").await.json();
        assert_eq!(info["readOnly"], json!(true), "{user}: {info}");
        assert_eq!(info["undoReady"], json!(false), "{user}: {info}");
        assert!(info.get("otherDatabasesHidden").is_none(), "{user}: {info}");
        let r = api.post("/api/rows", json!({"db": db, "name": "t"})).await;
        assert_eq!(r.status, 200, "{user} must still read: {}", r.body);

        let p = api
            .post(
                "/api/plan",
                json!({"db": db, "sql": "UPDATE t SET v = 0 WHERE id = 1"}),
            )
            .await;
        if p.status == 200 {
            let p = p.json();
            let r = api
                .post(
                    "/api/run",
                    json!({
                        "planId": p["planId"], "statementId": p["statements"][0]["id"],
                        "withUndo": false, "accepted": true
                    }),
                )
                .await;
            assert_eq!(r.status, 403, "{user}: {}", r.body);
        }
        assert_eq!(snapshot_table(db, "t").await, before, "{user}");
        drop_account(user, role).await;
    }
}
