mod common;

use common::{Api, Rng, exec_raw, raw_conn, reset_env};
use mysql_async::prelude::*;
use serde_json::{Value as JsonValue, json};
use std::collections::HashSet;
use whoopsql::db::query::{
    CountQueryRequest, FilterItem, RowsQueryRequest, SortItem, count_rows, query_rows,
};

const SEED: u64 = 0x5041_4B45_5431_5351;

fn id_from_row(row: &[serde_json::Value]) -> i64 {
    match &row[0] {
        serde_json::Value::Number(n) => n.as_i64().unwrap(),
        serde_json::Value::String(s) => s.parse().unwrap(),
        other => panic!("unexpected id value: {other:?}"),
    }
}

#[tokio::test]
async fn random_sort_and_filter_pages_visit_every_row_once() {
    println!("random_sort_and_filter_pages_visit_every_row_once seed = 0x{SEED:016x}");
    let db = "wtest_paging";
    let (session, _store) = reset_env(db).await;

    let mut c = raw_conn(Some(db)).await;
    c.query_drop("SET SESSION sql_mode = ''").await.unwrap();
    c.query_drop(
        "CREATE TABLE nav_t (
            id INT PRIMARY KEY,
            grp INT NULL,
            txt VARCHAR(64) COLLATE utf8mb4_unicode_ci NULL,
            fl DOUBLE NULL,
            dec_v DECIMAL(18,6) NULL,
            dt DATETIME(6) NULL
        ) ENGINE=InnoDB",
    )
    .await
    .unwrap();

    // NULLs, duplicates, case variants, trailing spaces, floats, decimals and zero dates
    let txts = [
        "NULL",
        "'alpha'",
        "'ALPHA'",
        "'Alpha'",
        "'beta'",
        "'BETA'",
        "'a'",
        "'a '",
        "''",
        "'👨‍👩‍👧‍👦'",
    ];
    let fls = [
        "NULL", "-1.5", "0.0", "1.5", "1.5", "1.000001", "1.000002", "100.25",
    ];
    let decs = [
        "NULL",
        "-10.000001",
        "0.000000",
        "10.000000",
        "10.000000",
        "123456789012.123456",
    ];
    let dts = [
        "NULL",
        "'0000-00-00 00:00:00.000000'",
        "'2026-06-01 12:00:00.123456'",
        "'2026-06-01 12:00:00.123456'",
        "'2026-06-01 12:00:00.123457'",
        "'2020-01-01 00:00:00.000000'",
    ];
    let grps = ["NULL", "1", "1", "2", "2", "3"];

    let mut rng = Rng(SEED);
    for id in 1..=48 {
        let sql = format!(
            "INSERT INTO nav_t VALUES ({id}, {}, {}, {}, {}, {})",
            grps[rng.range(grps.len())],
            txts[rng.range(txts.len())],
            fls[rng.range(fls.len())],
            decs[rng.range(decs.len())],
            dts[rng.range(dts.len())],
        );
        c.query_drop(sql).await.unwrap();
    }
    drop(c);

    let sort_cols = ["grp", "txt", "fl", "dec_v", "dt"];
    let mut scenarios: Vec<(Vec<SortItem>, Vec<FilterItem>, usize)> = Vec::new();

    // Systematic single-column ASC and DESC for every tricky data type
    for col in sort_cols {
        for dir in ["asc", "desc"] {
            scenarios.push((
                vec![SortItem {
                    column: col.to_string(),
                    dir: dir.to_string(),
                }],
                vec![],
                5,
            ));
        }
    }

    // Random multi-column sorts + filters with varying page sizes
    for _ in 0..12 {
        let c1 = sort_cols[rng.range(sort_cols.len())];
        let c2 = sort_cols[rng.range(sort_cols.len())];
        let d1 = if rng.range(2) == 0 { "asc" } else { "desc" };
        let d2 = if rng.range(2) == 0 { "asc" } else { "desc" };
        let mut sort = vec![SortItem {
            column: c1.to_string(),
            dir: d1.to_string(),
        }];
        if c2 != c1 {
            sort.push(SortItem {
                column: c2.to_string(),
                dir: d2.to_string(),
            });
        }
        let filters = match rng.range(4) {
            0 => vec![],
            1 => vec![FilterItem::Column {
                column: "grp".to_string(),
                op: "not_null".to_string(),
                value: json!(null),
            }],
            2 => vec![FilterItem::Column {
                column: "id".to_string(),
                op: "gte".to_string(),
                value: json!(10),
            }],
            _ => vec![FilterItem::Column {
                column: "txt".to_string(),
                op: "contains".to_string(),
                value: json!("a"),
            }],
        };
        let page_size = [3, 4, 7, 11][rng.range(4)];
        scenarios.push((sort, filters, page_size));
    }

    for (idx, (sort, filters, limit)) in scenarios.into_iter().enumerate() {
        let cnt = count_rows(
            &session,
            &CountQueryRequest {
                db: db.to_string(),
                name: "nav_t".to_string(),
                filters: filters.clone(),
                match_mode: "and".to_string(),
                raw_where: None,
                query_id: None,
            },
        )
        .await
        .unwrap()
        .count as usize;

        // Forward walk using `after`
        let mut fwd_ids = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let resp = query_rows(
                &session,
                &RowsQueryRequest {
                    db: db.to_string(),
                    name: "nav_t".to_string(),
                    filters: filters.clone(),
                    match_mode: "and".to_string(),
                    raw_where: None,
                    sort: sort.clone(),
                    limit: Some(limit),
                    page: None,
                    after: after.clone(),
                    before: None,
                    last: false,
                    query_id: None,
                },
            )
            .await
            .unwrap_or_else(|e| panic!("forward walk failed at scenario {idx}: {e}"));

            for r in &resp.rows {
                fwd_ids.push(id_from_row(r));
            }
            if !resp.has_more {
                break;
            }
            after = resp.next.clone();
            assert!(after.is_some(), "hasMore=true must provide next cursor");
            assert!(
                fwd_ids.len() <= cnt + limit,
                "infinite forward loop at scenario {idx}"
            );
        }

        let fwd_unique: HashSet<i64> = fwd_ids.iter().copied().collect();
        assert_eq!(
            fwd_ids.len(),
            cnt,
            "forward walk row count mismatch at scenario {idx} sort={sort:?} filters={filters:?}"
        );
        assert_eq!(
            fwd_unique.len(),
            cnt,
            "forward walk duplicate/missing rows at scenario {idx} sort={sort:?}"
        );

        // Backward walk starting from `last: true` then `before`
        let mut bwd_pages: Vec<Vec<i64>> = Vec::new();
        let mut before: Option<String> = None;
        let mut first_call = true;
        loop {
            let resp = query_rows(
                &session,
                &RowsQueryRequest {
                    db: db.to_string(),
                    name: "nav_t".to_string(),
                    filters: filters.clone(),
                    match_mode: "and".to_string(),
                    raw_where: None,
                    sort: sort.clone(),
                    limit: Some(limit),
                    page: None,
                    after: None,
                    before: before.clone(),
                    last: first_call,
                    query_id: None,
                },
            )
            .await
            .unwrap_or_else(|e| panic!("backward walk failed at scenario {idx}: {e}"));
            first_call = false;

            let page_ids: Vec<i64> = resp.rows.iter().map(|r| id_from_row(r)).collect();
            bwd_pages.push(page_ids);

            if !resp.has_prev {
                break;
            }
            before = resp.prev.clone();
            assert!(before.is_some(), "hasPrev=true must provide prev cursor");
            assert!(
                bwd_pages.len() <= cnt + 2,
                "infinite backward loop at scenario {idx}"
            );
        }

        bwd_pages.reverse();
        let bwd_ids: Vec<i64> = bwd_pages.into_iter().flatten().collect();
        assert_eq!(
            bwd_ids, fwd_ids,
            "backward walk must visit every row in exact same order as forward walk at scenario \
             {idx} sort={sort:?} filters={filters:?}"
        );
    }

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn like_is_escaped_and_raw_where_injection_is_rejected() {
    let db = "wtest_like";
    let (session, _store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE items (id INT PRIMARY KEY, label VARCHAR(64)) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO items VALUES
         (1, '100% legit'),
         (2, '1000 legit'),
         (3, 'foo_bar'),
         (4, 'fooXbar'),
         (5, 'path\\\\to\\\\file'),
         (6, 'pathtofile')",
    )
    .await;

    // LIKE escaping for %, _, \
    let like_cases = [
        ("contains", "100%", vec![1i64]),
        ("starts_with", "foo_bar", vec![3i64]),
        ("contains", "path\\to", vec![5i64]),
        ("ends_with", "\\file", vec![5i64]),
    ];
    for (op, val, expected_ids) in like_cases {
        let resp = query_rows(
            &session,
            &RowsQueryRequest {
                db: db.to_string(),
                name: "items".to_string(),
                filters: vec![FilterItem::Column {
                    column: "label".to_string(),
                    op: op.to_string(),
                    value: json!(val),
                }],
                match_mode: "and".to_string(),
                raw_where: None,
                sort: vec![],
                limit: Some(50),
                page: None,
                after: None,
                before: None,
                last: false,
                query_id: None,
            },
        )
        .await
        .unwrap();
        let got: Vec<i64> = resp.rows.iter().map(|r| id_from_row(r)).collect();
        assert_eq!(
            got, expected_ids,
            "LIKE escaping failed for op={op} val={val}"
        );
    }

    // rawWhere escape / injection attempts must all be rejected
    let malicious_raw_where = [
        "1=1; DROP TABLE items",
        "1=1) UNION SELECT 1, 'hacked'",
        "1=1 /*!50000 OR 1=1 */",
        "1=1 /*M!100300 OR 1=1 */",
        "1=1) INTO OUTFILE '/tmp/pwned'",
        "1=1) ORDER BY id LIMIT 1",
        "1=1) GROUP BY id HAVING 1=1",
        "1=1) FOR UPDATE",
        "id IN (SELECT 1 FROM _whoopsql.changes)",
        ") OR (1=1",
    ];
    for raw in malicious_raw_where {
        let res = query_rows(
            &session,
            &RowsQueryRequest {
                db: db.to_string(),
                name: "items".to_string(),
                filters: vec![],
                match_mode: "and".to_string(),
                raw_where: Some(raw.to_string()),
                sort: vec![],
                limit: Some(50),
                page: None,
                after: None,
                before: None,
                last: false,
                query_id: None,
            },
        )
        .await;
        assert!(res.is_err(), "malicious rawWhere must be rejected: `{raw}`");
    }

    // Legitimate rawWhere works
    let ok = query_rows(
        &session,
        &RowsQueryRequest {
            db: db.to_string(),
            name: "items".to_string(),
            filters: vec![],
            match_mode: "and".to_string(),
            raw_where: Some("id >= 5 AND label IS NOT NULL".to_string()),
            sort: vec![],
            limit: Some(50),
            page: None,
            after: None,
            before: None,
            last: false,
            query_id: None,
        },
    )
    .await
    .unwrap();
    let got: Vec<i64> = ok.rows.iter().map(|r| id_from_row(r)).collect();
    assert_eq!(got, vec![5, 6]);

    let _ = session.disconnect().await;
}

