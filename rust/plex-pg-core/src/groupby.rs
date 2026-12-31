/// Module: groupby
///
/// Enforces PostgreSQL GROUP BY strict mode:
///   - All non-aggregate SELECT columns must appear in GROUP BY
///   - SELECT DISTINCT → remove GROUP BY entirely
///   - ORDER BY col that has an aggregate in SELECT → replace with aggregate expr
///   - ORDER BY a column the GROUP BY does not settle → min() of it
use std::ops::ControlFlow;

use sqlparser::ast::*;
use sqlparser::tokenizer::Span;

pub fn transform(stmt: &mut Statement) {
    match stmt {
        Statement::Query(q) => transform_query(q),
        _ => {}
    }
}

fn transform_query(q: &mut Query) {
    // Recurse into CTEs
    if let Some(with) = &mut q.with {
        for cte in &mut with.cte_tables {
            transform_query(&mut cte.query);
        }
    }

    // A selected column its GROUP BY does not settle: one row a group, as
    // SQLite answers it. The derived table this makes is transformed below,
    // with the rest of FROM.
    pick_one_row_per_group(q);

    // Check if this is a SELECT (not DELETE/UPDATE/INSERT subquery)
    let is_select = matches!(q.body.as_ref(), SetExpr::Select(_));

    // Collect info from SELECT body before mutating order_by
    let (has_distinct, gb_exprs, agg_map) = if let SetExpr::Select(sel) = q.body.as_ref() {
        let has_distinct = matches!(sel.distinct, Some(Distinct::Distinct));
        let gb_exprs: Vec<Expr> = match &sel.group_by {
            GroupByExpr::Expressions(exprs, _) => exprs.clone(),
            _ => vec![],
        };
        // Build map: bare column name → aggregate expression that uses it
        // e.g. max(viewed_at) → "viewed_at" → Expr::Function(max(viewed_at))
        let agg_map = build_agg_map_from_projection(&sel.projection);
        (has_distinct, gb_exprs, agg_map)
    } else {
        (false, vec![], vec![])
    };

    let has_group_by = !gb_exprs.is_empty();

    // Plex's tag search is `select distinct(tags.id) ... group by tags.id
    // order by count(*) desc`: the GROUP BY carries the aggregate the ORDER
    // BY reads, so it stays, and the DISTINCT goes (the grouping already
    // makes the rows distinct, and PostgreSQL refuses a DISTINCT whose ORDER
    // BY is not in the select list). Only a DISTINCT with no aggregate in
    // sight makes its GROUP BY redundant (2026-10-16).
    let uses_aggregates = if let SetExpr::Select(sel) = q.body.as_ref() {
        let mut found = false;
        let mut see = |e: &Expr| {
            if let Expr::Function(f) = e {
                if is_aggregate_name(&func_name_str(f)) {
                    found = true;
                }
            }
        };
        for item in &sel.projection {
            if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = item {
                let _ = visit_expressions(e, |x| {
                    see(x);
                    ControlFlow::<()>::Continue(())
                });
            }
        }
        if let Some(h) = &sel.having {
            let _ = visit_expressions(h, |x| {
                see(x);
                ControlFlow::<()>::Continue(())
            });
        }
        if let Some(ob) = &q.order_by {
            if let OrderByKind::Expressions(exprs) = &ob.kind {
                for oe in exprs {
                    let _ = visit_expressions(&oe.expr, |x| {
                        see(x);
                        ControlFlow::<()>::Continue(())
                    });
                }
            }
        }
        found
    } else {
        false
    };
    let has_distinct = has_distinct && !(has_group_by && uses_aggregates);
    if let SetExpr::Select(sel) = q.body.as_mut() {
        if has_group_by && uses_aggregates {
            sel.distinct = None;
        }
    }

    // Fix ORDER BY: if a bare column appears as arg of aggregate in SELECT,
    // replace the ORDER BY expression with the aggregate call. Not a column
    // the grouping settles: it has one value a group and sorts by that. The
    // match is by the column's bare name, so `order by metadata_items.id`
    // beside `count(media_items.id)` sorted by the count.
    if has_group_by && !has_distinct {
        if let Some(ob) = &mut q.order_by {
            if let OrderByKind::Expressions(exprs) = &mut ob.kind {
                for oe in exprs.iter_mut() {
                    let settled = expr_in_group_by(&oe.expr, &gb_exprs)
                        || matches!(&oe.expr, Expr::CompoundIdentifier(p) if p.len() == 2
                            && column_is_grouped(&p[0].value, &p[1].value, &gb_exprs));
                    if settled {
                        continue;
                    }
                    if let Some(agg_expr) = find_agg_for_expr(&oe.expr, &agg_map) {
                        oe.expr = agg_expr;
                    }
                }
            }
        }
    }

    // Now mutate the SELECT body
    if let SetExpr::Select(sel) = q.body.as_mut() {
        if has_distinct {
            // DISTINCT present — remove GROUP BY (it's redundant with DISTINCT)
            sel.group_by = GroupByExpr::Expressions(vec![], vec![]);
        } else if has_group_by {
            // Collect missing non-aggregate columns from SELECT projection
            let missing = collect_missing_cols(&sel.projection, &gb_exprs, &sel.from);
            if let GroupByExpr::Expressions(ref mut exprs, _) = sel.group_by {
                exprs.extend(missing);
            }
        }

        // HAVING alias expansion: replace aliases with their underlying expressions
        if sel.having.is_some() {
            let alias_map = build_alias_map(&sel.projection);
            if let Some(ref mut having) = sel.having {
                expand_aliases_in_expr(having, &alias_map);
            }
        }

        // Recurse into subqueries in FROM
        for twj in &mut sel.from {
            transform_table_with_joins(twj);
        }
    }

    // ORDER BY a column the grouping does not settle. SQLite takes such a
    // column from some row of the group; PostgreSQL refuses the statement
    // ("must appear in the GROUP BY clause or be used in an aggregate
    // function"). Plex's music pages ask this way: an artist's popular
    // tracks are `group by lower(metadata_items.title) order by ...,
    // grandparents.title_sort, parents.title_sort, parents.year, ...`, and
    // every artist page and every `group=title` listing answered 500
    // (2026-12-13: the first music section on PostgreSQL). The selected id
    // joins the GROUP BY above, which settles metadata_items' own columns
    // (its primary key), but not the joined albums' and artists'. Each such
    // column is read through min(): one value per group, as SQLite gives,
    // and no group is split, which adding the joined ids would do to a
    // statement that selects only aggregates.
    if is_select && has_group_by && !has_distinct {
        let grouped: Vec<Expr> = match q.body.as_ref() {
            SetExpr::Select(sel) => match &sel.group_by {
                GroupByExpr::Expressions(exprs, _) => exprs.clone(),
                _ => vec![],
            },
            _ => vec![],
        };
        if let Some(ob) = &mut q.order_by {
            if let OrderByKind::Expressions(exprs) = &mut ob.kind {
                for oe in exprs.iter_mut() {
                    settle_ungrouped_columns(&mut oe.expr, &grouped);
                }
            }
        }
    }

    // NULLS FIRST: when GROUP BY is present and no ORDER BY exists,
    // add ORDER BY 1 NULLS FIRST to ensure SOCI sees NULLs first
    // (prevents "Null value not allowed" errors).
    if is_select && has_group_by && !has_distinct && q.order_by.is_none() {
        q.order_by = Some(OrderBy {
            kind: OrderByKind::Expressions(vec![OrderByExpr {
                expr: Expr::Value(ValueWithSpan {
                    value: Value::Number("1".to_string(), false),
                    span: Span::empty(),
                }),
                options: OrderByOptions {
                    asc: None,
                    nulls_first: Some(true),
                },
                with_fill: None,
            }]),
            interpolate: None,
        });
    }

    // GROUP BY + existing ORDER BY: each expr that does not say where its
    // NULLs go gets SQLite's place for them, first ascending and last
    // descending. (This added NULLS FIRST whatever the direction, which for a
    // descending term is PostgreSQL's own default and the wrong end.) A term
    // Plex never leaves NULL is not told, as in any other statement
    // (query.rs, state_sqlite_null_order).
    if is_select && has_group_by && !has_distinct {
        if let Some(ref mut ob) = q.order_by {
            if let OrderByKind::Expressions(ref mut exprs) = ob.kind {
                for oe in exprs.iter_mut() {
                    if oe.options.nulls_first.is_none() && !crate::query::sorts_no_null(&oe.expr) {
                        oe.options.nulls_first = Some(oe.options.asc != Some(false));
                    }
                }
            }
        }
    }
}

