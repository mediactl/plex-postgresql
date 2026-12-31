//! Module: cte
//!
//! A statement that begins with WITH: where it runs, and the form PostgreSQL
//! takes it in.
//!
//! Plex has one, the same in 1.43.5 and 1.43.6: the walk from an item to
//! everything under it.
//!
//! ```sql
//! WITH RECURSIVE media_item_of(n) AS (
//!     SELECT ? UNION
//!     SELECT id FROM metadata_items, media_item_of
//!      WHERE metadata_items.parent_id = media_item_of.n LIMIT ?)
//! SELECT id FROM metadata_items
//!  WHERE metadata_items.id IN media_item_of AND metadata_items.metadata_type IN (13)
//! ```
//!
//! A photo album's cover is one of the rows it returns ("Setting a random
//! cover for album"), and the library updater runs it on its rounds. Three
//! things stood between it and PostgreSQL.
//!
//! **It never got there.** The shim sent PostgreSQL what begins with SELECT
//! and left the rest of what is not a write to the shadow SQLite, which has
//! the library's tables and none of its rows. So the walk found nothing and
//! an album had no cover. And when the same connection had made a temp table
//! in the shadow (the search index's rebuild does), SQLite re-read its temp
//! schema to prepare this, through the interposed `sqlite3_exec`: PostgreSQL
//! was asked for `"temp".sqlite_temp_master`, and Plex's library updater
//! stopped on "SQL logic error". [`reads_library`] is what routes it now.
//!
//! **`IN <table>`** is SQLite's short form of `IN (SELECT * FROM <table>)`,
//! and sqlparser does not read it. [`rewrite_in_table`] writes the long form
//! before the statement is parsed, and only for a table the statement's own
//! WITH clause declares: after any other name the word is left alone.
//!
//! **PostgreSQL's rules for a recursive query**, each a refusal at prepare:
//!
//! - `recursive query "media_item_of" column 1 has type text in non-recursive
//!   term but type integer overall`. The column's type is the first term's,
//!   and a parameter standing alone there has none, which PostgreSQL reads as
//!   text. Where the recursive term returns an integer column of the schema
//!   in that place, the parameter is cast to BIGINT: SQLite's integer, and
//!   the type a union with any integer column comes out as.
//! - `LIMIT in a recursive query is not implemented`. In SQLite the limit is
//!   the most rows the table will ever hold, the first term's included, and
//!   the recursion stops there. So the recursion is renamed
//!   `<name>_unbounded` and `<name>` becomes its first rows:
//!
//!   ```sql
//!   WITH RECURSIVE media_item_of_unbounded (n) AS (
//!       SELECT $1::BIGINT UNION
//!       SELECT id FROM metadata_items, media_item_of_unbounded AS media_item_of
//!        WHERE metadata_items.parent_id = media_item_of.n),
//!   media_item_of (n) AS (SELECT * FROM media_item_of_unbounded LIMIT $2)
//!   SELECT ...
//!   ```
//!
//!   PostgreSQL works a recursive query out only as far as its reader
//!   fetches, so the recursion stops at the limit as SQLite's does, and a
//!   recursion that would not end without its limit still ends. Both go a
//!   level at a time, so they keep the same rows, up to the order of the
//!   rows of one level, which neither states. Checked on PostgreSQL 15 with
//!   an album of three photos: every row with a limit of 1000, the album and
//!   one photo with 2, the album alone with 1.
//!
//! A limit with an ORDER BY or an OFFSET is left as written, for PostgreSQL
//! to refuse: an ORDER BY there turns SQLite's walk depth first, and an
//! OFFSET drops rows the recursion still starts from. Plex writes neither.

use std::ops::ControlFlow;

use sqlparser::ast::helpers::attached_token::AttachedToken;
use sqlparser::ast::{
    Cte, DataType, Expr, Ident, LimitClause, ObjectName, ObjectNamePart, Query, Select, SelectItem,
    SetExpr, SetOperator, Statement, TableAlias, TableFactor, TableWithJoins, Value, ValueWithSpan,
    VisitMut, VisitorMut, With,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;

use crate::rewriter::ast_utils::{take_expr, wrap_double_colon_cast};
use crate::schema_columns::ColumnKind;

/// What a recursion that had a limit is renamed to.
const UNBOUNDED: &str = "_unbounded";
/// PostgreSQL's longest identifier, in bytes: a longer one is cut, and two
/// tables of one statement could then share a name.
const LONGEST_NAME: usize = 63;

/// What only SQLite can answer: its recovery, integrity and shell statements
/// begin with WITH too (`sqlite_dbptr`, `sqlite_dbdata`, `recovery.map`,
/// `getpage()`), and stay with the shadow as they always have.
const SQLITE_OWN: &[&str] = &["sqlite_", "recovery.", "getpage("];

// ─── The WITH clause, as text ────────────────────────────────────────────────

/// The WITH clause at the head of a statement.
pub(crate) struct Head<'a> {
    /// The tables it declares, as written.
    pub names: Vec<&'a str>,
    /// The statement they are declared for: what follows the last of them.
    pub statement: &'a str,
}

