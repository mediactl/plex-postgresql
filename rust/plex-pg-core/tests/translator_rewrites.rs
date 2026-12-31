//! Regression tests for the 2026-10-16 shim audit's translator items
//! (docs/audits/2026-10-16-shim-audit.md): each test names the audit item
//! it holds and asserts the translated SQL.

use plex_pg_core::translate;

fn sql(input: &str) -> String {
    translate(input)
        .unwrap_or_else(|e| panic!("did not translate: {e}\n  in: {input}"))
        .sql
}

// ─── #4: a projection alias used in WHERE ────────────────────────────────────

#[test]
fn audit_4_a_projection_alias_in_where_is_its_expression() {
    // Plex's Live TV guide: SQLite resolves the alias, PostgreSQL says the
    // column does not exist.
    let out = sql(
        "select min(begins_at, ends_at) as minimum_at from media_items \
         where minimum_at > ? order by minimum_at limit 1",
    );
    assert_eq!(
        out,
        "SELECT LEAST(begins_at, ends_at) AS minimum_at FROM media_items \
         WHERE LEAST(begins_at, ends_at) > $1 ORDER BY minimum_at NULLS FIRST LIMIT 1"
    );
}

#[test]
fn audit_4_an_alias_in_having_is_its_expression() {
    let out =
        sql("select channel_id, count(*) as n from media_items group by channel_id having n > 1");
    assert!(out.contains("HAVING count(*) > 1"), "{out}");
}

#[test]
fn audit_4_an_alias_that_names_a_real_column_is_left_to_the_column() {
    // SQLite resolves a column before an alias of the same name.
    let out = sql("select guid as title from metadata_items where title = 'x'");
    assert!(out.contains("WHERE title = 'x'"), "{out}");
}

// ─── #5: LIKE is case-insensitive, GLOB is not ───────────────────────────────

#[test]
fn audit_5_a_bare_like_is_ilike() {
    // SQLite's LIKE is ASCII case-insensitive: `studio LIKE 'a24'` finds A24.
    let out = sql("select id from metadata_items where studio like ?");
    assert_eq!(out, "SELECT id FROM metadata_items WHERE studio ILIKE $1");
    let out = sql("select id from metadata_items where studio not like 'a%' escape '\\'");
    assert_eq!(
        out,
        "SELECT id FROM metadata_items WHERE studio NOT ILIKE 'a%' ESCAPE '\\'"
    );
}

#[test]
fn audit_5_a_glob_is_an_anchored_case_sensitive_regular_expression() {
    let out = sql("select id from media_parts where file glob '/lib/*.mk?'");
    assert_eq!(
        out,
        "SELECT id FROM media_parts WHERE file ~ '^/lib/.*\\.mk.$'"
    );
    let out = sql("select id from media_parts where file not glob '[Aa]b(c)'");
    assert_eq!(
        out,
        "SELECT id FROM media_parts WHERE file !~ '^[Aa]b\\(c\\)$'"
    );
}

#[test]
fn audit_5_a_glob_built_from_a_bound_parameter_is_converted_at_run_time() {
    // The placeholder's number is the placeholder walker's business
    // (sqlparser's SIMILAR TO node, which carries the GLOB, is one it
    // visits once it walks with VisitorMut), so either spelling passes here.
    let out = sql("select id from media_parts where file glob '*' || ? || '*'").replace("$1", "?");
    assert_eq!(
        out,
        "SELECT id FROM media_parts WHERE file ~ ('^' || '.*' || \
         regexp_replace(regexp_replace(regexp_replace(?, '([\\\\.^$+(){}|])', '\\\\\\1', 'g'), \
         '\\*', '.*', 'g'), '\\?', '.', 'g') || '.*' || '$')"
    );
}

#[test]
fn audit_5_the_glob_function_form_is_the_same_match() {
    let out = sql("select id from media_parts where glob('a*', file)");
    assert_eq!(out, "SELECT id FROM media_parts WHERE file ~ '^a.*$'");
}

// ─── #10: a qualified column with COLLATE NOCASE ─────────────────────────────

#[test]
fn audit_10_a_qualified_column_collate_nocase_parses_and_lowers() {
    let out = sql(
        "select id from metadata_items where metadata_items.title collate nocase = ? \
         order by metadata_items.title_sort collate nocase",
    );
    assert_eq!(
        out,
        "SELECT id FROM metadata_items WHERE LOWER(metadata_items.title) = LOWER($1) \
         ORDER BY LOWER(metadata_items.title_sort) NULLS FIRST"
    );
}

// ─── #12: subqueries and JOIN … ON ───────────────────────────────────────────

#[test]
fn audit_12_rewrites_reach_in_subqueries_and_exists() {
    let out = sql("select id from metadata_items where id in \
         (select metadata_item_id from media_items where max(a, b) > 1 and id = '') \
         and exists (select 1 from tags where tag collate nocase = 'x')");
    assert!(out.contains("GREATEST(a, b) > 1 AND false"), "{out}");
    assert!(out.contains("LOWER(tag) = LOWER('x')"), "{out}");
}

#[test]
fn audit_12_rewrites_reach_join_on() {
    let out = sql("select m.id from metadata_items m \
         left join media_items mi on mi.metadata_item_id = m.id and mi.id = '' \
         and min(mi.a, mi.b) > 0");
    assert!(
        out.contains("ON mi.metadata_item_id = m.id AND false AND LEAST(mi.a, mi.b) > 0"),
        "{out}"
    );
}

#[test]
fn audit_12_a_scalar_subquery_is_entered() {
    let out = sql("select (select max(a, b) from t) from u");
    assert!(out.contains("(SELECT GREATEST(a, b) FROM t)"), "{out}");
}

// ─── #13: CASE 1/0 is boolean only where it is read as a condition ──────────

#[test]
fn audit_13_a_case_inside_an_aggregate_keeps_its_integers() {
    let out = sql("select sum(case when viewed_at > 0 then 1 else 0 end) from metadata_item_views");
    assert!(
        out.contains("sum(CASE WHEN viewed_at > 0 THEN 1 ELSE 0 END)"),
        "{out}"
    );
}

