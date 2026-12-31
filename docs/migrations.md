# Schema migrations

`schema/plex_schema.sql` is what a fresh database gets. A database that
already exists is brought to the same state by the files under
`schema/migrations/`, one per change, named by date. Both are kept in step:
a change to the schema lands in `plex_schema.sql` and in a new migration,
and the migration's end state is the fresh file's (`schema/migrations/`'s
functions, views, indexes and triggers are the ones `plex_schema.sql`
declares, sliced from the same text).

Nothing applies a migration on its own: neither the entrypoints nor
cluster-plex's bootstrap look in `schema/migrations/`. Apply each one by hand,
once, in date order.

## Applying one

Every migration is idempotent -- `CREATE OR REPLACE`, `IF NOT EXISTS`, `DROP
... IF EXISTS`, and `DO` blocks that check the catalogs first -- so a file
can be run again after a failure, or against a database that already has
part of it. Each runs in one transaction under `ON_ERROR_STOP`, so a failure
leaves the database as it was.

Stop Plex first: the `ALTER TABLE`s take `ACCESS EXCLUSIVE` locks that queue
behind, and then block, Plex's statements (the file sets `lock_timeout` so
it gives up rather than wait for ever; re-run it once Plex is stopped).

Against a local server:

```sh
psql -U postgres -d plex -v ON_ERROR_STOP=1 \
     -f schema/migrations/2026-10-16-fts-collations-indexes.sql
```

Against the CloudNativePG cluster, from a checkout:

```sh
kubectl scale deployment/<plex> --replicas=0
kubectl exec -i <cluster>-1 -c postgres -- \
    psql -U postgres -d plex -v ON_ERROR_STOP=1 \
    < schema/migrations/2026-10-16-fts-collations-indexes.sql
kubectl scale deployment/<plex> --replicas=1
```

Run it as `postgres` (the superuser CloudNativePG keeps), or as the owner of
schema `plex` and its tables. Each file's header says what it needs beyond
that; on PostgreSQL 13 and later nothing in the current one does:
`pg_trgm` and `unaccent` are trusted extensions, which the database owner
may install, `CREATE COLLATION` needs `CREATE` on the schema, and the rest
needs table ownership. The collations need a server built with ICU (every
Debian and CloudNativePG build is); without one the collation block
NOTICEs and is skipped, and the rest still applies.

`NOTICE` lines are expected: `extension "pg_trgm" already exists,
skipping`, `trigger ... does not exist, skipping` on a first run, and
`relation ... already exists, skipping` on a second. A `NOTICE` that names a
unique index not created because of duplicate keys is the one to act on:
the file lists the duplicates, and the index can be created once they are
resolved.

## Migrations

### 2026-12-31-icu-root-numeric.sql

`plex.icu_root`, the collation title sorts use, reads a run of digits as a
number (`und-u-kn`, was `und`), as Plex's own does: "Part 2" before "Part
10". Stop every Plex on the database first: a session holding a prepared
title sort keeps the old collation in its plan and may fail until it
reconnects. No table or index is touched. No order against the shim.

Verification, after applying:

```sql
-- t
SELECT 'Zz 2' COLLATE plex.icu_root < 'Zz 10';
```

### 2026-12-31-accounts-auto-select-default.sql

`accounts.auto_select_subtitle` and `accounts.auto_select_audio` default to
0, as a fresh `plex_schema.sql` now declares them; the default was 1.
Plex's own schema declares both `boolean DEFAULT "t"` and reads them as
numbers, so on a stock server an account made without the columns has
automatic selection off; here such an account had it on, and with no
language set for it a subtitle was picked for every film that has one.

Only the defaults change. No row is touched: an account that exists keeps
what it holds. Plex may be running (`ALTER COLUMN ... SET DEFAULT` changes
the catalog only). No order against the shim.

Verification, after applying:

```sql
-- two rows, each with column_default 0
SELECT column_name, column_default FROM information_schema.columns
 WHERE table_schema = 'plex' AND table_name = 'accounts'
   AND column_name LIKE 'auto_select%';
```

### 2026-11-27-stock-unique-indexes.sql

The last three of Plex's eleven UNIQUE indexes (`schema/sqlite_schema.sql`
declares them; `tests/schema_stock_uniqueness.rs` now fails when one has no
counterpart in `plex_schema.sql`):