/// Reads the WITH clause a statement begins with, or None when it begins with
/// anything else or the clause is not one this can follow.
pub(crate) fn head(sql: &str) -> Option<Head<'_>> {
    let b = sql.as_bytes();
    let mut i = skip_blank(b, word(b, skip_blank(b, 0), b"with")?);
    if let Some(after) = word(b, i, b"recursive") {
        i = skip_blank(b, after);
    }
    let mut names = Vec::new();
    loop {
        let end = name_end(b, i)?;
        names.push(&sql[i..end]);
        i = skip_blank(b, end);
        if b.get(i) == Some(&b'(') {
            i = skip_blank(b, closing_paren(b, i)? + 1);
        }
        i = skip_blank(b, word(b, i, b"as")?);
        if let Some(after) = word(b, i, b"not") {
            i = skip_blank(b, after);
        }
        if let Some(after) = word(b, i, b"materialized") {
            i = skip_blank(b, after);
        }
        if b.get(i) != Some(&b'(') {
            return None;
        }
        i = skip_blank(b, closing_paren(b, i)? + 1);
        if b.get(i) != Some(&b',') {
            break;
        }
        i = skip_blank(b, i + 1);
    }
    Some(Head {
        names,
        statement: &sql[i..],
    })
}

/// Whether a statement that begins with WITH reads the library: its own
/// statement is a SELECT, and nothing in it is SQLite's to answer.
///
/// A WITH before an INSERT, UPDATE or DELETE is not routed: Plex has none,
/// and the write path reads a statement's first word in more places than
/// this one.
pub(crate) fn reads_library(sql: &str) -> bool {
    let Some(head) = head(sql) else {
        return false;
    };
    if word(head.statement.as_bytes(), 0, b"select").is_none() {
        return false;
    }
    let lower = sql.to_ascii_lowercase();
    !SQLITE_OWN.iter().any(|own| lower.contains(own))
}

/// `x IN <table>` as `x IN (SELECT * FROM <table>)`, for each table the
/// statement's WITH clause declares.
pub(crate) fn rewrite_in_table(sql: &str) -> String {
    let Some(head) = head(sql) else {
        return sql.to_string();
    };
    let declared: Vec<String> = head.names.iter().map(|n| bare(n)).collect();
    let b = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        if let Some(end) = quoted_or_comment_end(b, i) {
            i = end;
            continue;
        }
        if !is_name_byte(b[i]) {
            i += 1;
            continue;
        }
        // A whole word starts here.
        let word_end = (i..b.len())
            .find(|&j| !is_name_byte(b[j]))
            .unwrap_or(b.len());
        let follows_a_dot = i > 0 && b[i - 1] == b'.';
        if follows_a_dot || !sql[i..word_end].eq_ignore_ascii_case("in") {
            i = word_end;
            continue;
        }
        let start = skip_blank(b, word_end);
        let Some(end) = name_end(b, start) else {
            i = word_end;
            continue;
        };
        // A function's arguments or a schema's table follow a name that is
        // not the whole of what IN reads.
        let next = b.get(skip_blank(b, end)).copied();
        if matches!(next, Some(b'(' | b'.')) || !declared.contains(&bare(&sql[start..end])) {
            i = word_end;
            continue;
        }
        out.push_str(&sql[copied..start]);
        out.push_str("(SELECT * FROM ");
        out.push_str(&sql[start..end]);
        out.push(')');
        copied = end;
        i = end;
    }
    out.push_str(&sql[copied..]);
    out
}

/// A name as it is compared: without its quotes, in lower case.
fn bare(name: &str) -> String {
    name.trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'))
        .to_ascii_lowercase()
}

fn is_name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

/// Past the whitespace and the comments at `i`.
fn skip_blank(b: &[u8], mut i: usize) -> usize {
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        match comment_end(b, i) {
            Some(end) => i = end,
            None => return i,
        }
    }
}

