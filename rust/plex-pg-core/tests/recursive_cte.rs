//! Plex's one library statement that begins with WITH: the walk from an item
//! to everything under it, which a photo album's cover is chosen from and
//! the library updater runs. `src/cte.rs` says what stood between it and
//! PostgreSQL; the forms asserted here were prepared and run on PostgreSQL 15.

use plex_pg_core::translate;

/// As the Plex binary holds it, 1.43.5.11079 and 1.43.6.11212 alike.
const MEDIA_ITEM_OF: &str = "WITH RECURSIVE media_item_of(n) AS (SELECT ? UNION SELECT id from metadata_items, media_item_of WHERE metadata_items.parent_id = media_item_of.n limit ?) SELECT id from metadata_items WHERE metadata_items.id IN media_item_of and metadata_items.metadata_type in (13)";

fn sql(input: &str) -> String {
    translate(input)
        .unwrap_or_else(|e| panic!("did not translate: {e}\n  in: {input}"))
        .sql
}

#[test]
fn the_walk_under_an_item_is_one_postgresql_prepares() {
    assert_eq!(
        sql(MEDIA_ITEM_OF),
        "WITH RECURSIVE media_item_of_unbounded (n) AS (\
         SELECT $1::BIGINT UNION \
         SELECT id FROM metadata_items, media_item_of_unbounded AS media_item_of \
         WHERE metadata_items.parent_id = media_item_of.n), \
         media_item_of (n) AS (SELECT * FROM media_item_of_unbounded LIMIT $2) \
         SELECT id FROM metadata_items \
         WHERE metadata_items.id IN (SELECT * FROM media_item_of) \
         AND metadata_items.metadata_type IN (13)"
    );
}

#[test]
fn its_parameters_keep_their_order() {
    let translated = translate(MEDIA_ITEM_OF).expect("translates");
    assert_eq!(translated.param_names, vec![None, None]);
    // The item first, the limit second: as Plex binds them.
    let item = translated.sql.find("$1").expect("$1");
    let limit = translated.sql.find("LIMIT $2").expect("LIMIT $2");
    assert!(item < limit, "{}", translated.sql);
}

#[test]
fn translating_the_result_again_changes_nothing() {
    let once = sql(MEDIA_ITEM_OF);
    assert_eq!(sql(&once), once);
}

#[test]
fn a_recursion_without_a_limit_keeps_its_name() {
    assert_eq!(
        sql("WITH RECURSIVE under(n) AS (SELECT ? UNION ALL SELECT id FROM metadata_items JOIN under ON metadata_items.parent_id = under.n) SELECT n FROM under"),
        "WITH RECURSIVE under (n) AS (SELECT $1::BIGINT UNION ALL SELECT id FROM metadata_items JOIN under ON metadata_items.parent_id = under.n) SELECT n FROM under"
    );
}

#[test]
fn a_first_term_is_typed_only_from_an_integer_column() {
    // A text column: PostgreSQL reads the parameter as text by itself.
    let text = sql("WITH RECURSIVE names(t) AS (SELECT ? UNION SELECT title FROM metadata_items, names WHERE metadata_items.title_sort = names.t) SELECT t FROM names");
    assert!(text.contains("AS (SELECT $1 UNION SELECT title"), "{text}");
    // An expression: nothing here says what it is.
    let sum = sql("WITH RECURSIVE seq(i) AS (SELECT ? UNION SELECT i + 1 FROM seq WHERE i < 5) SELECT i FROM seq");
    assert!(sum.contains("AS (SELECT $1 UNION SELECT i + 1"), "{sum}");
    // A value that already has a type is left with it.
    let literal = sql("WITH RECURSIVE under(n) AS (SELECT 7 UNION SELECT id FROM metadata_items, under WHERE metadata_items.parent_id = under.n) SELECT n FROM under");
    assert!(
        literal.contains("AS (SELECT 7 UNION SELECT id"),
        "{literal}"
    );
}

#[test]
fn a_limit_on_a_table_that_does_not_recurse_stays() {
    assert_eq!(
        sql("WITH RECURSIVE firsts(n) AS (SELECT id FROM metadata_items LIMIT ?) SELECT n FROM firsts"),
        "WITH RECURSIVE firsts (n) AS (SELECT id FROM metadata_items LIMIT $1) SELECT n FROM firsts"
    );
    assert_eq!(
        sql("WITH firsts(n) AS (SELECT id FROM metadata_items UNION SELECT id FROM media_items LIMIT 3) SELECT n FROM firsts"),
        "WITH firsts (n) AS (SELECT id FROM metadata_items UNION SELECT id FROM media_items LIMIT 3) SELECT n FROM firsts"
    );
}

#[test]
fn a_limit_with_an_order_or_an_offset_is_left_for_postgresql_to_refuse() {
    // (the order's NULLS FIRST is SQLite's place for them, stated: query.rs)
    for (tail, sent) in [
        ("ORDER BY 1 LIMIT 5", "ORDER BY 1 NULLS FIRST LIMIT 5"),
        ("LIMIT 5 OFFSET 2", "LIMIT 5 OFFSET 2"),
    ] {
        let out = sql(&format!(
            "WITH RECURSIVE under(n) AS (SELECT 1 UNION SELECT id FROM metadata_items, under WHERE metadata_items.parent_id = under.n {tail}) SELECT n FROM under"
        ));
        assert!(!out.contains("under_unbounded"), "{out}");
        assert!(out.contains(sent), "{out}");
    }
}

#[test]
fn a_second_table_of_the_clause_reads_the_bounded_one() {
    // The name every other reader knows is the bounded table's.
    let out = sql("WITH RECURSIVE under(n) AS (SELECT ? UNION SELECT id FROM metadata_items, under WHERE metadata_items.parent_id = under.n LIMIT 10), photos AS (SELECT n FROM under) SELECT count(*) FROM photos WHERE n NOT IN under");
    assert!(
        out.starts_with("WITH RECURSIVE under_unbounded (n) AS (SELECT $1::BIGINT UNION SELECT id FROM metadata_items, under_unbounded AS under WHERE metadata_items.parent_id = under.n), under (n) AS (SELECT * FROM under_unbounded LIMIT 10), photos AS (SELECT n FROM under) "),
        "{out}"
    );
    assert!(
        out.ends_with("WHERE n NOT IN (SELECT * FROM under)"),
        "{out}"
    );
}
