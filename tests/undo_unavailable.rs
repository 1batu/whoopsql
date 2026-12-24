mod common;

use common::{exec_raw, plan_one, reset_env, snapshot_table, table_exists};
use whoopsql::undo::exec::{RunRequest, run_planned_statement};
use whoopsql::undo::plan::plan_sql;

#[tokio::test]
async fn update_that_changes_the_key() {
    let db = "wtest_key_change";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE single_pk (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "CREATE TABLE comp_pk (a INT, b INT, v INT, PRIMARY KEY (a, b)) ENGINE=InnoDB",
    )
    .await;

    let p1 = plan_one(
        &session,
        &store,
        db,
        "UPDATE single_pk SET id = id + 100 WHERE id = 1",
    )
    .await;
    assert!(!p1.statements[0].undoable, "PK change must not be undoable");

    let p2 = plan_one(
        &session,
        &store,
        db,
        "UPDATE comp_pk SET b = 99 WHERE a = 1 AND b = 2",
    )
    .await;
    assert!(
        !p2.statements[0].undoable,
        "composite PK partial change must not be undoable"
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn update_of_a_column_referenced_by_a_foreign_key() {
    let db = "wtest_referenced_column";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE parent (id INT PRIMARY KEY, slug VARCHAR(32) UNIQUE) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "CREATE TABLE child (
            id INT PRIMARY KEY,
            parent_slug VARCHAR(32),
            CONSTRAINT fk_slug FOREIGN KEY (parent_slug) REFERENCES parent(slug) ON UPDATE CASCADE
        ) ENGINE=InnoDB",
    )
    .await;

    let p = plan_one(
        &session,
        &store,
        db,
        "UPDATE parent SET slug = 'new' WHERE id = 1",
    )
    .await;
    assert!(
        !p.statements[0].undoable,
        "UPDATE on FK-referenced non-PK column must not be undoable"
    );

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn no_key_myisam_memory_and_views() {
    let db = "wtest_engines";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE no_pk (a INT, b VARCHAR(10)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "CREATE TABLE nullable_uniq (email VARCHAR(64) UNIQUE, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "CREATE TABLE myisam_t (id INT PRIMARY KEY, v INT) ENGINE=MyISAM",
    )
    .await;
    exec_raw(
        db,
        "CREATE TABLE mem_t (id INT PRIMARY KEY, v INT) ENGINE=MEMORY",
    )
    .await;
    exec_raw(
        db,
        "CREATE TABLE base_t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "CREATE VIEW v_base AS SELECT id, v FROM base_t").await;

    for sql in [
        "UPDATE no_pk SET a = 2 WHERE a = 1",
        "UPDATE nullable_uniq SET v = 2 WHERE v = 1",
        "UPDATE myisam_t SET v = 2 WHERE id = 1",
        "UPDATE mem_t SET v = 2 WHERE id = 1",
        "UPDATE v_base SET v = 2 WHERE id = 1",
    ] {
        let p = plan_one(&session, &store, db, sql).await;
        assert!(
            !p.statements[0].undoable,
            "expected undoable=false for `{sql}`"
        );
    }

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn triggers_and_cascading_foreign_keys() {
    let db = "wtest_triggers";
    let (session, store) = reset_env(db).await;

    // Triggers
    exec_raw(
        db,
        "CREATE TABLE t_upd (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "CREATE TRIGGER trg_u BEFORE UPDATE ON t_upd FOR EACH ROW SET NEW.v = NEW.v",
    )
    .await;
    let p = plan_one(&session, &store, db, "UPDATE t_upd SET v = 2 WHERE id = 1").await;
    assert!(!p.statements[0].undoable);
    assert_eq!(p.statements[0].reason.as_deref(), Some("has_trigger"));

    exec_raw(
        db,
        "CREATE TABLE t_ins (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "CREATE TRIGGER trg_i AFTER INSERT ON t_ins FOR EACH ROW SET @a = 1",
    )
    .await;
    let p = plan_one(&session, &store, db, "DELETE FROM t_ins WHERE id = 1").await;
    assert!(
        !p.statements[0].undoable,
        "DELETE on table with INSERT trigger must be undoable=false"
    );
    assert_eq!(p.statements[0].reason.as_deref(), Some("has_trigger"));

    // CASCADE and SET NULL
    exec_raw(db, "CREATE TABLE gp (id INT PRIMARY KEY) ENGINE=InnoDB").await;
    exec_raw(
        db,
        "CREATE TABLE p_cas (id INT PRIMARY KEY, gp_id INT, FOREIGN KEY (gp_id) REFERENCES \
         gp(id) ON DELETE CASCADE) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "CREATE TABLE c_cas (id INT PRIMARY KEY, p_id INT, FOREIGN KEY (p_id) REFERENCES \
         p_cas(id) ON DELETE CASCADE) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "CREATE TABLE p_sn (id INT PRIMARY KEY) ENGINE=InnoDB").await;
    exec_raw(
        db,
        "CREATE TABLE c_sn (id INT PRIMARY KEY, p_id INT, FOREIGN KEY (p_id) REFERENCES p_sn(id) \
         ON DELETE SET NULL) ENGINE=InnoDB",
    )
    .await;

    for sql in [
        "DELETE FROM gp WHERE id = 1",
        "DELETE FROM p_cas WHERE id = 1",
        "DELETE FROM p_sn WHERE id = 1",
        "DROP TABLE gp",
        "TRUNCATE TABLE p_cas",
        "DROP TABLE t_ins",
        "TRUNCATE TABLE t_upd",
    ] {
        let p = plan_one(&session, &store, db, sql).await;
        assert!(
            !p.statements[0].undoable,
            "expected undoable=false for `{sql}`"
        );
    }

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn temporary_drop_and_partition_truncate() {
    let db = "wtest_temporary";
    let (session, store) = reset_env(db).await;
    exec_raw(db, "CREATE TABLE t (id INT PRIMARY KEY) ENGINE=InnoDB").await;
    exec_raw(
        db,
        "CREATE TABLE parts (id INT PRIMARY KEY) ENGINE=InnoDB
         PARTITION BY RANGE (id) (PARTITION p0 VALUES LESS THAN (10), PARTITION p1 VALUES LESS \
         THAN MAXVALUE)",
    )
    .await;
    for sql in [
        "DROP TEMPORARY TABLE t",
        "TRUNCATE TABLE parts PARTITION (p0)",
    ] {
        let plan = plan_sql(&session, &store, Some(db), sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert!(!plan.statements[0].undoable, "{sql}");
    }
    assert!(table_exists(db, "t").await);
    let _ = session.disconnect().await;
}

#[tokio::test]
async fn undo_is_checked_again_when_the_statement_runs() {
    let db = "wtest_recheck";
    let (session, store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, val INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10)").await;
    let snap_init = snapshot_table(db, "t").await;

    let plan = plan_one(&session, &store, db, "UPDATE t SET val = 20 WHERE id = 1").await;
    let stmt = &plan.statements[0];
    assert!(stmt.undoable);

    // The trigger appears after planning, before running
    exec_raw(
        db,
        "CREATE TRIGGER trg_late AFTER UPDATE ON t FOR EACH ROW SET @x = 1",
    )
    .await;

    let err = run_planned_statement(
        &session,
        &store,
        &RunRequest {
            plan_id: plan.plan_id,
            statement_id: stmt.id.clone(),
            with_undo: true,
            accepted: true,
        },
    )
    .await
    .expect_err("must stop with undo_unavailable when undo became impossible");
    assert_eq!(err.code, "undo_unavailable");
    assert_eq!(snapshot_table(db, "t").await, snap_init);

    let _ = session.disconnect().await;
}