fn transform_table_with_joins(twj: &mut TableWithJoins) {
    transform_table_factor(&mut twj.relation);
    for join in &mut twj.joins {
        transform_table_factor(&mut join.relation);
    }
}

fn transform_table_factor(tf: &mut TableFactor) {
    if let TableFactor::Derived { subquery, .. } = tf {
        transform_query(subquery);
    }
}

// ─── Aggregate detection ──────────────────────────────────────────────────────

const AGGREGATE_FUNCTIONS: &[&str] = &[
    "count",
    "sum",
    "avg",
    "min",
    "max",
    "group_concat",
    "string_agg",
    "array_agg",
    "bool_and",
    "bool_or",
    "every",
    "bit_and",
    "bit_or",
    "stddev",
    "stddev_pop",
    "stddev_samp",
    "variance",
    "var_pop",
    "var_samp",
    "percentile_cont",
    "percentile_disc",
    "first",
    "last",
];

fn is_aggregate_name(name: &str) -> bool {
    AGGREGATE_FUNCTIONS.contains(&name.to_lowercase().as_str())
}

fn func_name_str(func: &Function) -> String {
    func.name
        .0
        .first()
        .and_then(|p| match p {
            ObjectNamePart::Identifier(i) => Some(i.value.to_lowercase()),
            _ => None,
        })
        .unwrap_or_default()
}

/// Returns true if the expression should be skipped from GROUP BY expansion:
/// - aggregate function calls
/// - literals (numbers, strings, booleans, null)
/// - CASE expressions
/// - subqueries
/// - non-column expressions (arithmetic etc.)
fn should_skip(expr: &Expr) -> bool {
    match expr {
        Expr::Function(func) => is_aggregate_name(&func_name_str(func)),
        Expr::Value(_) => true,
        Expr::Case { .. } => true,
        Expr::Subquery(_) | Expr::InSubquery { .. } | Expr::Exists { .. } => true,
        Expr::Cast { .. } => false, // e.g. CAST(col AS type) — include
        Expr::BinaryOp { .. } | Expr::UnaryOp { .. } => true,
        Expr::Nested(inner) => should_skip(inner),
        _ => false,
    }
}

/// Extract the bare column name(s) from a SELECT item expression.
/// Returns None if the expression is not a simple column reference.
fn expr_column_key(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Identifier(ident) => Some(ident.value.to_lowercase()),
        Expr::CompoundIdentifier(parts) => {
            // e.g. t.name → "t.name"
            let s = parts
                .iter()
                .map(|p| p.value.to_lowercase())
                .collect::<Vec<_>>()
                .join(".");
            Some(s)
        }
        Expr::Nested(inner) => expr_column_key(inner),
        _ => None,
    }
}

/// Check whether `expr` is already present in `group_by` list.
fn expr_in_group_by(expr: &Expr, group_by: &[Expr]) -> bool {
    let key = expr_column_key(expr);
    for gb in group_by {
        // Direct equality
        if exprs_equivalent(expr, gb) {
            return true;
        }
        // Match by column key: handle "t.name" vs "name"
        if let (Some(ref k), Some(ref gbk)) = (&key, expr_column_key(gb)) {
            // When both are fully qualified (have dots), compare full keys
            // to avoid false matches like "a.id" == "b.id"
            if k.contains('.') && gbk.contains('.') {
                if k == gbk {
                    return true;
                }
            } else {
                // At least one is unqualified: compare bare column names
                let k_bare = k.rsplit('.').next().unwrap_or(k);
                let gbk_bare = gbk.rsplit('.').next().unwrap_or(gbk);
                if k_bare == gbk_bare {
                    return true;
                }
            }
        }
    }
    false
}

/// Check two expressions for equivalence (simplified: structural equality).
fn exprs_equivalent(a: &Expr, b: &Expr) -> bool {
    // Use Display for comparison (handles formatting differences)
    format!("{}", a).to_lowercase() == format!("{}", b).to_lowercase()
}

/// Extract table names (or aliases) from the FROM clause, as written there:
/// Plex has aliases with capitals (`grandparentsSettings`), which are quoted by
/// now and are another name in lower case.
fn collect_table_names_from_from(from: &[TableWithJoins]) -> Vec<Ident> {
    let mut names = Vec::new();
    for twj in from {
        if let Some(name) = table_factor_name(&twj.relation) {
            names.push(name);
        }
        for join in &twj.joins {
            if let Some(name) = table_factor_name(&join.relation) {
                names.push(name);
            }
        }
    }
    names
}

