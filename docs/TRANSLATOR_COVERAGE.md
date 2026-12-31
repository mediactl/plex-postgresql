# Translator Coverage Ledger (Draft)

Entry point: `docs/translator/README.md`

## Purpose
A living map of SQLite surface area vs. translator support, with direct pointers to the tests that cover each behavior.

## Status Legend
- Supported: intended to work for Plex workloads; tests exist.
- Partial: some patterns supported; gaps exist or behavior is heuristic.
- Skipped/No-op: explicitly ignored by the translator/runtime.
- Gap: known unsupported behavior; tracked in `docs/translator/KNOWN_GAPS.md`.

## Coverage Matrix
| Area | Status | Tag | Tests | Notes |
| --- | --- | --- | --- | --- |
| SELECT core (joins, aliases, subqueries) | Supported | `subset/core`, `compat/aliases` | `rust/plex-pg-core/src/query.rs`, `rust/plex-pg-core/src/keywords_tests.rs` | Core translator rules + alias fixes. |
| INSERT / UPDATE / DELETE | Supported | `subset/core` | `rust/plex-pg-core/src/query.rs`, `rust/plex-pg-core/src/dedup.rs` | UPDATE dedup rule is explicit. |
| INSERT OR REPLACE / IGNORE | Supported | `subset/core` | `rust/plex-pg-core/src/upsert.rs`, `rust/plex-pg-core/src/emit.rs` | Mapped to `ON CONFLICT` patterns. |
| Placeholders `?` / `:name` | Supported | `rewrite/placeholders` | `rust/plex-pg-core/src/placeholders.rs` | Deterministic bind ordering. |
| Identifier quoting (backticks) | Supported | `compat/backticks` | `rust/plex-pg-core/src/quotes.rs`, `rust/plex-pg-core/src/emit.rs` | Backticks → double quotes. |
| DISTINCT + ORDER BY | Supported | `rewrite/distinct-orderby` | `rust/plex-pg-core/src/query.rs` (distinct_fix tests) | Adds missing select items. |
| GROUP BY strictness | Supported | `rewrite/groupby` | `rust/plex-pg-core/src/groupby.rs` | Adds non-aggregate columns. |
| Tag exclusion (`id NOT IN` a tag's items) | Supported | `rewrite/notin` | `rust/plex-pg-core/src/notin.rs` | Written as `<> ALL(ARRAY(...))`, the same test in a form PostgreSQL estimates. Only a subquery that names its tags by id. |
| WITH, and a recursive query's SQLite forms | Supported | `rewrite/cte` | `rust/plex-pg-core/src/cte.rs`, `rust/plex-pg-core/tests/recursive_cte.rs` | A WITH clause and its SELECT run on PostgreSQL. `IN <table>` is written out for a table the clause declares; a parameter alone in a recursion's first term is cast to BIGINT where the recursive term returns an integer column; a recursion's LIMIT becomes a second table of its first rows. A recursion's ORDER BY or OFFSET is left for PostgreSQL to refuse, and a WITH before a write is not routed. |
| Function rewrites (IFNULL, IIF, STRFTIME, etc.) | Supported | `subset/core` | `rust/plex-pg-core/src/functions.rs`, `rust/plex-pg-core/src/emit.rs` | Includes common Plex patterns. |
| JSON functions / operators | Partial | `subset/json` | `rust/plex-pg-core/src/functions.rs`, `rust/plex-pg-core/src/query.rs` | JSONPath fallback used for some patterns. |
| FTS MATCH rewrite | Partial | `subset/fts` | `rust/plex-pg-core/src/db_interpose_helpers_tests.rs` | Limited to known Plex queries. The schema side -- the `fts4_*` views, `plex.fold`, `plex.fts_query`, the GIN expression indexes, `plex.spellfix_suggest` -- is in `docs/translator/KNOWN_GAPS.md` ("Schema-side support"). |
| DDL-lite (CREATE TABLE/INDEX IF NOT EXISTS) | Partial | `subset/ddl-lite` | `rust/plex-pg-core/src/quotes.rs`, `rust/plex-pg-core/src/db_interpose_helpers_tests.rs`, `rust/plex-pg-core/src/emit.rs` | Only patterns used by Plex. |
| PRAGMA / extension hooks | Skipped/No-op | `subset/pragma` | `rust/plex-pg-core/src/keywords_tests.rs`, `rust/plex-pg-core/src/pg_config.rs` | Explicit skip list and prefix checks. |
| Transaction control (BEGIN/COMMIT/ROLLBACK) | Skipped/No-op | `subset/txn` | `rust/plex-pg-core/src/pg_config.rs` | Skip-SQL (not routed to PG), matches C shim. |
| Type affinity / decltype mapping | Supported | `subset/core` | `rust/plex-pg-core/src/types.rs`, `rust/plex-pg-core/src/pg_statement.rs` | SQLite decltype → PG types. |
| Output validation (PG parser check) | Supported | `validation/output` | `rust/plex-pg-core/src/lib.rs` tests | Optional validation gate. |

## Notes
- Known gaps are tracked in `docs/translator/KNOWN_GAPS.md` and the overall intended surface is summarized in `docs/translator/SUPPORTED_SQLITE_SUBSET.md`.
- Test tagging conventions live in `TRANSLATOR_TEST_TAGS.md`; new tests should include tags that map to the matrix above.
- This document is not a guarantee of full SQLite compatibility; it is a practical ledger for the Plex translator.
