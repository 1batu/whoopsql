mod common;

use common::{
    Rng, TEST_HOST, exec_raw, jmap, raw_conn, reset_env, snapshot_table, table_exists, test_port,
    trash_table_count,
};
use mysql_async::prelude::*;
use serde_json::{Value as JsonValue, json};
use whoopsql::db::query::{RowsQueryRequest, query_rows};
use whoopsql::db::{ConnectConfig, DbSession};
use whoopsql::error::SecretString;
use whoopsql::undo::edit::{
    EditBatchRequest, EditDelete, EditInsert, EditUpdate, apply_edit, plan_edit,
};
use whoopsql::undo::list_changes;
use whoopsql::undo::restore::undo_change;

const SEED: u64 = 0x5041_4B45_5432_4544;

#[tokio::test]
async fn random_mixed_batches_are_one_change_and_undo_every_byte() {
    println!("random_mixed_batches_are_one_change_and_undo_every_byte seed = 0x{SEED:016x}");
    let db = "wtest_edit_random";
    let (session, _store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE items (
            id INT AUTO_INCREMENT PRIMARY KEY,
            txt VARCHAR(64) COLLATE utf8mb4_unicode_ci NULL,
            num DECIMAL(18,6) NULL,
            ts TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO items (id, txt, num, ts) VALUES
         (1, 'a', 1.250000, '2021-01-01 00:00:00'),
         (2, 'B', NULL, '2021-01-01 00:00:00'),
         (3, NULL, -9.500000, '2021-01-01 00:00:00'),
         (4, '👨‍👩‍👧‍👦', 0.000000, '2021-01-01 00:00:00'),
         (5, 'trail ', 42.123456, '2021-01-01 00:00:00'),
         (6, '', 100.000000, '2021-01-01 00:00:00')",
    )
    .await;

    let snap_base = snapshot_table(db, "items").await;
    let txt_pool = [
        json!(null),
        json!(""),
        json!("a"),
        json!("A"),
        json!("a "),
        json!("👨‍👩‍👧‍👦🇹🇷"),
        json!("it's \"ok\""),
    ];
    let num_pool = [
        json!(null),
        json!("0.000000"),
        json!("-12.345678"),
        json!("999999999.123456"),
    ];

    let mut rng = Rng(SEED);

    for iter in 0..100 {
        let before = snapshot_table(db, "items").await;
        assert_eq!(before, snap_base, "drift before iter {iter}");

        // Read current rows so we have exact originals
        let mut conn = raw_conn(Some(db)).await;
        let current: Vec<(i64, Option<String>, Option<String>)> = conn
            .query("SELECT id, txt, CAST(num AS CHAR) FROM items ORDER BY id")
            .await
            .unwrap();
        drop(conn);

        let mut updates = Vec::new();
        let mut deletes = Vec::new();
        let mut inserts = Vec::new();

        // Pick 1..=2 rows to update, 1..=2 different rows to delete, 1..=2 rows to insert
        let mut idxs: Vec<usize> = (0..current.len()).collect();
        for i in (1..idxs.len()).rev() {
            let j = rng.range(i + 1);
            idxs.swap(i, j);
        }

        let n_upd = (rng.range(2) + 1).min(idxs.len());
        let n_del = (rng.range(2) + 1).min(idxs.len() - n_upd);
        let n_ins = rng.range(2) + 1;

        for &idx in &idxs[..n_upd] {
            let (id, ref orig_txt, ref orig_num) = current[idx];
            let new_txt = txt_pool[rng.range(txt_pool.len())].clone();
            let new_num = num_pool[rng.range(num_pool.len())].clone();
            updates.push(EditUpdate {
                key: vec![json!(id)],
                set: jmap(&[("txt", new_txt), ("num", new_num)]),
                original: jmap(&[
                    (
                        "txt",
                        match orig_txt {
                            Some(s) => json!(s),
                            None => json!(null),
                        },
                    ),
                    (
                        "num",
                        match orig_num {
                            Some(s) => json!(s),
                            None => json!(null),
                        },
                    ),
                ]),
            });
        }

        for &idx in &idxs[n_upd..n_upd + n_del] {
            let (id, ref orig_txt, ref orig_num) = current[idx];
            deletes.push(EditDelete {
                key: vec![json!(id)],
                original: jmap(&[
                    (
                        "txt",
                        match orig_txt {
                            Some(s) => json!(s),
                            None => json!(null),
                        },
                    ),
                    (
                        "num",
                        match orig_num {
                            Some(s) => json!(s),
                            None => json!(null),
                        },
                    ),
                ]),
            });
        }

        for _ in 0..n_ins {
            let new_txt = txt_pool[rng.range(txt_pool.len())].clone();
            let new_num = num_pool[rng.range(num_pool.len())].clone();
            inserts.push(EditInsert {
                values: jmap(&[("txt", new_txt), ("num", new_num)]),
            });
        }

        let changes_before = list_changes(&session, None, 50).await.unwrap().len();
        let req = EditBatchRequest {
            db: db.to_string(),
            name: "items".to_string(),
            updates,
            inserts,
            deletes,
            with_undo: true,
            accepted: true,
        };

        let res = apply_edit(&session, &req)
            .await
            .unwrap_or_else(|e| panic!("apply_edit failed at iter {iter}: {e}"));
        assert!(
            res.applied,
            "iter {iter} should apply cleanly: {:?}",
            res.conflicts
        );
        let cid = res.change_id.expect("edit changeId");

        // Verify single 'edit' record in changes
        let changes_after = list_changes(&session, None, 50).await.unwrap();
        if changes_before < 50 {
            assert_eq!(changes_after.len(), changes_before + 1);
        }
        let rec = changes_after.iter().find(|c| c.id == cid).unwrap();
        assert_eq!(rec.kind, "edit");
        assert_eq!(rec.state, "undoable");

        let u = undo_change(&session, &cid, false)
            .await
            .unwrap_or_else(|e| panic!("undo_change failed at iter {iter}: {e}"));
        assert!(
            u.applied && u.conflicts == 0,
            "iter {iter} undo conflict: {u:?}"
        );
        assert!(!table_exists("_whoopsql", &format!("trash_{cid}")).await);

        let after = snapshot_table(db, "items").await;
        assert_eq!(
            after, before,
            "byte mismatch after undo at iter {iter} (seed=0x{SEED:016x})"
        );
    }

    assert_eq!(trash_table_count().await, 0);
    let _ = session.disconnect().await;
}

#[tokio::test]
async fn original_mismatch_writes_nothing() {
    let db = "wtest_edit_original";
    let (session, _store) = reset_env(db).await;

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
        "INSERT INTO t VALUES (1, 'abc'), (2, 'a'), (3, NULL), (4, 'del_me')",
    )
    .await;
    let snap_init = snapshot_table(db, "t").await;

    // The original value differs in case, trailing space, NULL or the row is missing
    let bad_batches = [
        // Case mismatch
        EditBatchRequest {
            db: db.to_string(),
            name: "t".to_string(),
            updates: vec![EditUpdate {
                key: vec![json!(1)],
                set: jmap(&[("val", json!("new1"))]),
                original: jmap(&[("val", json!("ABC"))]),
            }],
            inserts: vec![EditInsert {
                values: jmap(&[("id", json!(10)), ("val", json!("ins"))]),
            }],
            deletes: vec![EditDelete {
                key: vec![json!(4)],
                original: jmap(&[("val", json!("del_me"))]),
            }],
            with_undo: true,
            accepted: true,
        },
        // Trailing space mismatch
        EditBatchRequest {
            db: db.to_string(),
            name: "t".to_string(),
            updates: vec![EditUpdate {
                key: vec![json!(2)],
                set: jmap(&[("val", json!("new2"))]),
                original: jmap(&[("val", json!("a "))]),
            }],
            inserts: vec![EditInsert {
                values: jmap(&[("id", json!(11)), ("val", json!("ins"))]),
            }],
            deletes: vec![],
            with_undo: true,
            accepted: true,
        },
        // NULL vs empty string mismatch
        EditBatchRequest {
            db: db.to_string(),
            name: "t".to_string(),
            updates: vec![EditUpdate {
                key: vec![json!(3)],
                set: jmap(&[("val", json!("new3"))]),
                original: jmap(&[("val", json!(""))]),
            }],
            inserts: vec![],
            deletes: vec![],
            with_undo: true,
            accepted: true,
        },
        // Missing row on delete
        EditBatchRequest {
            db: db.to_string(),
            name: "t".to_string(),
            updates: vec![EditUpdate {
                key: vec![json!(1)],
                set: jmap(&[("val", json!("ok"))]),
                original: jmap(&[("val", json!("abc"))]),
            }],
            inserts: vec![],
            deletes: vec![EditDelete {
                key: vec![json!(99)],
                original: jmap(&[("val", json!("ghost"))]),
            }],
            with_undo: true,
            accepted: true,
        },
    ];

    for (i, batch) in bad_batches.iter().enumerate() {
        let res = apply_edit(&session, batch).await.unwrap();
        assert!(
            !res.applied,
            "batch {i} must not apply when original differs"
        );
        assert!(!res.conflicts.is_empty(), "batch {i} must report conflicts");
        assert!(res.change_id.is_none());
        assert_eq!(
            snapshot_table(db, "t").await,
            snap_init,
            "batch {i} must write NOTHING on original mismatch"
        );
        assert_eq!(
            trash_table_count().await,
            0,
            "no leftover trash after batch {i}"
        );
    }

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn error_in_mid_batch_rolls_back_and_leaves_no_backup() {
    let db = "wtest_edit_errors";
    let (session, _store) = reset_env(db).await;

    exec_raw(db, "CREATE TABLE parent (id INT PRIMARY KEY) ENGINE=InnoDB").await;
    exec_raw(db, "INSERT INTO parent VALUES (1)").await;
    exec_raw(
        db,
        "CREATE TABLE child (
            id INT PRIMARY KEY,
            pid INT NOT NULL,
            code VARCHAR(16) UNIQUE,
            qty INT NOT NULL,
            FOREIGN KEY (pid) REFERENCES parent(id)
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO child VALUES (1, 1, 'u1', 10), (2, 1, 'u2', 20)",
    )
    .await;
    let snap_init = snapshot_table(db, "child").await;

    // Mid-batch UNIQUE violation (update succeeds, insert fails)
    let req_uq = EditBatchRequest {
        db: db.to_string(),
        name: "child".to_string(),
        updates: vec![EditUpdate {
            key: vec![json!(1)],
            set: jmap(&[("qty", json!(99))]),
            original: jmap(&[("qty", json!(10))]),
        }],
        inserts: vec![EditInsert {
            values: jmap(&[
                ("id", json!(3)),
                ("pid", json!(1)),
                ("code", json!("u2")),
                ("qty", json!(5)),
            ]),
        }],
        deletes: vec![],
        with_undo: true,
        accepted: true,
    };
    let e1 = apply_edit(&session, &req_uq)
        .await
        .expect_err("UNIQUE error expected");
    assert_eq!(e1.code, "sql");
    assert_eq!(snapshot_table(db, "child").await, snap_init);
    assert_eq!(trash_table_count().await, 0);

    // Mid-batch FK violation
    let req_fk = EditBatchRequest {
        db: db.to_string(),
        name: "child".to_string(),
        updates: vec![EditUpdate {
            key: vec![json!(1)],
            set: jmap(&[("qty", json!(88))]),
            original: jmap(&[("qty", json!(10))]),
        }],
        inserts: vec![EditInsert {
            values: jmap(&[
                ("id", json!(4)),
                ("pid", json!(999)),
                ("code", json!("u4")),
                ("qty", json!(5)),
            ]),
        }],
        deletes: vec![],
        with_undo: true,
        accepted: true,
    };
    let e2 = apply_edit(&session, &req_fk)
        .await
        .expect_err("FK error expected");
    assert_eq!(e2.code, "sql");
    assert_eq!(snapshot_table(db, "child").await, snap_init);
    assert_eq!(trash_table_count().await, 0);

    // Mid-batch type error under STRICT_TRANS_TABLES
    let req_type = EditBatchRequest {
        db: db.to_string(),
        name: "child".to_string(),
        updates: vec![
            EditUpdate {
                key: vec![json!(1)],
                set: jmap(&[("qty", json!(77))]),
                original: jmap(&[("qty", json!(10))]),
            },
            EditUpdate {
                key: vec![json!(2)],
                set: jmap(&[("qty", json!("not_an_int"))]),
                original: jmap(&[("qty", json!(20))]),
            },
        ],
        inserts: vec![],
        deletes: vec![],
        with_undo: true,
        accepted: true,
    };
    let e3 = apply_edit(&session, &req_type)
        .await
        .expect_err("type error expected");
    assert_eq!(e3.code, "sql");
    assert_eq!(snapshot_table(db, "child").await, snap_init);
    assert_eq!(trash_table_count().await, 0);
    assert!(list_changes(&session, None, 10).await.unwrap().is_empty());

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn unique_value_can_be_reused_or_swapped_in_one_batch() {
    let db = "wtest_edit_unique";
    let (session, _store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE uq (id INT PRIMARY KEY, code VARCHAR(16) UNIQUE) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO uq VALUES (1, 'u1'), (2, 'u2')").await;
    let snap_init = snapshot_table(db, "uq").await;

    // Delete row 1 and give its unique value 'u1' to a new row in the same batch
    let req_reuse = EditBatchRequest {
        db: db.to_string(),
        name: "uq".to_string(),
        updates: vec![],
        deletes: vec![EditDelete {
            key: vec![json!(1)],
            original: jmap(&[("code", json!("u1"))]),
        }],
        inserts: vec![EditInsert {
            values: jmap(&[("id", json!(3)), ("code", json!("u1"))]),
        }],
        with_undo: true,
        accepted: true,
    };
    let res = apply_edit(&session, &req_reuse).await.unwrap();
    assert!(res.applied);
    let cid = res.change_id.unwrap();

    let u = undo_change(&session, &cid, false).await.unwrap();
    assert!(u.applied && u.conflicts == 0);
    assert_eq!(
        snapshot_table(db, "uq").await,
        snap_init,
        "undoing delete+insert with reused UNIQUE value must restore exact initial bytes"
    );

    // Swapping UNIQUE values between row 1 and row 2 in same batch
    let req_swap = EditBatchRequest {
        db: db.to_string(),
        name: "uq".to_string(),
        updates: vec![
            EditUpdate {
                key: vec![json!(1)],
                set: jmap(&[("code", json!("u2"))]),
                original: jmap(&[("code", json!("u1"))]),
            },
            EditUpdate {
                key: vec![json!(2)],
                set: jmap(&[("code", json!("u1"))]),
                original: jmap(&[("code", json!("u2"))]),
            },
        ],
        inserts: vec![],
        deletes: vec![],
        with_undo: true,
        accepted: true,
    };
    match apply_edit(&session, &req_swap).await {
        Ok(r) => {
            // If the server allows the swap, undo must restore the exact bytes
            assert!(r.applied);
            let cid_s = r.change_id.unwrap();
            let us = undo_change(&session, &cid_s, false).await.unwrap();
            assert!(us.applied && us.conflicts == 0);
            assert_eq!(snapshot_table(db, "uq").await, snap_init);
        }
        Err(err) => {
            // If the server refuses the swap, nothing may be left behind
            assert_eq!(err.code, "sql");
            assert_eq!(err.mysql_code, Some(1062));
            assert_eq!(snapshot_table(db, "uq").await, snap_init);
            assert_eq!(trash_table_count().await, 0);
        }
    }

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn types_keep_their_precision_through_json() {
    let db = "wtest_edit_types";
    let (session, _store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE typed (
            id INT AUTO_INCREMENT PRIMARY KEY,
            created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
            txt VARCHAR(64) NULL,
            bu BIGINT UNSIGNED NOT NULL,
            dec_v DECIMAL(38,18) NULL,
            j JSON NULL,
            bin VARBINARY(32) NULL
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO typed (id, created_at, txt, bu, dec_v, j, bin) VALUES
         (1, '2021-01-01 00:00:00', 'init', 1, 1.0, '{\"a\":1}', UNHEX('00414200'))",
    )
    .await;
    let snap_init = snapshot_table(db, "typed").await;

    // All types go through JSON, binary values as {"hex": ...}
    let payload = json!({
        "db": db,
        "name": "typed",
        "updates": [{
            "key": [1],
            "set": {
                "txt": "",
                "bu": "18446744073709551615",
                "dec_v": "12345678901234567890.123456789012345678",
                "j": "{\"k\":\"v\",\"arr\":[1,2]}",
                "bin": {"hex": "00fffe004100"}
            },
            "original": {
                "txt": "init",
                "bu": "1",
                "bin": {"hex": "00414200"}
            }
        }],
        "inserts": [{
            "values": {
                "txt": null,
                "bu": "18446744073709551615",
                "dec_v": "-0.000000000000000001",
                "j": "{\"ok\":true}",
                "bin": {"hex": "deadbeef00fffe"}
            }
        }],
        "deletes": [],
        "withUndo": true,
        "accepted": true
    });
    let req: EditBatchRequest = serde_json::from_value(payload).unwrap();
    let res = apply_edit(&session, &req).await.unwrap();
    assert!(res.applied);
    let cid = res.change_id.unwrap();

    // Plain string on binary column must be rejected with invalid_binary
    let bad_bin: EditBatchRequest = serde_json::from_value(json!({
        "db": db,
        "name": "typed",
        "updates": [{
            "key": [1],
            "set": { "bin": "plain_text" },
            "original": {}
        }],
        "inserts": [],
        "deletes": [],
        "withUndo": true,
        "accepted": true
    }))
    .unwrap();
    let err_bin = plan_edit(&session, &bad_bin)
        .await
        .expect_err("plain string on binary column must fail with invalid_binary");
    assert_eq!(err_bin.code, "invalid_binary");

    // Verify exact values stored in DB
    let mut verify = raw_conn(Some(db)).await;
    let row1: (Option<String>, String, String, String, String) = verify
        .query_first(
            "SELECT txt, CAST(bu AS CHAR), CAST(dec_v AS CHAR), j, HEX(bin) FROM typed \
             WHERE id = 1",
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row1.0.as_deref(), Some(""));
    assert_eq!(row1.1, "18446744073709551615");
    assert_eq!(row1.2, "12345678901234567890.123456789012345678");
    let parsed_j: JsonValue = serde_json::from_str(&row1.3).unwrap();
    assert_eq!(parsed_j, json!({"k": "v", "arr": [1, 2]}));
    assert_eq!(row1.4, "00FFFE004100");

    let row2: (i64, String, Option<String>, String, String, String) = verify
        .query_first(
            "SELECT id, CAST(created_at AS CHAR), txt, CAST(bu AS CHAR), CAST(dec_v AS \
             CHAR), HEX(bin) FROM typed WHERE id > 1",
        )
        .await
        .unwrap()
        .unwrap();
    assert!(row2.0 >= 2, "AUTO_INCREMENT must assign id");
    assert!(
        !row2.1.is_empty(),
        "DEFAULT CURRENT_TIMESTAMP must be populated"
    );
    assert_eq!(row2.2, None, "NULL must stay NULL");
    assert_eq!(row2.3, "18446744073709551615");
    assert_eq!(row2.4, "-0.000000000000000001");
    assert_eq!(row2.5, "DEADBEEF00FFFE");
    drop(verify);

    // Undo must restore exact initial bytes
    let u = undo_change(&session, &cid, false).await.unwrap();
    assert!(u.applied && u.conflicts == 0);
    assert_eq!(snapshot_table(db, "typed").await, snap_init);

    let _ = session.disconnect().await;
}

async fn check_timestamp_and_float_edit() {
    for tz in ["+03:00", "-05:00"] {
        let mut admin = raw_conn(None).await;
        admin
            .query_drop(format!("SET GLOBAL time_zone = '{tz}'"))
            .await
            .unwrap();
        drop(admin);

        let db = "wtest_edit_time_zone";
        let (session, _store) = reset_env(db).await;

        exec_raw(
            db,
            "CREATE TABLE t (
                id INT PRIMARY KEY,
                fl FLOAT NOT NULL,
                txt VARCHAR(32),
                bin VARBINARY(16),
                ts TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                j JSON
            ) ENGINE=InnoDB",
        )
        .await;
        exec_raw(
            db,
            "INSERT INTO t VALUES (1, 0.1, 'hi', UNHEX('00FF'), '2025-06-15 14:30:45', \
             '{\"a\":1}')",
        )
        .await;
        let snap_init = snapshot_table(db, "t").await;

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

        // JSON is "text" on MariaDB, where it is a LONGTEXT, and "json" on MySQL
        assert_eq!(qr.types.len(), 6);
        assert_eq!(qr.types[0], "number");
        assert_eq!(qr.types[1], "number");
        assert_eq!(qr.types[2], "text");
        assert_eq!(qr.types[3], "binary");
        assert_eq!(qr.types[4], "date");
        assert!(qr.types[5] == "json" || qr.types[5] == "text");

        // All numeric values must be JSON strings
        assert!(qr.rows[0][0].is_string(), "INT must be returned as string");
        assert!(
            qr.rows[0][1].is_string(),
            "FLOAT must be returned as string"
        );

        // TIMESTAMP must be the text the server prints, without T or Z
        let ts_str = qr.rows[0][4].as_str().unwrap();
        assert_eq!(
            ts_str, "2025-06-15 14:30:45",
            "TIMESTAMP must match server literal under tz={tz}"
        );
        assert!(!ts_str.contains('T') && !ts_str.contains('Z'));

        // The returned FLOAT and TIMESTAMP texts must be accepted as originals
        let fl_str = qr.rows[0][1].as_str().unwrap();
        let res = apply_edit(
            &session,
            &EditBatchRequest {
                db: db.to_string(),
                name: "t".to_string(),
                updates: vec![EditUpdate {
                    key: vec![json!("1")],
                    set: jmap(&[
                        ("fl", json!("2.71828")),
                        ("ts", json!("2025-07-01 09:00:00")),
                    ]),
                    original: jmap(&[("fl", json!(fl_str)), ("ts", json!(ts_str))]),
                }],
                inserts: vec![],
                deletes: vec![],
                with_undo: true,
                accepted: true,
            },
        )
        .await
        .unwrap();
        assert!(
            res.applied,
            "edit with FLOAT + TIMESTAMP original must succeed under tz={tz}: {:?}",
            res.conflicts
        );
        let cid = res.change_id.unwrap();
        let edited = snapshot_table(db, "t").await;
        assert_eq!(edited[0][1].as_deref(), Some(b"2.71828".as_slice()));
        assert_eq!(
            edited[0][4].as_deref(),
            Some(b"2025-07-01 09:00:00".as_slice()),
            "edited TIMESTAMP must keep its wall clock text under tz={tz}"
        );

        let u = undo_change(&session, &cid, false).await.unwrap();
        assert!(u.applied && u.conflicts == 0);
        assert_eq!(
            snapshot_table(db, "t").await,
            snap_init,
            "undo after FLOAT + TIMESTAMP edit must match initial bytes under tz={tz}"
        );

        let _ = session.disconnect().await;
    }
}

#[tokio::test]
async fn timestamp_and_float_originals_match_in_any_time_zone() {
    common::restoring_time_zone(check_timestamp_and_float_edit()).await;
}

#[tokio::test]
async fn edit_plan_writes_nothing_and_rules_are_enforced() {
    let db = "wtest_edit_rules";
    let (session, _store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10)").await;
    exec_raw(
        db,
        "CREATE TABLE m (id INT PRIMARY KEY, v INT) ENGINE=MyISAM",
    )
    .await;
    exec_raw(db, "INSERT INTO m VALUES (1, 10)").await;

    let snap_t = snapshot_table(db, "t").await;
    let snap_m = snapshot_table(db, "m").await;

    // plan_edit writes nothing
    let req_t = EditBatchRequest {
        db: db.to_string(),
        name: "t".to_string(),
        updates: vec![EditUpdate {
            key: vec![json!(1)],
            set: jmap(&[("v", json!(99))]),
            original: jmap(&[("v", json!(10))]),
        }],
        inserts: vec![],
        deletes: vec![],
        with_undo: true,
        accepted: false,
    };
    let plan = plan_edit(&session, &req_t).await.unwrap();
    assert!(plan.undoable);
    assert_eq!(plan.counts.updates, 1);
    assert_eq!(snapshot_table(db, "t").await, snap_t);
    assert!(list_changes(&session, None, 10).await.unwrap().is_empty());

    // withUndo=false without accepted=true -> confirmation_required
    let mut req_no_acc = req_t.clone();
    req_no_acc.with_undo = false;
    req_no_acc.accepted = false;
    let err_acc = apply_edit(&session, &req_no_acc)
        .await
        .expect_err("withUndo=false without accepted=true must fail");
    assert_eq!(err_acc.code, "confirmation_required");
    assert_eq!(snapshot_table(db, "t").await, snap_t);

    // Non-undoable table (MyISAM) with withUndo=true -> undo_unavailable
    let req_m_undo = EditBatchRequest {
        db: db.to_string(),
        name: "m".to_string(),
        updates: vec![EditUpdate {
            key: vec![json!(1)],
            set: jmap(&[("v", json!(99))]),
            original: jmap(&[("v", json!(10))]),
        }],
        inserts: vec![],
        deletes: vec![],
        with_undo: true,
        accepted: true,
    };
    let err_unavail = apply_edit(&session, &req_m_undo)
        .await
        .expect_err("MyISAM with withUndo=true must fail");
    assert_eq!(err_unavail.code, "undo_unavailable");
    assert_eq!(snapshot_table(db, "m").await, snap_m);

    // Read-only user rejected on apply_edit
    let mut conn = raw_conn(None).await;
    conn.query_drop("DROP USER IF EXISTS 'ro_edit'@'%'")
        .await
        .unwrap();
    conn.query_drop("CREATE USER 'ro_edit'@'%' IDENTIFIED BY 'ro_pass'")
        .await
        .unwrap();
    conn.query_drop(format!("GRANT SELECT ON `{db}`.* TO 'ro_edit'@'%'"))
        .await
        .unwrap();
    conn.query_drop("FLUSH PRIVILEGES").await.unwrap();
    drop(conn);

    let ro_session = DbSession::connect(ConnectConfig {
        host: TEST_HOST.to_string(),
        port: test_port(),
        user: "ro_edit".to_string(),
        password: SecretString::new("ro_pass".to_string()),
        database: common::session_db(db).await.filter(|d| d == db),
    })
    .await
    .unwrap();

    let err_ro = apply_edit(&ro_session, &req_t)
        .await
        .expect_err("read-only user must be rejected on apply_edit");
    assert_eq!(err_ro.code, "read_only");
    assert_eq!(snapshot_table(db, "t").await, snap_t);

    let _ = ro_session.disconnect().await;
    let mut conn = raw_conn(None).await;
    let _ = conn.query_drop("DROP USER IF EXISTS 'ro_edit'@'%'").await;

    // withUndo=false + accepted=true succeeds without trash table
    let mut req_ok = req_t.clone();
    req_ok.with_undo = false;
    req_ok.accepted = true;
    let res = apply_edit(&session, &req_ok).await.unwrap();
    assert!(res.applied);
    assert_eq!(trash_table_count().await, 0);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn deleting_and_updating_the_same_key_is_refused() {
    let db = "wtest_edit_same_key";
    let (session, _store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, val VARCHAR(32)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 'orig')").await;
    let snap_init = snapshot_table(db, "t").await;

    // The delete runs first, so the update of the same key finds no row
    let req = EditBatchRequest {
        db: db.to_string(),
        name: "t".to_string(),
        updates: vec![EditUpdate {
            key: vec![json!(1)],
            set: jmap(&[("val", json!("new"))]),
            original: jmap(&[("val", json!("orig"))]),
        }],
        deletes: vec![EditDelete {
            key: vec![json!(1)],
            original: jmap(&[("val", json!("orig"))]),
        }],
        inserts: vec![],
        with_undo: true,
        accepted: true,
    };

    let err = apply_edit(&session, &req)
        .await
        .expect_err("deleting and updating the same key in one batch must fail with undo_mismatch");
    assert_eq!(err.code, "undo_mismatch");
    assert_eq!(snapshot_table(db, "t").await, snap_init);
    assert_eq!(trash_table_count().await, 0);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn concurrent_commit_during_an_edit_is_noticed() {
    let db = "wtest_edit_race";
    let (session, _store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, val VARCHAR(32)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 'orig')").await;

    let mut conn2 = raw_conn(Some(db)).await;
    conn2.query_drop("START TRANSACTION").await.unwrap();
    conn2
        .query_drop("UPDATE t SET val = 'concurrent' WHERE id = 1")
        .await
        .unwrap();

    let session_bg = session.clone();
    let req = EditBatchRequest {
        db: db.to_string(),
        name: "t".to_string(),
        updates: vec![EditUpdate {
            key: vec![json!(1)],
            set: jmap(&[("val", json!("mine"))]),
            original: jmap(&[("val", json!("orig"))]),
        }],
        inserts: vec![],
        deletes: vec![],
        with_undo: true,
        accepted: true,
    };
    let handle = tokio::spawn(async move { apply_edit(&session_bg, &req).await });

    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    conn2.query_drop("COMMIT").await.unwrap();
    drop(conn2);

    let res = handle
        .await
        .unwrap()
        .expect("apply_edit should return conflict result cleanly");
    assert!(
        !res.applied,
        "concurrent commit while apply_edit waited on FOR UPDATE must be detected as conflict"
    );
    assert!(!res.conflicts.is_empty());

    let mut verify = raw_conn(Some(db)).await;
    let val: String = verify
        .query_first("SELECT val FROM t WHERE id = 1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(val, "concurrent");

    let _ = session.disconnect().await;
}
