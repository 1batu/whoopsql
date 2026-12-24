mod common;

use common::{exec_raw, raw_conn, reset_env, snapshot_table};
use mysql_async::prelude::*;
use whoopsql::db::query::{ExportRequest, start_export_stream};
use whoopsql::guard::split_statements;

async fn collect_export(session: &whoopsql::db::DbSession, req: &ExportRequest) -> String {
    let (_fmt, _fname, mut rx) = start_export_stream(session, req).await.unwrap();
    let mut out = Vec::new();
    while let Some(chunk) = rx.recv().await {
        let bytes = chunk.expect("export stream chunk error");
        out.extend_from_slice(&bytes);
    }
    String::from_utf8(out).expect("export output should be valid UTF-8")
}

/// Minimal RFC 4180 CSV parser supporting quoted fields, doubled quotes, and embedded CRLF/LF.
fn parse_csv(input: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut chars = input.chars().peekable();
    let mut in_quotes = false;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else {
            match ch {
                '"' => in_quotes = true,
                ',' => {
                    row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                _ => field.push(ch),
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

#[tokio::test]
async fn sql_export_restores_every_byte_and_csv_is_escaped() {
    let db = "wtest_export";
    let (session, _store) = reset_env(db).await;

    let mut c = raw_conn(Some(db)).await;
    c.query_drop("SET SESSION sql_mode = ''").await.unwrap();
    c.query_drop(
        "CREATE TABLE exp_t (
            k1 INT NOT NULL,
            k2 VARCHAR(16) NOT NULL,
            txt VARCHAR(128) COLLATE utf8mb4_unicode_ci NULL,
            num INT NULL,
            dec_v DECIMAL(38,18) NULL,
            big BIGINT UNSIGNED NOT NULL,
            bin VARBINARY(32) NULL,
            dt DATETIME(6) NULL,
            PRIMARY KEY (k1, k2)
        ) ENGINE=InnoDB",
    )
    .await
    .unwrap();

    c.query_drop(
        "INSERT INTO exp_t VALUES
         (1, 'a', 'hello, \"world\"', -42, 12345678901234567890.123456789012345678, \
         18446744073709551615, UNHEX('00FFFE004100'), '0000-00-00 00:00:00.000000'),
         (1, 'b', 'line1\nline2\r\nline3', 0, -0.000000000000000001, 0, UNHEX(''), '2026-12-24 \
         10:15:30.123456'),
         (2, 'c', '👨‍👩‍👧‍👦🇹🇷 it''s \\\\ backslash', 7, NULL, 9007199254740993, NULL, NULL),
         (2, 'd', '=SUM(A1)', -100, 1.500000000000000000, 1, UNHEX('DEADBEEF'), '2020-01-01 \
         00:00:00.000000'),
         (3, 'e', NULL, NULL, NULL, 2, NULL, NULL)",
    )
    .await
    .unwrap();
    drop(c);

    let snap_init = snapshot_table(db, "exp_t").await;

    // SQL export, TRUNCATE and import must give back the same bytes
    let sql_dump = collect_export(
        &session,
        &ExportRequest {
            db: db.to_string(),
            name: "exp_t".to_string(),
            format: "sql".to_string(),
            columns: vec![],
            filters: vec![],
            match_mode: "and".to_string(),
            raw_where: None,
            sort: vec![],
            keys: vec![],
            escape_formulas: false,
            query_id: None,
        },
    )
    .await;

    exec_raw(db, "TRUNCATE TABLE exp_t").await;
    assert!(snapshot_table(db, "exp_t").await.is_empty());

    let mut c2 = raw_conn(Some(db)).await;
    c2.query_drop("SET SESSION sql_mode = ''").await.unwrap();
    for stmt in split_statements(&sql_dump) {
        c2.query_drop(&stmt)
            .await
            .unwrap_or_else(|e| panic!("re-importing exported SQL failed:\n{stmt}\nerr: {e}"));
    }
    drop(c2);

    assert_eq!(
        snapshot_table(db, "exp_t").await,
        snap_init,
        "re-imported SQL export must match original table byte-for-byte"
    );

    // CSV export (quotes, newlines, emoji, NULL, formula escaping vs negative numbers)
    let csv_plain = collect_export(
        &session,
        &ExportRequest {
            db: db.to_string(),
            name: "exp_t".to_string(),
            format: "csv".to_string(),
            columns: vec![],
            filters: vec![],
            match_mode: "and".to_string(),
            raw_where: None,
            sort: vec![],
            keys: vec![],
            escape_formulas: false,
            query_id: None,
        },
    )
    .await;
    let parsed = parse_csv(&csv_plain);
    assert_eq!(parsed.len(), 6, "1 header + 5 rows expected in CSV");
    assert_eq!(
        parsed[0],
        vec!["k1", "k2", "txt", "num", "dec_v", "big", "bin", "dt"]
    );
    assert_eq!(parsed[1][2], "hello, \"world\"");
    assert_eq!(parsed[1][3], "-42");
    assert_eq!(parsed[1][4], "12345678901234567890.123456789012345678");
    assert_eq!(parsed[1][5], "18446744073709551615");
    assert_eq!(parsed[1][6], "00fffe004100");
    assert_eq!(parsed[2][2], "line1\nline2\r\nline3");
    assert_eq!(parsed[3][2], "👨‍👩‍👧‍👦🇹🇷 it's \\ backslash");
    assert_eq!(parsed[4][2], "=SUM(A1)");
    assert_eq!(parsed[5][2], "");

    let csv_esc = collect_export(
        &session,
        &ExportRequest {
            db: db.to_string(),
            name: "exp_t".to_string(),
            format: "csv".to_string(),
            columns: vec![],
            filters: vec![],
            match_mode: "and".to_string(),
            raw_where: None,
            sort: vec![],
            keys: vec![],
            escape_formulas: true,
            query_id: None,
        },
    )
    .await;
    let parsed_esc = parse_csv(&csv_esc);
    assert_eq!(
        parsed_esc[4][2], "'=SUM(A1)",
        "formula text must be prefixed with '"
    );
    assert_eq!(
        parsed_esc[1][3], "-42",
        "negative number must NOT be prefixed with '"
    );
    assert_eq!(
        parsed_esc[4][3], "-100",
        "negative number must NOT be prefixed with '"
    );

    let _ = session.disconnect().await;
}
