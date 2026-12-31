use sqlparser::ast::Statement;

use crate::{collation, cte, groupby, notin, query};

use super::rules::{RewriteContext, RewriteRule};

struct GroupByRule;
struct QueryRule;
struct CollationRule;
struct CteRule;
struct NotInRule;

impl RewriteRule for GroupByRule {
    fn name(&self) -> &'static str {
        "groupby"
    }

    fn apply(&self, stmt: &mut Statement, _ctx: &mut RewriteContext<'_>) {
        groupby::transform(stmt);
    }
}

impl RewriteRule for QueryRule {
    fn name(&self) -> &'static str {
        "query"
    }

    fn apply(&self, stmt: &mut Statement, _ctx: &mut RewriteContext<'_>) {
        query::transform(stmt);
    }
}

impl RewriteRule for CollationRule {
    fn name(&self) -> &'static str {
        "collation"
    }

    fn apply(&self, stmt: &mut Statement, _ctx: &mut RewriteContext<'_>) {
        collation::transform(stmt);
    }
}

// After the placeholders are numbered and the query rule has put a limit in
// one form: it moves a recursion's limit, parameter and all.
impl RewriteRule for CteRule {
    fn name(&self) -> &'static str {
        "cte"
    }

    fn apply(&self, stmt: &mut Statement, _ctx: &mut RewriteContext<'_>) {
        cte::transform(stmt);
    }
}

// Last: it sees a statement as the rules before it leave it, and only
// rewrites its tag exclusions (`NOT IN` over a tag's items).
impl RewriteRule for NotInRule {
    fn name(&self) -> &'static str {
        "notin"
    }

    fn apply(&self, stmt: &mut Statement, _ctx: &mut RewriteContext<'_>) {
        notin::transform(stmt);
    }
}

pub fn plex_rules() -> Vec<Box<dyn RewriteRule>> {
    vec![
        Box::new(GroupByRule),
        Box::new(QueryRule),
        Box::new(CollationRule),
        Box::new(CteRule),
        Box::new(NotInRule),
    ]
}