#[test]
fn audit_13_a_case_compared_or_added_keeps_its_integers() {
    let out = sql("select * from t where (case when a then 1 else 0 end) = 1");
    assert!(out.contains("(CASE WHEN a THEN 1 ELSE 0 END) = 1"), "{out}");
    let out = sql("select (case when a then 1 else 0 end) + 1 from t");
    assert!(out.contains("(CASE WHEN a THEN 1 ELSE 0 END) + 1"), "{out}");
}

#[test]
fn audit_13_a_case_as_a_condition_is_boolean() {
    let out = sql("select * from t where x = 1 and case when a then 1 else 0 end");
    assert!(
        out.contains("AND CASE WHEN a THEN true ELSE false END"),
        "{out}"
    );
    let out = sql("select * from t where not (case when a then 1 end)");
    assert!(out.contains("NOT (CASE WHEN a THEN true END)"), "{out}");
    let out = sql("select * from t join u on u.id = t.id and case when a then 1 else 0 end");
    assert!(
        out.contains("AND CASE WHEN a THEN true ELSE false END"),
        "{out}"
    );
}

#[test]
fn audit_13_a_case_with_mixed_integer_and_boolean_results_is_boolean_anywhere() {
    let out = sql("select (case when a then 0 else true end) from t");
    assert!(
        out.contains("CASE WHEN a THEN false ELSE true END"),
        "{out}"
    );
}

// ─── #14: column affinity from the schema ────────────────────────────────────

#[test]
fn audit_14_an_integer_column_is_not_cast_to_text() {
    let out = sql("select * from download_queue_items where status <> 1 and state = 0");
    assert_eq!(
        out,
        "SELECT * FROM download_queue_items WHERE status <> 1 AND state = 0"
    );
}

#[test]
fn audit_14_every_integer_column_folds_a_non_integer_string() {
    let out = sql(
        "select id from media_items where metadata_item_id = '' and section_location_id <> '' \
         and media_items.id = ''",
    );
    assert_eq!(
        out,
        "SELECT id FROM media_items WHERE false AND true AND false"
    );
    let out = sql("select id from metadata_items mi where mi.library_section_id = 'x'");
    assert_eq!(out, "SELECT id FROM metadata_items mi WHERE false");
}

#[test]
fn audit_14_an_integer_string_still_casts_and_a_real_one_is_a_number() {
    let out = sql("select id from media_items where metadata_item_id = '12' and duration > '1.5'");
    assert_eq!(
        out,
        "SELECT id FROM media_items WHERE metadata_item_id = CAST('12' AS INTEGER) AND duration > 1.5"
    );
}

#[test]
fn audit_14_an_in_list_drops_members_that_are_no_integer() {
    let out = sql("select id from metadata_items where id in ('', '3', 'x', 4)");
    assert_eq!(
        out,
        "SELECT id FROM metadata_items WHERE id IN (CAST('3' AS INTEGER), 4)"
    );
    let out = sql("select id from metadata_items where id in ('') and parent_id not in ('')");
    assert_eq!(out, "SELECT id FROM metadata_items WHERE false AND true");
}

#[test]
fn audit_14_ordering_follows_sqlite_affinity() {
    // Integer sorts before text: id < '' is true, id > '' false, and with
    // the literal on the left the other way round.
    let out =
        sql("select id from metadata_items where id < '' and id >= '' and '' > id and '' <= id");
    assert_eq!(
        out,
        "SELECT id FROM metadata_items WHERE true AND false AND true AND false"
    );
}

#[test]
fn audit_14_a_text_column_compared_with_a_number_casts_the_number() {
    let out = sql("select id from metadata_items where guid = 123 and title > 5");
    assert_eq!(
        out,
        "SELECT id FROM metadata_items WHERE guid = 123::TEXT AND title > 5::TEXT"
    );
}

#[test]
fn audit_14_a_column_is_judged_by_its_own_table_through_its_alias() {
    // version is text on schema_migrations and an integer on play_queues.
    let out = sql(
        "select sm.version from schema_migrations sm join play_queues pq on pq.id = 1 \
         where sm.version = 202608120900 and pq.version = '7'",
    );
    assert!(out.contains("sm.version = 202608120900::TEXT"), "{out}");
    assert!(out.contains("pq.version = CAST('7' AS INTEGER)"), "{out}");
}

#[test]
fn audit_14_a_correlated_subquery_sees_the_outer_table() {
    let out = sql("select id from metadata_items m where exists \
         (select 1 from media_items where media_items.metadata_item_id = m.id and m.guid = 5)");
    assert!(out.contains("m.guid = 5::TEXT"), "{out}");
}

#[test]
fn audit_14_a_bare_column_of_an_unknown_table_is_not_judged_by_an_outer_one() {
    // The subquery's table is not in the schema, so its `status` may be
    // anything; the outer download_queue_items.status must not decide it.
    let out = sql("select id from download_queue_items d where exists \
         (select 1 from unknown_t where status = '')");
    assert!(out.contains("WHERE status = ''"), "{out}");
}

// ─── #15: (metadata_type=18) alone is kept ───────────────────────────────────

#[test]
fn audit_15_a_collections_only_predicate_is_kept() {
    let out =
        sql("select id from metadata_items where library_section_id=? and (metadata_type=18)");
    assert_eq!(
        out,
        "SELECT id FROM metadata_items WHERE library_section_id = $1 AND (metadata_type = 18)"
    );
}

#[test]
fn audit_15_metadata_type_18_stays_in_an_or() {
    // Upstream dropped it against a 500 its C shim gave for collection rows (2025-12).
    // It is how PMS lists a library's collections among its items, and without it a
    // collection never showed in a library (2026-11-16).
    let out = sql("select id from metadata_items where (metadata_type=1 or metadata_type=18)");
    assert_eq!(
        out,
        "SELECT id FROM metadata_items WHERE (metadata_type = 1 OR metadata_type = 18)"
    );
}

