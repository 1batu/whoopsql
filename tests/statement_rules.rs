use whoopsql::guard::{StatementKind, inspect_statement, split_statements};

#[test]
fn split_statements_preserves_strings_and_comments() {
    let sql = "UPDATE t SET note = 'a; DROP TABLE t' WHERE id = 1; /* ; */ DELETE FROM t WHERE \
         id = 2 -- ; \n; SELECT 'it\\'s;ok' # ;";
    let parts = split_statements(sql);
    assert_eq!(parts.len(), 3);
    assert_eq!(
        parts[0],
        "UPDATE t SET note = 'a; DROP TABLE t' WHERE id = 1"
    );
    assert_eq!(parts[1], "/* ; */ DELETE FROM t WHERE id = 2 -- ;");
    assert_eq!(parts[2], "SELECT 'it\\'s;ok' # ;");
}

#[test]
fn conditional_comments_are_never_trusted() {
    let cases = [
        "SELECT 1 /*!50000 ; DROP TABLE t */",
        "/*M!100300 DELETE FROM t WHERE id = 1 */",
        "UPDATE /*!50000 IGNORE */ t SET a = 1 WHERE id = 1",
        "SELECT /*! 1 */",
    ];
    for sql in cases {
        let st = inspect_statement(sql, Some("app"), "").expect("inspect should not error");
        assert_eq!(
            st.kind,
            StatementKind::Other,
            "conditional comment must be Other: {sql}"
        );
        assert!(st.pre_reason.is_some());
    }
}

#[test]
fn plain_comments_are_ignored_and_analyze_is_not_a_read() {
    let s1 = inspect_statement("/* DELETE FROM t; */ SELECT 1", Some("app"), "").unwrap();
    assert_eq!(s1.kind, StatementKind::Read);

    let s2 = inspect_statement(
        "-- DROP TABLE t\nUPDATE t SET a = 1 WHERE id = 1",
        Some("app"),
        "",
    )
    .unwrap();
    assert_eq!(s2.kind, StatementKind::Update);
    assert_eq!(s2.target_table.as_deref(), Some("t"));
    assert_eq!(s2.pre_reason, None);

    for read_sql in ["SHOW TABLES", "DESCRIBE t", "DESC t", "EXPLAIN SELECT 1"] {
        let st = inspect_statement(read_sql, Some("app"), "").unwrap();
        assert_eq!(st.kind, StatementKind::Read, "expected Read for {read_sql}");
    }

    for other_sql in ["EXPLAIN ANALYZE SELECT 1", "ANALYZE SELECT 1"] {
        let st = inspect_statement(other_sql, Some("app"), "").unwrap();
        assert_eq!(
            st.kind,
            StatementKind::Other,
            "expected Other for {other_sql}"
        );
    }
}

#[test]
fn session_commands_are_rejected() {
    let cases = [
        "BEGIN",
        "START TRANSACTION",
        "COMMIT",
        "ROLLBACK",
        "SAVEPOINT sp1",
        "SET @x = 1",
        "SET SESSION sql_mode = ''",
        "USE other_db",
        "LOCK TABLES t WRITE",
        "UNLOCK TABLES",
        "CREATE TEMPORARY TABLE tmp (id INT)",
    ];
    for sql in cases {
        let err = inspect_statement(sql, Some("app"), "").expect_err(&format!("must reject {sql}"));
        assert_eq!(err.code, "session_command", "wrong error code for {sql}");
    }
}

#[test]
fn undo_database_can_be_read_but_not_written() {
    let blocked = [
        ("DELETE FROM _whoopsql.changes WHERE id = '1'", Some("app")),
        ("DROP TABLE _whoopsql.trash_1", Some("app")),
        (
            "UPDATE `_whoopsql`.`changes` SET state = 'none'",
            Some("app"),
        ),
        ("TRUNCATE TABLE _whoopsql.changes", Some("app")),
        ("DELETE FROM changes WHERE id = '1'", Some("_whoopsql")),
        ("UPDATE changes SET state = 'none'", Some("_whoopsql")),
        (
            "WITH c AS (SELECT 1) DELETE FROM _whoopsql.changes",
            Some("app"),
        ),
    ];
    for (sql, db) in blocked {
        let err =
            inspect_statement(sql, db, "").expect_err(&format!("must reject side db write: {sql}"));
        assert_eq!(err.code, "protected_database", "wrong code for {sql}");
    }

    let ok = inspect_statement("SELECT * FROM _whoopsql.changes", Some("app"), "").unwrap();
    assert_eq!(ok.kind, StatementKind::Read);
}