/// The end of the comment that starts at `i`, if one does.
fn comment_end(b: &[u8], i: usize) -> Option<usize> {
    if b[i..].starts_with(b"--") {
        return Some(
            (i..b.len())
                .find(|&j| b[j] == b'\n')
                .map_or(b.len(), |j| j + 1),
        );
    }
    if b[i..].starts_with(b"/*") {
        return Some(
            (i + 2..b.len().saturating_sub(1))
                .find(|&j| &b[j..j + 2] == b"*/")
                .map_or(b.len(), |j| j + 2),
        );
    }
    None
}

/// Whether `word` (in the case `sql` is in) stands in the statement itself, not
/// only in a text value or a comment of it: a title may hold any words, and none
/// of them says where the statement goes.
pub(crate) fn names_outside_text(sql: &str, word: &str) -> bool {
    if !sql.contains(word) {
        return false;
    }
    let b = sql.as_bytes();
    let (mut from, mut i) = (0, 0);
    while i < b.len() {
        match quoted_or_comment_end(b, i) {
            // A quoted name is a name: `"sqlite_master"`.
            Some(end) if matches!(b[i], b'"' | b'`' | b'[') => i = end,
            Some(end) => {
                if sql[from..i].contains(word) {
                    return true;
                }
                (from, i) = (end, end);
            }
            None => i += 1,
        }
    }
    sql[from..].contains(word)
}

/// The end of the string, quoted name or comment that starts at `i`, if one
/// does. A quote doubled inside its own quotes is part of the text.
fn quoted_or_comment_end(b: &[u8], i: usize) -> Option<usize> {
    let close = match b[i] {
        b'\'' => b'\'',
        b'"' => b'"',
        b'`' => b'`',
        b'[' => b']',
        _ => return comment_end(b, i),
    };
    let mut j = i + 1;
    while j < b.len() {
        if b[j] == close {
            if close != b']' && b.get(j + 1) == Some(&close) {
                j += 2;
                continue;
            }
            return Some(j + 1);
        }
        j += 1;
    }
    Some(b.len())
}

/// Past the keyword at `i`, when it is there and a whole word.
fn word(b: &[u8], i: usize, keyword: &[u8]) -> Option<usize> {
    let end = i.checked_add(keyword.len())?;
    let found = b.get(i..end)?;
    (found.eq_ignore_ascii_case(keyword) && !b.get(end).is_some_and(|c| is_name_byte(*c)))
        .then_some(end)
}

/// The end of the name that starts at `i`, bare or quoted.
fn name_end(b: &[u8], i: usize) -> Option<usize> {
    match *b.get(i)? {
        b'"' | b'`' | b'[' => quoted_or_comment_end(b, i),
        c if is_name_byte(c) && !c.is_ascii_digit() => Some(
            (i..b.len())
                .find(|&j| !is_name_byte(b[j]))
                .unwrap_or(b.len()),
        ),
        _ => None,
    }
}

