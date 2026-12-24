use crate::db::meta::sql_mode_blocks_parsing;
use crate::db::quote_ident;
use crate::error::{AppError, Result};
use crate::policy::SIDE_DB;
use serde::Serialize;
use sqlparser::ast::{
    AssignmentTarget, Expr, FromTable, Function, FunctionArg, FunctionArgExpr, FunctionArguments,
    Ident, ObjectName, ObjectNamePart, ObjectType, OrderByExpr, Query, SetExpr, Statement,
    TableFactor, TableWithJoins, UnaryOperator,
};
use sqlparser::dialect::MySqlDialect;
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError, ParserOptions};
use sqlparser::tokenizer::{Token, Tokenizer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StatementKind {
    Read,
    Update,
    Delete,
    DropTable,
    Truncate,
    Other,
}

#[derive(Debug, Clone)]
pub struct GuardedStatement {
    pub original_sql: String,
    pub kind: StatementKind,
    pub target_db: Option<String>,
    pub target_table: Option<String>,
    pub no_where: bool,
    pub set_columns: Vec<String>,
    pub where_sql: Option<String>,
    pub order_by_sql: Option<String>,
    pub order_by_columns: Vec<String>,
    pub limit_sql: Option<String>,
    /// Quoted alias of the target table, needed because WHERE may refer to it.
    pub alias_sql: Option<String>,
    pub pre_reason: Option<&'static str>,
    pub targets_side_db: bool,
}

impl GuardedStatement {
    /// FROM target for queries that reuse the user's WHERE.
    pub fn from_sql(&self, table_fq: &str) -> String {
        match self.alias_sql.as_deref() {
            Some(alias) => format!("{table_fq} AS {alias}"),
            None => table_fq.to_string(),
        }
    }
}

/// Splits input SQL into individual statements while preserving exact original slices.
pub fn split_statements(input: &str) -> Vec<String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        match b {
            b'\'' | b'"' | b'`' => {
                let quote = b;
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' && quote != b'`' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        if i + 1 < len && bytes[i + 1] == quote {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'#' => {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'-' if i + 2 < len
                && bytes[i + 1] == b'-'
                && is_mysql_dash_comment_ws(bytes[i + 2]) =>
            {
                i += 3;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                if i + 1 < len {
                    i += 2;
                }
            }
            b';' => {
                let slice = input[start..i].trim();
                if !slice.is_empty() {
                    out.push(slice.to_string());
                }
                i += 1;
                start = i;
            }
            _ => {
                i += 1;
            }
        }
    }

    let tail = input[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }

    out
}

fn is_mysql_dash_comment_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// Classifies and validates a single SQL statement under the current session sql_mode.
pub fn inspect_statement(
    raw_sql: &str,
    default_db: Option<&str>,
    sql_mode: &str,
) -> Result<GuardedStatement> {
    let trimmed = raw_sql.trim();
    if trimmed.is_empty() {
        return Err(AppError::bad_request("empty_sql", "SQL statement is empty"));
    }

    if is_rejected_session_command_tokens(trimmed) {
        return Err(AppError::bad_request(
            "session_command",
            "Session-scoped commands are not allowed because each command runs standalone",
        ));
    }

    if sql_mode_blocks_parsing(sql_mode) {
        let targets_side = raw_mentions_side_db(trimmed, default_db);
        if targets_side && !looks_like_plain_read(trimmed) {
            return Err(AppError::forbidden(
                "protected_database",
                "Direct writes to _whoopsql are not allowed",
            ));
        }
        return Ok(other_statement(trimmed, Some("sql_mode"), targets_side));
    }

    // Conditional comments can execute hidden SQL on specific server versions
    if trimmed.contains("/*!") || trimmed.contains("/*M!") || trimmed.contains("/*m!") {
        let targets_side = raw_mentions_side_db(trimmed, default_db);
        if targets_side {
            return Err(AppError::forbidden(
                "protected_database",
                "Direct writes to _whoopsql are not allowed",
            ));
        }
        return Ok(other_statement(trimmed, Some("unsupported"), targets_side));
    }

    // MariaDB ANALYZE DML actually executes the inner statement
    if first_keyword_is(trimmed, Keyword::ANALYZE) {
        let targets_side = raw_mentions_side_db(trimmed, default_db);
        if targets_side {
            return Err(AppError::forbidden(
                "protected_database",
                "Direct writes to _whoopsql are not allowed",
            ));
        }
        return Ok(other_statement(trimmed, Some("unsupported"), targets_side));
    }

    let dialect = MySqlDialect {};
    let parsed = match parse_verbatim(&dialect, trimmed) {
        Ok(mut stmts) if stmts.len() == 1 => {
            let Some(stmt) = stmts.pop() else {
                return Ok(other_statement(trimmed, Some("unsupported"), false));
            };
            stmt
        }
        _ => {
            let targets_side = raw_mentions_side_db(trimmed, default_db);
            if targets_side && !looks_like_plain_read(trimmed) {
                return Err(AppError::forbidden(
                    "protected_database",
                    "Direct writes to _whoopsql are not allowed",
                ));
            }
            return Ok(other_statement(trimmed, Some("unsupported"), targets_side));
        }
    };

    if is_session_statement(&parsed) {
        return Err(AppError::bad_request(
            "session_command",
            "Session-scoped commands are not allowed because each command runs standalone",
        ));
    }

    let guarded = classify_ast(trimmed, &parsed, default_db);

    if guarded.kind != StatementKind::Read && guarded.targets_side_db {
        return Err(AppError::forbidden(
            "protected_database",
            "Direct writes to _whoopsql are not allowed",
        ));
    }

    Ok(guarded)
}

/// Parses with literals kept verbatim, because the backup SELECT is rebuilt from this AST
/// and an unescaped 'C:\\new' would be rendered as a different string.
fn parse_verbatim(
    dialect: &MySqlDialect,
    sql: &str,
) -> std::result::Result<Vec<Statement>, ParserError> {
    Parser::new(dialect)
        .with_options(ParserOptions::new().with_unescape(false))
        .try_with_sql(sql)?
        .parse_statements()
}

/// Validates a user-supplied raw WHERE expression as a single read-safe expression.
pub fn validate_raw_where(
    raw_where: &str,
    default_db: Option<&str>,
    sql_mode: &str,
) -> Result<String> {
    let trimmed = raw_where.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }

    if sql_mode_blocks_parsing(sql_mode) {
        return Err(AppError::bad_request(
            "sql_mode",
            "Server SQL mode prevents safe parsing of rawWhere",
        ));
    }

    if trimmed.contains("/*!") || trimmed.contains("/*M!") || trimmed.contains("/*m!") {
        return Err(AppError::bad_request(
            "invalid_where",
            "Conditional comments are not allowed in rawWhere",
        ));
    }

    if raw_mentions_side_db(trimmed, default_db) {
        return Err(AppError::forbidden(
            "protected_database",
            "References to _whoopsql are not allowed in rawWhere",
        ));
    }

    let parts = split_statements(trimmed);
    if parts.len() != 1 {
        return Err(AppError::bad_request(
            "invalid_where",
            "rawWhere must be a single expression",
        ));
    }

    // Verify balanced parentheses at the token level to block '1) OR (1' breakouts
    let dialect = MySqlDialect {};
    let tokens = Tokenizer::new(&dialect, trimmed)
        .tokenize()
        .map_err(|_| AppError::bad_request("invalid_where", "rawWhere has invalid SQL syntax"))?;
    let mut paren_depth: i32 = 0;
    for tok in &tokens {
        match tok {
            Token::SemiColon => {
                return Err(AppError::bad_request(
                    "invalid_where",
                    "rawWhere must be a single expression",
                ));
            }
            Token::LParen => paren_depth += 1,
            Token::RParen => {
                paren_depth -= 1;
                if paren_depth < 0 {
                    return Err(AppError::bad_request(
                        "invalid_where",
                        "Unbalanced parentheses in rawWhere",
                    ));
                }
            }
            _ => {}
        }
    }
    if paren_depth != 0 {
        return Err(AppError::bad_request(
            "invalid_where",
            "Unbalanced parentheses in rawWhere",
        ));
    }

    // Put a newline before the closing paren so trailing line comments cannot swallow it
    let wrapped = format!("SELECT 1 FROM `_whoopsql_dummy` WHERE (\n{trimmed}\n)");
    let parsed = Parser::parse_sql(&dialect, &wrapped).map_err(|_| {
        AppError::bad_request("invalid_where", "rawWhere is not a valid SQL expression")
    })?;

    if parsed.len() != 1 {
        return Err(AppError::bad_request(
            "invalid_where",
            "rawWhere must be a single expression",
        ));
    }

    let Statement::Query(q) = &parsed[0] else {
        return Err(AppError::bad_request(
            "invalid_where",
            "rawWhere must be a single expression",
        ));
    };

    if q.with.is_some() || q.order_by.is_some() || q.limit_clause.is_some() || !q.locks.is_empty() {
        return Err(AppError::bad_request(
            "invalid_where",
            "rawWhere cannot contain ORDER BY, LIMIT, or locking clauses",
        ));
    }

    let SetExpr::Select(sel) = q.body.as_ref() else {
        return Err(AppError::bad_request(
            "invalid_where",
            "rawWhere must be a single expression",
        ));
    };

    // Selection must remain a single Nested node so nothing escaped the outer parentheses
    if sel.into.is_some()
        || sel.having.is_some()
        || !matches!(sel.selection.as_ref(), Some(Expr::Nested(_)))
        || !matches!(&sel.group_by, sqlparser::ast::GroupByExpr::Expressions(v, _) if v.is_empty())
    {
        return Err(AppError::bad_request(
            "invalid_where",
            "rawWhere must be a single filter expression",
        ));
    }

    Ok(trimmed.to_string())
}

fn other_statement(
    raw_sql: &str,
    reason: Option<&'static str>,
    targets_side_db: bool,
) -> GuardedStatement {
    GuardedStatement {
        original_sql: raw_sql.to_string(),
        kind: StatementKind::Other,
        target_db: None,
        target_table: None,
        no_where: false,
        set_columns: Vec::new(),
        where_sql: None,
        order_by_sql: None,
        order_by_columns: Vec::new(),
        limit_sql: None,
        alias_sql: None,
        pre_reason: reason,
        targets_side_db,
    }
}

fn is_session_statement(stmt: &Statement) -> bool {
    match stmt {
        Statement::StartTransaction { .. }
        | Statement::Commit { .. }
        | Statement::Rollback { .. }
        | Statement::Savepoint { .. }
        | Statement::ReleaseSavepoint { .. }
        | Statement::Set(_)
        | Statement::Use(_)
        | Statement::LockTables { .. }
        | Statement::UnlockTables => true,
        Statement::CreateTable(ct) if ct.temporary => true,
        _ => false,
    }
}

fn significant_tokens(sql: &str) -> Vec<Token> {
    let dialect = MySqlDialect {};
    let Ok(tokens) = Tokenizer::new(&dialect, sql).tokenize() else {
        return Vec::new();
    };
    tokens
        .into_iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .collect()
}

fn first_keyword_is(sql: &str, kw: Keyword) -> bool {
    matches!(
        significant_tokens(sql).first(),
        Some(Token::Word(w)) if w.keyword == kw
    )
}

fn is_rejected_session_command_tokens(sql: &str) -> bool {
    let toks = significant_tokens(sql);
    let Some(Token::Word(first)) = toks.first() else {
        return false;
    };
    if matches!(
        first.keyword,
        Keyword::BEGIN
            | Keyword::COMMIT
            | Keyword::ROLLBACK
            | Keyword::SAVEPOINT
            | Keyword::SET
            | Keyword::USE
            | Keyword::LOCK
            | Keyword::UNLOCK
    ) {
        return true;
    }
    if first.keyword == Keyword::START
        && matches!(toks.get(1), Some(Token::Word(w)) if w.keyword == Keyword::TRANSACTION)
    {
        return true;
    }
    if first.keyword == Keyword::CREATE
        && matches!(toks.get(1), Some(Token::Word(w)) if w.keyword == Keyword::TEMPORARY)
    {
        return true;
    }
    false
}

fn classify_ast(raw_sql: &str, stmt: &Statement, default_db: Option<&str>) -> GuardedStatement {
    match stmt {
        Statement::Query(q) => classify_query(raw_sql, q, default_db),
        Statement::ShowTables { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowCreate { .. }
        | Statement::ShowDatabases { .. }
        | Statement::ShowStatus { .. }
        | Statement::ShowVariables { .. }
        | Statement::ShowCollation { .. }
        | Statement::ShowFunctions { .. }
        | Statement::ShowVariable { .. } => GuardedStatement {
            original_sql: raw_sql.to_string(),
            kind: StatementKind::Read,
            target_db: None,
            target_table: None,
            no_where: false,
            set_columns: Vec::new(),
            where_sql: None,
            order_by_sql: None,
            order_by_columns: Vec::new(),
            limit_sql: None,
            alias_sql: None,
            pre_reason: None,
            targets_side_db: false,
        },
        Statement::Explain { analyze, .. } => {
            if *analyze {
                let targets_side = raw_mentions_side_db(raw_sql, default_db);
                other_statement(raw_sql, Some("unsupported"), targets_side)
            } else {
                GuardedStatement {
                    original_sql: raw_sql.to_string(),
                    kind: StatementKind::Read,
                    target_db: None,
                    target_table: None,
                    no_where: false,
                    set_columns: Vec::new(),
                    where_sql: None,
                    order_by_sql: None,
                    order_by_columns: Vec::new(),
                    limit_sql: None,
                    alias_sql: None,
                    pre_reason: None,
                    targets_side_db: false,
                }
            }
        }
        Statement::ExplainTable { .. } => GuardedStatement {
            original_sql: raw_sql.to_string(),
            kind: StatementKind::Read,
            target_db: None,
            target_table: None,
            no_where: false,
            set_columns: Vec::new(),
            where_sql: None,
            order_by_sql: None,
            order_by_columns: Vec::new(),
            limit_sql: None,
            alias_sql: None,
            pre_reason: None,
            targets_side_db: false,
        },
        Statement::Update(upd) => classify_update(raw_sql, upd, default_db),
        Statement::Delete(del) => classify_delete(raw_sql, del, default_db),
        // Undo renames the real table, but this statement may only touch a temporary one
        Statement::Drop {
            temporary: true, ..
        } => {
            let targets_side = raw_mentions_side_db(raw_sql, default_db);
            other_statement(raw_sql, Some("unsupported"), targets_side)
        }
        Statement::Drop {
            object_type, names, ..
        } => classify_drop(raw_sql, *object_type, names, default_db),
        // MySQL rejects this syntax, while our rename would empty the whole table
        Statement::Truncate(trunc) if trunc.partitions.is_some() => {
            let targets_side = raw_mentions_side_db(raw_sql, default_db);
            other_statement(raw_sql, Some("unsupported"), targets_side)
        }
        Statement::Truncate(trunc) => classify_truncate(raw_sql, &trunc.table_names, default_db),
        _ => {
            let targets_side = raw_mentions_side_db(raw_sql, default_db);
            other_statement(raw_sql, Some("unsupported"), targets_side)
        }
    }
}

fn classify_query(raw_sql: &str, query: &Query, default_db: Option<&str>) -> GuardedStatement {
    // Allowlist only pure read trees across CTEs and nested SetExpr nodes
    if !is_pure_read_query(query) {
        let targets_side =
            query_writes_side_db(query, default_db) || raw_mentions_side_db(raw_sql, default_db);
        return other_statement(raw_sql, Some("unsupported"), targets_side);
    }

    GuardedStatement {
        original_sql: raw_sql.to_string(),
        kind: StatementKind::Read,
        target_db: None,
        target_table: None,
        no_where: false,
        set_columns: Vec::new(),
        where_sql: None,
        order_by_sql: None,
        order_by_columns: Vec::new(),
        limit_sql: None,
        alias_sql: None,
        pre_reason: None,
        targets_side_db: false,
    }
}

fn is_pure_read_query(query: &Query) -> bool {
    if let Some(with) = query.with.as_ref() {
        for cte in &with.cte_tables {
            if !is_pure_read_query(&cte.query) {
                return false;
            }
        }
    }
    is_pure_read_set_expr(query.body.as_ref())
}

fn is_pure_read_set_expr(expr: &SetExpr) -> bool {
    match expr {
        SetExpr::Select(sel) => sel.into.is_none(),
        SetExpr::Values(_) | SetExpr::Table(_) => true,
        SetExpr::Query(inner) => is_pure_read_query(inner),
        SetExpr::SetOperation { left, right, .. } => {
            is_pure_read_set_expr(left) && is_pure_read_set_expr(right)
        }
        _ => false,
    }
}

fn query_writes_side_db(query: &Query, default_db: Option<&str>) -> bool {
    if let Some(with) = query.with.as_ref() {
        for cte in &with.cte_tables {
            if query_writes_side_db(&cte.query, default_db) {
                return true;
            }
        }
    }
    set_expr_writes_side_db(query.body.as_ref(), default_db)
}

fn set_expr_writes_side_db(expr: &SetExpr, default_db: Option<&str>) -> bool {
    match expr {
        SetExpr::Select(sel) => {
            if let Some(into) = sel.into.as_ref()
                && (is_side_db(default_db)
                    || into.to_string().to_ascii_lowercase().contains(SIDE_DB))
            {
                return true;
            }
            false
        }
        SetExpr::Query(inner) => query_writes_side_db(inner, default_db),
        SetExpr::SetOperation { left, right, .. } => {
            set_expr_writes_side_db(left, default_db) || set_expr_writes_side_db(right, default_db)
        }
        SetExpr::Insert(stmt)
        | SetExpr::Update(stmt)
        | SetExpr::Delete(stmt)
        | SetExpr::Merge(stmt) => statement_targets_side_db(stmt, default_db),
        _ => is_side_db(default_db),
    }
}

fn statement_targets_side_db(stmt: &Statement, default_db: Option<&str>) -> bool {
    match stmt {
        Statement::Update(upd) => {
            let (db, _, _) = extract_table_factor(&upd.table.relation, default_db);
            is_side_db(db.as_deref())
        }
        Statement::Delete(del) => {
            let from_tables: &[TableWithJoins] = match &del.from {
                FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t) => t.as_slice(),
            };
            from_tables.iter().any(|twj| {
                let (db, _, _) = extract_table_factor(&twj.relation, default_db);
                is_side_db(db.as_deref())
            }) || del.tables.iter().any(|n| {
                let (db, _) = split_object_name(n, default_db);
                is_side_db(db.as_deref())
            })
        }
        Statement::Insert(ins) => {
            if let sqlparser::ast::TableObject::TableName(name) = &ins.table {
                let (db, _) = split_object_name(name, default_db);
                if is_side_db(db.as_deref()) {
                    return true;
                }
            }
            false
        }
        _ => is_side_db(default_db),
    }
}

fn classify_update(
    raw_sql: &str,
    upd: &sqlparser::ast::Update,
    default_db: Option<&str>,
) -> GuardedStatement {
    let (target_db, target_table, has_partitions) =
        extract_table_factor(&upd.table.relation, default_db);
    let targets_side =
        is_side_db(target_db.as_deref()) || raw_mentions_side_db(raw_sql, default_db);
    let no_where = upd.selection.is_none();
    let alias_sql = table_alias(&upd.table.relation);

    let mut pre_reason: Option<&'static str> = None;

    if first_keyword_is(raw_sql, Keyword::WITH) {
        pre_reason = Some("unsupported");
    } else if has_ignore_token(raw_sql, Keyword::UPDATE) {
        pre_reason = Some("ignore");
    } else if !upd.table.joins.is_empty() || upd.from.is_some() {
        pre_reason = Some("multi_table");
    } else if has_partitions || upd.returning.is_some() {
        pre_reason = Some("unsupported");
    }

    let mut set_columns = Vec::new();
    for a in &upd.assignments {
        match &a.target {
            AssignmentTarget::ColumnName(name) => {
                if let Some(col) = name.0.last().and_then(part_ident) {
                    set_columns.push(col);
                }
            }
            AssignmentTarget::Tuple(names) => {
                for n in names {
                    if let Some(col) = n.0.last().and_then(part_ident) {
                        set_columns.push(col);
                    }
                }
            }
        }
        if pre_reason.is_none()
            && let Err(reason) = validate_expr(&a.value, true)
        {
            pre_reason = Some(reason);
        }
    }

    let where_sql = upd.selection.as_ref().map(ToString::to_string);
    if pre_reason.is_none()
        && let Some(expr) = upd.selection.as_ref()
        && let Err(reason) = validate_expr(expr, false)
    {
        pre_reason = Some(reason);
    }

    let mut order_by_columns = Vec::new();
    let mut order_by_parts = Vec::new();
    for expr in &upd.order_by {
        if pre_reason.is_none()
            && let Err(reason) = validate_expr(&expr.expr, false)
        {
            pre_reason = Some(reason);
        }
        if let Some(col) = extract_simple_column(&expr.expr) {
            order_by_columns.push(col);
        }
        order_by_parts.push(format_order_by_expr(expr));
    }
    let order_by_sql = if order_by_parts.is_empty() {
        None
    } else {
        Some(order_by_parts.join(", "))
    };

    let limit_sql = upd.limit.as_ref().map(ToString::to_string);
    if pre_reason.is_none()
        && let Some(lim) = upd.limit.as_ref()
    {
        if let Err(reason) = validate_expr(lim, false) {
            pre_reason = Some(reason);
        } else if order_by_columns.is_empty() {
            pre_reason = Some("limit_without_order");
        }
    }

    GuardedStatement {
        original_sql: raw_sql.to_string(),
        kind: StatementKind::Update,
        target_db,
        target_table,
        no_where,
        set_columns,
        where_sql,
        order_by_sql,
        order_by_columns,
        limit_sql,
        alias_sql,
        pre_reason,
        targets_side_db: targets_side,
    }
}

fn classify_delete(
    raw_sql: &str,
    del: &sqlparser::ast::Delete,
    default_db: Option<&str>,
) -> GuardedStatement {
    let from_tables: &[TableWithJoins] = match &del.from {
        FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t) => t.as_slice(),
    };

    let (target_db, target_table, has_partitions) = if let Some(first) = from_tables.first() {
        extract_table_factor(&first.relation, default_db)
    } else {
        (default_db.map(ToString::to_string), None, false)
    };

    let targets_side =
        is_side_db(target_db.as_deref()) || raw_mentions_side_db(raw_sql, default_db);
    let no_where = del.selection.is_none();
    let alias_sql = from_tables.first().and_then(|t| table_alias(&t.relation));

    let mut pre_reason: Option<&'static str> = None;

    if first_keyword_is(raw_sql, Keyword::WITH) {
        pre_reason = Some("unsupported");
    } else if has_ignore_token(raw_sql, Keyword::DELETE) {
        pre_reason = Some("ignore");
    } else if from_tables.len() != 1
        || !from_tables[0].joins.is_empty()
        || del.using.is_some()
        || del.tables.len() > 1
    {
        pre_reason = Some("multi_table");
    } else if has_partitions || del.returning.is_some() {
        pre_reason = Some("unsupported");
    }

    let where_sql = del.selection.as_ref().map(ToString::to_string);
    if pre_reason.is_none()
        && let Some(expr) = del.selection.as_ref()
        && let Err(reason) = validate_expr(expr, false)
    {
        pre_reason = Some(reason);
    }

    let mut order_by_columns = Vec::new();
    let mut order_by_parts = Vec::new();
    for ob in &del.order_by {
        if pre_reason.is_none()
            && let Err(reason) = validate_expr(&ob.expr, false)
        {
            pre_reason = Some(reason);
        }
        if let Some(col) = extract_simple_column(&ob.expr) {
            order_by_columns.push(col);
        }
        order_by_parts.push(format_order_by_expr(ob));
    }

    let order_by_sql = if order_by_parts.is_empty() {
        None
    } else {
        Some(order_by_parts.join(", "))
    };

    let limit_sql = del.limit.as_ref().map(ToString::to_string);
    if pre_reason.is_none()
        && let Some(lim) = del.limit.as_ref()
    {
        if let Err(reason) = validate_expr(lim, false) {
            pre_reason = Some(reason);
        } else if del.order_by.is_empty() {
            pre_reason = Some("limit_without_order");
        }
    }

    GuardedStatement {
        original_sql: raw_sql.to_string(),
        kind: StatementKind::Delete,
        target_db,
        target_table,
        no_where,
        set_columns: Vec::new(),
        where_sql,
        order_by_sql,
        order_by_columns,
        limit_sql,
        alias_sql,
        pre_reason,
        targets_side_db: targets_side,
    }
}

fn classify_drop(
    raw_sql: &str,
    object_type: ObjectType,
    names: &[ObjectName],
    default_db: Option<&str>,
) -> GuardedStatement {
    if object_type != ObjectType::Table {
        let targets_side = raw_mentions_side_db(raw_sql, default_db);
        return other_statement(raw_sql, Some("unsupported"), targets_side);
    }

    let mut targets_side = false;
    for name in names {
        let (db, _) = split_object_name(name, default_db);
        if is_side_db(db.as_deref()) {
            targets_side = true;
        }
    }

    if names.len() != 1 {
        return GuardedStatement {
            original_sql: raw_sql.to_string(),
            kind: StatementKind::DropTable,
            target_db: None,
            target_table: None,
            no_where: false,
            set_columns: Vec::new(),
            where_sql: None,
            order_by_sql: None,
            order_by_columns: Vec::new(),
            limit_sql: None,
            alias_sql: None,
            pre_reason: Some("multi_table"),
            targets_side_db: targets_side,
        };
    }

    let (target_db, target_table) = split_object_name(&names[0], default_db);
    GuardedStatement {
        original_sql: raw_sql.to_string(),
        kind: StatementKind::DropTable,
        target_db,
        target_table,
        no_where: false,
        set_columns: Vec::new(),
        where_sql: None,
        order_by_sql: None,
        order_by_columns: Vec::new(),
        limit_sql: None,
        alias_sql: None,
        pre_reason: None,
        targets_side_db: targets_side,
    }
}

fn classify_truncate(
    raw_sql: &str,
    table_names: &[sqlparser::ast::TruncateTableTarget],
    default_db: Option<&str>,
) -> GuardedStatement {
    let mut targets_side = false;
    for t in table_names {
        let (db, _) = split_object_name(&t.name, default_db);
        if is_side_db(db.as_deref()) {
            targets_side = true;
        }
    }

    if table_names.len() != 1 {
        return GuardedStatement {
            original_sql: raw_sql.to_string(),
            kind: StatementKind::Truncate,
            target_db: None,
            target_table: None,
            no_where: false,
            set_columns: Vec::new(),
            where_sql: None,
            order_by_sql: None,
            order_by_columns: Vec::new(),
            limit_sql: None,
            alias_sql: None,
            pre_reason: Some("multi_table"),
            targets_side_db: targets_side,
        };
    }

    let (target_db, target_table) = split_object_name(&table_names[0].name, default_db);
    GuardedStatement {
        original_sql: raw_sql.to_string(),
        kind: StatementKind::Truncate,
        target_db,
        target_table,
        no_where: false,
        set_columns: Vec::new(),
        where_sql: None,
        order_by_sql: None,
        order_by_columns: Vec::new(),
        limit_sql: None,
        alias_sql: None,
        pre_reason: None,
        targets_side_db: targets_side,
    }
}

fn extract_table_factor(
    factor: &TableFactor,
    default_db: Option<&str>,
) -> (Option<String>, Option<String>, bool) {
    match factor {
        TableFactor::Table {
            name, partitions, ..
        } => {
            let (db, tbl) = split_object_name(name, default_db);
            (db, tbl, !partitions.is_empty())
        }
        _ => (default_db.map(ToString::to_string), None, false),
    }
}

fn table_alias(factor: &TableFactor) -> Option<String> {
    match factor {
        TableFactor::Table { alias: Some(a), .. } => Some(quote_ident(&ident_name(&a.name))),
        _ => None,
    }
}

fn part_ident(part: &ObjectNamePart) -> Option<String> {
    part.as_ident().map(ident_name)
}

/// Verbatim parsing keeps doubled backticks, so undo that to get the real name.
fn ident_name(ident: &Ident) -> String {
    if ident.quote_style == Some('`') {
        ident.value.replace("``", "`")
    } else {
        ident.value.clone()
    }
}

fn split_object_name(
    name: &ObjectName,
    default_db: Option<&str>,
) -> (Option<String>, Option<String>) {
    match name.0.as_slice() {
        [tbl] => (default_db.map(ToString::to_string), part_ident(tbl)),
        [db, tbl] => (part_ident(db), part_ident(tbl)),
        many if many.len() >= 2 => (
            part_ident(&many[many.len() - 2]),
            part_ident(&many[many.len() - 1]),
        ),
        _ => (default_db.map(ToString::to_string), None),
    }
}

fn is_side_db(db: Option<&str>) -> bool {
    db.is_some_and(|d| d.eq_ignore_ascii_case(SIDE_DB))
}

fn raw_mentions_side_db(sql: &str, default_db: Option<&str>) -> bool {
    if is_side_db(default_db) {
        return true;
    }
    sql.to_ascii_lowercase().contains(SIDE_DB)
}

/// True for SELECT and WITH, where sql_select_limit applies. EXPLAIN is left out so its plan stays honest.
pub fn is_select_text(sql: &str) -> bool {
    first_keyword_is(sql, Keyword::SELECT) || first_keyword_is(sql, Keyword::WITH)
}

fn looks_like_plain_read(sql: &str) -> bool {
    first_keyword_is(sql, Keyword::SELECT)
        || first_keyword_is(sql, Keyword::SHOW)
        || first_keyword_is(sql, Keyword::DESCRIBE)
        || first_keyword_is(sql, Keyword::DESC)
}

/// Inspects leading SQL tokens for the IGNORE modifier without matching string literals.
fn has_ignore_token(sql: &str, verb: Keyword) -> bool {
    let toks = significant_tokens(sql);
    let Some(Token::Word(first)) = toks.first() else {
        return false;
    };
    if first.keyword != verb {
        return false;
    }
    for tok in toks.iter().skip(1).take(3) {
        let Token::Word(w) = tok else {
            break;
        };
        if w.keyword == Keyword::IGNORE {
            return true;
        }
        if w.keyword != Keyword::LOW_PRIORITY && !w.value.eq_ignore_ascii_case("QUICK") {
            break;
        }
    }
    false
}

fn extract_simple_column(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Identifier(ident) => Some(ident_name(ident)),
        Expr::CompoundIdentifier(parts) => parts.last().map(ident_name),
        _ => None,
    }
}

