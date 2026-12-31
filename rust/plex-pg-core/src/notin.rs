//! Module: notin
//!
//! A tag's exclusion is written so that PostgreSQL can estimate it.
//!
//! An account whose share excludes labels (`label!=A,B` on plex.tv) has one
//! clause a label, at each level of a title, on every hub and search
//! statement Plex runs for it:
//!
//! ```sql
//! grandparents.id NOT IN (SELECT taggings.metadata_item_id FROM taggings
//!     JOIN tags ON tags.id = taggings.tag_id WHERE tags.id = 171983)
//! ```
//!
//! The check itself is cheap: the subquery is hashed once and removes a
//! handful of rows. What it costs is the plan. PostgreSQL has no statistics
//! for `NOT IN (subquery)` and takes each one to keep half the rows, so three
//! labels leave an eighth: it expected 8 of a library's 1,472 films, drove
//! the join from them and walked every title's taggings before it applied
//! the search term. Measured on the owner's library, 2026-12-30, the same
//! statement without and with three exclusions: the "recently added" query
//! of a show library 70 ms and 120 ms, a search's actor query (`Bl*`) 17 ms
//! and 660 ms. A member's search took two to three times the owner's.
//!
//! The clause is rewritten to the same test on an array:
//!
//! ```sql
//! (grandparents.id <> ALL(ARRAY(SELECT taggings.metadata_item_id FROM taggings
//!     JOIN tags ON tags.id = taggings.tag_id WHERE tags.id = 171983)))
//! ```
//!
//! PostgreSQL runs the subquery once a statement, and estimates a `<> ALL`
//! over an array it has not seen as keeping nearly every row, which is what
//! an excluded label does: the plan is the one the statement has with no
//! exclusion (57 ms and 8 ms for the two above), and planning takes no
//! longer. `x NOT IN (subquery)` and `x <> ALL (ARRAY(subquery))` are one
//! test: true when no row equals `x`, false when one does, and NULL when
//! none does and a row or `x` is NULL; over no rows both are true, of a NULL
//! `x` too. So the rewrite holds wherever the clause stands (under an OR, in
//! a CASE, on the NULL side of an outer join), and it is put in parentheses
//! because `<>` binds more loosely than `NOT IN` did.
//!
//! Two other forms were measured and are not used. `NOT EXISTS` with the
//! item compared inside the subquery becomes an anti-join a clause: planning
//! took 24 ms with 18 of them and 237 ms with 60 (Plex was seen sending 60),
//! and three labels on 83 to 103 shows were joined by a scan of their lists
//! for every row: 233 ms where the arrays take 112 ms. Keeping the `NOT IN`
//! beside the array (`NOT IN (...) OR <> ALL (...)`, for the estimate alone)
//! left the hub statements as slow as they were: the subquery in the filter
//! is itself what turns the plan.
//!
//! What it costs: the array is searched from its start for every row the
//! clause is asked of, where `NOT IN` looked a row up in a hash, so a clause
//! costs (rows) x (titles that carry the tag), at about 4 ns each. Six
//! labels of 83 to 745 titles at three levels of 14,000 episodes added 78 ms
//! to the hub statement above (104 ms to 182 ms), and took the search's from
//! 208 ms to 18 ms. A tag on thousands of titles, excluded over hundreds of
//! thousands of rows, would cost seconds: this is for tags on few titles,
//! which is why only a subquery that names its tags by id is rewritten, and
//! one over every tagging is never.
//!
//! What is rewritten, and nothing else:
//!
//! - `<name>.id NOT IN (<subquery>)`, the left side a table's or an alias's
//!   own `id`;
//! - the subquery `SELECT taggings.metadata_item_id FROM taggings`, alone or
//!   with `JOIN tags ON tags.id = taggings.tag_id`, and nothing else in it
//!   (no DISTINCT, GROUP BY, ORDER BY, LIMIT, set operation, alias or other
//!   table);
//! - whose WHERE holds the tags to an id or a list of ids: `tags.id = N`,
//!   `taggings.tag_id = N` or either `IN (N, ...)`, alone or as one of the
//!   conditions an AND joins.
//!
//! Anything else keeps the `NOT IN` Plex wrote.