// ─── #18: IS <expr>, the self-join rewrite, LIMIT -1, IS NULL DESC ──────────

#[test]
fn audit_18_is_against_an_expression_is_not_distinct_from() {
    // The placeholder's number is the placeholder walker's business (it
    // does not yet visit IS [NOT] DISTINCT FROM), so either spelling passes.
    let out = sql("select id from t where a is ? and b is not 3 and c is null and d is not null and e is not true")
        .replace("$1", "?");
    assert_eq!(
        out,
        "SELECT id FROM t WHERE a IS NOT DISTINCT FROM ? AND b IS DISTINCT FROM 3 \
         AND c IS NULL AND d IS NOT NULL AND e IS NOT TRUE"
    );
    let out = sql("select id from t where a is (select 1) and 'this is' = b");
    assert!(
        out.contains("a IS NOT DISTINCT FROM (SELECT 1) AND 'this is' = b"),
        "{out}"
    );
}

#[test]
fn audit_18_the_self_join_rewrite_keeps_a_left_join_left() {
    let out = sql("SELECT metadata_items.id FROM metadata_item_settings \
         LEFT JOIN metadata_items AS parents ON parents.id = metadata_items.parent_id \
         JOIN metadata_items ON metadata_items.id = metadata_item_settings.metadata_item_id \
         WHERE metadata_items.library_section_id = 1");
    assert_eq!(
        out,
        "SELECT mi.id FROM metadata_item_settings \
         JOIN metadata_items AS mi ON mi.id = metadata_item_settings.metadata_item_id \
         LEFT JOIN metadata_items AS parents ON parents.id = mi.parent_id \
         WHERE mi.library_section_id = 1"
    );
}

#[test]
fn audit_18_a_negative_limit_is_no_limit() {
    let out = sql("select id from t order by id limit -1");
    assert_eq!(out, "SELECT id FROM t ORDER BY id");
    let out = sql("select id from t limit -1 offset 5");
    assert_eq!(out, "SELECT id FROM t OFFSET 5");
    let out = sql("update t set a = 1 where b = 2 limit -1");
    assert_eq!(out, "UPDATE t SET a = 1 WHERE b = 2");
}

#[test]
fn audit_18_order_by_is_null_desc_puts_nulls_first() {
    let out = sql("select * from t order by y is null desc, y");
    assert_eq!(out, "SELECT * FROM t ORDER BY y NULLS FIRST");
    let out = sql("select * from t order by y is null, y desc");
    assert_eq!(out, "SELECT * FROM t ORDER BY y DESC NULLS LAST");
    let out = sql("select * from t order by y is not null, y");
    assert_eq!(out, "SELECT * FROM t ORDER BY y NULLS FIRST");
}

// SQLite sorts NULL below every value and PostgreSQL above it, so a term that
// does not say where its NULLs go is told SQLite's place: first ascending,
// last descending. A library sorted by rating or last viewed, descending,
// began with every item that has neither (the e2e suite's state.null-order).
#[test]
fn an_order_states_sqlites_place_for_nulls() {
    let out = sql(
        "select id from metadata_items order by rating desc, year, originally_available_at asc",
    );
    assert_eq!(
        out,
        "SELECT id FROM metadata_items ORDER BY rating DESC NULLS LAST, year NULLS FIRST, originally_available_at ASC NULLS FIRST"
    );
    // Plex's own word stands, written or as its IS NULL pattern.
    let out = sql("select id from t order by a desc nulls first, b is null, b, c nulls last");
    assert_eq!(
        out,
        "SELECT id FROM t ORDER BY a DESC NULLS FIRST, b NULLS LAST, c NULLS LAST"
    );
    // A subquery's order decides which rows its LIMIT keeps.
    let out = sql("select id from t where id in (select id from u order by seen desc limit 3)");
    assert_eq!(
        out,
        "SELECT id FROM t WHERE id IN (SELECT id FROM u ORDER BY seen DESC NULLS LAST LIMIT 3)"
    );
}

// What Plex never leaves NULL is left as it is, so an index read in order
// still answers it: a row's id, when it was added, an airing's channel and
// start; and a count or an IS NULL test, which have no NULL to place.
#[test]
fn an_order_by_what_is_never_null_is_left_alone() {
    let out = sql("select id from metadata_items order by metadata_items.added_at desc, metadata_items.id asc, media_items.width desc limit 5");
    assert_eq!(
        out,
        "SELECT id FROM metadata_items ORDER BY metadata_items.added_at DESC, metadata_items.id ASC, media_items.width DESC NULLS LAST LIMIT 5"
    );
    let out =
        sql("select id from media_items order by media_items.channel_id, media_items.begins_at");
    assert_eq!(
        out,
        "SELECT id FROM media_items ORDER BY media_items.channel_id, media_items.begins_at"
    );
    let out = sql("select id from t order by id desc");
    assert_eq!(out, "SELECT id FROM t ORDER BY id DESC");
    let out = sql("select t.id from t order by t.id, t.\"id\" desc, (t.id)");
    assert_eq!(out, "SELECT t.id FROM t ORDER BY t.id, t.\"id\" DESC, t.id");
    let out = sql("select a from t order by a is null");
    assert_eq!(out, "SELECT a FROM t ORDER BY a IS NULL");
}

// In a statement with a GROUP BY too: the pass there added NULLS FIRST
// whatever the direction, which for a descending term is the wrong end (On
// Deck's `ORDER BY max(viewed_at) DESC` among them).
#[test]
fn a_grouped_statements_descending_order_puts_nulls_last() {
    let out = sql("select guid, max(viewed_at) from metadata_item_views group by guid order by max(viewed_at) desc");
    assert!(
        out.ends_with("ORDER BY max(viewed_at) DESC NULLS LAST"),
        "{out}"
    );
    let out = sql("select guid, max(viewed_at) from metadata_item_views group by guid order by max(viewed_at)");
    assert!(
        out.ends_with("ORDER BY max(viewed_at) NULLS FIRST"),
        "{out}"
    );
}