fn format_order_by_expr(ob: &OrderByExpr) -> String {
    ob.to_string()
}

/// Validates an AST expression against the deterministic function allowlist.
fn validate_expr(expr: &Expr, allow_set_volatile: bool) -> std::result::Result<(), &'static str> {
    match expr {
        Expr::Identifier(ident) => {
            if ident.value.starts_with('@') {
                return Err("unstable_where");
            }
            Ok(())
        }
        Expr::CompoundIdentifier(parts) => {
            if parts.iter().any(|p| p.value.starts_with('@')) {
                return Err("unstable_where");
            }
            Ok(())
        }
        Expr::Value(_) => Ok(()),
        Expr::Nested(inner) => validate_expr(inner, allow_set_volatile),
        Expr::UnaryOp { op, expr } => {
            if matches!(
                op,
                UnaryOperator::Plus
                    | UnaryOperator::Minus
                    | UnaryOperator::Not
                    | UnaryOperator::BitwiseNot
            ) {
                validate_expr(expr, allow_set_volatile)
            } else {
                Err("unstable_where")
            }
        }
        Expr::BinaryOp { left, op, right } => {
            if op.to_string() == ":=" {
                return Err("unstable_where");
            }
            validate_expr(left, allow_set_volatile)?;
            validate_expr(right, allow_set_volatile)
        }
        Expr::IsNull(e) | Expr::IsNotNull(e) | Expr::IsTrue(e) | Expr::IsFalse(e) => {
            validate_expr(e, allow_set_volatile)
        }
        Expr::In { expr, target, .. } => {
            validate_expr(expr, allow_set_volatile)?;
            match target {
                sqlparser::ast::InTarget::List(items) => {
                    for item in items {
                        validate_expr(item, allow_set_volatile)?;
                    }
                    Ok(())
                }
                sqlparser::ast::InTarget::Subquery(_) => Err("subquery"),
                _ => Err("unstable_where"),
            }
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            validate_expr(expr, allow_set_volatile)?;
            validate_expr(low, allow_set_volatile)?;
            validate_expr(high, allow_set_volatile)
        }
        Expr::Like { expr, pattern, .. } | Expr::ILike { expr, pattern, .. } => {
            validate_expr(expr, allow_set_volatile)?;
            validate_expr(pattern, allow_set_volatile)
        }
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            if let Some(op) = operand {
                validate_expr(op, allow_set_volatile)?;
            }
            for cw in conditions {
                validate_expr(&cw.condition, allow_set_volatile)?;
                validate_expr(&cw.result, allow_set_volatile)?;
            }
            if let Some(el) = else_result {
                validate_expr(el, allow_set_volatile)?;
            }
            Ok(())
        }
        Expr::Cast { expr, .. } => validate_expr(expr, allow_set_volatile),
        Expr::Extract { expr, .. } => validate_expr(expr, allow_set_volatile),
        Expr::Substring {
            expr,
            substring_from,
            substring_for,
            ..
        } => {
            validate_expr(expr, allow_set_volatile)?;
            if let Some(f) = substring_from {
                validate_expr(f, allow_set_volatile)?;
            }
            if let Some(l) = substring_for {
                validate_expr(l, allow_set_volatile)?;
            }
            Ok(())
        }
        Expr::Trim {
            expr, trim_what, ..
        } => {
            validate_expr(expr, allow_set_volatile)?;
            if let Some(w) = trim_what {
                validate_expr(w, allow_set_volatile)?;
            }
            Ok(())
        }
        Expr::Interval(iv) => validate_expr(&iv.value, allow_set_volatile),
        Expr::Tuple(items) => {
            for item in items {
                validate_expr(item, allow_set_volatile)?;
            }
            Ok(())
        }
        Expr::Function(func) => validate_function(func, allow_set_volatile),
        Expr::Subquery(_) | Expr::Exists { .. } => Err("subquery"),
        _ => Err("unstable_where"),
    }
}