use std::ops::ControlFlow;

use sqlparser::ast::{
    BinaryOperator, Expr, Function, FunctionArguments, GroupByExpr, Ident, Join, JoinConstraint,
    JoinOperator, ObjectName, ObjectNamePart, Query, SelectItem, SetExpr, Statement, TableFactor,
    Value, ValueWithSpan, VisitMut, VisitorMut,
};

/// The table a tag exclusion reads, the column it reads of it, and the
/// column that names the tag.
const TAGGINGS: &str = "taggings";
const TAGGED_ITEM: &str = "metadata_item_id";
const TAGGING_TAG: &str = "tag_id";
/// The table the subquery may join, and its key.
const TAGS: &str = "tags";
const TAG_KEY: &str = "id";
/// The key of the row a tag excludes.
const ITEM_KEY: &str = "id";

pub fn transform(stmt: &mut Statement) {
    let mut v = TagExclusions;
    let _ = stmt.visit(&mut v);
}

struct TagExclusions;

impl VisitorMut for TagExclusions {
    type Break = ();

    // Every expression of the statement comes through here, a subquery's too.
    fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Self::Break> {
        let Expr::InSubquery {
            expr: item,
            subquery,
            negated: true,
        } = expr
        else {
            return ControlFlow::Continue(());
        };
        if !is_column(item, None, ITEM_KEY) || !is_tag_items(subquery) {
            return ControlFlow::Continue(());
        }
        let all = Expr::AllOp {
            left: item.clone(),
            compare_op: BinaryOperator::NotEq,
            right: Box::new(array_of(subquery.as_ref().clone())),
        };
        *expr = Expr::Nested(Box::new(all));
        ControlFlow::Continue(())
    }
}

