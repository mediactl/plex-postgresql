-- 2026-12-31: an account Plex makes without saying so picks no track by itself
--
-- Brings a database that plex_schema.sql created before 2026-12-31 to the
-- state a fresh plex_schema.sql now creates:
--
--   accounts.auto_select_subtitle  DEFAULT 1  ->  DEFAULT 0
--   accounts.auto_select_audio     DEFAULT 1  ->  DEFAULT 0
--
-- Why. Plex's own schema (schema/sqlite_schema.sql) declares both columns
-- `boolean DEFAULT "t"`, and a stock server's first account holds the text
-- 't' in each (scripts/schema-diff/schemas/*/rows.sql). Plex reads the
-- columns as numbers, and 't' as a number is 0: on a stock server automatic
-- selection is off until someone turns it on. Here the columns are integers
-- and the default was 1, which Plex reads as on. With it on and no language
-- set for the account, every audio track is foreign and a subtitle is picked
-- for every film that has one (the e2e suite's state.auto-select).
--
-- No row is changed. An account that exists keeps what it holds: someone may
-- have turned selection on, and 1 written by the old default cannot be told
-- from 1 written by Plex. To turn it off for an account, use Plex's own
-- audio and subtitle setting for that account, which writes the row.
--
-- Apply, with Plex running or stopped (ALTER COLUMN ... SET DEFAULT changes
-- the catalog only; it takes ACCESS EXCLUSIVE on accounts for an instant and
-- gives up after ten seconds rather than queue behind a long statement):
--
--     psql -U postgres -d plex -v ON_ERROR_STOP=1 \
--          -f schema/migrations/2026-12-31-accounts-auto-select-default.sql
--
-- Re-runnable. Needs ownership of plex.accounts (run it as postgres or as
-- the owner of schema plex).
--
-- Order against the shim: none.

\set ON_ERROR_STOP on

BEGIN;

SET LOCAL lock_timeout = '10s';

ALTER TABLE plex.accounts ALTER COLUMN auto_select_subtitle SET DEFAULT 0;
ALTER TABLE plex.accounts ALTER COLUMN auto_select_audio SET DEFAULT 0;

COMMIT;