/// Get the effective name (alias or table name) from a TableFactor.
fn table_factor_name(tf: &TableFactor) -> Option<Ident> {
    match tf {
        TableFactor::Table { name, alias, .. } => {
            if let Some(a) = alias {
                Some(a.name.clone())
            } else {
                name.0.last().and_then(|p| match p {
                    ObjectNamePart::Identifier(i) => Some(i.clone()),
                    _ => None,
                })
            }
        }
        TableFactor::Derived { alias, .. } => alias.as_ref().map(|a| a.name.clone()),
        _ => None,
    }
}

/// Build a `table.id` compound identifier expression.
fn make_table_dot_id(table: &Ident) -> Expr {
    Expr::CompoundIdentifier(vec![table.clone(), Ident::new("id")])
}

/// Collect SELECT projection columns that are not aggregates and not in GROUP BY.
/// When wildcards are present alongside GROUP BY, adds `table.id` for each
/// wildcarded table so PostgreSQL's strict GROUP BY is satisfied.
fn collect_missing_cols(
    projection: &[SelectItem],
    group_by: &[Expr],
    from: &[TableWithJoins],
) -> Vec<Expr> {
    let mut missing = Vec::new();
    for item in projection {
        match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                if should_skip(e) {
                    continue;
                }
                if expr_in_group_by(e, group_by) {
                    continue;
                }
                missing.push(e.clone());
            }
            SelectItem::QualifiedWildcard(kind, _) => {
                // Extract table name from `table.*` and add `table.id` to GROUP BY
                if let SelectItemQualifiedWildcardKind::ObjectName(ref name) = kind {
                    if let Some(last) = name.0.last() {
                        let table_name = match last {
                            ObjectNamePart::Identifier(i) => i.clone(),
                            _ => continue,
                        };
                        let id_expr = make_table_dot_id(&table_name);
                        if !expr_in_group_by(&id_expr, group_by) {
                            missing.push(id_expr);
                        }
                    }
                }
            }
            SelectItem::Wildcard(_) => {
                // Bare `*`: add `table.id` for every table in FROM
                let table_names = collect_table_names_from_from(from);
                for table_name in &table_names {
                    let id_expr = make_table_dot_id(table_name);
                    if !expr_in_group_by(&id_expr, group_by) {
                        missing.push(id_expr);
                    }
                }
            }
        }
    }
    missing
}

// ─── ORDER BY aggregate map ───────────────────────────────────────────────────

/// Map from bare column name → aggregate expression containing that column.
/// E.g. `max(viewed_at)` in SELECT → ("viewed_at", Expr::Function(max(viewed_at)))
type AggMap = Vec<(String, Expr)>;

fn build_agg_map_from_projection(projection: &[SelectItem]) -> AggMap {
    let mut map = Vec::new();
    for item in projection {
        let expr = match item {
            SelectItem::UnnamedExpr(e) => e,
            SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => continue,
        };
        if let Expr::Function(func) = expr {
            if is_aggregate_name(&func_name_str(func)) {
                // Extract the first argument as the key
                if let FunctionArguments::List(ref al) = func.args {
                    for arg in &al.args {
                        if let FunctionArg::Unnamed(FunctionArgExpr::Expr(inner)) = arg {
                            if let Some(key) = expr_column_key(inner) {
                                let bare_key = key.rsplit('.').next().unwrap_or(&key).to_string();
                                map.push((bare_key, expr.clone()));
                            }
                        }
                    }
                }
            }
        }
    }
    map
}

/// If `expr` (an ORDER BY expression) is a bare column that appears as an arg
/// of an aggregate in the SELECT, return the aggregate expression.
fn find_agg_for_expr(expr: &Expr, agg_map: &AggMap) -> Option<Expr> {
    let key = expr_column_key(expr)?;
    let bare_key = key.rsplit('.').next().unwrap_or(&key).to_string();
    for (col, agg_expr) in agg_map {
        if col == &bare_key {
            return Some(agg_expr.clone());
        }
    }
    None
}

// ─── ORDER BY columns outside the grouping ───────────────────────────────────