- `blobs (linked_type, linked_guid, blob_type)`. A blob belongs to its row
  by number or by guid, and PMS writes one with an upsert that names the
  index of the link it uses. PostgreSQL refuses `ON CONFLICT (linked_type,
  linked_guid, blob_type)` outright while no unique index is on those
  columns, so a blob linked by guid could not be stored. What Plex keeps in
  blobs is subtitles it downloads on demand, intro and credits detection
  data and sonic analysis; posters and artwork are files in its bundles.
- `metadata_agent_providers (identifier)` and
  `metadata_agent_provider_group_items (metadata_agent_provider_group_id,
  metadata_agent_provider_id)`.

Plex may be running: each `CREATE INDEX` takes a `SHARE` lock on a small
table for as long as reading it takes. A table already unique on the
columns under another name (upstream's `idx_*`) is left alone; a table that
holds duplicates is reported in a `NOTICE` and skipped. No order against
the shim.

Verification, after applying:

```sql
-- three rows
SELECT indexname FROM pg_indexes WHERE schemaname = 'plex' AND indexname IN (
  'index_blobs_on_linked_type_linked_guid_and_blob_type',
  'index_metadata_agent_providers_on_identifier',
  'index_metadata_agent_provider_group_items_on_group_and_provider');
```

### 2026-10-16-fts-collations-indexes.sql

Audit items #1, #24, #25, #26, #27 of `docs/audits/2026-10-16-shim-audit.md`:

- Full-text search: the `fts4_metadata_titles[_icu]` and
  `fts4_tag_titles[_icu]` views carry every column Plex names, with
  `plex.fold(text)` (unaccent + lower, over the `unaccent` extension) and
  `plex.fts_query(text)` (FTS4 query syntax to `tsquery`) and GIN expression
  indexes `to_tsvector('simple', plex.fold(col))` on `metadata_items.title`,
  `title_sort`, `original_title` and `tags.tag`. The dead `title_fts` and
  `search_vector` columns, their indexes and triggers go.
- Collations: `plex.nocase` (ICU, `und-u-ks-level2`, non-deterministic) on
  `tags.tag`, `metadata_items.title_sort` and `library_sections.name_sort`,
  which stock Plex declares `COLLATE NOCASE`; `plex.icu_root` (ICU, `und`)
  for `ORDER BY ... COLLATE icu_root`.
- Indexes stock Plex has, under their stock names (Live TV's
  `media_items(channel_id, begins_at)` and friends, `metadata_item_views`,
  `tags(tag_type, tag)`, ...), the four UNIQUE ones Plex's `ON CONFLICT`
  targets, and a trigram index on `media_items.extra_data` for cluster-plex's
  `cp:mediaFile` lookups.
- spellfix: `plex.spellfix_vocab` (the folded words of every title and tag,
  kept by triggers and seeded from the library) and
  `plex.spellfix_suggest(term, n)` over `pg_trgm` similarity.
- PG-only extras removed: the `subtype` generated column, the
  `chk_not_orphan` CHECK, the cross-section and self-reference parent
  triggers and the two orphan-season regex triggers.
  `metadata_items_set_available_at` stays (it only fills a NULL
  `available_at` from `added_at`).

Verification, after applying:

```sql
SET search_path = plex, public;
-- #1: a title search answers rows and the query is served by the index
EXPLAIN SELECT rowid FROM fts4_metadata_titles
 WHERE to_tsvector('simple', plex.fold(title)) @@ plex.fts_query('the*');
-- #24: the three columns carry plex.nocase
SELECT attrelid::regclass, attname, attcollation::regcollation FROM pg_attribute
 WHERE attcollation = 'plex.nocase'::regcollation;
-- #25: the stock indexes exist
SELECT indexname FROM pg_indexes WHERE schemaname = 'plex' AND indexname LIKE 'index\_%';
-- #26: a misspelling finds its word
SELECT * FROM plex.spellfix_suggest('matrx');
-- #27: no guard trigger or extra column is left
SELECT tgname FROM pg_trigger WHERE tgrelid = 'plex.metadata_items'::regclass AND NOT tgisinternal;
```

Applied as a superuser, a migration hands what it creates to the `plex` role at its end (the 2026-10-16 file does); check with `SELECT relname FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='plex' AND pg_get_userbyid(c.relowner)<>'plex';` after applying.