// ─── #9: LIMIT off, n and UPDATE … LIMIT keep their placeholders in order ───

#[test]
fn audit_9_limit_offset_comma_binds_the_offset_first() {
    let t = translate("select id from t order by id limit ?, ?").unwrap();
    assert_eq!(t.sql, "SELECT id FROM t ORDER BY id LIMIT $2 OFFSET $1");
    assert_eq!(t.param_names.len(), 2);
    let out = sql("select id from t limit 5, 10");
    assert_eq!(out, "SELECT id FROM t LIMIT 10 OFFSET 5");
}

#[test]
fn audit_9_update_limit_keeps_the_set_placeholders_ahead_of_the_where() {
    let t = translate("update media_parts set file = ?, size = ? where id = ? limit 1").unwrap();
    assert_eq!(
        t.sql,
        "UPDATE media_parts SET file = $1, size = $2 \
         WHERE ctid IN (SELECT ctid FROM media_parts WHERE id = $3 LIMIT 1)"
    );
    assert_eq!(t.param_names.len(), 3);
    let t = translate("update t set a = :a where b = :b order by c limit 2 returning id").unwrap();
    assert_eq!(
        t.sql,
        "UPDATE t SET a = $1 WHERE ctid IN (SELECT ctid FROM t WHERE b = $2 ORDER BY c NULLS FIRST LIMIT 2) RETURNING id"
    );
    assert_eq!(
        t.param_names,
        vec![Some("a".to_string()), Some("b".to_string())]
    );
}

// ─── #1: FTS MATCH, literal and bound ────────────────────────────────────────

#[test]
fn audit_1_a_bound_match_term_goes_through_fts_query() {
    let t = translate(
        "select rowid from fts4_metadata_titles_icu \
         where fts4_metadata_titles_icu.title_sort match ? limit ?",
    )
    .unwrap();
    assert_eq!(
        t.sql,
        "SELECT rowid FROM fts4_metadata_titles_icu \
         WHERE to_tsvector('simple', plex.fold(fts4_metadata_titles_icu.title_sort)) \
         @@ plex.fts_query($1) LIMIT $2"
    );
    assert_eq!(t.param_names.len(), 2);
}

#[test]
fn audit_1_a_literal_match_term_is_handed_over_whole() {
    let out =
        sql("select rowid from fts4_tag_titles where tag match '(star wars) \"a b\" -x OR y*'");
    assert_eq!(
        out,
        "SELECT rowid FROM fts4_tag_titles WHERE to_tsvector('simple', plex.fold(tag)) \
         @@ plex.fts_query('(star wars) \"a b\" -x OR y*')"
    );
}

#[test]
fn audit_1_a_match_against_the_view_searches_every_column() {
    let out = sql("select rowid from fts4_metadata_titles where fts4_metadata_titles match ?");
    assert_eq!(
        out,
        "SELECT rowid FROM fts4_metadata_titles WHERE to_tsvector('simple', \
         plex.fold(coalesce(title, '') || ' ' || coalesce(title_sort, '') || ' ' || \
         coalesce(original_title, ''))) @@ plex.fts_query($1)"
    );
}

#[test]
fn audit_1_integrity_and_checkpoint_pragmas_answer_a_row() {
    assert_eq!(
        sql("PRAGMA integrity_check"),
        "SELECT 'ok' AS integrity_check"
    );
    assert_eq!(sql("PRAGMA quick_check(1)"), "SELECT 'ok' AS quick_check");
    assert_eq!(sql("PRAGMA optimize"), "SELECT 1 AS optimize");
    assert_eq!(
        sql("PRAGMA wal_checkpoint(TRUNCATE)"),
        "SELECT 0 AS busy, 0 AS log, 0 AS checkpointed"
    );
}

// SQLite's two-argument `trim(x, y)` is a parse error for sqlparser, which
// knows only `TRIM(y FROM x)`; PostgreSQL's btrim takes SQLite's form
// (2026-10-16). ltrim/rtrim and a literal containing "trim(" are untouched.
#[test]
fn audit_leftover_two_argument_trim_is_btrim() {
    let t = translate("select trim(title, ?) from metadata_items where rtrim(title, 'x') = 'trim(a, b)' and TRIM(guid) <> ''").unwrap();
    let low = t.sql.to_lowercase();
    assert!(low.contains("btrim(title, $1)"), "sql={}", t.sql);
    assert!(low.contains("rtrim(title, 'x')"), "sql={}", t.sql);
    assert!(low.contains("'trim(a, b)'"), "sql={}", t.sql);
    assert!(low.contains("btrim(guid)"), "sql={}", t.sql);
    assert_eq!(t.param_names.len(), 1);
}

// tags.tag, metadata_items.title_sort and library_sections.name_sort carry
// the non-deterministic plex.nocase collation; PostgreSQL refuses a pattern
// match on them, so the match compares under plex.icu_root (2026-10-16).
#[test]
fn a_pattern_match_on_a_nocase_column_compares_under_icu_root() {
    let t = translate("select id from tags where tags.tag like ? and tag_type = 1").unwrap();
    assert!(
        t.sql.contains("(tags.tag COLLATE plex.icu_root) ILIKE $1"),
        "sql={}",
        t.sql
    );
    let t = translate(
        "select id from metadata_items where title_sort glob 'M*' and instr(name_sort, 'x') > 0",
    )
    .unwrap();
    assert!(
        t.sql.contains("(title_sort COLLATE plex.icu_root) ~ "),
        "sql={}",
        t.sql
    );
    assert!(
        t.sql
            .contains("STRPOS((name_sort COLLATE plex.icu_root), 'x')"),
        "sql={}",
        t.sql
    );
    // Other columns, and equality on the three, are untouched.
    let t = translate("select id from metadata_items where title like ? and tags.tag = ?").unwrap();
    assert!(
        t.sql.contains("title ILIKE $1 AND tags.tag = $2"),
        "sql={}",
        t.sql
    );
}