fn validate_function(
    func: &Function,
    allow_set_volatile: bool,
) -> std::result::Result<(), &'static str> {
    // Schema-qualified calls are stored functions and cannot be trusted as pure
    if func.name.0.len() != 1 {
        return Err("unknown_function");
    }
    let Some(raw_name) = part_ident(&func.name.0[0]) else {
        return Err("unknown_function");
    };
    let name = raw_name.to_ascii_uppercase();

    if is_volatile_builtin(&name) {
        if !allow_set_volatile {
            return Err("unstable_where");
        }
    } else if !is_deterministic_builtin(&name) {
        return Err("unknown_function");
    }

    if let FunctionArguments::List(arg_list) = &func.args {
        for arg in &arg_list.args {
            match arg {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(e))
                | FunctionArg::Named {
                    arg: FunctionArgExpr::Expr(e),
                    ..
                } => validate_expr(e, allow_set_volatile)?,
                _ => {}
            }
        }
    }

    Ok(())
}

fn is_volatile_builtin(name: &str) -> bool {
    matches!(
        name,
        "NOW"
            | "SYSDATE"
            | "CURRENT_TIMESTAMP"
            | "LOCALTIME"
            | "LOCALTIMESTAMP"
            | "CURDATE"
            | "CURRENT_DATE"
            | "CURTIME"
            | "CURRENT_TIME"
            | "UTC_DATE"
            | "UTC_TIME"
            | "UTC_TIMESTAMP"
            | "UNIX_TIMESTAMP"
            | "RAND"
            | "UUID"
            | "UUID_SHORT"
            | "UUID_TO_BIN"
            | "LAST_INSERT_ID"
            | "CONNECTION_ID"
            | "FOUND_ROWS"
            | "ROW_COUNT"
            | "USER"
            | "CURRENT_USER"
            | "SESSION_USER"
            | "SYSTEM_USER"
            | "DATABASE"
            | "SCHEMA"
            | "VERSION"
            | "SLEEP"
    )
}