/// The parenthesis that closes the one at `open`.
fn closing_paren(b: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < b.len() {
        if let Some(end) = quoted_or_comment_end(b, i) {
            i = end;
            continue;
        }
        match b[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

// ─── A recursive query, as PostgreSQL takes it ───────────────────────────────

pub fn transform(stmt: &mut Statement) {
    let _ = stmt.visit(&mut Recursions);
}

struct Recursions;

impl VisitorMut for Recursions {
    type Break = ();

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Self::Break> {
        if let Some(with) = query.with.as_mut().filter(|w| w.recursive) {
            fix_recursions(with);
        }
        ControlFlow::Continue(())
    }
}

fn fix_recursions(with: &mut With) {
    let mut taken: Vec<String> = with
        .cte_tables
        .iter()
        .map(|c| lower(&c.alias.name))
        .collect();
    let mut tables = Vec::with_capacity(with.cte_tables.len() + 1);
    for mut cte in std::mem::take(&mut with.cte_tables) {
        let name = lower(&cte.alias.name);
        if !recurses(&cte.query.body, &name) {
            tables.push(cte);
            continue;
        }
        type_first_term(&mut cte.query.body, &name);
        match bound(&cte, &name, &taken) {
            Some((inner, first_rows)) => {
                taken.push(lower(&inner));
                let whole = Cte {
                    alias: cte.alias.clone(),
                    query: Box::new(first_rows),
                    from: None,
                    materialized: None,
                    closing_paren_token: AttachedToken::empty(),
                };
                cte.query.limit_clause = None;
                rename_in_recursion(&mut cte.query.body, &name, &inner);
                cte.alias.name = inner;
                tables.push(cte);
                tables.push(whole);
            }
            None => tables.push(cte),
        }
    }
    with.cte_tables = tables;
}

fn lower(ident: &Ident) -> String {
    ident.value.to_lowercase()
}

/// The SELECTs a union joins, left to right.
fn terms<'a>(body: &'a SetExpr, out: &mut Vec<&'a Select>) {
    match body {
        SetExpr::Select(select) => out.push(select),
        SetExpr::SetOperation { left, right, .. } => {
            terms(left, out);
            terms(right, out);
        }
        _ => {}
    }
}

fn terms_mut<'a>(body: &'a mut SetExpr, out: &mut Vec<&'a mut Select>) {
    match body {
        SetExpr::Select(select) => out.push(select),
        SetExpr::SetOperation { left, right, .. } => {
            terms_mut(left, out);
            terms_mut(right, out);
        }
        _ => {}
    }
}

/// Whether a table's body is a union with a term that reads the table.
fn recurses(body: &SetExpr, name: &str) -> bool {
    if !matches!(
        body,
        SetExpr::SetOperation {
            op: SetOperator::Union,
            ..
        }
    ) {
        return false;
    }
    let mut all = Vec::new();
    terms(body, &mut all);
    all.iter().any(|select| reads(select, name))
}

/// Whether a SELECT's FROM names the table.
fn reads(select: &Select, name: &str) -> bool {
    fn factor(factor: &TableFactor, name: &str) -> bool {
        match factor {
            TableFactor::Table { name: table, .. } => is_table(table, name),
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => joined(table_with_joins, name),
            _ => false,
        }
    }
    fn joined(twj: &TableWithJoins, name: &str) -> bool {
        factor(&twj.relation, name) || twj.joins.iter().any(|j| factor(&j.relation, name))
    }
    select.from.iter().any(|twj| joined(twj, name))
}

fn is_table(table: &ObjectName, name: &str) -> bool {
    match table.0.as_slice() {
        [ObjectNamePart::Identifier(ident)] => lower(ident) == name,
        _ => false,
    }
}

/// Types the parameters that stand alone in a recursion's first terms, from
/// the column the recursive term returns in the same place.
fn type_first_term(body: &mut SetExpr, name: &str) {
    let kinds: Vec<Option<ColumnKind>> = {
        let mut all = Vec::new();
        terms(body, &mut all);
        let Some(recursive) = all.into_iter().find(|select| reads(select, name)) else {
            return;
        };
        (0..recursive.projection.len())
            .map(|i| crate::query::output_kind(recursive, i))
            .collect()
    };
    let mut all = Vec::new();
    terms_mut(body, &mut all);
    for select in all {
        if reads(select, name) {
            continue;
        }
        for (item, kind) in select.projection.iter_mut().zip(&kinds) {
            let (SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) = item
            else {
                continue;
            };
            if *kind == Some(ColumnKind::Integer) && is_parameter(expr) {
                *expr = wrap_double_colon_cast(take_expr(expr), DataType::BigInt(None));
            }
        }
    }
}

fn is_parameter(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Value(ValueWithSpan {
            value: Value::Placeholder(_),
            ..
        })
    )
}

/// For a recursion with a limit PostgreSQL can state another way: the name
/// the recursion takes, and the query of its first rows.
fn bound(cte: &Cte, name: &str, taken: &[String]) -> Option<(Ident, Query)> {
    let query = &cte.query;
    let limit = match &query.limit_clause {
        Some(
            limit @ LimitClause::LimitOffset {
                limit: Some(_),
                offset: None,
                limit_by,
            },
        ) if limit_by.is_empty() => limit.clone(),
        _ => return None,
    };
    if query.order_by.is_some() || query.fetch.is_some() {
        return None;
    }
    let inner = format!("{name}{UNBOUNDED}");
    let plain = name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
    if !plain || inner.len() > LONGEST_NAME || taken.contains(&inner) {
        return None;
    }
    let mut parsed =
        Parser::parse_sql(&PostgreSqlDialect {}, &format!("SELECT * FROM {inner}")).ok()?;
    let Some(Statement::Query(mut first_rows)) = parsed.pop() else {
        return None;
    };
    first_rows.limit_clause = Some(limit);
    Some((Ident::new(inner), *first_rows))
}