// `COLLATE icu_root` used to be stripped, leaving the sort to the database's
// locale; it is the schema's plex.icu_root now.
#[test]
fn collate_icu_root_is_the_schemas_icu_collation() {
    let t = translate("select id from metadata_items where library_section_id = ? order by metadata_items.title_sort collate icu_root asc, title collate unicode").unwrap();
    assert!(
        t.sql.contains("ORDER BY (metadata_items.title_sort) COLLATE plex.icu_root ASC NULLS FIRST, title COLLATE plex.icu_root NULLS FIRST"),
        "sql={}",
        t.sql
    );
}

// sqlparser parses `col MATCH 'x' AND a = 1` as `col MATCH ('x' AND a = 1)`;
// SQLite binds MATCH like LIKE, so only the leftmost leaf is the term and
// the conjunction stays outside plex.fts_query (2026-10-16: Plex's every
// search answered 500 with "invalid input syntax for type boolean").
#[test]
fn a_match_followed_by_and_keeps_the_rest_of_the_where_outside_the_query() {
    let t = translate("select metadata_items.id from metadata_items join fts4_metadata_titles_icu on metadata_items.id=fts4_metadata_titles_icu.rowid where fts4_metadata_titles_icu.title match 'Magnolia*' and metadata_items.library_section_id in (1) and metadata_items.metadata_type=1 limit 5").unwrap();
    assert!(
        t.sql.contains("@@ plex.fts_query('Magnolia*') AND metadata_items.library_section_id IN (1) AND metadata_items.metadata_type = 1 LIMIT 5"),
        "sql={}",
        t.sql
    );
    let t = translate("select id from metadata_items join fts4_metadata_titles_icu on metadata_items.id=fts4_metadata_titles_icu.rowid where fts4_metadata_titles_icu.title match ? and library_section_id=? or metadata_type=?").unwrap();
    assert!(
        t.sql
            .contains("@@ plex.fts_query($1) AND library_section_id = $2 OR metadata_type = $3"),
        "sql={}",
        t.sql
    );
    assert_eq!(t.param_names.len(), 3);
}

// Plex's playlists filter: `CASE WHEN "index" = 2 THEN id IN (...) ELSE 1 END`
// in a WHERE. The IN branch is boolean on PostgreSQL, so the 1 beside it is
// TRUE (2026-10-16: /playlists answered 500 with "CASE types integer and
// boolean cannot be matched"); a CASE of integer expressions read as a
// condition compares with 0 instead.
#[test]
fn a_case_mixing_a_condition_branch_with_0_1_is_boolean_and_an_integer_case_in_a_condition_compares_with_zero(
) {
    let t = translate("select id from metadata_items where account_id = 1 and (case when metadata_items.\"index\" = 2 then metadata_items.id in (select metadata_item_id from play_queue_generators) else 1 end)").unwrap();
    assert!(
        t.sql.contains("THEN metadata_items.id IN (SELECT metadata_item_id FROM play_queue_generators) ELSE true END"),
        "sql={}",
        t.sql
    );
    let t = translate("select id from metadata_items where (case when metadata_type = 1 then media_item_count else 0 end) and id > 0").unwrap();
    assert!(
        t.sql.contains(
            "WHERE ((CASE WHEN metadata_type = 1 THEN media_item_count ELSE 0 END) <> 0) AND id > 0"
        ),
        "sql={}",
        t.sql
    );
    // Not a condition: the integers stay.
    let t =
        translate("select sum(case when metadata_type = 1 then 1 else 0 end) from metadata_items")
            .unwrap();
    assert!(t.sql.contains("THEN 1 ELSE 0 END"), "sql={}", t.sql);
}

// Plex's tag search: `select distinct(tags.id) ... group by tags.id order
// by count(*) desc`. The GROUP BY feeds the ORDER BY's aggregate, so it stays
// and the DISTINCT goes (2026-10-16: the shim dropped the GROUP BY and
// PostgreSQL refused "tags.id must appear in the GROUP BY clause").
#[test]
fn a_distinct_over_a_group_by_with_an_aggregate_keeps_the_group_by() {
    let t = translate("select distinct(tags.id) from metadata_items join taggings on taggings.metadata_item_id=metadata_items.id join tags on tags.id=taggings.tag_id join fts4_tag_titles_icu on fts4_tag_titles_icu.rowid=tags.id where fts4_tag_titles_icu.tag match 'magnolia*' and tag_type=6 and metadata_items.library_section_id in (2) and metadata_items.metadata_type=1 group by tags.id order by count(*) desc limit 5").unwrap();
    assert!(t.sql.starts_with("SELECT (tags.id) FROM"), "sql={}", t.sql);
    assert!(
        t.sql.contains("GROUP BY tags.id ORDER BY count(*) DESC"),
        "sql={}",
        t.sql
    );
    // Without an aggregate the DISTINCT makes the GROUP BY redundant, as before.
    let t = translate("select distinct tags.id from tags group by tags.id").unwrap();
    assert_eq!(t.sql, "SELECT DISTINCT tags.id FROM tags");
}

// ─── a join that names a later join's alias ──────────────────────────────────
//
// SQLite resolves an ON clause against the whole FROM clause; PostgreSQL
// against the joins before it. Plex's Live TV "What's On" hub joined a hub's
// items on grandchildren.id four joins before it joined grandchildren
// (talos, 2026-10-21: every /hubs/discover answered 500, "missing
// FROM-clause entry for table "grandchildren"").

const WHATS_ON: &str = "select distinct metadata_items.id as \"metadata_items_id\" from metadata_items \
 join media_items on media_items.metadata_item_id=grandchildren.id \
 join media_parts on media_parts.media_item_id=media_items.id \
 join play_queue_generators on play_queue_generators.metadata_item_id=grandchildren.id and play_queue_generators.playlist_id=1667 \
 left join metadata_item_settings on metadata_item_settings.guid=metadata_items.guid and metadata_item_settings.account_id=1 \
 join metadata_items as children on children.parent_id=metadata_items.id \
 join metadata_items as grandchildren on grandchildren.parent_id=children.id \
 where metadata_items.id in (1, 2) order by metadata_items.title_sort";