/// `ARRAY(<query>)`, as sqlparser reads it back.
fn array_of(query: Query) -> Expr {
    Expr::Function(Function {
        name: ObjectName::from(vec![Ident::new("ARRAY")]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::Subquery(Box::new(query)),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: vec![],
    })
}

/// Whether `expr` is `<table>.<column>`, of `table` if one is given and of
/// any table or alias if not.
fn is_column(expr: &Expr, table: Option<&str>, column: &str) -> bool {
    let Expr::CompoundIdentifier(parts) = expr else {
        return false;
    };
    let [of, name] = parts.as_slice() else {
        return false;
    };
    table.is_none_or(|t| of.value.eq_ignore_ascii_case(t))
        && name.value.eq_ignore_ascii_case(column)
}

/// Whether `query` is the items of tags named by id: `SELECT
/// taggings.metadata_item_id FROM taggings [JOIN tags ON tags.id =
/// taggings.tag_id] WHERE <the tags' ids>`, and nothing more.
fn is_tag_items(query: &Query) -> bool {
    if query.with.is_some()
        || query.order_by.is_some()
        || query.limit_clause.is_some()
        || query.fetch.is_some()
        || !query.locks.is_empty()
        || query.for_clause.is_some()
        || query.settings.is_some()
        || query.format_clause.is_some()
        || !query.pipe_operators.is_empty()
    {
        return false;
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    if select.distinct.is_some()
        || select.top.is_some()
        || select.exclude.is_some()
        || select.into.is_some()
        || !select.lateral_views.is_empty()
        || select.prewhere.is_some()
        || !select.connect_by.is_empty()
        || !select.cluster_by.is_empty()
        || !select.distribute_by.is_empty()
        || !select.sort_by.is_empty()
        || select.having.is_some()
        || !select.named_window.is_empty()
        || select.qualify.is_some()
        || select.value_table_mode.is_some()
    {
        return false;
    }
    if !matches!(&select.group_by, GroupByExpr::Expressions(by, with) if by.is_empty() && with.is_empty())
    {
        return false;
    }

    let [SelectItem::UnnamedExpr(column)] = select.projection.as_slice() else {
        return false;
    };
    if !is_column(column, Some(TAGGINGS), TAGGED_ITEM) {
        return false;
    }

    let [tables] = select.from.as_slice() else {
        return false;
    };
    if !is_table(&tables.relation, TAGGINGS) {
        return false;
    }
    let tags_joined = match tables.joins.as_slice() {
        [] => false,
        [join] if is_tags_join(join) => true,
        _ => return false,
    };

    select
        .selection
        .as_ref()
        .is_some_and(|w| names_tags(w, tags_joined))
}

/// A table read as it stands, under its own name.
fn is_table(factor: &TableFactor, table: &str) -> bool {
    let TableFactor::Table {
        name,
        alias: None,
        args: None,
        with_hints,
        version: None,
        with_ordinality: false,
        partitions,
        json_path: None,
        sample: None,
        index_hints,
    } = factor
    else {
        return false;
    };
    if !with_hints.is_empty() || !partitions.is_empty() || !index_hints.is_empty() {
        return false;
    }
    matches!(name.0.as_slice(), [ObjectNamePart::Identifier(ident)] if ident.value.eq_ignore_ascii_case(table))
}

/// `JOIN tags ON tags.id = taggings.tag_id`: each tagging beside its tag.
fn is_tags_join(join: &Join) -> bool {
    let (JoinOperator::Join(JoinConstraint::On(on)) | JoinOperator::Inner(JoinConstraint::On(on))) =
        &join.join_operator
    else {
        return false;
    };
    !join.global && is_table(&join.relation, TAGS) && is_tag_of_tagging(on)
}

/// `tags.id = taggings.tag_id`, either way round.
fn is_tag_of_tagging(on: &Expr) -> bool {
    let Expr::BinaryOp {
        left,
        op: BinaryOperator::Eq,
        right,
    } = on
    else {
        return false;
    };
    let pair = |tag: &Expr, tagging: &Expr| {
        is_column(tag, Some(TAGS), TAG_KEY) && is_column(tagging, Some(TAGGINGS), TAGGING_TAG)
    };
    pair(left, right) || pair(right, left)
}

/// Whether a WHERE holds the tags to an id or a list of ids, itself or in
/// one of the conditions an AND joins. That is what bounds the array: the
/// titles that carry those tags.
fn names_tags(condition: &Expr, tags_joined: bool) -> bool {
    let is_tag = |e: &Expr| {
        is_column(e, Some(TAGGINGS), TAGGING_TAG)
            || (tags_joined && is_column(e, Some(TAGS), TAG_KEY))
    };
    match condition {
        Expr::Nested(inner) => names_tags(inner, tags_joined),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => names_tags(left, tags_joined) || names_tags(right, tags_joined),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } => (is_tag(left) && is_id(right)) || (is_tag(right) && is_id(left)),
        Expr::InList {
            expr,
            list,
            negated: false,
        } => is_tag(expr) && !list.is_empty() && list.iter().all(is_id),
        _ => false,
    }
}

/// A number, or a parameter bound to one.
fn is_id(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Value(ValueWithSpan {
            value: Value::Number(..) | Value::Placeholder(_),
            ..
        })
    )
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use sqlparser::dialect::PostgreSqlDialect;
    use sqlparser::parser::Parser;

    use crate::translate;

    fn sql(input: &str) -> String {
        translate(input)
            .unwrap_or_else(|e| panic!("did not translate: {e}\n  in: {input}"))
            .sql
    }

    /// A label's titles, in Plex's spelling.
    const LABEL: &str = "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id where tags.id=";

    /// One label kept off one level of a title, as PostgreSQL is given it.
    fn excluded(item: &str, tag: u32) -> String {
        format!(
            "({item} <> ALL(ARRAY(SELECT taggings.metadata_item_id FROM taggings \
             JOIN tags ON tags.id = taggings.tag_id WHERE tags.id = {tag})))"
        )
    }

    // The "recently added" statement of a show library, as Plex ran it for a
    // member whose share excludes three labels (talos, 2026-12-30: the
    // statement PostgreSQL logged, in Plex's own spelling).
    #[test]
    fn rewrite_notin__a_hubs_label_exclusions_are_array_tests() {
        let input = format!(
            "select distinct metadata_items.id as id, parents.id as parent_id, grandparents.id as grandparent_id, \
             metadata_items.added_at as added_at, metadata_items.library_section_id as library_section_id, \
             grandparents.extra_data as extra_data from metadata_items \
             join metadata_items as parents on metadata_items.parent_id=parents.id \
             join metadata_items as grandparents on parents.parent_id=grandparents.id \
             where metadata_items.library_section_id in (4) and ((metadata_items.metadata_type=4 or metadata_items.metadata_type=10) \
             and (grandparents.id not in ({LABEL}171983) and grandparents.id not in ({LABEL}172984) \
             and grandparents.id not in ({LABEL}177461))) order by metadata_items.added_at desc limit 200"
        );
        let out = sql(&input);
        let expected = format!(
            "WHERE metadata_items.library_section_id IN (4) AND ((metadata_items.metadata_type = 4 OR metadata_items.metadata_type = 10) \
             AND ({} AND {} AND {})) ORDER BY metadata_items.added_at DESC LIMIT 200",
            excluded("grandparents.id", 171983),
            excluded("grandparents.id", 172984),
            excluded("grandparents.id", 177461),
        );
        assert!(out.ends_with(&expected), "sql={out}");
        assert!(!out.contains("NOT IN"), "sql={out}");
    }

    // A search's tag statement, the one that took 660 ms for a member and
    // 17 ms for the owner.
    #[test]
    fn rewrite_notin__a_searchs_label_exclusions_are_array_tests() {
        let input = format!(
            "select distinct(tags.id) from metadata_items join taggings on taggings.metadata_item_id=metadata_items.id \
             join tags on tags.id=taggings.tag_id join fts4_tag_titles_icu on fts4_tag_titles_icu.rowid=tags.id \
             where fts4_tag_titles_icu.tag match 'Bl*' and tag_type=6 and metadata_items.library_section_id in (3) \
             and (metadata_items.metadata_type=1 and (metadata_items.id not in ({LABEL}171983) \
             and metadata_items.id not in ({LABEL}172984))) group by tags.id order by count(*) desc limit 100"
        );
        let out = sql(&input);
        let expected = format!(
            "AND (metadata_items.metadata_type = 1 AND ({} AND {})) \
             GROUP BY tags.id ORDER BY count(*) DESC NULLS FIRST LIMIT 100",
            excluded("metadata_items.id", 171983),
            excluded("metadata_items.id", 172984),
        );
        assert!(out.ends_with(&expected), "sql={out}");
        assert!(!out.contains("NOT IN"), "sql={out}");
    }

    // The two forms are one test whatever stands around them, so the clause
    // is rewritten where it stands: a hub of mixed types excludes a label of
    // its episodes alone (an OR), and an item an outer join may leave NULL
    // is a NULL to both.
    #[test]
    fn rewrite_notin__an_exclusion_is_rewritten_wherever_it_stands() {
        let out = sql(&format!(
            "select metadata_items.id from metadata_items join metadata_items as parents on parents.id=metadata_items.parent_id \
             where metadata_items.library_section_id in (4) and (metadata_items.metadata_type<>4 or parents.id not in ({LABEL}7))"
        ));
        assert!(
            out.ends_with(&format!(
                "AND (metadata_items.metadata_type <> 4 OR {})",
                excluded("parents.id", 7)
            )),
            "sql={out}"
        );

        let out = sql(&format!(
            "select metadata_items.id from metadata_items left join metadata_items as parents on parents.id=metadata_items.parent_id \
             where not (parents.id not in ({LABEL}7))"
        ));
        assert!(
            out.ends_with(&format!("WHERE NOT ({})", excluded("parents.id", 7))),
            "sql={out}"
        );

        let out = sql(&format!(
            "select case when metadata_items.id not in ({LABEL}7) then 1 else 0 end from metadata_items \
             where metadata_items.id in (select media_items.metadata_item_id from media_items \
             where media_items.metadata_item_id not in ({LABEL}8) and metadata_items.id not in ({LABEL}9))"
        ));
        assert!(
            out.contains(&format!(
                "CASE WHEN {} THEN 1 ELSE 0 END",
                excluded("metadata_items.id", 7)
            )),
            "sql={out}"
        );
        // In the subquery: its own `id` is rewritten, another column is not.
        assert!(
            out.contains("media_items.metadata_item_id NOT IN (SELECT"),
            "sql={out}"
        );
        assert!(out.contains(&excluded("metadata_items.id", 9)), "sql={out}");
    }

    // `<>` binds more loosely than `NOT IN`: what is compared with the
    // clause's answer must still be compared with all of it.
    #[test]
    fn rewrite_notin__the_array_test_is_parenthesised() {
        let out = sql(&format!(
            "select metadata_items.id from metadata_items where metadata_items.id not in ({LABEL}7) = metadata_items.metadata_type"
        ));
        assert!(
            out.ends_with(&format!(
                "WHERE {} = metadata_items.metadata_type",
                excluded("metadata_items.id", 7)
            )),
            "sql={out}"
        );
    }

    // The other ways a subquery names its tags by id.
    #[test]
    fn rewrite_notin__tags_named_by_id_are_rewritten() {
        let cases = [
            (
                "select taggings.metadata_item_id from taggings where taggings.tag_id=7",
                "SELECT taggings.metadata_item_id FROM taggings WHERE taggings.tag_id = 7",
            ),
            (
                "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id where tags.id in (7,8,9)",
                "SELECT taggings.metadata_item_id FROM taggings JOIN tags ON tags.id = taggings.tag_id WHERE tags.id IN (7, 8, 9)",
            ),
            (
                "select taggings.metadata_item_id from taggings inner join tags on taggings.tag_id=tags.id where 7=tags.id",
                "SELECT taggings.metadata_item_id FROM taggings INNER JOIN tags ON taggings.tag_id = tags.id WHERE 7 = tags.id",
            ),
            (
                "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id where tags.tag_type=11 and (tags.id=7)",
                "SELECT taggings.metadata_item_id FROM taggings JOIN tags ON tags.id = taggings.tag_id WHERE tags.tag_type = 11 AND (tags.id = 7)",
            ),
            (
                "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id where tags.id=?",
                "SELECT taggings.metadata_item_id FROM taggings JOIN tags ON tags.id = taggings.tag_id WHERE tags.id = $1",
            ),
        ];
        for (subquery, expected) in cases {
            let out = sql(&format!(
                "select metadata_items.id from metadata_items where metadata_items.id not in ({subquery})"
            ));
            assert_eq!(
                out,
                format!(
                    "SELECT metadata_items.id FROM metadata_items WHERE (metadata_items.id <> ALL(ARRAY({expected})))"
                )
            );
        }
    }

    /// Statements this module must hand on as Plex wrote them.
    fn kept(input: &str) {
        let out = sql(input);
        assert!(out.contains("NOT IN (SELECT"), "rewritten: {out}");
        assert!(!out.contains("ALL("), "rewritten: {out}");
    }

    #[test]
    fn rewrite_notin__only_a_rows_own_id_is_rewritten() {
        // Not the key.
        kept(&format!(
            "select metadata_items.id from metadata_items where metadata_items.parent_id not in ({LABEL}7)"
        ));
        // No table named.
        kept(&format!(
            "select id from metadata_items where id not in ({LABEL}7)"
        ));
        // An expression.
        kept(&format!(
            "select metadata_items.id from metadata_items where metadata_items.id + 0 not in ({LABEL}7)"
        ));
    }

    // The array is searched for every row: a subquery that is not held to
    // tags named by id may be every tagging there is, and keeps the hash
    // `NOT IN` gives it. So does any other shape.
    #[test]
    fn rewrite_notin__only_the_items_of_tags_named_by_id_are_rewritten() {
        let cases = [
            // Every tagging, or every tagging of a kind.
            "select taggings.metadata_item_id from taggings",
            "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id",
            "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id where tags.tag_type=11",
            "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id where tags.id=7 or tags.tag_type=11",
            "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id where tags.id<>7",
            "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id where tags.id not in (7,8)",
            "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id where tags.id=tags.parent_id",
            "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id where tags.id in (select 7)",
            "select taggings.metadata_item_id from taggings where tags.id=7",
            "select taggings.metadata_item_id from taggings where taggings.id=7",
            // Another shape of query.
            "select distinct taggings.metadata_item_id from taggings where taggings.tag_id=7",
            "select taggings.metadata_item_id from taggings where taggings.tag_id=7 limit 5",
            "select taggings.metadata_item_id from taggings where taggings.tag_id=7 order by taggings.id",
            "select taggings.metadata_item_id from taggings where taggings.tag_id=7 group by taggings.metadata_item_id",
            "select taggings.metadata_item_id from taggings where taggings.tag_id=7 union select 1",
            "select taggings.tag_id from taggings where taggings.tag_id=7",
            "select metadata_item_id from taggings where taggings.tag_id=7",
            "select taggings.metadata_item_id, taggings.tag_id from taggings where taggings.tag_id=7",
            // Other tables, or these under other names.
            "select t.metadata_item_id from taggings as t where t.tag_id=7",
            "select taggings.metadata_item_id from taggings as t where taggings.tag_id=7",
            "select taggings.metadata_item_id from taggings left join tags on tags.id=taggings.tag_id where tags.id=7",
            "select taggings.metadata_item_id from taggings, tags where tags.id=taggings.tag_id and tags.id=7",
            "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.metadata_item_id where tags.id=7",
            "select taggings.metadata_item_id from taggings join tags as t on t.id=taggings.tag_id where taggings.tag_id=7",
            "select taggings.metadata_item_id from taggings join media_items on media_items.id=taggings.tag_id where taggings.tag_id=7",
            "select taggings.metadata_item_id from taggings join media_items as tags on tags.id=taggings.tag_id where tags.id=7",
            "select taggings.metadata_item_id from taggings join tags on tags.id=taggings.tag_id join media_items on media_items.id=taggings.metadata_item_id where tags.id=7",
            "select media_items.metadata_item_id from media_items where media_items.id=7",
        ];
        for subquery in cases {
            kept(&format!(
                "select metadata_items.id from metadata_items where metadata_items.id not in ({subquery})"
            ));
        }
    }

    // A positive tag filter is an IN, which PostgreSQL plans as a semi-join.
    #[test]
    fn rewrite_notin__an_in_is_left_alone() {
        let out = sql(&format!(
            "select metadata_items.id from metadata_items where metadata_items.id in ({LABEL}7)"
        ));
        assert!(out.contains("metadata_items.id IN (SELECT"), "sql={out}");
        assert!(!out.contains("ALL("), "sql={out}");
    }

    #[test]
    fn rewrite_idempotence__notin_output_translates_to_itself() {
        let input = format!(
            "select metadata_items.id from metadata_items join metadata_items as parents on parents.id=metadata_items.parent_id \
             where metadata_items.library_section_id in (3) and (metadata_items.id not in ({LABEL}7) and parents.id not in ({LABEL}8))"
        );
        let once = sql(&input);
        assert!(once.contains("<> ALL(ARRAY("), "sql={once}");
        assert_eq!(sql(&once), once);
    }

    #[test]
    fn validation_output__notin_output_is_postgresql() {
        let out = sql(&format!(
            "select distinct(tags.id) from metadata_items join taggings on taggings.metadata_item_id=metadata_items.id \
             join tags on tags.id=taggings.tag_id where tag_type=6 and metadata_items.library_section_id in (3) \
             and (metadata_items.metadata_type=1 and (metadata_items.id not in ({LABEL}171983))) \
             group by tags.id order by count(*) desc limit 100"
        ));
        assert!(out.contains("<> ALL(ARRAY("), "sql={out}");
        Parser::parse_sql(&PostgreSqlDialect {}, &out)
            .unwrap_or_else(|e| panic!("not PostgreSQL: {e}\n  sql: {out}"));
    }
}