#[test]
fn unsafe_sql_modes_turn_undo_off() {
    for mode in [
        "ANSI_QUOTES",
        "STRICT_TRANS_TABLES,ANSI_QUOTES",
        "NO_BACKSLASH_ESCAPES",
    ] {
        let st = inspect_statement("UPDATE t SET a = 1 WHERE id = 1", Some("app"), mode).unwrap();
        assert_eq!(
            st.kind,
            StatementKind::Other,
            "mode {mode} must force Other"
        );
        assert!(st.pre_reason.is_some());
    }
}

#[test]
fn joins_ignore_partition_returning_and_ctes_are_not_undoable() {
    let cases = [
        "UPDATE a JOIN b ON a.id = b.a_id SET a.val = 1",
        "DELETE a FROM a JOIN b ON a.id = b.a_id",
        "UPDATE IGNORE t SET a = 1 WHERE id = 1",
        "DELETE IGNORE FROM t WHERE id = 1",
        "DELETE FROM t PARTITION (p0) WHERE id = 1",
        "DELETE FROM t WHERE id = 1 RETURNING *",
        "WITH c AS (SELECT id FROM t) UPDATE t SET a = 1 WHERE id = 1",
        "WITH c AS (SELECT id FROM t) DELETE FROM t WHERE id = 1",
    ];
    for sql in cases {
        let st = inspect_statement(sql, Some("app"), "").unwrap();
        assert!(
            st.pre_reason.is_some() || st.kind == StatementKind::Other,
            "must not be undoable: {sql} (got kind={:?}, pre_reason={:?})",
            st.kind,
            st.pre_reason
        );
    }
}

#[test]
fn limit_and_unstable_expressions_are_checked() {
    // LIMIT without ORDER BY
    let s = inspect_statement("DELETE FROM t LIMIT 5", Some("app"), "").unwrap();
    assert_eq!(s.kind, StatementKind::Delete);
    assert!(
        s.pre_reason.is_some(),
        "DELETE LIMIT without ORDER BY must have pre_reason"
    );

    let s = inspect_statement("UPDATE t SET a = 1 LIMIT 5", Some("app"), "").unwrap();
    assert!(
        s.pre_reason.is_some() || s.kind == StatementKind::Other,
        "UPDATE LIMIT without ORDER BY must not be undoable"
    );

    // Non-deterministic WHERE, stored func, user var, subquery
    let bad_where = [
        ("DELETE FROM t WHERE RAND() < 0.5", "unstable_where"),
        ("DELETE FROM t WHERE code = UUID()", "unstable_where"),
        ("DELETE FROM t WHERE created_at < NOW()", "unstable_where"),
        (
            "DELETE FROM t WHERE created_at < SYSDATE()",
            "unstable_where",
        ),
        ("DELETE FROM t WHERE val = @user_var", "unstable_where"),
        (
            "DELETE FROM t WHERE id = LAST_INSERT_ID()",
            "unstable_where",
        ),
        (
            "DELETE FROM t WHERE x = my_stored_func(id)",
            "unknown_function",
        ),
        (
            "DELETE FROM t WHERE id IN (SELECT id FROM other)",
            "subquery",
        ),
    ];
    for (sql, expected_reason) in bad_where {
        let st = inspect_statement(sql, Some("app"), "").unwrap();
        assert_eq!(
            st.pre_reason,
            Some(expected_reason),
            "wrong pre_reason for {sql}"
        );
    }

    // SET allows NOW(), RAND(), UUID() but rejects stored functions
    let set_ok = inspect_statement(
        "UPDATE t SET updated_at = NOW(), token = UUID(), score = RAND() WHERE id = 1",
        Some("app"),
        "",
    )
    .unwrap();
    assert_eq!(set_ok.kind, StatementKind::Update);
    assert_eq!(set_ok.pre_reason, None);

    let set_bad = inspect_statement(
        "UPDATE t SET x = my_stored_func(id) WHERE id = 1",
        Some("app"),
        "",
    )
    .unwrap();
    assert_eq!(set_bad.pre_reason, Some("unknown_function"));
}

#[test]
fn string_literal_containing_limit_or_ignore_is_not_misclassified() {
    let st = inspect_statement(
        "UPDATE t SET note = 'please IGNORE this LIMIT 5 text' WHERE id = 1",
        Some("app"),
        "",
    )
    .unwrap();
    assert_eq!(st.kind, StatementKind::Update);
    assert_eq!(
        st.pre_reason, None,
        "string literal containing IGNORE/LIMIT should not falsely block undo: {:?}",
        st.pre_reason
    );
}