fn id_from_json(v: &JsonValue) -> i64 {
    v.as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| v.as_i64())
        .unwrap_or_else(|| panic!("expected id, got {v:?}"))
}

#[tokio::test]
async fn filter_groups_raw_parts_and_any_column_search() {
    let db = "wtest_filters";
    let (session, _store) = reset_env(db).await;

    exec_raw(
        db,
        "CREATE TABLE flt (
            id INT PRIMARY KEY,
            name VARCHAR(64) NOT NULL,
            tag VARCHAR(32) NULL,
            bin VARBINARY(16) NULL
        ) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        "INSERT INTO flt VALUES
         (1, 'a;b)', 'ok', UNHEX('00FF')),
         (2, 'alpha', 'findme', UNHEX('66696E646D65')),
         (3, 'findme_name', 'other', NULL),
         (4, 'beta', 'ok', NULL)",
    )
    .await;
    exec_raw(
        db,
        "CREATE FUNCTION sneaky_flt_write() RETURNS INT DETERMINISTIC MODIFIES SQL DATA
         BEGIN
             INSERT INTO flt VALUES (99, 'pwned', NULL, NULL);
             RETURN 1;
         END",
    )
    .await;

    // Raw parts joined with AND and OR find the same rows as their whereSql
    for (mode, expected) in [("and", vec![4i64]), ("or", vec![1i64, 4i64])] {
        let resp = query_rows(
            &session,
            &RowsQueryRequest {
                db: db.to_string(),
                name: "flt".to_string(),
                filters: vec![
                    FilterItem::Raw {
                        raw: "tag = 'ok'".to_string(),
                    },
                    FilterItem::Raw {
                        raw: "id >= 4".to_string(),
                    },
                ],
                match_mode: mode.to_string(),
                raw_where: None,
                sort: vec![],
                limit: Some(50),
                page: None,
                after: None,
                before: None,
                last: false,
                query_id: None,
            },
        )
        .await
        .unwrap();
        let got: Vec<i64> = resp.rows.iter().map(|r| id_from_json(&r[0])).collect();
        assert_eq!(got, expected, "multi-raw with match={mode}");

        let wsql = resp.where_sql.expect("whereSql should be present");
        let mut c = raw_conn(Some(db)).await;
        let direct: Vec<i64> = c
            .query(format!("SELECT id FROM flt WHERE {wsql} ORDER BY id"))
            .await
            .unwrap();
        assert_eq!(
            direct, got,
            "whereSql must return identical rows for match={mode}"
        );
    }

    // filterIndex points to the exact failing filter (index 1)
    let err_idx = query_rows(
        &session,
        &RowsQueryRequest {
            db: db.to_string(),
            name: "flt".to_string(),
            filters: vec![
                FilterItem::Raw {
                    raw: "id > 0".to_string(),
                },
                FilterItem::Column {
                    column: "no_such_col".to_string(),
                    op: "eq".to_string(),
                    value: json!("x"),
                },
            ],
            match_mode: "and".to_string(),
            raw_where: None,
            sort: vec![],
            limit: Some(50),
            page: None,
            after: None,
            before: None,
            last: false,
            query_id: None,
        },
    )
    .await
    .expect_err("invalid column at index 1 must error");
    assert_eq!(err_idx.to_payload().error.filter_index, Some(1));

    // Escape / comment / injection attempts in raw filter rejected with filterIndex=0
    for bad in [
        "1) OR (1",
        "1=1 -- trailing comment\n) OR (1=1",
        "1=1 /*!50000 OR 1=1 */",
        "1=1; DROP TABLE flt",
    ] {
        let res = query_rows(
            &session,
            &RowsQueryRequest {
                db: db.to_string(),
                name: "flt".to_string(),
                filters: vec![FilterItem::Raw {
                    raw: bad.to_string(),
                }],
                match_mode: "and".to_string(),
                raw_where: None,
                sort: vec![],
                limit: Some(50),
                page: None,
                after: None,
                before: None,
                last: false,
                query_id: None,
            },
        )
        .await;
        let err = res.expect_err(&format!("malicious raw filter must fail: {bad}"));
        assert_eq!(err.to_payload().error.filter_index, Some(0));
    }

    // A trailing comment is allowed but must not swallow the filter that follows it
    for raw in ["id > 0 # hash", "id > 0 -- dash"] {
        let resp = query_rows(
            &session,
            &RowsQueryRequest {
                db: db.to_string(),
                name: "flt".to_string(),
                filters: vec![
                    FilterItem::Raw {
                        raw: raw.to_string(),
                    },
                    FilterItem::Raw {
                        raw: "id = 1".to_string(),
                    },
                ],
                match_mode: "and".to_string(),
                raw_where: None,
                sort: vec![],
                limit: Some(50),
                page: None,
                after: None,
                before: None,
                last: false,
                query_id: None,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("trailing comment must be harmless: {raw}: {e}"));
        let got: Vec<i64> = resp.rows.iter().map(|r| id_from_json(&r[0])).collect();
        assert_eq!(got, vec![1], "comment swallowed the next filter: {raw}");
    }

    // A writing function in a raw filter is stopped by the READ ONLY transaction
    let err_fn = query_rows(
        &session,
        &RowsQueryRequest {
            db: db.to_string(),
            name: "flt".to_string(),
            filters: vec![FilterItem::Raw {
                raw: "id = sneaky_flt_write()".to_string(),
            }],
            match_mode: "and".to_string(),
            raw_where: None,
            sort: vec![],
            limit: Some(50),
            page: None,
            after: None,
            before: None,
            last: false,
            query_id: None,
        },
    )
    .await
    .expect_err("writing stored function in raw filter must be rejected by READ ONLY tx");
    assert_eq!(err_fn.code, "sql");
    assert_eq!(
        err_fn.to_payload().error.mysql_code,
        Some(1792),
        "must fail because the transaction is read only"
    );
    let mut fc = raw_conn(Some(db)).await;
    let pwned: Option<i64> = fc
        .query_first("SELECT COUNT(*) FROM flt WHERE id = 99")
        .await
        .unwrap();
    assert_eq!(pwned, Some(0), "stored function must not have written");

    // `*` any-column search matches text columns (id 2, 3) and skips binary
    let r_star = query_rows(
        &session,
        &RowsQueryRequest {
            db: db.to_string(),
            name: "flt".to_string(),
            filters: vec![FilterItem::Column {
                column: "*".to_string(),
                op: "contains".to_string(),
                value: json!("findme"),
            }],
            match_mode: "and".to_string(),
            raw_where: None,
            sort: vec![],
            limit: Some(50),
            page: None,
            after: None,
            before: None,
            last: false,
            query_id: None,
        },
    )
    .await
    .unwrap();
    let star_ids: Vec<i64> = r_star.rows.iter().map(|r| id_from_json(&r[0])).collect();
    assert_eq!(star_ids, vec![2, 3]);
    let star_wsql = r_star.where_sql.expect("whereSql for * filter");
    let mut c = raw_conn(Some(db)).await;
    let star_direct: Vec<i64> = c
        .query(format!("SELECT id FROM flt WHERE {star_wsql} ORDER BY id"))
        .await
        .unwrap();
    assert_eq!(star_direct, star_ids);

    let _ = session.disconnect().await;
}