fn is_deterministic_builtin(name: &str) -> bool {
    matches!(
        name,
        // String functions
        "CONCAT"
            | "CONCAT_WS"
            | "LOWER"
            | "LCASE"
            | "UPPER"
            | "UCASE"
            | "TRIM"
            | "LTRIM"
            | "RTRIM"
            | "LEFT"
            | "RIGHT"
            | "SUBSTR"
            | "SUBSTRING"
            | "SUBSTRING_INDEX"
            | "REPLACE"
            | "LENGTH"
            | "CHAR_LENGTH"
            | "CHARACTER_LENGTH"
            | "LOCATE"
            | "INSTR"
            | "POSITION"
            | "LPAD"
            | "RPAD"
            | "REVERSE"
            | "REPEAT"
            | "SPACE"
            | "HEX"
            | "UNHEX"
            | "TO_BASE64"
            | "FROM_BASE64"
            | "MD5"
            | "SHA1"
            | "SHA2"
            | "CRC32"
            | "ASCII"
            | "ORD"
            | "CHAR"
            | "FORMAT"
            | "FIELD"
            | "FIND_IN_SET"
            | "ELT"
            | "REGEXP_LIKE"
            | "REGEXP_REPLACE"
            | "REGEXP_SUBSTR"
            // Numeric functions
            | "ABS"
            | "CEIL"
            | "CEILING"
            | "FLOOR"
            | "ROUND"
            | "TRUNCATE"
            | "MOD"
            | "POW"
            | "POWER"
            | "SQRT"
            | "SIGN"
            | "LEAST"
            | "GREATEST"
            | "DIV"
            // Null and control flow
            | "COALESCE"
            | "IFNULL"
            | "NULLIF"
            | "IF"
            // Date and time pure functions
            | "DATE"
            | "TIME"
            | "YEAR"
            | "MONTH"
            | "DAY"
            | "DAYOFMONTH"
            | "DAYOFWEEK"
            | "DAYOFYEAR"
            | "WEEK"
            | "WEEKDAY"
            | "HOUR"
            | "MINUTE"
            | "SECOND"
            | "MICROSECOND"
            | "DATE_ADD"
            | "DATE_SUB"
            | "ADDDATE"
            | "SUBDATE"
            | "DATEDIFF"
            | "TIMEDIFF"
            | "TIMESTAMPDIFF"
            | "TIMESTAMPADD"
            | "DATE_FORMAT"
            | "STR_TO_DATE"
            | "FROM_UNIXTIME"
            | "LAST_DAY"
            | "MAKEDATE"
            | "MAKETIME"
            // JSON pure functions
            | "JSON_EXTRACT"
            | "JSON_UNQUOTE"
            | "JSON_SET"
            | "JSON_INSERT"
            | "JSON_REPLACE"
            | "JSON_REMOVE"
            | "JSON_OBJECT"
            | "JSON_ARRAY"
            | "JSON_CONTAINS"
            | "JSON_CONTAINS_PATH"
            | "JSON_LENGTH"
            | "JSON_TYPE"
            | "JSON_VALID"
            // Conversion and bit functions
            | "CAST"
            | "CONVERT"
            | "BINARY"
            | "INET_ATON"
            | "INET_NTOA"
            | "INET6_ATON"
            | "INET6_NTOA"
            | "BIN_TO_UUID"
    )
}
