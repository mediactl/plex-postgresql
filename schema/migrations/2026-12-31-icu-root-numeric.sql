-- 2026-12-31: titles that differ in a number sort by the number
--
-- Brings a database that plex_schema.sql created before 2026-12-31 to the
-- state a fresh plex_schema.sql now creates:
--
--   COLLATION plex.icu_root  locale 'und'  ->  'und-u-kn'
--
-- Why. Plex sorts titles with its ICU collation icu_root, which reads a run
-- of digits as a number. plex.icu_root stood in for it without that, so
-- "Part 10" came before "Part 2" (the e2e suite's browse.numeric-sort).
--
-- Apply with every Plex on this database stopped. A session that has
-- prepared a statement sorting by title holds the old collation in its plan
-- and may fail with "cache lookup failed for collation" until it reconnects.
--
--     psql -U postgres -d plex -v ON_ERROR_STOP=1 \
--          -f schema/migrations/2026-12-31-icu-root-numeric.sql
--
-- Re-runnable. Needs ownership of the collation (run it as postgres or as
-- the owner of schema plex) and a server built with ICU. Nothing in the
-- schema uses the collation but the statements that name it; if an index or
-- a column of your own does, the DROP is refused and nothing is changed.
--
-- Order against the shim: none.

\set ON_ERROR_STOP on

BEGIN;

SET LOCAL lock_timeout = '10s';

DROP COLLATION IF EXISTS plex.icu_root;
CREATE COLLATION plex.icu_root (provider = icu, locale = 'und-u-kn');

COMMIT;