#[test]
fn a_join_that_names_a_later_alias_gets_that_join_moved_ahead_of_it() {
    let out = sql(WHATS_ON);
    assert_eq!(
        out,
        "SELECT DISTINCT metadata_items.id AS \"metadata_items_id\", metadata_items.title_sort FROM metadata_items \
         JOIN metadata_items AS children ON children.parent_id = metadata_items.id \
         JOIN metadata_items AS grandchildren ON grandchildren.parent_id = children.id \
         JOIN media_items ON media_items.metadata_item_id = grandchildren.id \
         JOIN media_parts ON media_parts.media_item_id = media_items.id \
         JOIN play_queue_generators ON play_queue_generators.metadata_item_id = grandchildren.id AND play_queue_generators.playlist_id = 1667 \
         LEFT JOIN metadata_item_settings ON metadata_item_settings.guid = metadata_items.guid AND metadata_item_settings.account_id = 1 \
         WHERE metadata_items.id IN (1, 2) ORDER BY metadata_items.title_sort NULLS FIRST"
    );
}

#[test]
fn joins_in_scope_order_are_left_in_their_order() {
    let out = sql("select media_items.id from metadata_items \
         left join metadata_item_settings on metadata_item_settings.guid=metadata_items.guid \
         join media_items on media_items.metadata_item_id=metadata_items.id \
         join media_parts on media_parts.media_item_id=media_items.id where media_parts.id=?");
    assert_eq!(
        out,
        "SELECT media_items.id FROM metadata_items \
         LEFT JOIN metadata_item_settings ON metadata_item_settings.guid = metadata_items.guid \
         JOIN media_items ON media_items.metadata_item_id = metadata_items.id \
         JOIN media_parts ON media_parts.media_item_id = media_items.id WHERE media_parts.id = $1"
    );
}

#[test]
fn a_join_that_needs_a_later_left_join_is_left_as_it_came() {
    // Moving a LEFT JOIN changes which rows survive; PostgreSQL's error is
    // better than a quietly different answer.
    let input = "select 1 from metadata_items \
                 join media_items on media_items.metadata_item_id=s.metadata_item_id \
                 left join metadata_item_settings as s on s.guid=metadata_items.guid";
    assert_eq!(
        sql(input),
        "SELECT 1 FROM metadata_items \
         JOIN media_items ON media_items.metadata_item_id = s.metadata_item_id \
         LEFT JOIN metadata_item_settings AS s ON s.guid = metadata_items.guid"
    );
}

#[test]
fn a_qualifier_no_join_defines_moves_nothing() {
    // An outer query's alias, or a typo: not this rule's to fix.
    let input = "select 1 from metadata_items \
                 join media_items on media_items.metadata_item_id=outer_q.id \
                 join media_parts on media_parts.media_item_id=media_items.id";
    assert_eq!(
        sql(input),
        "SELECT 1 FROM metadata_items \
         JOIN media_items ON media_items.metadata_item_id = outer_q.id \
         JOIN media_parts ON media_parts.media_item_id = media_items.id"
    );
}

#[test]
fn a_hoisted_join_takes_its_own_definers_with_it() {
    // grandchildren needs children, which is defined after it too.
    let out = sql("select 1 from metadata_items \
         join media_items on media_items.metadata_item_id=grandchildren.id \
         join metadata_items as grandchildren on grandchildren.parent_id=children.id \
         join metadata_items as children on children.parent_id=metadata_items.id");
    assert_eq!(
        out,
        "SELECT 1 FROM metadata_items \
         JOIN metadata_items AS children ON children.parent_id = metadata_items.id \
         JOIN metadata_items AS grandchildren ON grandchildren.parent_id = children.id \
         JOIN media_items ON media_items.metadata_item_id = grandchildren.id"
    );
}

// ─── json_each against an integer column ─────────────────────────────────────
//
// PMS asks for an item's streams with `st.media_item_id IN (SELECT value FROM
// json_each(:C2))`. json_each is json_array_elements_text, whose value is
// text, and PostgreSQL compares an integer with text only through the plex
// schema's own operator, which a Live TV guide's connection, on the guide's
// schema and public, cannot see (talos, 2026-10-21: "operator does not
// exist: integer = text"). SQLite gives the elements the column's integer
// affinity, so one that is no integer never matches: the list keeps its
// integers, as bigints.

/// The json_each list an integer column is compared with.
const INTEGER_ELEMENTS: &str =
    "SELECT value::BIGINT FROM json_array_elements_text($2::JSON) AS json_each \
     WHERE value ~ '^\\s*[-+]?[0-9]{1,18}\\s*$'";

#[test]
fn an_integer_column_in_a_json_each_list_takes_its_integer_elements() {
    let out = sql(
        "SELECT st.`id`,st.`url` FROM media_streams st WHERE (st.`url` LIKE :C1 AND st.`media_item_id` IN (SELECT value FROM json_each(:C2)))",
    );
    assert_eq!(
        out,
        format!(
            "SELECT st.\"id\", st.\"url\" FROM media_streams st \
             WHERE (st.\"url\" ILIKE $1 AND st.\"media_item_id\" IN ({INTEGER_ELEMENTS}))"
        )
    );
}

#[test]
fn an_integer_column_not_in_a_json_each_list_drops_the_other_elements_too() {
    // NOT IN: an element that is no integer matches nothing, so it excludes
    // nothing either.
    let out = sql(
        "SELECT st.`id` FROM media_streams st WHERE st.`url` LIKE :C1 AND st.`media_item_id` NOT IN (SELECT value FROM json_each(:C2))",
    );
    assert_eq!(
        out,
        format!(
            "SELECT st.\"id\" FROM media_streams st \
             WHERE st.\"url\" ILIKE $1 AND st.\"media_item_id\" NOT IN ({INTEGER_ELEMENTS})"
        )
    );
}