/// Points the recursive terms at the recursion's new name, under the name
/// they know it by.
fn rename_in_recursion(body: &mut SetExpr, name: &str, inner: &Ident) {
    fn factor(factor: &mut TableFactor, name: &str, inner: &Ident) {
        match factor {
            TableFactor::Table {
                name: table, alias, ..
            } if is_table(table, name) => {
                let ObjectNamePart::Identifier(known_as) =
                    std::mem::replace(&mut table.0[0], ObjectNamePart::Identifier(inner.clone()))
                else {
                    return;
                };
                if alias.is_none() {
                    *alias = Some(TableAlias {
                        explicit: true,
                        name: known_as,
                        columns: vec![],
                    });
                }
            }
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => joined(table_with_joins, name, inner),
            _ => {}
        }
    }
    fn joined(twj: &mut TableWithJoins, name: &str, inner: &Ident) {
        factor(&mut twj.relation, name, inner);
        for join in &mut twj.joins {
            factor(&mut join.relation, name, inner);
        }
    }
    let mut all = Vec::new();
    terms_mut(body, &mut all);
    for select in all {
        for twj in &mut select.from {
            joined(twj, name, inner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_head_names_each_table_and_the_statement() {
        let head = head(
            "  WITH RECURSIVE a(n) AS (SELECT ')' UNION SELECT n FROM a), \"b c\" AS NOT MATERIALIZED (SELECT 1 /* ) */) select * from a",
        )
        .expect("a WITH clause");
        assert_eq!(head.names, vec!["a", "\"b c\""]);
        assert_eq!(head.statement, "select * from a");
    }

    #[test]
    fn what_does_not_begin_with_a_with_clause_has_no_head() {
        assert!(head("SELECT 1").is_none());
        assert!(head("WITHOUT x").is_none());
        assert!(head("WITH a AS SELECT 1").is_none());
        assert!(head("WITH a AS (SELECT 1").is_none());
        assert!(head("").is_none());
    }

    #[test]
    fn a_with_statement_is_a_library_read_when_its_statement_is_a_select() {
        assert!(reads_library("WITH a AS (SELECT 1) SELECT * FROM a"));
        assert!(reads_library(
            "-- c\n with recursive a(n) as (select 1) select n from a"
        ));
        assert!(!reads_library(
            "WITH a AS (SELECT 1) INSERT INTO t SELECT * FROM a"
        ));
        assert!(!reads_library("WITH a AS (SELECT 1) DELETE FROM t"));
        assert!(!reads_library("SELECT 1"));
    }

    #[test]
    fn sqlites_own_with_statements_are_not_library_reads() {
        // sqlite3_recover and sqlite3_intck, as the Plex binary holds them.
        for sql in [
            "WITH RECURSIVE pages(page) AS (SELECT ?1 UNION SELECT child FROM sqlite_dbptr('getpage()'), pages WHERE pgno=page) SELECT page, cell, field, value FROM sqlite_dbdata('getpage()') d, pages p WHERE p.page=d.pgno",
            "WITH RECURSIVE p(pgno) AS (SELECT ? UNION SELECT parent FROM recovery.map AS m, p WHERE m.pgno=p.pgno) SELECT p.pgno FROM p, recovery.map m WHERE m.pgno=p.pgno AND m.parent IS NULL",
            "WITH trunk(pgno) AS (SELECT read_i32(getpage(1), 8) AS x WHERE x>0) SELECT pgno FROM trunk",
        ] {
            assert!(!reads_library(sql), "{sql}");
        }
    }

    #[test]
    fn in_a_declared_table_is_in_its_rows() {
        assert_eq!(
            rewrite_in_table("WITH a(n) AS (SELECT 1) SELECT id FROM t WHERE t.id IN a and t.k in (13)"),
            "WITH a(n) AS (SELECT 1) SELECT id FROM t WHERE t.id IN (SELECT * FROM a) and t.k in (13)"
        );
        assert_eq!(
            rewrite_in_table("with A as (select 1) select 1 where 1 not in\n a"),
            "with A as (select 1) select 1 where 1 not in\n (SELECT * FROM a)"
        );
    }

    #[test]
    fn in_anything_else_is_left_as_written() {
        for sql in [
            // No WITH clause: the word is not looked for at all.
            "SELECT id FROM t WHERE id IN a",
            // Not a table the clause declares.
            "WITH a AS (SELECT 1) SELECT id FROM t WHERE id IN b",
            // Already a subquery, a function's rows, a schema's table.
            "WITH a AS (SELECT 1) SELECT id FROM t WHERE id IN (SELECT * FROM a)",
            "WITH a AS (SELECT 1) SELECT id FROM t WHERE id IN a(1)",
            "WITH a AS (SELECT 1) SELECT id FROM t WHERE id IN a.b",
            // The word inside a string, a quoted name, a longer word, a column.
            "WITH a AS (SELECT 1) SELECT ' in a ', \"in a\" FROM a WHERE x = 'IN a'",
            "WITH a AS (SELECT 1) SELECT min a FROM a AS login",
            "WITH a AS (SELECT 1) SELECT t.in a FROM t",
        ] {
            assert_eq!(rewrite_in_table(sql), sql);
        }
    }
}