#[tokio::test]
async fn semicolon_inside_quoted_value_is_one_expression() {
    let db = "wtest_semicolon";
    let (session, _store) = reset_env(db).await;
    exec_raw(
        db,
        "CREATE TABLE flt (id INT PRIMARY KEY, name VARCHAR(64) NOT NULL) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO flt VALUES (1, 'a;b)'), (2, 'alpha')").await;

    let ask = |raw: &str| RowsQueryRequest {
        db: db.to_string(),
        name: "flt".to_string(),
        filters: vec![FilterItem::Raw {
            raw: raw.to_string(),
        }],
        match_mode: "and".to_string(),
        raw_where: None,
        sort: vec![],
        limit: Some(50),
        page: None,
        after: None,
        before: None,
        last: false,
        query_id: None,
    };

    // A real separator stays refused, also when a quoted one comes first
    for bad in [
        "1=1;",
        "1=1; DROP TABLE flt",
        "name = 'a;b)'; DROP TABLE flt",
    ] {
        let err = query_rows(&session, &ask(bad))
            .await
            .expect_err(&format!("separator outside quotes must be refused: {bad}"));
        assert_eq!(err.code, "invalid_where", "{bad}");
    }

    for good in ["name = 'a;b)'", "name = \"a;b)\"", "name LIKE '%;%'"] {
        let resp = query_rows(&session, &ask(good))
            .await
            .unwrap_or_else(|e| panic!("semicolon inside a value must be accepted: {good}: {e}"));
        let got: Vec<i64> = resp.rows.iter().map(|r| id_from_json(&r[0])).collect();
        assert_eq!(got, vec![1], "{good}");
    }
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
async fn binary_key_pages_and_malformed_hex() {
    let db = "wtest_binary_keys";
    let (session, _) = reset_env(db).await;
    let _ = session.disconnect().await;
    exec_raw(
        db,
        "CREATE TABLE b (k BINARY(16) PRIMARY KEY, n INT, d VARBINARY(8)) ENGINE=InnoDB",
    )
    .await;
    // Bytes that are not valid UTF-8, so a lossy cursor would move
    for n in 1..=8 {
        exec_raw(
            db,
            &format!(
                "INSERT INTO b VALUES (UNHEX(CONCAT('{:02X}FFFE', REPEAT('80', 13))), {n}, NULL)",
                0x7c + n * 2
            ),
        )
        .await;
    }
    let api = Api::connect(db).await;

    let ask = |after: JsonValue| json!({"db": db, "name": "b", "limit": 3, "after": after});
    let mut after = JsonValue::Null;
    let mut pages = Vec::new();
    loop {
        let r = api.post("/api/rows", ask(after)).await;
        assert_eq!(r.status, 200, "{}", r.body);
        let r = r.json();
        pages.push(column(&r, "n"));
        after = r["next"].clone();
        if after.is_null() || pages.len() > 4 {
            break;
        }
    }
    assert_eq!(
        pages,
        vec![vec!["1", "2", "3"], vec!["4", "5", "6"], vec!["7", "8"]]
    );

    for bad in ["\u{e9}\u{e9}", "a\u{e9}b", "zz", "abc"] {
        let r = api.post("/api/rows", ask(json!(bad))).await;
        assert_eq!(r.status, 400, "cursor {bad}: {}", r.body);
        let r = api
            .post(
                "/api/edit/apply",
                json!({
                    "db": db, "name": "b", "withUndo": true, "accepted": true,
                    "inserts": [{"values": {"k": {"hex": bad}, "n": 99}}]
                }),
            )
            .await;
        assert_eq!(r.status, 400, "binary cell {bad}: {}", r.body);
    }
    assert_eq!(api.get("/api/session").await.status, 200);
}

#[tokio::test]
async fn where_sql_finds_the_same_rows() {
    let db = "wtest_where_sql";
    let (session, _) = reset_env(db).await;
    let _ = session.disconnect().await;
    exec_raw(
        db,
        "CREATE TABLE w (id INT PRIMARY KEY, s VARCHAR(40), f FLOAT, g INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(
        db,
        r"INSERT INTO w VALUES (1, 'why?', 0.1, 1), (2, 'it''s', 0.2, 1), (3, 'a\\b', 0.1, 2),
          (4, '50%', 1e30, 2), (5, 'plain', -2.5, 3)",
    )
    .await;
    let api = Api::connect(db).await;
    let col = |c: &str, op: &str, v: &str| json!({"column": c, "op": op, "value": v});

    let cases = vec![
        (json!([col("s", "eq", "why?")]), "and", None, vec![1]),
        (json!([col("s", "eq", "it's")]), "and", None, vec![2]),
        (json!([col("s", "eq", "a\\b")]), "and", None, vec![3]),
        (json!([col("s", "contains", "\\")]), "and", None, vec![3]),
        (json!([col("s", "contains", "%")]), "and", None, vec![4]),
        (
            json!([col("s", "contains", "?"), col("s", "contains", "'")]),
            "or",
            None,
            vec![1, 2],
        ),
        (json!([col("f", "eq", "0.1")]), "and", None, vec![1, 3]),
        (json!([col("f", "eq", "1e30")]), "and", None, vec![4]),
        (json!([col("f", "lt", "-2")]), "and", None, vec![5]),
        // rawWhere must narrow the whole OR group, not only its last part
        (
            json!([col("g", "eq", "1"), col("g", "eq", "2")]),
            "or",
            Some("id > 1"),
            vec![2, 3, 4],
        ),
        (
            json!([{"raw": "g = 1 -- note"}, col("g", "eq", "3")]),
            "or",
            Some("id > 1 # note"),
            vec![2, 5],
        ),
        (
            json!([{"raw": "s = 'why?'"}, col("s", "eq", "a\\b")]),
            "or",
            None,
            vec![1, 3],
        ),
    ];
    let mut c = raw_conn(Some(db)).await;
    for (filters, mode, raw, want) in cases {
        let label = format!("{filters} {mode} {raw:?}");
        let body =
            json!({"db": db, "name": "w", "filters": filters, "match": mode, "rawWhere": raw});
        let r = api.post("/api/rows", body.clone()).await;
        assert_eq!(r.status, 200, "{label}: {}", r.body);
        let r = r.json();
        let want_text: Vec<String> = want.iter().map(ToString::to_string).collect();
        assert_eq!(column(&r, "id"), want_text, "{label}");

        let shown = r["whereSql"].as_str().unwrap();
        let direct: Vec<i64> = c
            .query(format!("SELECT id FROM w WHERE {shown}\nORDER BY id"))
            .await
            .unwrap_or_else(|e| panic!("{label}: whereSql does not run: {shown}: {e}"));
        assert_eq!(direct, want, "{label}: whereSql {shown}");

        let n = api.post("/api/count", body.clone()).await.json();
        assert_eq!(n["count"], json!(want.len()), "{label}");
        let mut export = body;
        export["format"] = json!("csv");
        export["columns"] = json!(["id"]);
        let csv = api.post("/api/export", export).await;
        assert_eq!(csv.status, 200, "{label}: {}", csv.body);
        let ids: Vec<&str> = csv
            .body
            .lines()
            .map(|l| l.trim().trim_matches('"'))
            .skip(1)
            .collect();
        assert_eq!(ids, want_text, "{label}: export {}", csv.body);
    }
}