#[test]
fn a_text_column_in_a_json_each_list_keeps_the_elements_text() {
    // Plex's collection delete compares both kinds in one statement.
    let out = sql(
        "DELETE FROM taggings WHERE (`tag_id` IN (SELECT tg.`id` FROM tags tg WHERE (tg.`tag` IN (SELECT value FROM json_each(:C1)) AND tg.`tag_type`=:C2)) AND `metadata_item_id` IN (SELECT value FROM json_each(:C3)))",
    );
    assert_eq!(
        out,
        "DELETE FROM taggings WHERE (\"tag_id\" IN (SELECT tg.\"id\" FROM tags tg \
         WHERE (tg.\"tag\" IN (SELECT value::TEXT FROM json_array_elements_text($1::JSON) AS json_each) \
         AND tg.\"tag_type\" = $2)) \
         AND \"metadata_item_id\" IN (SELECT value::BIGINT FROM json_array_elements_text($3::JSON) AS json_each \
         WHERE value ~ '^\\s*[-+]?[0-9]{1,18}\\s*$'))"
    );
}

// SQLite answers one row a group whatever is selected, from the row of the
// max() when there is one. The columns were added to the GROUP BY instead,
// and On Deck got a row for every episode of a show ever watched.
#[test]
fn a_column_the_grouping_does_not_settle_comes_from_one_row_of_the_group() {
    let out = sql(
        "select grandparents.id, v.`index`, max(viewed_at) from metadata_item_views as v \
         join metadata_items as grandparents on grandparents.guid = v.grandparent_guid \
         where v.account_id = ? group by grandparents.id order by viewed_at desc limit 5",
    );
    assert_eq!(
        out,
        "SELECT picked.c1 AS id, picked.c2 AS \"index\", picked.c3 AS max FROM (\
         SELECT DISTINCT ON (grandparents.id) grandparents.id AS c1, v.\"index\" AS c2, \
         max(viewed_at) OVER (PARTITION BY grandparents.id) AS c3, viewed_at AS o1 \
         FROM metadata_item_views AS v \
         JOIN metadata_items AS grandparents ON grandparents.guid = v.grandparent_guid \
         WHERE v.account_id = $1 \
         ORDER BY grandparents.id, viewed_at DESC NULLS LAST, v.id, grandparents.id) AS picked \
         ORDER BY picked.o1 DESC NULLS LAST LIMIT 5"
    );
    // DISTINCT over a selected grouping adds nothing to it.
    let out = sql("select distinct c.id, title from c group by title order by title");
    assert!(out.contains("DISTINCT ON (title) c.id AS c1"), "{out}");
}

// Shapes the one-row form has to leave valid, or leave alone.
#[test]
fn the_one_row_form_keeps_a_statement_valid() {
    // max() of two arguments is SQLite's scalar function: no window, and not
    // the extreme that says which row stands for the group.
    let out = sql("select v.id, max(v.a, v.b), g.title, max(v.at) from metadata_item_views v join g on g.i = v.i group by v.id");
    assert!(out.contains("GREATEST(v.a, v.b) AS c2"), "{out}");
    assert!(
        out.contains("ORDER BY v.id, max(v.at) DESC")
            || out.contains("ORDER BY v.id, v.at DESC NULLS LAST"),
        "{out}"
    );
    // A subquery and a WITH name are not known to have an id.
    let out = sql("select m.guid, m.title from metadata_items m join (select metadata_item_id from media_items) d on d.metadata_item_id = m.id group by m.guid");
    assert!(
        out.contains("ORDER BY m.guid NULLS FIRST, m.id) AS picked"),
        "{out}"
    );
    assert!(!out.contains("d.id"), "{out}");
    let out = sql("with w as (select guid from tags) select m.guid, m.title from metadata_items m join w on w.guid = m.guid group by m.guid");
    assert!(!out.contains("w.id"), "{out}");
    // A select alias the WHERE reads.
    let out = sql("select t.id, j.x as foo from tags t join taggings j on j.tag_id = t.id where foo > 0 group by t.id");
    assert!(out.contains("WHERE j.x > 0"), "{out}");
    // DISTINCT over the rows of groups adds nothing, and no column either.
    let out = sql("select distinct t.id, j.x, max(j.v) from tags t join taggings j on j.tag_id = t.id group by t.id order by j.y");
    assert!(
        out.starts_with("SELECT picked.c1 AS id, picked.c2 AS x, picked.c3 AS max FROM ("),
        "{out}"
    );
    // The sort's column comes from the row of the extreme too, though what is
    // selected is settled; with no extreme, or on its own column, it does not.
    let grouped = "from metadata_item_views v join metadata_items m on m.guid = v.guid group by m.id order by";
    let out = sql(&format!(
        "select m.id, max(v.viewed_at) {grouped} v.parent_index limit 5"
    ));
    assert!(out.contains("v.parent_index AS o1"), "{out}");
    for q in [
        format!("select m.id, count(*) {grouped} v.parent_index"),
        format!("select m.id, max(v.viewed_at) {grouped} v.viewed_at desc"),
        format!("select m.id, max(v.viewed_at) as at {grouped} at desc"),
    ] {
        assert!(!sql(&q).contains("DISTINCT ON"), "{}", sql(&q));
    }
    // A settled column sorts by itself, whatever aggregate has its name.
    let out = sql("select m.id, count(i.id) from metadata_items m join media_items i on i.metadata_item_id = m.id group by m.id order by m.id desc");
    assert!(out.ends_with("ORDER BY m.id DESC"), "{out}");
    // A key or a sort that is rewritten later keeps the GROUP BY form.
    for q in [
        "select a, b from t group by a order by rowid",
        "select id, b from t group by case when a = 1 then 2 else 3 end",
    ] {
        let out = sql(q);
        assert!(
            out.contains("GROUP BY") && !out.contains("DISTINCT ON"),
            "{out}"
        );
    }
}