/// Wraps in `min()` every `table.column` of an ORDER BY expression that the
/// GROUP BY list `grouped` does not settle. A column is settled when the
/// list holds it, holds its table's `id` (Plex's primary key everywhere, so
/// PostgreSQL reads the table's other columns as dependent on it), or holds
/// the expression it stands in (`lower(t.title)` grouped and ordered by).
/// Left alone: an unqualified name (a select alias, or a column PostgreSQL
/// resolves itself), anything inside an aggregate or a window function, and
/// a subquery. A GROUP BY that names a bare `id` or the bare column settles
/// it too: which table it means is PostgreSQL's to say, and a statement
/// that runs today must not change.
fn settle_ungrouped_columns(expr: &mut Expr, grouped: &[Expr]) {
    if grouped.iter().any(|g| exprs_equivalent(expr, g)) {
        return;
    }
    match expr {
        Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
            if !column_is_grouped(&parts[0].value, &parts[1].value, grouped) {
                let column = std::mem::replace(expr, _make_null());
                *expr = make_min(column);
            }
        }
        Expr::Nested(inner)
        | Expr::UnaryOp { expr: inner, .. }
        | Expr::Cast { expr: inner, .. }
        | Expr::Collate { expr: inner, .. } => settle_ungrouped_columns(inner, grouped),
        Expr::BinaryOp { left, right, .. } => {
            settle_ungrouped_columns(left, grouped);
            settle_ungrouped_columns(right, grouped);
        }
        Expr::Function(func) => {
            if is_aggregate_name(&func_name_str(func)) || func.over.is_some() {
                return;
            }
            if let FunctionArguments::List(ref mut al) = func.args {
                for arg in al.args.iter_mut() {
                    if let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = arg {
                        settle_ungrouped_columns(e, grouped);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Whether the GROUP BY list settles `table.column`: see
/// [`settle_ungrouped_columns`].
fn column_is_grouped(table: &str, column: &str, grouped: &[Expr]) -> bool {
    let (table, column) = (table.to_lowercase(), column.to_lowercase());
    grouped.iter().any(|g| {
        let mut g = g;
        while let Expr::Nested(inner) = g {
            g = inner;
        }
        match g {
            Expr::Identifier(ident) => {
                let name = ident.value.to_lowercase();
                name == "id" || name == column
            }
            Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
                let name = parts[1].value.to_lowercase();
                parts[0].value.to_lowercase() == table && (name == "id" || name == column)
            }
            _ => false,
        }
    })
}

/// `min(<expr>)`.
fn make_min(expr: Expr) -> Expr {
    Expr::Function(Function {
        name: ObjectName(vec![ObjectNamePart::Identifier(Ident::new("min"))]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: vec![FunctionArg::Unnamed(FunctionArgExpr::Expr(expr))],
            clauses: vec![],
        }),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: vec![],
    })
}

// ─── One row a group ─────────────────────────────────────────────────────────

/// The derived table `pick_one_row_per_group` selects from.
const PICKED: &str = "picked";

/// Rewrites a grouped SELECT of columns its GROUP BY does not settle so that
/// it answers one row a group, as SQLite does.
///
/// SQLite takes such a column from one row of the group: the row that holds
/// the value when the statement asks for a single `max()` or `min()`, else
/// the first it read. PostgreSQL refuses the statement, and adding the column
/// to the GROUP BY, which is what `collect_missing_cols` does, makes it valid
/// by splitting the group. Plex's On Deck asks for a show's latest view,
/// `select grandparents.id, ..., parent_index, "index", max(viewed_at) ...
/// group by grandparents.id`, and got a row for every episode ever watched;
/// a listing grouped by title (`group by lower(metadata_items.title)`)
/// listed every item.
///
/// PostgreSQL's own word for it is DISTINCT ON, with the aggregates read as
/// window functions over the same grouping:
///
/// ```sql
/// SELECT picked.c1 AS id, picked.c2 AS "index", picked.c3 AS max FROM (
///   SELECT DISTINCT ON (g.id) g.id AS c1, v."index" AS c2,
///          max(v.at) OVER (PARTITION BY g.id) AS c3
///     FROM ... ORDER BY g.id, v.at DESC NULLS LAST, v.id, g.id
/// ) AS picked ORDER BY picked.c3 DESC
/// ```
///
/// A column selected this way keeps its table and column in the result's
/// description, which is where its declared type is read from.
///
/// Left as it was, columns added to the GROUP BY: a statement whose selected
/// columns are all settled, and its sort with them (nothing is split), and one this form cannot say
/// (a HAVING, a wildcard, an aggregate over DISTINCT values, a subquery in
/// what is selected or ordered by, an expression with no name of its own).
fn pick_one_row_per_group(q: &mut Query) {
    let SetExpr::Select(sel) = q.body.as_ref() else {
        return;
    };
    let GroupByExpr::Expressions(group_by, modifiers) = &sel.group_by else {
        return;
    };
    if group_by.is_empty()
        || !modifiers.is_empty()
        || !matches!(sel.distinct, None | Some(Distinct::Distinct))
        || sel.having.is_some()
        || sel.qualify.is_some()
        || !sel.named_window.is_empty()
    {
        return;
    }

    // The selected expressions and the names they are answered under.
    let mut selected: Vec<(Expr, Ident)> = Vec::new();
    for item in &sel.projection {
        let named = match item {
            SelectItem::ExprWithAlias { expr, alias } => Some((expr.clone(), alias.clone())),
            SelectItem::UnnamedExpr(e) => output_name(e).map(|name| (e.clone(), name)),
            _ => None,
        };
        let Some(named) = named else { return };
        selected.push(named);
    }

    // The grouping, with a select alias or position as what it stands for.
    let alias_map = build_alias_map(&sel.projection);
    let mut keys: Vec<Expr> = Vec::new();
    for g in group_by {
        let mut key = g.clone();
        if let Some(n) = position_of(&key) {
            let Some((e, _)) = n.checked_sub(1).and_then(|i| selected.get(i)) else {
                return;
            };
            key = e.clone();
        } else {
            expand_aliases_in_expr(&mut key, &alias_map);
        }
        keys.push(key);
    }

    // One row a group is distinct already when the grouping is selected.
    if sel.distinct.is_some()
        && !keys
            .iter()
            .all(|k| selected.iter().any(|(e, _)| exprs_equivalent(e, k)))
    {
        return;
    }

    let mut order: Vec<OrderByExpr> = match &q.order_by {
        None => vec![],
        Some(OrderBy {
            kind: OrderByKind::Expressions(exprs),
            interpolate: None,
        }) => exprs.clone(),
        Some(_) => return,
    };
    if !keys.iter().all(is_plain_key) || order.iter().any(|oe| is_rowid(&oe.expr)) {
        return;
    }

    let mut extremes: Vec<Function> = Vec::new();
    for e in selected
        .iter()
        .map(|(e, _)| e)
        .chain(order.iter().map(|oe| &oe.expr))
    {
        if !note_aggregates(e, &mut extremes) {
            return;
        }
    }

    // Settled, there is nothing to pick: unless the sort reads a column that
    // is not, which SQLite takes from the row of the extreme too. With no
    // extreme SQLite's row is its own affair, and `settle_ungrouped_columns`
    // answers. The extreme's own column sorts as the extreme does.
    if selected.iter().all(|(e, _)| is_settled(e, &keys)) {
        let [extreme] = extremes.as_slice() else {
            return;
        };
        let of = sole_argument(extreme);
        let settled = |oe: &OrderByExpr| {
            let mut e = oe.expr.clone();
            expand_aliases_in_expr(&mut e, &alias_map);
            position_of(&e).is_some()
                || is_settled(&e, &keys)
                || of.is_some_and(|of| exprs_equivalent(&e, of))
        };
        if order.iter().all(settled) {
            return;
        }
    }

    // Which row stands for its group: the extreme's, then the first by id.
    let mut pick: Vec<OrderByExpr> = keys.iter().cloned().map(plain_order).collect();
    if let [extreme] = extremes.as_slice() {
        if let Some(of) = sole_argument(extreme) {
            pick.push(OrderByExpr {
                expr: of.clone(),
                options: OrderByOptions {
                    asc: Some(func_name_str(extreme) == "min"),
                    nulls_first: Some(false),
                },
                with_fill: None,
            });
        }
    }
    pick.extend(
        tables_with_an_id(&sel.from)
            .iter()
            .map(|t| plain_order(make_table_dot_id(t))),
    );

    let mut inner_items: Vec<SelectItem> = Vec::new();
    let mut outer_items: Vec<SelectItem> = Vec::new();
    for (i, (mut expr, name)) in selected.into_iter().enumerate() {
        window_aggregates(&mut expr, &keys);
        let column = Ident::new(format!("c{}", i + 1));
        inner_items.push(SelectItem::ExprWithAlias {
            expr,
            alias: column.clone(),
        });
        outer_items.push(SelectItem::ExprWithAlias {
            expr: picked_column(column),
            alias: name,
        });
    }
    for (i, oe) in order.iter_mut().enumerate() {
        // A position or a select alias means the same outside.
        if position_of(&oe.expr).is_some() {
            continue;
        }
        if let Expr::Identifier(id) = &oe.expr {
            if alias_map.iter().any(|(a, _)| *a == id.value.to_lowercase()) {
                continue;
            }
        }
        // The collation stays with the sort it is for.
        let mut target = &mut oe.expr;
        while let Expr::Collate { expr, .. } | Expr::Nested(expr) = target {
            target = expr.as_mut();
        }
        let column = Ident::new(format!("o{}", i + 1));
        let mut expr = std::mem::replace(target, picked_column(column.clone()));
        window_aggregates(&mut expr, &keys);
        inner_items.push(SelectItem::ExprWithAlias {
            expr,
            alias: column,
        });
    }
    if order.is_empty() {
        let mut first = plain_order(Expr::Value(ValueWithSpan {
            value: Value::Number("1".to_string(), false),
            span: Span::empty(),
        }));
        first.options.nulls_first = Some(true);
        order.push(first);
    }

    let mut inner = sel.as_ref().clone();
    let mut outer = sel.as_ref().clone();
    // A select alias the WHERE reads goes by another name inside.
    crate::query::expand_projection_aliases(&mut inner);
    inner.distinct = Some(Distinct::On(keys));
    inner.group_by = GroupByExpr::Expressions(vec![], vec![]);
    inner.projection = inner_items;

    // One row a group is distinct already, checked above; left in place, what
    // the ORDER BY reads would be added to the columns Plex asked for.
    outer.distinct = None;
    outer.group_by = GroupByExpr::Expressions(vec![], vec![]);
    outer.selection = None;
    outer.projection = outer_items;
    outer.from = vec![TableWithJoins {
        relation: TableFactor::Derived {
            lateral: false,
            subquery: Box::new(Query {
                with: None,
                body: Box::new(SetExpr::Select(Box::new(inner))),
                order_by: Some(OrderBy {
                    kind: OrderByKind::Expressions(pick),
                    interpolate: None,
                }),
                limit_clause: None,
                fetch: None,
                locks: vec![],
                for_clause: None,
                settings: None,
                format_clause: None,
                pipe_operators: vec![],
            }),
            alias: Some(TableAlias {
                explicit: true,
                name: Ident::new(PICKED),
                columns: vec![],
            }),
            sample: None,
        },
        joins: vec![],
    }];
    *q.body = SetExpr::Select(Box::new(outer));
    q.order_by = Some(OrderBy {
        kind: OrderByKind::Expressions(order),
        interpolate: None,
    });
}

fn picked_column(column: Ident) -> Expr {
    Expr::CompoundIdentifier(vec![Ident::new(PICKED), column])
}

fn plain_order(expr: Expr) -> OrderByExpr {
    OrderByExpr {
        expr,
        options: OrderByOptions {
            asc: None,
            nulls_first: None,
        },
        with_fill: None,
    }
}

/// `2` in `GROUP BY 2` or `ORDER BY 2`.
fn position_of(e: &Expr) -> Option<usize> {
    match e {
        Expr::Value(ValueWithSpan {
            value: Value::Number(n, _),
            ..
        }) => n.parse().ok(),
        _ => None,
    }
}

/// The name PostgreSQL gives a selected expression that has no alias, for the
/// ones that have one of their own: a column's, a function's.
fn output_name(e: &Expr) -> Option<Ident> {
    match e {
        Expr::Identifier(i) => Some(i.clone()),
        Expr::CompoundIdentifier(parts) => parts.last().cloned(),
        Expr::Nested(inner) => output_name(inner),
        Expr::Function(f) => match f.name.0.last() {
            Some(ObjectNamePart::Identifier(i)) => Some(Ident::new(i.value.to_lowercase())),
            _ => None,
        },
        _ => None,
    }
}

/// The tables of `plex_schema.sql` that have an `id`, in order.
pub const TABLES_WITH_AN_ID: &[&str] = &[
    "accounts",
    "activities",
    "blobs",
    "custom_channels",
    "devices",
    "directories",
    "download_queue_items",
    "download_queues",
    "external_metadata_items",
    "external_metadata_sources",
    "hub_templates",
    "library_section_permissions",
    "library_sections",
    "locatables",
    "location_places",
    "locations",
    "media_grabs",
    "media_item_settings",
    "media_items",
    "media_part_settings",
    "media_parts",
    "media_provider_resources",
    "media_stream_settings",
    "media_streams",
    "media_subscriptions",
    "metadata_agent_provider_group_items",
    "metadata_agent_provider_groups",
    "metadata_agent_providers",
    "metadata_item_accounts",
    "metadata_item_clusterings",
    "metadata_item_clusters",
    "metadata_item_setting_markers",
    "metadata_item_settings",
    "metadata_item_views",
    "metadata_items",
    "metadata_relations",
    "play_queue_generators",
    "play_queue_items",
    "play_queues",
    "plugin_prefixes",
    "plugins",
    "preferences",
    "remote_id_translation",
    "schema_migrations",
    "section_locations",
    "statistics_bandwidth",
    "statistics_media",
    "statistics_resources",
    "taggings",
    "tags",
    "versioned_metadata_items",
    "view_settings",
];

/// The names in FROM, as written there, whose rows an `id` puts in order: the
/// tables known to have one. A subquery, a WITH name, a search index or a
/// table this does not know may have none, and naming it would refuse the
/// statement for the sake of which of several equal rows is taken.
fn tables_with_an_id(from: &[TableWithJoins]) -> Vec<Ident> {
    from.iter()
        .flat_map(|twj| std::iter::once(&twj.relation).chain(twj.joins.iter().map(|j| &j.relation)))
        .filter(|tf| match tf {
            TableFactor::Table { name, .. } => name.0.last().is_some_and(|p| {
                matches!(p, ObjectNamePart::Identifier(i)
                    if TABLES_WITH_AN_ID.contains(&i.value.to_lowercase().as_str()))
            }),
            _ => false,
        })
        .filter_map(table_factor_name)
        .collect()
}

/// Whether PostgreSQL's planner can be given `e` as a grouping more than
/// once: `query` rewrites a CASE and a comparison where it finds them, which
/// is not in every place this form repeats the key, and DISTINCT ON has to
/// match the ORDER BY to the letter.
fn is_plain_key(e: &Expr) -> bool {
    match e {
        Expr::Identifier(_) | Expr::CompoundIdentifier(_) | Expr::Value(_) => true,
        Expr::Nested(inner)
        | Expr::Cast { expr: inner, .. }
        | Expr::Collate { expr: inner, .. } => is_plain_key(inner),
        Expr::Function(f) => match &f.args {
            FunctionArguments::List(al) => al.args.iter().all(|a| match a {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => is_plain_key(e),
                _ => false,
            }),
            _ => false,
        },
        _ => false,
    }
}

/// `rowid`, which `query` takes out of an ORDER BY where it finds it there.
fn is_rowid(e: &Expr) -> bool {
    match e {
        Expr::Identifier(i) => i.value.eq_ignore_ascii_case("rowid"),
        _ => false,
    }
}

/// An aggregate call. `max(a, b)` and `min(a, b)` are not: SQLite's scalar
/// functions of those names take two arguments or more, and `functions`
/// writes them GREATEST and LEAST.
fn is_aggregate_call(f: &Function) -> bool {
    let name = func_name_str(f);
    is_aggregate_name(&name)
        && !(matches!(name.as_str(), "max" | "min")
            && matches!(&f.args, FunctionArguments::List(al) if al.args.len() > 1))
}

/// Whether every column `e` reads outside an aggregate is settled by the
/// grouping: see [`settle_ungrouped_columns`], whose rule this is, with an
/// unqualified name settled by a key of that name or by any table's `id`.
fn is_settled(e: &Expr, keys: &[Expr]) -> bool {
    if keys.iter().any(|k| exprs_equivalent(e, k)) {
        return true;
    }
    match e {
        Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
            column_is_grouped(&parts[0].value, &parts[1].value, keys)
        }
        Expr::Identifier(ident) => keys.iter().any(|k| {
            expr_column_key(k).is_some_and(|k| {
                let bare = k.rsplit('.').next().unwrap_or(&k);
                bare == "id" || bare == ident.value.to_lowercase()
            })
        }),
        Expr::Nested(inner)
        | Expr::UnaryOp { expr: inner, .. }
        | Expr::Cast { expr: inner, .. }
        | Expr::Collate { expr: inner, .. } => is_settled(inner, keys),
        Expr::BinaryOp { left, right, .. } => is_settled(left, keys) && is_settled(right, keys),
        Expr::Function(func) => {
            if is_aggregate_call(func) || func.over.is_some() {
                return true;
            }
            match &func.args {
                FunctionArguments::List(al) => al.args.iter().all(|a| match a {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => is_settled(e, keys),
                    _ => true,
                }),
                _ => true,
            }
        }
        // Anything else is left to the rule it had.
        _ => true,
    }
}

/// Looks through `e` for what `pick_one_row_per_group` has to turn into a
/// window function, and collects its distinct `max()` and `min()` calls.
/// False for what has no such form.
fn note_aggregates(e: &Expr, extremes: &mut Vec<Function>) -> bool {
    visit_expressions(e, |x| {
        match x {
            Expr::Subquery(_) | Expr::InSubquery { .. } | Expr::Exists { .. } => {
                return ControlFlow::Break(())
            }
            Expr::Function(f) if f.over.is_some() => return ControlFlow::Break(()),
            Expr::Function(f) if is_aggregate_call(f) => {
                let plain = match &f.args {
                    FunctionArguments::List(al) => {
                        al.duplicate_treatment.is_none() && al.clauses.is_empty()
                    }
                    _ => false,
                };
                if !plain || f.filter.is_some() || !f.within_group.is_empty() {
                    return ControlFlow::Break(());
                }
                if matches!(func_name_str(f).as_str(), "max" | "min")
                    && !extremes
                        .iter()
                        .any(|k| k.to_string().eq_ignore_ascii_case(&f.to_string()))
                {
                    extremes.push(f.clone());
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    })
    .is_continue()
}

fn sole_argument(f: &Function) -> Option<&Expr> {
    match &f.args {
        FunctionArguments::List(al) => match al.args.as_slice() {
            [FunctionArg::Unnamed(FunctionArgExpr::Expr(e))] => Some(e),
            _ => None,
        },
        _ => None,
    }
}

/// `max(x)` as `max(x) OVER (PARTITION BY <keys>)`.
fn window_aggregates(e: &mut Expr, keys: &[Expr]) {
    let _ = visit_expressions_mut(e, |x| {
        if let Expr::Function(f) = x {
            if is_aggregate_call(f) {
                f.over = Some(WindowType::WindowSpec(WindowSpec {
                    window_name: None,
                    partition_by: keys.to_vec(),
                    order_by: vec![],
                    window_frame: None,
                }));
            }
        }
        ControlFlow::<()>::Continue(())
    });
}

// ─── HAVING alias expansion ───────────────────────────────────────────────────

/// Build a map from alias name → expression for SELECT aliases.
/// E.g. `count(media_items.id) AS cnt` → ("cnt", Expr::Function(count(…)))
pub(crate) fn build_alias_map(projection: &[SelectItem]) -> Vec<(String, Expr)> {
    let mut map = Vec::new();
    for item in projection {
        if let SelectItem::ExprWithAlias { expr, alias } = item {
            map.push((alias.value.to_lowercase(), expr.clone()));
        }
    }
    map
}

/// Replace bare identifier references in an expression with their aliased
/// expressions. E.g. `cnt = 0` → `count(media_items.id) = 0`. Subqueries are
/// left alone: an alias is not visible inside one.
pub(crate) fn expand_aliases_in_expr(expr: &mut Expr, alias_map: &[(String, Expr)]) {
    match expr {
        Expr::Identifier(ident) => {
            let name = ident.value.to_lowercase();
            for (alias, replacement) in alias_map {
                if &name == alias {
                    *expr = replacement.clone();
                    return;
                }
            }
        }
        Expr::BinaryOp { left, right, .. } => {
            expand_aliases_in_expr(left, alias_map);
            expand_aliases_in_expr(right, alias_map);
        }
        Expr::UnaryOp { expr: inner, .. }
        | Expr::Nested(inner)
        | Expr::Cast { expr: inner, .. }
        | Expr::IsNull(inner)
        | Expr::IsNotNull(inner)
        | Expr::IsTrue(inner)
        | Expr::IsNotTrue(inner)
        | Expr::IsFalse(inner)
        | Expr::IsNotFalse(inner)
        | Expr::Collate { expr: inner, .. } => {
            expand_aliases_in_expr(inner, alias_map);
        }
        Expr::IsDistinctFrom(a, b) | Expr::IsNotDistinctFrom(a, b) => {
            expand_aliases_in_expr(a, alias_map);
            expand_aliases_in_expr(b, alias_map);
        }
        Expr::InList {
            expr: inner, list, ..
        } => {
            expand_aliases_in_expr(inner, alias_map);
            for e in list {
                expand_aliases_in_expr(e, alias_map);
            }
        }
        Expr::InSubquery { expr: inner, .. } => {
            expand_aliases_in_expr(inner, alias_map);
        }
        Expr::Between {
            expr: inner,
            low,
            high,
            ..
        } => {
            expand_aliases_in_expr(inner, alias_map);
            expand_aliases_in_expr(low, alias_map);
            expand_aliases_in_expr(high, alias_map);
        }
        Expr::Like {
            expr: inner,
            pattern,
            ..
        }
        | Expr::ILike {
            expr: inner,
            pattern,
            ..
        }
        | Expr::SimilarTo {
            expr: inner,
            pattern,
            ..
        } => {
            expand_aliases_in_expr(inner, alias_map);
            expand_aliases_in_expr(pattern, alias_map);
        }
        Expr::Function(func) => {
            if let FunctionArguments::List(ref mut al) = func.args {
                for arg in &mut al.args {
                    if let FunctionArg::Unnamed(FunctionArgExpr::Expr(e))
                    | FunctionArg::Named {
                        arg: FunctionArgExpr::Expr(e),
                        ..
                    } = arg
                    {
                        expand_aliases_in_expr(e, alias_map);
                    }
                }
            }
        }
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            if let Some(op) = operand {
                expand_aliases_in_expr(op, alias_map);
            }
            for cw in conditions {
                expand_aliases_in_expr(&mut cw.condition, alias_map);
                expand_aliases_in_expr(&mut cw.result, alias_map);
            }
            if let Some(er) = else_result {
                expand_aliases_in_expr(er, alias_map);
            }
        }
        _ => {}
    }
}

// ─── Helpers ──────────────────────────────────────────────────────────────────

fn _make_null() -> Expr {
    Expr::Value(ValueWithSpan {
        value: Value::Null,
        span: Span::empty(),
    })
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use crate::translate;

    #[test]
    fn rewrite_groupby__groupby_adds_missing_column() {
        let r = translate("SELECT id, name, title FROM t GROUP BY id").unwrap();
        let sql = r.sql.to_uppercase();
        assert!(sql.contains("GROUP BY"));
        // name and title should be added
        assert!(
            sql.contains("NAME") && sql.contains("TITLE"),
            "Expected NAME and TITLE in GROUP BY, got: {}",
            r.sql
        );
    }

    #[test]
    fn rewrite_groupby__groupby_skips_aggregate() {
        let r = translate("SELECT id, count(*) as cnt FROM t GROUP BY id").unwrap();
        let sql = r.sql.to_uppercase();
        // count(*) should NOT appear in GROUP BY
        let gb_pos = sql.find("GROUP BY").unwrap();
        let after_gb = &sql[gb_pos..];
        assert!(
            !after_gb.contains("COUNT"),
            "COUNT should not be in GROUP BY, got: {}",
            r.sql
        );
    }

    #[test]
    fn rewrite_groupby__groupby_already_complete() {
        let r = translate("SELECT id, name FROM t GROUP BY id, name").unwrap();
        // name should NOT be doubled
        let count = r.sql.to_lowercase().matches("name").count();
        // appears in SELECT and GROUP BY = 2 times, not 3
        assert!(
            count <= 2,
            "name should not be duplicated, got sql: {}",
            r.sql
        );
    }

    #[test]
    fn rewrite_groupby__groupby_distinct_removes_groupby() {
        let r = translate(
            "SELECT DISTINCT metadata_item_clusterings.id, title \
             FROM metadata_item_clusterings GROUP BY title ORDER BY title",
        )
        .unwrap();
        // DISTINCT present → GROUP BY should be removed
        assert!(
            !r.sql.to_uppercase().contains("GROUP BY"),
            "GROUP BY should be removed when DISTINCT, got: {}",
            r.sql
        );
    }

    #[test]
    fn rewrite_groupby__groupby_plex_external_metadata() {
        // Real Plex query: GROUP BY title, one row a title
        let r = translate(
            "SELECT external_metadata_items.id,uri,user_title,library_section_id,\
             metadata_type,year,added_at,updated_at,extra_data,title \
             FROM external_metadata_items \
             group by title order by added_at",
        )
        .unwrap();
        let sql = r.sql.to_lowercase();
        assert!(
            sql.contains("select distinct on (title) external_metadata_items.id as c1"),
            "{}",
            r.sql
        );
        assert!(!sql.contains("group by"), "{}", r.sql);
    }

    #[test]
    fn rewrite_groupby__groupby_plex_viewed_at_order_by() {
        // When GROUP BY is present and ORDER BY uses non-aggregated col that has max() in SELECT
        let r = translate(
            "SELECT metadata_item_id, max(viewed_at) FROM metadata_item_views \
             GROUP BY metadata_item_id ORDER BY viewed_at DESC",
        )
        .unwrap();
        let sql = r.sql.to_lowercase();
        // ORDER BY viewed_at should become ORDER BY max(viewed_at)
        assert!(
            sql.contains("max(viewed_at)") || sql.contains("order by max"),
            "ORDER BY should use max(viewed_at), got: {}",
            r.sql
        );
    }

    #[test]
    fn rewrite_groupby__groupby_table_dot_column() {
        let r = translate("SELECT t.id, t.name, count(*) FROM t GROUP BY t.id").unwrap();
        let sql = r.sql.to_lowercase();
        let gb_pos = sql.find("group by").unwrap();
        let after_gb = &sql[gb_pos..];
        assert!(
            after_gb.contains("t.name") || after_gb.contains("name"),
            "t.name should be added to GROUP BY, got: {}",
            r.sql
        );
    }

    #[test]
    fn rewrite_groupby__groupby_preserves_having() {
        let r =
            translate("SELECT id, name, count(*) as cnt FROM t GROUP BY id HAVING count(*) > 1")
                .unwrap();
        assert!(
            r.sql.to_uppercase().contains("HAVING"),
            "HAVING should be preserved, got: {}",
            r.sql
        );
    }

    #[test]
    fn rewrite_groupby__groupby_no_groupby_unchanged() {
        let r = translate("SELECT id, name FROM t").unwrap();
        assert!(
            !r.sql.to_uppercase().contains("GROUP BY"),
            "Should not add GROUP BY, got: {}",
            r.sql
        );
    }

    #[test]
    fn rewrite_groupby__qualified_wildcard_adds_table_id() {
        // Real Plex pattern: SELECT table.* with GROUP BY from another table's column
        let r = translate(
            "SELECT metadata_items.*, metadata_item_settings.* \
             FROM metadata_items \
             LEFT JOIN metadata_item_settings ON metadata_item_settings.id = metadata_items.id \
             GROUP BY metadata_items.id",
        )
        .unwrap();
        let sql = r.sql.to_lowercase();
        let gb_pos = sql.find("group by").unwrap();
        let after_gb = &sql[gb_pos..];
        // metadata_item_settings.id should be added to GROUP BY
        assert!(
            after_gb.contains("metadata_item_settings.id"),
            "metadata_item_settings.id should be in GROUP BY, got: {}",
            r.sql
        );
        // metadata_items.id should already be there (it was in original GROUP BY)
        assert!(
            after_gb.contains("metadata_items.id"),
            "metadata_items.id should be in GROUP BY, got: {}",
            r.sql
        );
    }

    #[test]
    fn rewrite_groupby__bare_wildcard_adds_all_table_ids() {
        // Bare * with GROUP BY should add table.id for all FROM tables
        let r = translate(
            "SELECT * FROM metadata_items \
             LEFT JOIN metadata_item_settings ON metadata_item_settings.id = metadata_items.id \
             GROUP BY metadata_items.id",
        )
        .unwrap();
        let sql = r.sql.to_lowercase();
        let gb_pos = sql.find("group by").unwrap();
        let after_gb = &sql[gb_pos..];
        assert!(
            after_gb.contains("metadata_item_settings.id"),
            "metadata_item_settings.id should be in GROUP BY for bare *, got: {}",
            r.sql
        );
    }

    #[test]
    fn rewrite_groupby__qualified_wildcard_no_dup_when_already_in_groupby() {
        // If table.id is already in GROUP BY, don't duplicate it
        let r = translate("SELECT t.* FROM t GROUP BY t.id").unwrap();
        let sql = r.sql.to_lowercase();
        let gb_pos = sql.find("group by").unwrap();
        let after_gb = &sql[gb_pos..];
        // Count occurrences of "id" in GROUP BY — should be exactly 1
        let id_count = after_gb.matches("id").count();
        assert!(
            id_count == 1,
            "t.id should appear exactly once in GROUP BY, got: {}",
            r.sql
        );
    }

    /// An artist page's popular tracks, as Plex asks for them (2026-12-13:
    /// every artist page of the first music section answered 500): one track
    /// a title, sorted by its own columns and its own album's and artist's.
    #[test]
    fn rewrite_groupby__order_by_joined_columns_under_group_by_title() {
        let r = translate(
            "select metadata_items.id from metadata_items \
             join metadata_items as parents on parents.id=metadata_items.parent_id \
             join metadata_items as grandparents on grandparents.id=parents.parent_id \
             where metadata_items.library_section_id in (69) and (metadata_items.metadata_type=10 \
             and grandparents.id=cast('65772' as integer) and metadata_items.rating_count>=1) \
             group by lower(metadata_items.title) \
             order by metadata_items.rating_count desc, grandparents.title_sort collate icu_root asc, \
             parents.title_sort collate icu_root asc, parents.year asc, metadata_items.absolute_index asc, \
             metadata_items.`index` asc, metadata_items.title_sort collate icu_root asc, metadata_items.id asc \
             limit 6",
        )
        .unwrap();
        let sql = r.sql.to_lowercase();
        for want in [
            "select distinct on (lower(metadata_items.title)) metadata_items.id as c1",
            "grandparents.title_sort as o2",
            "order by picked.o1 desc nulls last, (picked.o2) collate plex.icu_root asc",
            "limit 6",
        ] {
            assert!(sql.contains(want), "want {want:?} in: {}", r.sql);
        }
        for unwanted in ["min(", "group by"] {
            assert!(!sql.contains(unwanted), "no {unwanted:?} in: {}", r.sql);
        }
    }

    /// A statement that selects only aggregates keeps its groups: the
    /// ordering column is read through min(), not added to the GROUP BY.
    #[test]
    fn rewrite_groupby__order_by_ungrouped_column_keeps_the_groups() {
        let r = translate(
            "select count(*) from metadata_items \
             join metadata_items as parents on parents.id=metadata_items.parent_id \
             group by lower(metadata_items.title) order by parents.year desc, metadata_items.title_sort asc",
        )
        .unwrap();
        let sql = r.sql.to_lowercase();
        assert!(
            sql.contains("group by lower(metadata_items.title) order by"),
            "{}",
            r.sql
        );
        assert!(sql.contains("min(parents.year)"), "{}", r.sql);
        assert!(sql.contains("min(metadata_items.title_sort)"), "{}", r.sql);
    }

    /// What the grouping settles is left as written: the grouped column,
    /// the grouped expression, a column of a table grouped by its id, an
    /// aggregate, and an unqualified name.
    #[test]
    fn rewrite_groupby__order_by_grouped_columns_left_alone() {
        for sql_in in [
            "select parents.id, count(*) from metadata_items join metadata_items as parents on parents.id=metadata_items.parent_id group by parents.id order by parents.title_sort asc",
            "select metadata_items.year, count(*) from metadata_items group by metadata_items.year order by metadata_items.year desc",
            "select count(*) from metadata_items group by lower(metadata_items.title) order by lower(metadata_items.title) asc",
            "select metadata_item_id, max(viewed_at) from metadata_item_views group by metadata_item_id order by max(metadata_item_views.viewed_at) desc",
            "select tags.id, count(*) as cnt from tags group by tags.id order by cnt desc",
            "select id, count(*) from metadata_items group by id order by metadata_items.title_sort asc",
        ] {
            let r = translate(sql_in).unwrap();
            let sql = r.sql.to_lowercase();
            assert!(!sql.contains("min("), "nothing to settle in {sql_in:?}, got: {}", r.sql);
        }
    }
}