#[test]
fn the_tables_with_an_id_are_the_schemas() {
    let schema = include_str!("../../../schema/plex_schema.sql");
    let mut have: Vec<&str> = schema
        .split("CREATE TABLE ")
        .skip(1)
        .filter_map(|t| {
            let (name, rest) = t.split_once('(')?;
            let body = rest.split_once("\n);")?.0;
            body.lines()
                .any(|l| {
                    l.trim_start().trim_start_matches('"').starts_with("id")
                        && matches!(
                            l.trim_start().trim_start_matches('"').as_bytes().get(2),
                            Some(b' ' | b'"')
                        )
                })
                .then(|| {
                    name.trim()
                        .trim_start_matches("IF NOT EXISTS ")
                        .trim_start_matches("plex.")
                        .trim_matches('"')
                })
        })
        .collect();
    have.sort_unstable();
    assert_eq!(plex_pg_core::groupby::TABLES_WITH_AN_ID, have);
}

// What the grouping settles is answered as it was: nothing is split.
#[test]
fn a_settled_selection_keeps_its_group_by() {
    for q in [
        "select tags.id, tags.tag, count(*) from tags group by tags.id",
        "select upper(title) as c, count(distinct id) from t group by c",
        "select a, count(*) from t group by a having count(*) > 1",
    ] {
        let out = sql(q);
        assert!(
            out.contains("GROUP BY") && !out.contains("DISTINCT ON"),
            "{out}"
        );
    }
}

// An alias with a capital keeps it: Plex's On Deck joins a table as
// `grandparentsSettings`, and the same name in lower case is no table.
#[test]
fn a_joined_alias_with_a_capital_is_named_as_it_is_written() {
    for q in [
        "select g.id, gS.extra_data from metadata_items g join metadata_item_settings as gS on gS.guid = g.guid group by g.id",
        "select g.id, gS.* from g join s as gS on gS.guid = g.guid group by g.id",
        "select * from g join s as gS on gS.guid = g.guid group by g.id",
    ] {
        let out = sql(q);
        assert!(out.contains("\"gS\".id"), "{out}");
        assert!(!out.contains("gs."), "{out}");
    }
}

// Text is data: whatever a title holds, PostgreSQL gets the same characters.
// Three faults changed it. "release ", "savepoint " or "rollback to " in any
// literal made the whole statement a savepoint; "indexed by x" was cut out
// after an apostrophe; and an apostrophe beside another, or after a
// backslash, was printed as one, so the text lost it or ended early.
#[test]
fn text_reaches_postgres_as_it_was_written() {
    for text in [
        "Press release me",
        "The savepoint x",
        "rollback to y",
        "It''s indexed by i, not indexed",
        "It''s a glob b",
        "a''''b",
        "''''",
        "''''''",
        r"a\''b",
        r"\'' and b = ",
        r"C:\",
    ] {
        for form in [
            "select id from metadata_items where title = '{}' and year = 1",
            "select id, '{}' as x from metadata_items",
            "insert into metadata_items (title, year) values ('{}', ?)",
            "insert or replace into preferences (name, value) values ('{}', 1)",
            "update metadata_items set title = '{}' where id = ?",
            "delete from tags where tag = '{}'",
        ] {
            let q = form.replace("{}", text);
            let out = sql(&q);
            assert!(out.contains(&format!("'{text}'")), "{q}\n{out}");
        }
    }
}

// The two lists the INSERT rules go by are the schema's: a table with no
// unique key takes a REPLACE as an INSERT, and one with no id returns none.
#[test]
fn an_insert_asks_only_for_what_the_table_has() {
    use plex_pg_core::upsert::{TABLES_WITHOUT_AN_ID, TABLES_WITHOUT_A_KEY};
    let schema = include_str!("../../../schema/plex_schema.sql");
    // The shim's own and the search and place indexes', which Plex writes
    // through nothing the shim translates.
    let not_plexs = |t: &str| {
        t.starts_with("locations_") || ["spellfix_vocab", "maintenance_control"].contains(&t)
    };
    let (mut no_id, mut no_key) = (vec![], vec![]);
    for def in schema.split("\nCREATE TABLE plex.").skip(1) {
        let Some((name, rest)) = def.split_once('(') else {
            continue;
        };
        let name = name.trim();
        let body = rest.split("\n);").next().unwrap();
        if not_plexs(name) {
            continue;
        }
        if !body
            .lines()
            .any(|l| l.trim_start().replace('"', "").starts_with("id "))
        {
            no_id.push(name);
        }
        let keyed = body.contains("PRIMARY KEY")
            || body.contains("UNIQUE")
            || schema.split(';').any(|s| {
                (s.contains(&format!("ALTER TABLE ONLY plex.{name}\n"))
                    && (s.contains("PRIMARY KEY") || s.contains("UNIQUE (")))
                    || (s.contains("CREATE UNIQUE INDEX")
                        && s.contains(&format!(" ON plex.{name} ")))
            });
        if !keyed {
            no_key.push(name);
        }
    }
    no_id.sort_unstable();
    no_key.sort_unstable();
    assert_eq!(TABLES_WITHOUT_AN_ID, no_id);
    assert_eq!(TABLES_WITHOUT_A_KEY, no_key);
    for q in [
        "insert or replace into metadata_subscription_desired_items (sub_id, remote_id) values (?, ?)",
        "replace into metadata_subscription_desired_items (sub_id, remote_id) values (?, ?)",
    ] {
        assert_eq!(
            sql(q),
            "INSERT INTO metadata_subscription_desired_items (sub_id, remote_id) VALUES ($1, $2)"
        );
    }
}

// A REPLACE with no key among its columns meets no row, and one whose columns
// are all the key's has none to set: neither leaves a clause half written.
#[test]
fn a_replace_is_a_whole_statement_whatever_it_names() {
    assert_eq!(
        sql("insert or replace into view_settings (account_id, client_type) values (?, ?)"),
        "INSERT INTO view_settings (account_id, client_type) VALUES ($1, $2)"
    );
    let out = sql("insert or replace into location_places (location_id, guid) values (?, ?)");
    assert!(
        out.contains("DO UPDATE SET location_id = excluded.location_id"),
        "{out}"
    );
}
