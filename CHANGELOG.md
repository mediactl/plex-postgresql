# Changelog

All notable changes to plex-postgresql will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).


## [Unreleased]

### v1.3.17-clusterplex.67 (2026-12-31)

Faults the end-to-end suite had recorded as known gaps, twelve fixes that had waited on the unmerged branch `upstream-compare-2026-11-26` (ten taken here), and what turned up while fixing them. Two changes reach a database that exists by themselves: since the commit after the tag they are in `pg_compat_functions.sql`, which runs at every start, with Plex running or not (`docs/migrations.md`); the tag had them as two files to apply by hand.

- **A grouped statement answers one row a group** (`groupby.rs`, `pick_one_row_per_group`). SQLite takes a selected column its GROUP BY does not settle from one row of the group: the row of the `max()` or `min()` when there is one, else the first. PostgreSQL refuses that, and the translator made it valid by adding the column to the GROUP BY, which splits the group. On Deck asks for each show's latest view and got a row for every episode ever watched; a listing grouped by title listed every item; external metadata grouped by title the same. Such a statement is now a `DISTINCT ON` of the grouping, its aggregates read as window functions. A statement whose selected columns are all settled is left as it was.
- **A grouped statement sorts as SQLite sorts it.** A sort by a column the grouping does not settle reads it from the row of the statement's one `max()` or `min()`; it was read through `min()`, so another order, and under a LIMIT other rows. A sort by a grouped column stays a sort by that column: matched by its bare name, `order by metadata_items.id` beside `count(media_items.id)` sorted by the count. `max(a, b)` in a grouped statement is SQLite's scalar function, not an aggregate. None of these is a statement Plex sent in the suite's logs. 3600 random grouped statements answer the same rows in the same order on SQLite and, translated, on PostgreSQL 15 (one `max()` or `min()` each, no NULL among its values: with none but NULLs, SQLite's row is an arbitrary one).
- **NULLs sort where SQLite puts them** (`query.rs`, `state_sqlite_null_order`): first ascending, last descending. A library sorted descending by rating, year, release date or last viewed began with every item that has none. `id`, `added_at`, `begins_at` and `channel_id`, which Plex always fills and an index serves in order, are not told: with `added_at` told, Recently Added over 14,288 episodes went from 3 ms to 46 ms on a production replica.
- **Titles sort by the number in them** (`plex.icu_root` is `und-u-kn`): "Part 2" before "Part 10". A database that exists has it from the next start (`pg_compat_functions.sql`); the old collation is kept as `icu_root_und`, so a Plex still running on it keeps sorting.
- **On Deck lists a show's next episode** (`max()` and `min()` of an integer answer digits, never a date).
- **A fresh server picks no subtitle by itself.** The first account was seeded with automatic selection on, and the columns' default was on. `pg_compat_functions.sql` changes the default for accounts made later; no row is changed.
- **The server exits when it is asked to** (`subreaper`, `scripts/docker-build-shim.sh`). It forwarded SIGTERM to its process group, itself included, and its own copy, pending while the handler ran, was forwarded again without end: tens of thousands of signals a second, and a SIGKILL when the grace ran out. It discards its copy now. A container stop took 59 s and exit 137 before, 6 s and exit 0 after.
- **One recovery for a lost connection** (`db_interpose_conn_utils.rs`, `recover_connection`). The read, write and exec paths each had their own. None forgot the statements prepared on the session that was gone, so the next request met "prepared statement does not exist" and later "already exists"; the write path did not set the search path again, which for a guide's handle would be the library's tables; none set the socket timeout.
- **A statement asked for its columns on a lost connection has them** (`db_interpose_column/metadata_support.rs`). Plex's database layer reads a statement's columns before its first step, so that is where a session PostgreSQL has ended is first met. Only the step brought the connection back: the statement went on with no columns and the request was answered 500, "Column 'metadata_items_id' not found". 9 of the first 16 requests for a Live TV guide's grid after PostgreSQL came back were. The connection is brought back there too, and the columns asked for once more; a statement whose transaction went with the session is still refused.
- **Text reaches PostgreSQL as it was written** (`emit.rs`, `keywords/preprocess.rs`). Whatever a title holds, in a read or a write. sqlparser prints two apostrophes in a row as one, and does not escape one after a backslash: `'a\''b'` came out as `'a\'b'`, which ends the literal there and leaves the rest of the text to be read as SQL. "release ", "savepoint " or "rollback to " anywhere in a statement's text made the whole statement a savepoint. "indexed by x" was cut out of a text that had an apostrophe before it. 12,540 statements with such texts: 1,243 changed the text before, none now.
- **A word in a text does not route the statement** (`pg_config.rs`, `cte::names_outside_text`). A write whose text held "spellfix" or "sqlite_master" was kept from PostgreSQL and answered done.
- **An INSERT asks only for what its table has** (`upsert.rs`, `insert_suffix`, one rule for the prepare, the cached write and `sqlite3_exec`). The shim ends an INSERT with `RETURNING id`; `metadata_subscription_desired_items`, what a recording rule wants, has no `id`, so PostgreSQL refused each of its rows. A REPLACE into it or into `external_metadata_items`, which have no unique key, named one, and is an INSERT now.
- **From the branch**: `column_int`, `column_int64` and `column_double` read a live value; a write to a search index is answered done and never sent; COMMIT of a transaction PostgreSQL aborted is refused; a drain after a cancelled stream reads to its end; a library read no longer sends `SET statement_timeout` first; a lost connection noted in one step is forgotten when the step ends; `INSERT OR IGNORE` names no conflict target; an aggregate under any alias has no declared type. Not taken: `c6c328e`, which drops two UNIQUE indexes Plex does not have and needs its own migration.
- **The crate's tests** failed about one run in twelve on a loaded machine, and crashed about one in twenty: five races between tests over the environment, the SQLite function pointers, the exception counters and the allocation counters. 300 runs in a row pass.
- **Checked.** The crate's tests: 1442 passed, 0 failed, 3 ignored. End to end, on an image of this tree from before the last three translation faults above were fixed (text as it was written, words in a text, what an INSERT asks for): fresh 59 pass, 1 skip; the upgrade from .66 with both migrations 71 pass, 2 skip; resilience with the slow checks and staged guide loads 42 pass; no failure. Those three were checked by the crate's tests, 12,540 statements for their text, and every INSERT and REPLACE form over the schema's 58 tables prepared by PostgreSQL 15 (464, none refused); not on a running Plex when this was tagged.

### v1.3.17-clusterplex.66 (2026-12-31)

The images pin Plex Media Server 1.43.6.11212 (`plexinc/pms-docker:1.43.6.11212-fa660d0cd`, `linuxserver/plex:1.43.6.11212-fa660d0cd-ls340`). The release changes no schema, and the shim took its one migration as it was. What verifying it found is older than it: the one statement Plex begins with WITH has never reached PostgreSQL; a statement stepped while no connection could be had went to the shadow SQLite, where its second step never returned; a Live TV guide's connection, once lost, was never made again; and a transaction whose connection went under it was carried on outside it, half kept.

- **One migration, `202611021200`, and it changes rows, not the schema.** `update media_items set media_analysis_version=0 where media_analysis_version>0 and id in (select distinct media_item_id from media_streams where stream_type_id=2 and codec='aac' and ifnull(case when json_valid(extra_data) then extra_data ->> 'ma:profile' end, '')='')` (`DatabaseMigrationsReanalyzeAACWithoutProfile` in the binary). 1.43.5 stored an AAC stream with no profile (`{"ma:samplingRate":"44100",...}`); 1.43.6 stores `"ma:profile":"lc"`, and sends every analysed item that has none back for analysis. The translator as it was gave PostgreSQL the same statement with `COALESCE` and a JSONB read behind `json_valid`; it ran in the library and in each guide's schema, inside the transaction that records it, with no error. The items it marks are analysed again in the background, on the shim as on stock: the rig's eight films and nine episodes all had a profile within half an hour of the upgrade, the episodes with nothing asking for it. The server binary holds that one new statement and no `CREATE`, `ALTER` or `DROP` it did not hold before; a fresh 1.43.6 database and one upgraded from 1.43.5 dump to the same schema, in PostgreSQL (`pg_dump --schema-only`) and on stock (`sqlite_master`), and a fresh stock 1.43.5 has that same `sqlite_master` byte for byte (86 tables, 164 indexes, 8 triggers); the bundled SQLite is the same build (3.53.3). On a replica of the owner's database the predicate ran in 0.67 s and matched 792 of 26,519 analysed items.
- **A statement that begins with WITH is a read** (`rust/plex-pg-core/src/cte.rs`). Plex has one, the same in 1.43.5: `WITH RECURSIVE media_item_of(n) AS (SELECT ? UNION SELECT id from metadata_items, media_item_of WHERE metadata_items.parent_id = media_item_of.n limit ?) SELECT id from metadata_items WHERE metadata_items.id IN media_item_of and metadata_items.metadata_type in (13)`, the walk from an item to everything under it. The shim sent PostgreSQL what begins with SELECT and left any other statement that is not a write to the shadow SQLite, which has the tables and none of the rows: the walk found nothing, and **a photo album had no cover** (`thumb` and `art` absent on the shim, both there on stock; "Setting a random cover for album" in Plex's log each scan, to no effect). It is routed now (`is_read_operation_str`: a WITH clause and its SELECT; a WITH before a write is not, Plex having none, and SQLite's own recovery and integrity statements, which begin with WITH too, stay with the shadow).
- **The form PostgreSQL takes it in.** Three things in it are SQLite's. `IN <table>` is its short form of `IN (SELECT * FROM <table>)`, which sqlparser does not read: written out before parsing, only for a table the statement's own WITH clause declares. A parameter alone in the first term has no type, PostgreSQL reads it as text and refuses the union (`recursive query "media_item_of" column 1 has type text in non-recursive term but type integer overall`): it is cast to BIGINT where the recursive term returns an integer column of the schema in its place. And `LIMIT in a recursive query is not implemented`: in SQLite the limit is the most rows the table ever holds, so the recursion is renamed `<name>_unbounded` and `<name>` is its first rows (`media_item_of (n) AS (SELECT * FROM media_item_of_unbounded LIMIT $2)`); PostgreSQL works a recursive query out only as far as its reader fetches, so the recursion stops where SQLite's does. Run by hand on PostgreSQL 15 over an album of three photos: all three with a limit of 1000, one with 2 (the album and one photo), none with 1. On the owner's replica the plan reads `idx_metadata_items_parent_id` for each level. A limit with an ORDER BY or an OFFSET is left for PostgreSQL to refuse.
- **SQLite's temp catalog is SQLite's** (`is_sqlite_passthrough_str`: `sqlite_temp_master`, `sqlite_temp_schema`). When SQLite prepares a statement on a handle whose temp schema changed, it reads that schema with `sqlite3_exec`, which is interposed like a caller's and sent everything but `sqlite_master` to PostgreSQL: `relation "temp.sqlite_temp_master" does not exist`, the prepare failed with "SQL logic error", and Plex logged `LibraryUpdater: exception updating libraries; pausing updates briefly before retrying`. Seen once, on the upgrade to 1.43.6 with the shim as it was: the search index's rebuild had made and dropped `temp.tokenizer` in the shadow on that connection, and the WITH statement was the next thing prepared there. It was not reproduced on demand; the rule is held by a test of the routing alone.
- **A statement PostgreSQL answers is never stepped in SQLite** (`db_interpose_step.rs`, `step_without_connection`). With no connection to be had -- PostgreSQL down, the pool with none to give -- the step of a statement Plex had prepared earlier and kept went on to real SQLite, whose file is the shadow, with the tables and none of the rows: a read answered no rows as a success (`step: retry succeeded after 1 attempt(s)` in the log), a write answered `SQLITE_DONE` with nothing sent, and **the second such step of a read never returned**. SQLite resets a halted statement itself and steps it again (`sqlite3Step`, `restart_step`); that reset comes through the shim's `sqlite3_reset`, which leaves SQLite alone for a statement of PostgreSQL's (`reset_pg_stmt_locked`), so the statement stayed halted and the loop has no other way out. Seen on the suite's rig with PostgreSQL two minutes in restarting on a loaded machine: Plex's HTTP thread span in `SELECT ... FROM accounts ac WHERE ac.id=:C1` (a debugger on the server: `sqlite3_step`, `sqlite3_reset`, `reset_pg_stmt_locked`, `rust_stmt_clear_result`, round and round with no system call) and the server answered nothing more, PostgreSQL back or not. The step is refused with `SQLITE_ERROR` now, as the prepare has refused since 2026-10-16; a write already sent and a read already at its end still answer `SQLITE_DONE`. It is not tried again by the step's own retries: the acquire that found no connection has been through the pool's, the same delays. The same on 1.43.5.11079, and older than this branch. Upstream (`cgnl/plex-postgresql` at `e33e359`) keeps the same fall-through and the same reset, and refuses at the head of the step when the handle's own session is not ready (`5573fc1`, 2026-10-09: a session for each handle, a model this fork does not have), so its change is not one to port; this is the same answer in the same place, by what this fork has.
- **An acquire stops connecting at its first failure** (`pg_client/pool_acquire`; upstream `61e037b`, 2026-10-11, ported). One acquire tried a fresh connection for every empty slot and every slot in error and then grew the pool by one, and each of its retries did that again: `Pool: failed to create connection for slot 12` to slot 33 inside one acquire on the rig above, eleven seconds with PostgreSQL's name failing to resolve at once, and five seconds an attempt against a host that does not answer. After the first failed connect a round goes to the pool's backoff, and does not grow the pool. One round of eight slots, three of them in error, tried nine connections and tries one (`a_round_stops_connecting_at_the_first_failure`).
- **A guide's or the blobs database's own connection is made again once lost** (`pg_client/connection_lifecycle.rs`, `revive_handle_session`). The library's statements run on pool slots, and the pool makes a slot's connection again at its next acquire. A Live TV guide's handle and the blobs handle each own their one connection, and nothing made that one again: the step and exec paths try a `PQreset` and a fresh connect when they find it bad, and when both fail -- PostgreSQL is still away -- they close it and clear `is_pg_active`, after which `rust_pg_find_connection` answered null for that handle for the life of the process. On a rig, after PostgreSQL had been away for 3 min 17 s, the library answered again and both guide routes answered 500, after 10.5 s each, until Plex was restarted; before the refusal above they were answered from the shadow, a guide with nothing in it. A registered handle that is not the library's is now PostgreSQL's with or without a session, and a lookup that finds it without one makes it: the connection, the look for the guide's schema that the open makes, the socket timeout and the guide's session settings. An attempt that fails holds every such handle off for a second (`REVIVE_INTERVAL_MS`), since a request prepares and steps many statements and a connect to a host that does not answer costs its timeout; in between, the statement is refused. A handle opened while PostgreSQL was away, which was SQLite's for good, gets its session the same way; a guide found then to have no schema stays the SQLite file it is (`PgConnection::stays_sqlite`). Upstream never clears the handle and re-establishes its one session at each step (`ensure_handle_session`, since `5573fc1`); this is the same idea on this fork's handles.
- **With no connection to be had, the prepare and `sqlite3_exec` refuse too.** The prepare refused only the library's statements (`refuse_without_pool_connection`, 2026-10-16): a guide's handle whose session was lost read as a SQLite handle, and its new statements were prepared on the shadow. It is `SQLITE_BUSY` for any handle PostgreSQL answers (`handle_is_pg_backed`). `sqlite3_exec` sent a statement to real SQLite whenever `rust_pg_find_connection` answered null, which for the library is also what a pool with none to give answers: a write ran on the shadow and was lost, and a `BEGIN` or a `COMMIT` was answered there as if PostgreSQL had heard it. It is `SQLITE_ERROR` with an errmsg now (`db_interpose_exec.rs`, `refuse_without_connection`); passthrough and skipped SQL still go to the shadow, where they belong. A `ROLLBACK` with no connection is done, at the step and at the exec: a transaction lives on the connection its `BEGIN` went to, and with that gone there is nothing left to roll back; refusing it gave Plex, which rolls back on its error path, a second error for the same outage. `sqlite3_errmsg` reads the refusal from a guide's handle that has no session (`peek_connection`).
- **A transaction that went with its connection is rolled back whole** (`pg_client/txn.rs`, `is_lost`, `answer_lost`). A transaction lives on one connection. When that connection went -- PostgreSQL restarted, a failover, the network -- the server had rolled the transaction back, and the shim logged `the handle's COMMIT will be a no-op`, reconnected and carried on: the handle's remaining statements ran one by one in autocommit on the new session and its `COMMIT` was a no-op answered as done. What Plex wrote before the loss was gone, what it wrote after was kept, and Plex was told all of it was committed: half a library item, or a Live TV guide load with a hole in it. Since the transactions were forwarded (2026-10-16); read in the code while tracing what a guide load does across an outage, then made to happen on the build before this change: while a library was made and removed over and over, 37 sessions were ended inside a transaction, no request was refused, and three `section_locations` rows were left with no library (`COMMIT will be a no-op` 32 times in the shim's log). Never reported from the field. It is PostgreSQL's own rule for a failed transaction now: the handle's transaction is recorded as lost when its connection is forgotten with one open, every statement of that handle is refused (`SQLITE_ERROR`, `the transaction was lost with its PostgreSQL connection and is rolled back`) until Plex ends it, its `COMMIT` is an error, and its `ROLLBACK` is done. The statement that meets the loss is not run on the connection the step has just made again. A `BEGIN` is the start of the next transaction and clears the loss, since SQLite refuses one inside a transaction and Plex sends it only when it holds the last to be over; a handle that closes takes its loss with it, and one closed before the pool rolled its transaction back has lost nothing.
- **A stream whose connection went between two rows is an error** (`db_interpose_step_read_utils/next_result.rs`). It ended as if the rows had (`STREAM: conn disappeared before next row`, `SQLITE_DONE`), a cut-off list read as the whole; the two cases beside it, a NULL result and an error mid-stream, were already errors.
- **What else 1.43.6 changes, read on stock; none of it is the shim's.**
  - *Legacy agents are off.* `/system/agents` lists only `tv.plex.agents.*`, a library cannot be made with `com.plexapp.agents.none` (400; `AllowLegacyAgents` turns them back on) and no plug-in host runs on a fresh server: the 264 `plugins` and `plugin_prefixes` statements of a run on 1.43.5 are gone. A library made on 1.43.5 with a legacy agent keeps it across the upgrade.
  - *`Preferences.json`* is written beside `Preferences.xml`, with the token in it, by a change through the API and at every start. Of the two the XML is read at start, whichever is newer, and the JSON rewritten from it (five edits of one or the other with the server stopped).
  - *Statements.* Of 876 shapes PostgreSQL logged from a whole run on 1.43.5 and 871 on 1.43.6, 854 are shared. The 17 new ones are the migration, a play queue's item, a photo timeline's clusters and a library's row, each now built as it runs (quoted columns under the aliases `pqi`, `mcl`, `mic`, `ls`) where the binary held 17 statements whole, and the language filter, which reads a language with its variants (`media_streams.language IN ('en', 'en-Latn', 'en-US', 'en-Latn-US')`). None was refused.
  - *Gone:* the Media-Flags bundle and `/system/bundle/media/flags`, the legacy TheTVDB bundle. *Changed:* the codec build (`a336ba9-16a9aaf440ee9a92b75f070b` to `60e266c-3e26921037932c07fdb879ba`, so the decoders are fetched again), and, by the release's notes, the 503 a starting server answers says how far its migrations are.
- **The suite** (`scripts/e2e`), each new check that reads what Plex answers passing on stock 1.43.6 first: `resilience.postgres-outage` (PostgreSQL stopped for a minute under four clients: no answer in that minute lists a library or the guide short, the server keeps its process, and every route answers again when PostgreSQL is back; on the shim as it was the server never answered again, its HTTP thread running, 420 s after PostgreSQL returned), `resilience.guide-connection` (every session ended, the library's made again by asking for the library, and the role kept from logging in while the guide is asked for, so that the guide's own connection is lost and cannot be made at once; the guide has to list its programmes again when the role may log in, with no restart. A minute without PostgreSQL does not show this: a request for the guide fails on the library before it reaches the guide's connection, and the rig that first showed it had been 3 min 17 s without PostgreSQL, long enough for a statement of the server's own to reach the guide. On the build before the change it fails: the guide answered 500 for the 180 s the check waits and the server had to be restarted; on this one the session was made again after 20 failed attempts and the check passes in 35 s), `resilience.lost-transaction` (a library made and removed over and over, which Plex writes as its row and its folder's row in one transaction, while every session found idle inside a transaction is ended: no folder may be left without its library and no library without its folder. On the build before the change it fails with three folders left; on this one 24 transactions were lost, each refused until Plex rolled it back, and nothing was left), `scan.album-cover` (an album's cover is there and is a JPEG; it failed on the shim as it was, on a fresh server and after a scan), `scan.photo-add-remove` (a photo added and removed moves on and off the timeline, through the cluster statements 1.43.6 builds), an AAC stream's profile in `scan.analysis` from 1.43.6, the languages a library lists in `browse.filters` and the route sweep, and across `202611021200` in `upgrade.migrations`: the old server left analysed items with an AAC stream and no profile, and the new one leaves none. `run.py all --stock NEW --from OLD` upgrades a stock server in place, the reference for the same upgrade on the shim. `run.py test` takes a check's id (`resilience.guide-connection`) as well as a group. A photo library asks the server for its agent. Three things were the suite's own: What's On Now is empty in the last minute of an airing (stock 1.43.5 and 1.43.6 emptied the hub 58 s before the hour), which `livetv.whats-on` now waits out; after `resilience.postgres-restart` the pool still held connections whose session was gone, which `resilience.idle-park`'s sixteen clients found later as 500s outside any window, so both restart checks now use the whole pool before they end; and no client reaches the connections of Plex's own threads, whose next use of one is logged whenever it comes (`Failed to begin transaction ... server closed the connection unexpectedly` from its statistics, 32 s and 62 s after `resilience.password`, on the run with `E2E_SLOW=1`, whose fourteen-minute wait comes before the gate). `gate.pms-log` now leaves out what a check named with `ctx.allow`, as the gates over PostgreSQL's log and the shim's did.
- **Checked.** The crate's tests: 1417 passed, 0 failed, 3 ignored. The whole suite on a fresh 1.43.5.11079 with this shim: 62 pass, 7 gap, 4 skip and no failure (1414 s, 4109 requests). The upgrade, from `.65`'s shim on 1.43.5 to this on 1.43.6: 52 pass, 1 FAIL and 5 gap before (`scan.album-cover`, the fault this release fixes), 64 pass, 7 gap, 2 skip after, the cover mended. On a fresh 1.43.6.11212 with the slow checks: 62 pass, 1 FAIL, 7 gap, 3 skip, the three new resilience checks and `resilience.idle-park` among the passes. The failure is `gate.postgres`, one `prepared statement "ps_..." already exists` in PostgreSQL's log, which the shim took and ran the statement 24 ms later: **known, not fixed here.** Several threads met a guide's dead session at once, each reset the handle's one connection (`STEP READ: PQreset succeeded`, five times in a second), and a statement one of them had prepared on the new session was forgotten by another's cleared cache, so it was prepared again 38 s later, outside the window of the check that ended the sessions. The reset is older than this release; the checks that end sessions under load are what show it. The way back: 1.43.5.11079 started on a database 1.43.6 had migrated and passed boot, scan and browse (23 pass, 2 gap). `scripts/schema-diff 1.43.5.11079-b3b13e506 1.43.6.11212-fa660d0cd` on this shim: no schema change, one migration added, PASS. The tag was cut before the last two of these runs had ended, by the owner's word (2026-12-31: "Publish a new cluster-plex version now"); the release's own notes say so. Rolled onto the owner's cluster the same morning in cluster-plex `800d337` (three pods, Helm revision 913): the migration recorded, every library, search and guide route answering on each pod, no error in PostgreSQL's log. `cargo clippy -- -D warnings` fails under rust 1.101 on six lines this release did not write.
- **Known, not fixed here: the first request on a pooled connection after PostgreSQL has come back is answered 500** (`resilience.reconnect`, a gap). The shim finds the session gone while it steps the statement (`CONNECTION_BAD in STEP READ`), reports it and opens another connection for the next request; a read outside a transaction could be run again on the new one. A `BEGIN` on such a connection fails once the same way (`TXN: BEGIN failed`); Plex's statistics thread logged it and began again at once on a new connection, and committed. cluster-plex's health watch counts a 500 against the pod.

### v1.3.17-clusterplex.65 (2026-12-30)

Excluded labels. An account whose share excludes labels (`label!=A,B` on plex.tv, for a managed user or a friend) has one clause a label, at each level of a title, on every hub, listing and search statement Plex runs for it: `grandparents.id NOT IN (SELECT taggings.metadata_item_id FROM taggings JOIN tags ON tags.id = taggings.tag_id WHERE tags.id = 171983)`. On the owner's server a member with three excluded labels waited two to three times as long as the owner for a search (2.5 s against 1.1 s for "Bluey", end to end on the LAN) and 15 to 30 % longer for a library's home rows, and all 23 statements with such a clause that PostgreSQL logged as slower than a second in thirty days were from the last 25 hours.

- **The clause is cheap; the plan it leads to is not.** PostgreSQL has no statistics for `NOT IN (subquery)` and takes each one to keep half the rows, so three labels leave an eighth: it expected 8 of the library's 1,472 films, drove the join from them and read every title's taggings before it applied the search term (706,000 buffers where the owner's statement reads 6,000). The labels themselves were on one, two and six titles.
- **A tag's exclusion is written `(<name>.id <> ALL(ARRAY(<the same subquery>)))`** (`rust/plex-pg-core/src/notin.rs`, the rule `notin`, last in the pipeline). The subquery runs once a statement, and PostgreSQL takes `<> ALL` over an array it has not seen to keep nearly every row, which is what an excluded label does: the plan is the one the statement has with no exclusion, and planning takes no longer. The two forms are one test (true when no row equals the id, false when one does, NULL when none does and a row or the id is NULL, true over no rows), compared cell by cell on PostgreSQL 15, so the clause is rewritten wherever it stands: under an OR, in a CASE, on a row an outer join may leave NULL. It is put in parentheses, `<>` binding more loosely than `NOT IN` did.
- **Measured on a replica of the owner's database** (PostgreSQL 15.19, the statements as logged against the translator's own output, three runs each): the "recently added" statement of the show library 120 ms to 55 ms (81,368 buffers to 10,278), a search's actor statement for `Bl*` 652 ms to 8 ms (706,578 to 6,152), the same for `dune*` with six exclusions 672 ms to 0.4 ms, the hub statement with its exclusions under an OR, as Plex writes them where a hub mixes types, 78 ms to 63 ms. The same rows in the same order each time, with the member's three labels and with three labels on 83 to 745 titles. All 189 exclusions in the 23 logged statements are rewritten (two of them, over what is airing now, hold 30 and 60, under ORs, of rows a `LEFT JOIN` may leave NULL), and nothing else in those statements changes.
- **What is rewritten, and nothing else:** `<name>.id NOT IN (SELECT taggings.metadata_item_id FROM taggings [JOIN tags ON tags.id = taggings.tag_id] WHERE ...)` whose WHERE holds the tags to an id or a list of ids (`tags.id = N`, `taggings.tag_id = N`, either `IN (N, ...)`, alone or as one of the conditions an AND joins). Plex's own `label!=` filter writes the same clause and is rewritten with it. Any other left side or subquery (DISTINCT, LIMIT, an alias, another table, an outer join, no tag named by id) keeps its `NOT IN`.
- **What it costs.** An array is searched from its start for every row the clause is asked of; `NOT IN` looked a row up in a hash. A clause costs rows times the titles that carry the tag, about 4 ns each: six labels on 83 to 745 titles each, at three levels of 14,272 episodes, took the hub statement from 104 ms to 182 ms, and the search's from 208 ms to 18 ms. A tag on thousands of titles excluded over hundreds of thousands of rows would cost seconds. This is for tags on few titles, which is why a subquery over every tagging, or every tagging of a kind, is never rewritten.
- **Two other forms were measured and are not used.** `NOT EXISTS` with the id compared inside the subquery, an anti-join a clause: as fast for three small labels, but planning took 24 ms with 18 of them and 139 to 237 ms with 60, three labels on 83 to 103 shows were joined by scanning their lists for every row (233 ms for the hub statement, 112 ms as arrays), and it is not the same test under an OR or over a NULL. `NOT IN (...) OR <> ALL (...)`, for the estimate alone: the search statement as fast, the hub statements as slow as they were, because the subquery in the filter is itself what turns the plan.
- **On the two-server rig against the published `.64`** (Plex 1.43.5.11079, PostgreSQL 15, this tree built by the release's own `libs` target): the request mix (scan, voice, read, write, Live TV, butler, eight clients at once) drew the same tallies on both sides (336 answers of 200, 150 of 400 and 6 of 404 under load, 200 of 200 `/library/sections` probes) over libraries that are the same title for title; of 882 compared calls the 222 that differ do so in row ids and what follows from them, the two scans having numbered their items differently. With labels on ten films and a show, 16 of 17 requests that exclude them drew the same titles on both sides and the 17th is Plex's random hubs; the 11 statements with the clause reached PostgreSQL as `NOT IN` on `.64` and as array tests here. A tagging of the label with no item (the row that makes a `NOT IN` hide everything) left both sides answering 0 of 27 films, and 27 again when it was removed. With the title view renamed under eight clients both sides answered 500 until it was back and every search after it (684 and 650), 200 of 200 probes, each Plex the same process throughout. Of the 1,120 statement shapes in PostgreSQL's logs, the only statements of Plex's that one side sent and the other did not are the nine with the clause, and no session of Plex's logged an error but the renamed view's.
- The crate's tests hold each condition of the rule (every one was removed in turn and a test failed). The whole suite passed three times earlier in the day; on the final runs, under a host load of 30, two tests this change does not reach failed intermittently: the interposer's `concurrent_delegations_each_get_their_own_answer` (the segfault opening SQLite that it has always had now and then) and `tests/pool_exhaustion.rs`, a timing test of a pool of its own that links nothing of the crate. Not run on a cluster.

### v1.3.17-clusterplex.64 (2026-12-30)

A password that is rotated. The shim read `PLEX_PG_PASSWORD` once, when Plex started, and nothing outside a process can change its environment: a role whose password changed locked a running Plex out one connection at a time (a slot the idle parker had closed, a reconnect after a failover, a pool that grew), and only restarting Plex, which ends every stream it serves, brought it back.

- **`PLEX_PG_PASSWORD_FILE` names a file that holds the password, read each time a connection is opened** (`rust/plex-pg-core/src/pg_password.rs`). A Kubernetes Secret's key mounted as a file is rewritten by the kubelet when the Secret changes, so the next connection after that is made with the new password and Plex is not restarted. The sessions that are open are not touched: PostgreSQL asks for a password when a session starts and never again. `PLEX_PG_PASSWORD` stands while the variable is unset or the file is absent or empty, so nothing changes for an install that sets neither. Both connection strings (the pool's and a handle's own, which is also the fresh connection tried after a failed `PQreset`) and the two probes at pool start take the password this way. A changed password is logged once at INFO, an unreadable file once at ERROR; the password itself is kept and logged nowhere.
- **The file and the server do not change together.** Where CloudNativePG sets the role's password and a kubelet rewrites the file, the server was first by 86 s and 89 s on a kind cluster (2026-12-30). A connection opened in between is refused, as every one was before; the first after the file changes is not.
- **The password is quoted in the connection string** (`conninfo_value`). It was written bare, where libpq ends a value at a space and reads a backslash as an escape: a generated password holding either was another password to the server, or no connection string at all. The tests hold the quoting against libpq's own parser (`PQconninfoParse`), over every symbol External Secrets' password generator can draw.
- **On a rig, two Plex servers on this build, each with its own PostgreSQL 15 and eight clients** (2026-12-30, twice): the role's password was changed to one that holds a backslash, a space and a quote and the role's sessions were ended, and 15 s later one side's file was rewritten. That side had 444 connections refused in those 15 s, the last in the second the file changed, then answered 20,931 of 20,931 requests and 200 of 200 `/library/sections` probes, its Plex Media Server the same process throughout. The side with the variable alone answered nothing again. The request mix with a copied library, writes and a failing statement under load has not been run on this build and is owed before it reaches a cluster.

### v1.3.17-clusterplex.63 (2026-12-13)

An artist's page in a music library. Opening an artist in a Plex music section (an audiobook library on the music scanner is one) answered "Something went wrong": `GET /library/metadata/<artist>?includePopularLeaves=1` was a 500, and so was every listing of the section grouped by title or guid (`/library/sections/<id>/all?type=10&group=title`, `type=9&group=title`, `type=10&group=guid`). PostgreSQL refused the statement behind each: `column "grandparents.title_sort" must appear in the GROUP BY clause or be used in an aggregate function` (and the same for `parents.title_sort`).

- **An ORDER BY column the GROUP BY does not settle is read through `min()`** (`rust/plex-pg-core/src/groupby.rs`). Plex groups tracks by `lower(metadata_items.title), metadata_items.id` and orders by the album's and the artist's columns (`grandparents.title_sort`, `parents.title_sort`, `parents.year`, `parents."index"`). SQLite takes any row's value for those; PostgreSQL takes one only where the GROUP BY names the column or its table's primary key. The rewriter had settled the SELECT list and left the ORDER BY as written. It now wraps in `min()` each `table.column` of the ORDER BY that the GROUP BY does not settle, through casts, `COLLATE`, parentheses, operators and plain function calls. Within one group these columns hold one value (a track has one album and one artist), so the order is the one SQLite gave.
- **What is left as written:** a column the GROUP BY names, a column of a table grouped by its `id`, an unqualified name (it may be a SELECT alias), an aggregate, a window function, a subquery, and any statement with `DISTINCT` (its ORDER BY must match the SELECT list).
- Checked with the rewriter's own tests on the three shapes, with `EXPLAIN` of the rewritten statements on the PostgreSQL the live server uses, and on the two-server rig against `.62` (`scripts/upgrade-rig`, a music section of two artists, four albums and twelve tracks, two of them sharing a title): the artist page and the four grouped listings answer 500 on `.62` and 200 here, a listing grouped by title returns all twelve tracks, 200 of 200 `/library/sections` probes answer 200 on both, and of 431 compared calls the only differences are the row ids of one recently-added hub. PostgreSQL logged the two GROUP BY errors ten times on `.62` and never here, and no error that `.62` does not log.
- **Known, not fixed here:** `/hubs/metadata/<id>/related` answers 500 on both for an artist the Plex Music agent matched (`nondeterministic collations are not supported for ILIKE`).

### v1.3.17-clusterplex.62 (2026-11-27)

Blobs, and the last of Plex's UNIQUE indexes. Plex's blobs database (`com.plexapp.plugins.library.blobs.db`, table `blobs`) is where PMS keeps subtitles it downloads on demand, intro and credits detection data and sonic analysis; its server binary names those and no image (`Subtitle: Saved sub of %zu bytes to blob db.`, `DatabaseMigrationsClearAllIntroBlobs`, `Found album %d with missing sonic blobs`). Posters and artwork are files in its bundles and its PhotoTranscoder cache, which no table lists. The README and the migration scripts said "thumbnails and artwork"; they say what it holds now.

- **A blob linked by guid can be stored** (`schema/plex_schema.sql`, `schema/migrations/2026-11-27-stock-unique-indexes.sql`, `scripts/doctor.sh`). Plex's table is unique on `(linked_type, linked_id, blob_type)` and on `(linked_type, linked_guid, blob_type)`; the PostgreSQL one had the first alone. PMS's upsert names its index (` ON CONFLICT(`%s`) DO UPDATE SET ` in the binary), and PostgreSQL refuses the statement while no unique index is on exactly those columns: "there is no unique or exclusion constraint matching the ON CONFLICT specification". Shown on PostgreSQL 15 with the schema as it was, then with the migration applied: the same upsert stores its row, and a second one replaces its bytes (`00ff8950` then `cafe00`, one row). From upstream be86ce0, under Plex's name for the index. Not seen on a live server: the owner's has never written a blob (no insert in the table's statistics, 1.9 million reads).
- **The two other UNIQUE indexes of Plex's that were missing** go in with it: `metadata_agent_providers (identifier)` and `metadata_agent_provider_group_items (metadata_agent_provider_group_id, metadata_agent_provider_id)`. `tests/schema_stock_uniqueness.rs` reads both schema files and fails when one of Plex's UNIQUE indexes has no counterpart, or one named `index_*` has no migration; against the schema as it was it names the three.
- **`REPLACE INTO blobs` is aimed at the link it names** (`upsert.rs`: `blobs_conflict_columns`). It was always `ON CONFLICT (id)`, so the second write of one blob without an id failed on the unique index instead of replacing. A statement that names `linked_id` and not `linked_guid` conflicts on the first index, the other way round on the second; one that names its `id`, or both links, or neither, keeps the id. From upstream 301f606, which does not look at the id.
- The migration is applied by hand, as every one is (`docs/migrations.md`): on the owner's server on 2026-11-28 at 00:06Z, with Plex running, three indexes created and no duplicate reported. cluster-plex's vendored `hack/plex-postgresql/schema/plex_schema.sql` takes the new schema with its next pin.

### v1.3.17-clusterplex.61 (2026-11-26)

The memory a connection holds in its PostgreSQL backend. Measured on the owner's server: the primary held 1.34 GB in the backends of Plex's 33 connections, the replicas 75 MB each. A prepared statement of Plex's costs its backend about 0.4 MB (plan source, query tree, generic plan); a connection that had filled the shim's 512 held 233 MB of them, 285 MB resident, and a backend does not return that memory when a statement is deallocated (400 wide statements: 98 MB; after `DEALLOCATE ALL`, still 51 MB). Twenty connections unused for between three hours and a day and a half held 575 MB: their threads had exited, and a slot a database handle still points at is never taken back.

- **A connection keeps 128 prepared statements, not 512** (`PLEX_PG_STMT_CACHE_SIZE`, 1 to 4096; `pg_client_stmt_cache.rs`). The cache is a map with a limit now. The fixed table it replaces found an entry by probing to the first empty place, which was only sound while eviction happened with every place taken; the least recently used is chosen by a use counter, where the clock's second tied hundreds of statements.
- **A statement is prepared on its second use on a connection** (`PLEX_PG_PREPARE_THRESHOLD`, default 2; 1 is the old behaviour). The first use is sent unprepared, through the path each of the five prepare sites already took when a prepare failed, so a statement a connection runs once takes no place in the cache and no memory in the backend.
- **A pooled connection unused for 30 minutes has its PostgreSQL session closed** (`PLEX_PG_PARK_TIMEOUT`, seconds, default 1800, 0 never, otherwise at least 600; `PoolManager::park_idle`, `park_connection`). The slot, its owner, the connection struct and the handles recorded on it stay, so nothing is left pointing at freed memory; the slot's thread finds the connection not OK at its next acquire and reconnects it, the path a failover takes. A connection in use is left: its mutex held, a stream or a transaction open. The parker holds the slot RECONNECTING while it closes and reads `last_used` under the hold; phase 1 and a handle's close now write `last_used` and then read the state, so of the two the later sees the earlier and a connection is never closed under a thread just handed it.
- **Verified on the upgrade rig** (`scripts/upgrade-rig`, PMS 1.43.5.11079, a copy of a 925-film, 7,679-episode library, `read,write,load`): 845 calls, the same statuses as `.60`, 839 answers identical and six differing; two runs of `.60` differ from each other on fourteen, the same on-deck and hub orderings among them. With `PLEX_PG_STMT_CACHE_SIZE=16`, 840 identical. After ten idle minutes at `PLEX_PG_PARK_TIMEOUT=600` five connections were closed, four reconnected at their threads' next use, and the mix ran again with no error in the shim's log or PostgreSQL's. With `fts4_metadata_titles_icu` renamed away under the load phase, searches answered 500, all 300 `/library/sections` probes 200, and searches answered again once it was back. A Live TV guide's and the blobs database's own connections are not pooled and are left open.
- **The pool says what it holds** at INFO every ten minutes: slots in use, how many have their connection closed, and the statement caches' hits, prepares, unprepared sends and evictions.

### v1.3.17-clusterplex.60 (2026-11-16)

- **A library lists its collections again** (`query.rs`: the collections filter is gone). For a library's Library tab PMS asks `(metadata_type=1 or metadata_type=18) and absolute_index is null`: the items and the collections together, a row out of the listing when PMS has marked it hidden. The translator dropped `metadata_type=18` from every such OR, an upstream workaround from December 2025 against a 500 its C shim gave for collection rows, so no collection was ever listed in a library, whatever its mode or the library's, and a plain collection set to "Hide items in this collection" took its items out of the library with nothing in their place. Found on talos, where a smart collection in that mode was missing from the library (owner, 2026-11-16). On the rig the shim now lists what a stock 1.43.5.11079 lists under every combination of the library's three collection modes and a collection's four, for a smart and a plain collection, and 37 routes that list items and collections together answer alike, with nothing refused by PostgreSQL. Two things are Plex's own and stay: a smart collection never hides its items (stock does not either), and "Visible on Library" is the library's Recommended tab, not its Library tab.

### v1.3.17-clusterplex.59 (2026-11-16)

Plex Media Server 1.43.5.11079, and what verifying it found. The images pin 1.43.5.11079-b3b13e506 (`Dockerfile.standalone`'s `PLEX_VERSION`, a build argument now, so the last release can be built beside the next; `Dockerfile`'s `linuxserver/plex:1.43.5.11079-b3b13e506-ls333`). The two servers were run side by side on one shim build and two copies of one database (the 2026-10-22 talos dump: 925 movies, 105 shows, 7,679 episodes, one Live TV guide), through the same 990 calls: reads of every section, hub, search and item route, playback state, edits, playlists, collections, a scan of new libraries, an XMLTV DVR with its guide load, the butler tasks and a concurrent load. On `.58` they answered alike (972 calls identical once build ids and times were masked, the rest tie order and container addresses), and of some 205,000 statements each sent to PostgreSQL no shape was 11029's alone; 11079's one extra is the System plug-in registering its prefixes again at the first start, since its bundle moved. The binaries agree: the SQL text, the migrations, the SQLite imports and `libsqlite3.so` are 11029's byte for byte. The faults below were on both servers, found by reading the run's logs and by running a stock 11079 on the same media as the reference; with them fixed, both servers ran the whole mix with no statement refused by PostgreSQL (216,000 and 220,000 statements) and no error in the shim's log.

- **PMS 1.43.5.11079 replaces a `ProcessedMachineIdentifier` that is not 40 hex digits** with the one it derives (`sha1(MachineIdentifier + "- Plex Media Server")`); 11029 kept whatever the file said, and a well-formed value is still kept (a stock server of each, 2026-11-16). Both entrypoints seeded it with the MachineIdentifier's own 32 digits, so **a server they set up gets a new identity from this upgrade**: clients and plex.tv see another server, and a smart collection's or playlist's stored `server://<old id>/...` URI no longer names it. Nothing in the shim can keep the old value. The entrypoints no longer write the key, so a new server's identity is PMS's own from its first start. cluster-plex derives the key itself and is not affected.
- **The scanner runs with the shim again when PMS starts it** (`pms_child_env.rs`: `exec_scanner_with_preload`). PMS starts every job with `vfork` and `execve`; the shim takes `LD_PRELOAD` out of PMS's environment at load and, since 2026-09-18, builds no environment in a vfork child, so `Plex Media Scanner` was started without it: `--analyze` and `--match` opened the empty shadow SQLite file, found nothing and exited 0 in 80 ms. No scanned file was analysed (no duration, codecs or streams) and every match job ended in "Scanner: error reading match results", retried every 30 s. The `execve` wrapper now adds the preload for the scanner alone, from a string made at load and an array on its own stack, with nothing allocated, locked or logged in the child. On the rig the three sample films then carried what a stock server gives them (duration, `h264`/`aac`, container, streams, the `.srt` beside one), and the scanner's jobs exited 0: 58 of 58 on one server, 56 of 59 on the other, whose three PMS ended at its own 30 s limit while the scanner was still downloading its H.264 decoder. **For a deployment whose rows something else writes (cluster-plex's projection), this means PMS's own analysis and match jobs take effect again.**
- **The process check names the scanner and the server by argv[0]** (`runtime_common::process_label`). It read the text after the command line's last `/`, so `Plex Media Scanner --match ... --content-type=application/json` was `json` and a scan of `--directory /media/tv/Show` was `Show`, and the shim, loaded, stood aside. Every other process reads as it always has, the wrapper `subreaper "/usr/lib/plexmediaserver/Plex Media Server"` included.
- **`instr()` read as a condition is compared with zero** (`query.rs`): `where instr(extra_data, 'pv%3Acredits')` became a bare `STRPOS()`, which PostgreSQL refuses ("argument of WHERE must be type boolean, not type integer"; "argument of NOT ..." for `and not instr(...)`). PMS asks this way in five migration and fixup statements. On the rig it ended a Live TV guide's migration 20210207150001 and the OptimizeDatabase butler task with it, and RefreshPeriodicMetadata at its first count. An `instr()` that yields a value is left alone.
- **`levenshtein(text, text)`** (`schema/pg_compat_functions.sql`): voice search (`GET /hubs/search/voice`) orders by `LEVENSHTEIN('<query>', metadata_items.title)`, a function PMS registers on its own SQLite handles, and answered 500 for want of one. It folds case, as PMS's does (a stock server reports distance 0 from `ABCDEF` to the title `abcdef`), and is `fuzzystrmatch`'s C function when the extension can be had, installed in a schema of its own (`plex_fuzzy`) and called with both arguments cut at its 255 characters; otherwise a PL/pgSQL one, about a hundred times slower (1 s over 7,679 episode titles). A role that may not install extensions gets the C one once an administrator has run `CREATE SCHEMA plex_fuzzy AUTHORIZATION <role>; CREATE EXTENSION fuzzystrmatch WITH SCHEMA plex_fuzzy;`, at the next start. The file is applied at every start; cluster-plex carries a copy to update.
- **A whole-library read is six times faster.** `/library/all?type=4` and a section's `/unwatched` make PMS read every row at once, 170 columns each; 7,665 episodes took 47 s, all of it in the shim. Every column accessor validates its type (`validate_type_consistency`), which read the statement's text, about 10 KB, to learn that a value was not a collection's type 18 (`rust_should_mask_collection_metadata_type` now tests the value first; `rust_decltype_special_case` reads the text only for the one column that needs it) and walked the whole declared-type cache for any alias of a joined table, which never is a key (`rust_decltype_cache_lookup_alias` remembers what it matched, and matches again once a key is added). 8 s now.
- **SIGCHLD is Plex's own unless `PLEX_PG_FORCE_SIGCHLD_IGNORE=1`** (`runtime_linux.rs`). The shim set it to SIG_IGN and kept it there, against a crash loop from Plex's CrashUploader. The kernel then reaps every child and PMS never learns one ended: `PUT /library/metadata/<id>/analyze` hung until the client gave up, an item's page waited 30 s and a part's 20 s for jobs long gone, and every child PMS ever started stayed in its job table, read every five seconds as "Resources: Unexpected result when reading /proc/<pid>/stat". None of it happens on a stock server. cluster-plex has set `PLEX_PG_DISABLE_SIGCHLD_IGNORE=1` since October for the same reason; that variable now changes nothing. `Dockerfile` replaces CrashUploader with the no-op binary, as `Dockerfile.standalone` and cluster-plex already do.
- **`Dockerfile`'s entrypoint loads the seed data**, as the standalone one does. Without account 1 PMS makes it in the middle of its first start's fixups, and the image crashed there (SIGSEGV after `INSERT INTO accounts ... RETURNING id`) on six fresh starts in seven (one in two on 11029 with `.58`, five in five on 11079); with it, three in three came up. What crashes in that path is not found: a database that reaches PMS without account 1 some other way is still exposed.

### v1.3.17-clusterplex.58 (2026-11-10)

- Playback statistics are recorded: a `statistics_media` insert runs as SQLite runs it. PMS opens every statistics bucket with count 0 and duration 0 and then adds to it with `UPDATE statistics_media SET count=?, duration=? WHERE id=<the inserted row's id>`. The shim skipped such an insert (upstream's "310M empty rows" guard, 2025-12-31, whose check also read the count from parameter 6, which is the duration in PMS 1.43.5's seven parameters), and the schema dump's `statistics_media_reject_empty` trigger dropped it in PostgreSQL. So no bucket ever existed (talos: 0 rows against a sequence at 16445), every update missed, and PMS read back another insert's id, or 0 on a connection that had inserted nothing yet, where its DB layer threw `DB::Exception`: "Thread: Uncaught exception running async task ... std::exception" 30 to 60 seconds after a restart with a session playing (reproduced on the kind rig; caught in gdb as `N2DB9ExceptionE`, thrown inside the statistics transaction, which then rolled back). The skip is gone; the trigger and its function leave `plex_schema.sql` and `doctor.sh`, and `pg_compat_functions.sql`, which runs at every start, drops them (`DROP FUNCTION ... CASCADE`, so every guide schema's copy goes too). On the rig a session's statistics then held one row per bucket (five), each updated in place, and no new row after them.

### v1.3.17-clusterplex.57 (2026-11-10)

- A text value's `server://<machine>/com.plexapp.plugins.library/library/...` URI reaches PMS as stored (`rust_column_text_transform`; `rewrite_server_library_uri_bytes` and `rust_rewrite_server_library_uri` are gone). Upstream's 0.9.23 rewrote every such URI to `library://...` on read, against an "LPE: only library URIs are allowed" error that PMS 1.43.5 no longer has (the string is not in its binary). PMS converts a smart collection's server URI itself, to `library://x/directory/<encoded path>`, and the rewritten `library://sections/1/all?...` is a form it refuses: at every start `29DatabaseFixupsSyncCollections` logged "LPE: caller provided arguments in top-level url instead of in encoded path" and "Failed to generate a query from uri library://sections/1/all?..." for each smart collection and refreshed none of their attributes, the API listed that form as each one's `content`, and an edit from Plex Web wrote it back into `extra_data` for good (talos, seven smart collections, one of them saved that way). A stock PMS 1.43.5 given the rewritten URI logs the same two errors; given the stored one it converts it and logs none.

### v1.3.17-clusterplex.56 (2026-11-10)

- A Live TV guide's own connection starts its session with no statement timeout (`session_statement_timeout_sql`, `handle_session`, `pg_client/session.rs`): `rust_pg_connect` and `rust_pg_ensure_connection` set `statement_timeout = '60s'` on every handle's connection, a guide's included, and `.46`'s reset to none before each guide read was what lifted it -- until `.51` dropped that reset for guides on the belief that the connect had set none. Since then every statement on a guide's connection ran under sixty seconds. PMS's guide refresh (at boot when the guide's chunk state is stale, and on its own 24-hour timer) reads the whole guide it holds through one SELECT, about six minutes on talos's 248 channels, so PostgreSQL cancelled it at sixty seconds ("canceling statement due to statement timeout", 2026-11-09 22:51Z and 2026-11-10 07:58Z), PMS's loader died with an uncaught exception, its "Refreshing guide data" activity sat at 0% until the next restart -- which cluster-plex reads as a guide load and so holds every channel-map save and DVR change behind -- and no refresh completed after `.53` reached talos. The rig's 12-channel guide reads in seconds, which is why it never showed. A library connection keeps sixty seconds at connect and five minutes before each read.

### v1.3.17-clusterplex.55 (2026-11-10)

- A held guide write answers as a write that ran (`guide_writer.rs`): an INSERT's synthetic `last_insert_rowid` counts down from 2^31-1, and `changes()` is what the statement would have changed by its own text (`held_changes`: one per row an INSERT or REPLACE lists, one for an UPDATE, none for a DELETE or DDL). `.54` started the ids at 2^62, whose low 32 bits are zero, and answered 0 changes for everything; on the kind rig PMS's incremental cloud refresh died at its first held write (an INSERT into `tags`) the moment it read that id back -- "Uncaught exception running async task ... std::exception" -- and its "Refreshing guide data" activity stayed at 0% until PMS restarted. Under `.55` the same refresh ran all seven steps (197 s) and the guide's rows were unchanged.

### v1.3.17-clusterplex.54 (2026-11-10)

- `PLEX_PG_GUIDE_WRITER_FILE` gives the Live TV guides one writer (`guide_writer.rs`; cluster-plex's `docs/superpowers/specs/2026-11-10-guide-writer-and-built-cloud-guide-design.md`, plan A). Every PMS refreshes a cloud guide at its start and on its own 24-hour timer, and purges ended airings, against the one schema per guide the pods share; a refresh is not atomic, so two at once leave holes or doubled airings (the kind rig, 2026-11-09). With the variable set, a write (`INSERT`, `UPDATE`, `DELETE`, `REPLACE`, DDL) on a guide's own connection runs only when the file allows the guide's schema: lines `*`, `epg_<uuid>` and `-epg_<uuid>` (a deny wins); an absent or empty file allows none. A write not allowed is held, not refused: never sent, `SQLITE_DONE` with `changes()` 0, a synthetic `last_insert_rowid` counting down from 2^62, no row for PMS's own `RETURNING`, `SQLITE_OK` from `sqlite3_exec`. A refused statement kills PMS's loader and leaves a ghost activity (2026-11-04). The file is re-read when its mtime, size or inode changes, stat-ed at most once a second; transaction control and reads pass; a load file is never gated (the manager gates loads). Unset, nothing changes.

### v1.3.17-clusterplex.53 (2026-11-05)

- A guide load's sequence resync (`.50`) runs in a savepoint of its own (`plex_pg_resync`) when PMS's transaction is open, so a refused resync -- a table with no `id` column, a table the clone lacks -- is rolled back to the savepoint and logged, and the load goes on; until now a refusal would have aborted PMS's transaction, which the statement savepoints no longer prevent since `.51` turned them off, and PMS would have failed the load. The sequence lookup uses `to_regclass`, so only the `max(id)` read can refuse. Proven on the rig's PostgreSQL. `.52` is reserved for a peer session.

### v1.3.17-clusterplex.51 (2026-11-04)

- A guide's or a load's own connection skips the `SET statement_timeout` before each read (`read_resets_timeout`, `prepared_send.rs`): it was set to no timeout at its connect (`.46`) and serves nothing else, where a pooled library connection serves many handles and keeps the reset. On the rig's 100-channel, 1,400-airing staged load that `SET` was 91,229 of the loader connection's 267,006 statements; PostgreSQL's own time for the load was 25 s of 97, the rest round trips at about 0.16 ms each, and the volume is PMS's: the loader rewrites a show's taggings on every airing of the show (73,612 tagging inserts and 2,212 deletes for 2,212 final rows). The library's reads are unchanged.
- `PLEX_PG_GUIDE_LOAD_SAVEPOINTS` is off by default (`1` turns it on). The rig showed PMS's loader never continues past a refused statement -- `Exception inside transaction (inside=1)`, `Failed to load EPG` -- so the savepoint keeps nothing usable, and its two statements per write were 168,000 more of that load's.

### v1.3.17-clusterplex.50 (2026-11-04)

- A guide load's statement that assigns an id itself has the table's id sequence raised after it (`guide_load::id_assignment`, `resync_sequence`, in both write paths): an UPDATE whose SET list names `id`, or an INSERT or REPLACE whose column list does, is followed by one `setval` to the greater of `max(id)` and the sequence's own last value (never lowered past another session's take), so the next INSERT takes max(id)+1 as SQLite's next rowid would. PMS's loader makes each EPG section with an INSERT (id 1 from the sequence) and then renumbers it, `update library_sections set id=2 where id=1`; on the first staged load on the kind rig (2026-11-04 19:45Z) the next section's INSERT took 2 from the sequence again, PostgreSQL refused it (`duplicate key value violates unique constraint "library_sections_pkey"`), and PMS ended the load at once -- `Exception inside transaction (inside=1)`, `Failed to load EPG` -- which also answers the design's open question: the loader never continues past a refused statement, whatever a savepoint leaves usable. Only a load handle is affected; the library's writes are untouched.

### v1.3.17-clusterplex.49 (2026-11-04)

- The quotes pass reaches an identifier under a collation (and in a tuple, and either side of IS DISTINCT FROM): `order by parents.`title_sort` collate icu_root` reached PostgreSQL as `(parents.`title_sort`) COLLATE plex.icu_root`, a syntax error at the backtick, which killed the last statement of PMS's incremental guide refresh (its show-level episode lookup) after every chunk had loaded, left its activity at 100% as a ghost and the provider row unwritten (talos, 2026-11-04 18:26Z; the third and, by the refresh's own order, last statement of the loader the translator refused).

### v1.3.17-clusterplex.48 (2026-11-04)

- `rewrite_sqlite_collations` stays inside a single-quoted literal at a doubled quote (`''`) and inside a double-quoted identifier at `""`, where it ended them: after `title='America''s Funniest Home Videos'` the rest of PMS's show lookup was copied as if quoted, its ORDER BY's `collate icu_root` reached sqlparser unrewritten ("Expected: end of statement, found: collate"), the statement was never prepared and PMS's first bind failed as SQLITE_RANGE, failing the incremental guide refresh on any title with an apostrophe (talos, 2026-11-04 17:28Z; found through .47's whole-statement log).
- Also in this tag, inert until `PLEX_PG_GUIDE_LOADS=1` (cluster-plex's half ships it as .49): a Live TV guide load can be PostgreSQL's from its first statement (`guide_load.rs`; the shim half of cluster-plex's `docs/superpowers/specs/2026-11-04-guide-loads-in-postgresql-design.md`, owner 2026-11-04). PMS builds every load in `<guide>-loading.db`; until now that handle was genuine SQLite and the `rename()` hook had the manager copy the finished file into the guide's schema (35 s for a cloud guide). With `PLEX_PG_GUIDE_LOADS=1`: the open of a load file asks the manager `stage <path>` on `PLEX_PG_GUIDE_SOCKET` first (60 s; the manager's own deadline is shorter), and on `ok` -- the staging schema `epg_<uuid>_next` made, PMS's template copy replaced by a shadow -- the handle connects as a guide does, so `epg_schema_for_path` reads a load file as its guide's staging schema; any other answer, or none, opens the file as SQLite as before, logged at ERROR, and the rename's copy stands. A load handle's reads never touch the thread's result cache (the loader looks a title up, inserts it and looks it up again within the cache's second), and each of its writes inside PMS's transaction runs in a savepoint (`plex_pg_stmt`), so a statement PostgreSQL refuses leaves the transaction usable as SQLite leaves its own; `PLEX_PG_GUIDE_LOAD_SAVEPOINTS=0` turns that off. A load runs with no statement timeout, as a guide does. With `PLEX_PG_GUIDE_LOADS` unset or `0` a load file never redirects, and nothing else changes.

### v1.3.17-clusterplex.47 (2026-11-04)

- `x IN (...) COLLATE icu_root` parses: `rewrite_sqlite_collations` drops an ICU collation that follows an IN list (`closes_in_list`), since sqlparser reads the list as a finished expression and refused the COLLATE after it, and `plex.icu_root` is deterministic, so the IN's equality is unchanged. PMS's incremental guide refresh sends that shape as its bulk title lookup of a chunk; with the statement never prepared, PMS's first bind failed as SQLITE_RANGE ("Error 25 when binding to pos 1 on bulk operations") and the refresh ended "Failed to load EPG" (talos, 2026-11-04 16:50Z; the 16:12Z refresh, which never issued it, had completed).
- A refused statement is logged whole (up to 64 KiB) instead of its first 200 characters, which said nothing of the COLLATE 9 KiB in.

### v1.3.17-clusterplex.46 (2026-11-04)

- A Live TV guide's connection runs with no statement timeout (`GUIDE_STATEMENT_TIMEOUT_SQL`, `statement_timeout_sql`, `is_guide_path`; the library keeps its five minutes, at the session and before each read as before). PMS's guide refresh -- the nightly `RefreshEpgGuides` butler task, and the load it starts at boot when the guide's chunk state is stale -- begins by streaming the whole guide it already holds through one SELECT (every item with its airings, parts, settings, parent and grandparent; 98,180 rows for 248 channels, 657 ms on the server) and does its per-row work as the rows arrive, for longer than five minutes. PostgreSQL cancelled that statement ("canceling statement due to statement timeout"), PMS's loader task died with an uncaught exception, its "Refreshing guide data" activity sat at 0% until the next restart, and it retried the same read every five minutes; no incremental refresh ever completed on talos (found 2026-11-04 15:02Z). A load PMS runs from scratch (a channel-map save, `reloadGuide`) was never affected: it reads nothing back.

### v1.3.17-clusterplex.45 (2026-11-04)

- The shim's half of cluster-plex's guide-loads-copied-at-rename design (2026-10-21): `rename(old, new)` is interposed like `sigaction` (`guide_swap.rs`). When `old` is a Live TV guide load (`tv.plex.providers.epg.<provider>-<uuid>-loading.db`) and `new` its guide, and `PLEX_PG_GUIDE_SOCKET` names the manager's socket, the hook sends `swap <old>` and waits up to 240 s for `ok`, `skip <why>` or `fail <why>` before libc's rename; any other rename passes straight through, and a refused connection, a timeout or a malformed answer is logged and the rename passes too (the manager's poll copies the load within 30 s, as before). Until now the shim routed a guide to PostgreSQL only when its schema existed at PMS's reopen after the rename, and the copy came after it: a new DVR's first guide was served from the SQLite file until PMS next reopened it, and every later load was served stale for the minute the poll took -- on a Plex cloud lineup (DIRECTV Mobile, 167 channels, 14 days, 354,116 rows, 35 s to copy) the larger window.

### v1.3.17-clusterplex.44 (2026-11-04)

- FTS statements are rewritten or refused only on a handle the shim serves from PostgreSQL (`handle_is_pg_backed`: the library, the blobs database, a Live TV guide with a schema), whose SQLite file is the shadow. A genuine SQLite handle -- a guide load's `-loading.db`, a plugin's database -- runs PMS's own FTS statements as written, on the `collating` tokenizer PMS registers through the passed-through `fts3_tokenizer`. Since upstream `ff63333` (2026-01-09, when the library was the only database the shim served) every handle got the rewrite and the block, so a Live TV cloud-guide load (Plex's own Gracenote lineups, PMS 1.43.4) failed: its loader prepares `select ... join fts4_metadata_titles_icu on metadata_items.id = fts4_metadata_titles_icu.rowid where ... match ?` on the `-loading.db`, the block substituted `SELECT 1 WHERE 0`, and the first bind answered SQLITE_RANGE ("Error 25 when binding to pos 1 on bulk operations", then "EPG[cloud]: Failed to load EPG"), after which PMS replaced the DVR's channel map with its own pairing.
- A PG-routed statement's shadow carries one placeholder per parameter however many there are (`dummy_shadow_sql`): the C shim's 4 KiB buffer stopped at about 225, so a bulk statement's later binds answered SQLITE_RANGE.

### v1.3.17-clusterplex.43 (2026-10-27)

- A tag now publishes Linux release assets from GitHub Actions (`release-linux-artifacts.yml`): `plex-postgresql-<tag>-linux-x86_64.tar.gz` and `-aarch64.tar.gz`, each everything the Docker builder stage leaves in `/libs` (`db_interpose_pg.so`, `libpq.so.5`, `libgcc_s.so.1`, `subreaper`, `noop`), beside upstream's combined zip and `SHA256SUMS`. The builder stage always builds `noop`. The fork had never run a workflow or published a release, so every consumer built the shim from source; mediactl/clusterplex downloads the bundle instead. The Docker image, wiki and macOS workflows run by dispatch only on this fork. A `libs` stage (`FROM scratch`, the builder's `/libs`) is what the workflows export: exporting the builder stage streamed its whole root filesystem through the buildx session, and when the session's health check had failed during the five-minute build ("session healthcheck failed fatally: only one connection allowed") the export hung at "copying files" for good -- the first run's aarch64 job sat there for 30 minutes, and a workstation reproduced it. `scripts/publish-release.sh` dispatches the workflow for a pushed tag, since no push has ever started a workflow on this fork.

### v1.3.17-clusterplex.41 (2026-10-26)

- A read answered from PostgreSQL (`is_pg == 2`) is finalized in SQLite as well (`finalize_impl`). That covers both a read routed at prepare and a cached read, which steps the statement in SQLite before PostgreSQL answers.
  - **The bug:** every such statement is one SQLite prepared, its own SQL or a dummy `SELECT 1 WHERE 0`. Its finalize skipped SQLite's, a rule from when `is_pg == 2` meant a handle that was no SQLite statement at all. The statement lived on, and its connection could never close.
  - **On talos (2026-10-23 to 10-26):** every Live TV guide swap left the old guide's connections open on the replaced file, 43 generations and 902 descriptors in PMS. Their one shared `-wal` was replayed into each new guide ("recovered 32 frames from WAL", then "database corruption"). cluster-plex could not copy the guide, its schema drained to no airings, and every tune failed with "Unable to find title for item of type 5".
  - **Since when:** guides have taken these paths since clusterplex.35. The library's connections, which never close, leaked the statements too.

### v1.3.17-clusterplex.40 (2026-10-22)

- `sqlite3_last_insert_rowid`, `sqlite3_changes`, `sqlite3_errcode` and `sqlite3_errmsg` answer from the connection the handle's last write ran on (`connection_state::write_conn`): inside a transaction that is the connection the BEGIN pinned, where every statement of the handle runs since the transaction work, not the handle's own connection. PMS 1.43.5.11029 registers a metadata agent provider at start as BEGIN, INSERT, last_insert_rowid; the handle's connection had inserted nothing and answered 0, Plex threw `DB::Exception`, rolled back and every start ended "Unable to set up server" (talos, 2026-10-22, after clusterplex.39 had passed the rig and a canary pod, where Plex found every provider and inserted none). Outside a transaction the answer is the handle's connection's, as before.

### v1.3.17-clusterplex.39 (2026-10-22)

- A write whose own SQL names RETURNING steps as SQLite steps it: SQLITE_ROW with the row PostgreSQL answered, then SQLITE_DONE (`write_exec::plex_reads_returning_rows`). The `RETURNING id` the shim appends to an INSERT for `last_insert_rowid` still steps straight to DONE. PMS 1.43.5.11029's one new migration, 202609141200, upserts a preference with `INSERT INTO preferences ... ON CONFLICT(name) DO UPDATE SET value = excluded.value RETURNING id` and reads the id from the row; given DONE and no row it threw, rolled the migration back and every start ended "Unable to set up server" (standalone rig, 2026-10-22). Since 0.8.9.5 a write's RETURNING result was dropped on purpose, when SOCI read nothing but `lastval()`.
- A write's column metadata, asked for before its first step, comes from PQdescribePrepared, never from running the statement (`metadata_support::metadata_source`): the metadata path executed that upsert on a second connection, outside Plex's transaction, before the step ran it again. A write without a prepared name answers no metadata until the step. A read is described while its parameters are unbound and executed once they are, as before.

### v1.3.17-clusterplex.38 (2026-10-21)

- An integer column compared with a json_each list (`st.media_item_id IN (SELECT value FROM json_each(:C2))`) takes the list's integer elements, as bigints, and drops the rest (`integer_json_each_elements`), as SQLite's integer affinity does and as a literal list already did. json_each is json_array_elements_text, whose `value` is text, and PostgreSQL compared it with the integer only through the plex schema's `=`, which a Live TV guide's connection, on the guide's schema and public, cannot see: "operator does not exist: integer = text" (talos, 2026-10-21). The list still plans as an index lookup per element.
- `pg_compat_functions.sql` defines the integer/text `=` (`integer_equals_text`, `text_equals_integer`) in public as well as in plex, so a Live TV guide's connection can compare an integer with text as the library's can. The library's search path finds plex's first, the same function. The file runs at every start, so an existing database takes it at the next one.
- A bound time value that is neither a number nor one of SQLite's date and time forms (YYYY-MM-DD, then optionally T or a space with HH:MM, :SS, .SSS and Z or ±HH:MM; or `now`) is NULL, as SQLite reads a time value it cannot parse, instead of an error. A Plex client asked a Live TV guide for the day "Invalid Date" (talos, 2026-10-21): SQLite answers no airings, while clusterplex.36's cast refused it. A time of day alone, which SQLite puts on 2000-01-01, is NULL too.

### v1.3.17-clusterplex.37 (2026-10-21)

- A join whose ON clause names a later inner join's alias gets that join moved ahead of it, its own definers first (`hoist_forward_referenced_joins`). SQLite resolves an ON clause against the whole FROM clause; PostgreSQL against the joins before it. PMS builds the Live TV "What's On" hub (`/tv.plex.providers.epg.xmltv:N/hubs/discover`) by joining the hub's items on `grandchildren.id` four joins before it joins `metadata_items AS children` and `AS grandchildren`, so once the guide was served from PostgreSQL every "What's On" answered 500 with `missing FROM-clause entry for table "grandchildren"` (450 in twelve hours on talos, 2026-10-21). A LEFT JOIN is never moved, and a statement that would need one moved is left as it came.

### v1.3.17-clusterplex.36 (2026-10-21)

- A bound time value in strftime, datetime, date, time or unixepoch without `'unixepoch'` is read as a date when its text is one, and as seconds since the epoch when it is a number. A number keeps the shim's existing reading. PMS asks a Live TV guide for a day's airings with the day bound as text (`strftime('%s', ?, '+1 days')` with `'2026-10-21'`), and `TO_TIMESTAMP($n)` refused it: once the guide was served from PostgreSQL (clusterplex.35), every such query failed with "invalid input syntax for type double precision", 4,341 in ten minutes on talos.

### v1.3.17-clusterplex.35 (2026-10-21)

- A Live TV guide database, `tv.plex.providers.epg.<provider>-<DVR uuid>.db`, is served from PostgreSQL, from the schema `epg_<uuid without dashes>` in the library's database. Each guide handle gets a connection of its own, as the blobs do, and that connection and every reconnect run with the guide's schema as `search_path`. A guide whose schema does not exist stays SQLite. cluster-plex makes the schemas before PMS starts. PMS's load file, `<guide>-loading.db`, is never redirected: PMS fills it in SQLite and renames it onto the guide (talos, 2026-10-21), and cluster-plex copies each load into the schema.
- The thread's query result cache keys a guide's statements by the guide's schema, so the same SELECT against a guide and against the library never shares an answer.

### v1.3.17-clusterplex.34 (2026-10-20)

- `pg_stmt_clear_result`'s "streaming_conn invalid" line, a burst of which followed every collection write on talos under clusterplex.33, is INFO rather than ERROR (the flag is cleared and the statement lets go either way) and now says where the connection is: its pool slot, the slot's state, whether this thread owns it and the handle references on it, or "not pooled".
- A statement letting go of its stream settles a handle's own connection as it does a READY slot's (`PoolManager::stream_settles_on`). Plex's blobs database streams on its handle's connection, which no slot holds, so every reset of its cached `SELECT COUNT(*) FROM blobs` was the "streaming_conn invalid" line: 2,022 of plex-0's 2,272 log lines on talos in four hours (2026-10-20). Settling cancels only a query still sending rows. It clears the results already received first, so a reset after a one-row COUNT opens no cancel connection to the server.

### v1.3.17-clusterplex.33 (2026-10-16)

The clusterplex.31 regressions seen on talos, each reproduced on the standalone rig (`docker-compose.standalone.yml`) and fixed: a MATCH followed by AND or OR keeps the conjunction outside `plex.fts_query`; no pool slot is given back at thread exit; a CASE whose branch is a condition makes its 0/1 booleans and an integer CASE read as a condition compares with 0; the rtree stays out of the shadow schema; a DISTINCT keeps a GROUP BY an aggregate reads; `errcode`/`errmsg` on a redirected handle never read the shadow SQLite's stale error, and a successful step clears the connection's last error (Plex polls errcode on its error path, and one failed statement used to make every later request throw). The migration hands its objects to the `plex` role when applied as a superuser.

### v1.3.17-clusterplex.31 (2026-10-16)

Fixes from the 2026-10-16 audit (`docs/audits/2026-10-16-shim-audit.md`).

#### Translator
- Placeholders and SQLite builtins are rewritten in every AST position (sqlparser `VisitorMut`): `? IS NULL`, COLLATE, SUBSTR/TRIM, window and FILTER clauses, tuples, CTEs, `ON CONFLICT`, `LIMIT`/`OFFSET`; `?NNN`, `@name` and `$name` parameters; `LIMIT ?, ?` binds the offset first; `UPDATE ... LIMIT` keeps its SET binds.
- A projection alias in WHERE/HAVING is its expression; bare `LIKE` is `ILIKE` (SQLite's case-insensitive LIKE); `GLOB` is an anchored regular expression; `IS <expr>` is `IS [NOT] DISTINCT FROM`; `qualified.col COLLATE NOCASE` parses; rewrites reach subqueries and JOIN ON; CASE 1/0 becomes boolean only in a boolean context; integer columns compared with non-integer strings fold to their SQLite constant (every integer column of the schema, IN lists and ordering included); `(metadata_type=18)` is kept; two-argument `trim` is `btrim`.
- `json_each` yields element text; a rewrite that cannot translate a call leaves it whole instead of emptying it; bound JSON paths use jsonpath; date functions honour SQLite's modifiers (`utc`, `localtime`, `start of day|month|year`, `unixepoch`, `weekday N`, `subsec`) and `datetime`/`date`/`time`; `group_concat` keeps DISTINCT and ORDER BY; `substr` with a negative start; `typeof` is `plex.sqlite_typeof`; `printf`, `hex`, `round` map to PostgreSQL forms.
- `fts4_* ... MATCH term` is `to_tsvector('simple', plex.fold(col)) @@ plex.fts_query(term)` for literal and bound terms; `PRAGMA integrity_check`/`quick_check`/`optimize`/`wal_checkpoint` answer a row.
- `COLLATE icu_root` is `plex.icu_root`; pattern matches on `tags.tag`, `title_sort`, `name_sort` compare under `plex.icu_root`.

#### Runtime
- One error classifier: only connection loss, serialization failures and stale plans (26000, 0A000) are retried; everything else fails at once with the message in `sqlite3_errmsg`; the eager read path returns an error instead of a silent empty result; `LIMIT 1` is matched as a token.
- A PostgreSQL write error is SQLITE_ERROR, `changes()` is 0 and `last_insert_rowid()` is 0 after a failed INSERT.
- A full pool or a low stack refuses a library statement with SQLITE_BUSY instead of routing it to the empty shadow SQLite; pool slots are released when their thread exits; `streaming_active` is cleared on recycle; metadata accessors never acquire a slot.
- A bind past the translated parameter count is SQLITE_RANGE; `sqlite3_exec` delivers rows to its callback and sets `*errmsg`; value/column text buffers are per thread and per statement; timestamps read as text; expression columns without metadata have a NULL decltype; control bytes in text binds stay text.
- Transactions are forwarded on the thread's own connection (`PLEX_PG_TRANSACTIONS=0` turns it off); `last_insert_rowid` never falls back to a process-global value.

#### Schema (apply `schema/migrations/2026-10-16-fts-collations-indexes.sql` to an existing database)
- `fts4_*` views carry every column Plex names; `plex.fold`, `plex.fts_query`, `plex.spellfix_suggest` with trigram GIN indexes; `unaccent` installed.
- Collations `plex.nocase` (on `tags.tag`, `metadata_items.title_sort`, `library_sections.name_sort`) and `plex.icu_root`.
- Stock Plex's missing indexes (Live TV guide, Recently Added, view history, tags, unique keys); PG-only `subtype`, `title_fts`, orphan-fixing triggers and cross-section checks removed; `sqlite_schema.sql` loads into the shadow without errors.

## [1.3.17] - 2026-09-10

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.16] - 2026-09-07

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.15] - 2026-08-31

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.14] - 2026-08-18

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.13] - 2026-08-17

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.12] - 2026-08-10

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.11] - 2026-08-04

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.10] - 2026-08-03

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.9] - 2026-07-27

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.8] - 2026-07-15

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.7] - 2026-07-14

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.6] - 2026-07-13

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.5] - 2026-07-06

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.4] - 2026-06-29

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.3] - 2026-06-22

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

## [1.3.2] - 2026-06-22

### Changed
- Updated upstream base Docker images (linuxserver/plex:latest / plexinc/pms-docker:latest).

### Added
- Automated check for upstream Docker base image updates (`linuxserver/plex:latest` and `plexinc/pms-docker:latest`) that triggers automatic patch releases and builds.

### Fixed
- Derive `Flags.dat` path from `$SQLITE_DB` for non-`/config` mount layouts during data migration.

## [1.3.1] - 2026-04-01

### Fixed
- Prevent `BindAddrInUseException` crash loop in Docker via a `subreaper` wrapper.

## [1.3.0] - 2026-04-01

### Changed
- Added German, Esperanto, Irish, and Dutch README documentations with flag emoji links.

### Fixed
- Resolved `LD_PRELOAD` deadlock, DDL routing, and SQLite passthrough.
- Fixed `bad_cast` issues by handling `dt_integer(8)` mapping to `BIGINT` decltype.
- Corrected column type/decltype SQLite semantics per the SOCI database connector contract.
- Added automatic clearing of `Flags.dat` after data migration to prevent UUID-related crashes.
- Added `pg_trgm` extension checks and stderr logging to all migration paths.
- Allowed wildcard expansion in `GROUP BY` clause for joined tables.
- Mapped `TIMESTAMP`/`TIMESTAMPTZ` OIDs to `SQLITE_INTEGER`.
- Fixed SQL translator backtick parsing in `ON CONFLICT` and FTS column names.
- Fixed various compiler and linter warnings (Clippy `let_and_return`, `dead_code`).

## [1.2.0] - 2026-03-28

### Changed
- **92% unsafe reduction** — raw pointer dereferences 806→59. Internal functions use safe `&mut PgStmt` / `&mut PgConnection` references. Business logic is now Rust-safe; unsafe confined to FFI boundary.
- **PgStmt Vec-based allocation** — inline `[T; 1024]` arrays replaced with `Vec<T>` that grow on-demand. 0-param SELECT uses 540 bytes (was 88KB). Allocated via `Box::new()`, freed via Drop.
- **Rust Mutex on PgStmt** — `pthread_mutex_t` replaced with `std::sync::Mutex<()>`. Auto-initialized, no manual pthread calls.
- **138 functions de-FFI'd** — removed `#[no_mangle] extern "C"` from Rust-only functions, enabling inlining and eliminating C ABI overhead.
- **Safe orig_sqlite3 accessors** — 55 static mut function pointer reads encapsulated in safe accessor functions via macro-generated wrappers.

### Fixed
- **Memory leak (1.8GB→59MB)** — PGresult leak in re-execution path, transaction control routing mismatch (BEGIN/COMMIT sent to PG instead of skipped), cached_result ref_count not released on stmt free.
- **3 deadlocks eliminated** — connection mutex self-deadlock (PTHREAD_MUTEX_RECURSIVE), ABBA deadlock (stmt→LOGGER mutex), connection mutex convoy (reduced lock hold time).
- **Stack overflow** — 512KB thread-local buffers heap-allocated via `vec![].into_boxed_slice()` for Plex's 544K worker threads.
- **11 data races fixed** — atomic counters/flags, seqlock on crash buffers, OnceLock for lazy config, eager hook resolution, AtomicPtr for fishhook linked list.
- **All clippy warnings resolved** — zero warnings on Linux CI with `-D warnings`.
## [1.1.0] - 2026-03-26

### Changed
- **Full Rust shim runtime** — all interpose/runtime C code eliminated. The shim is now 100% Rust (compiled to a single `.dylib`/`.so` via static linking). No C object files remain. Rust's ownership model, borrow checker, and type system prevent entire classes of bugs that plagued the C implementation: use-after-free, buffer overflows, double-free, null pointer dereference, and data races are caught at compile time rather than discovered in production.
- **Module split** — large monolithic Rust files split into focused submodules: `db_interpose_column/`, `db_interpose_common/`, `db_interpose_step/`, `db_interpose_prepare/`, `pg_client/`, `pg_statement/`, and 15+ other module directories.
- **Thread-local text buffers heap-allocated** — fixes stack overflow on Plex worker threads (544K stacks) by using `Box::new()` for the 512KB column text buffer pool.

### Fixed
- **Connection mutex self-deadlock** — `PgConnection.mutex` changed from `PTHREAD_MUTEX_DEFAULT` to `PTHREAD_MUTEX_RECURSIVE`, matching `PgStmt.mutex`. Fixes self-deadlock when `ensure_pg_result_for_metadata` calls `resolve_column_tables_impl` on the same connection.
- **Connection mutex convoy** — `ensure_pg_result_for_metadata` now releases the connection mutex before calling `resolve_column_tables`, reducing lock hold time and preventing thread convoy effects under concurrent metadata access.
- **ABBA deadlock (stmt mutex / LOGGER mutex)** — logging calls removed from inside stmt/conn mutex scopes across all column accessor modules. Logger uses `try_lock` with stderr fallback when contended.
- **Double-lock on stmt mutex** — `validate_type_consistency` moved outside the stmt mutex scope in scalar accessors. `ensure_pg_result_for_metadata` and `allocate_fake_sqlite_value` moved outside stmt mutex in metadata/value accessors.
- **rusqlite 0.32 compatibility** — test files updated to use FFI `sqlite3_prepare_v2` instead of removed `Statement::as_raw()` method.

## [1.0.0] - 2026-02-22

### Changed
- **SQL translator fully migrated to Rust (Phase 1)** — the entire SQLite-to-PostgreSQL SQL translation pipeline now runs on Rust's `sqlparser-rs` AST engine. The C translator (`sql_tr_*.c`, `sql_translator.c`) has been removed. 525 Rust tests cover all translation paths (318 lib + 54 batch1 + 51 batch2 + 42 batch3 + 60 batch4).
- **PG modules migrated to hybrid C/Rust (Phase 2)** — all 7 backend modules now have their core logic in Rust with thin C shims: `pg_config`, `pg_logging`, `pg_mem_telemetry`, `shim_alloc`, `pg_query_cache`, `pg_statement`, `pg_client`. ~550 C tests across 25 suites continue to pass.
- **`transform_expr` refactored to `&mut Expr`** — functions.rs, keywords.rs, and query.rs now use in-place mutation instead of by-value transform, reducing unnecessary AST cloning.
- **Log level demotion** — 5 informational `LOG_ERROR` messages demoted to `LOG_INFO` (pool init, fresh connection succeeded). These are filtered at the default `PLEX_PG_LOG_LEVEL=ERROR` setting, reducing log noise in production.
- **Docker and CI builds updated for Rust** — Dockerfiles, build_shim_musl.sh, and GitHub Actions workflows now install the Rust toolchain and build the sql-translator staticlib.

### Removed
- **C SQL translator** — `sql_tr_*.c`, `sql_translator.c`, `sql_translator_internal.h` and all `SQL_TR_OBJS` from Makefile. The Rust translator is now the sole implementation.

### Fixed
- **Git repository size** — removed accidentally committed `rust/sql-translator/target/` from all history via `git-filter-repo`. Repository size reduced from 243MB to 60MB.

## [0.9.40] - 2026-02-22

### Fixed
- **Duplicate prepared statement handling (SQLSTATE 42P05)** — after a Plex restart (while PG keeps running), the shim's empty cache would try to re-prepare statements that already exist on the PG backend. Now detects SQLSTATE `42P05` via `pg_is_duplicate_prepared_stmt()` (locale-independent), replaces fragile `strstr(err, "already exists")` checks. Fixed missing 42P05 handling in `db_interpose_exec.c` and `db_interpose_column.c` (METADATA_DESCRIBE path).
- **DEALLOCATE ALL at connection init** — new connections now run `DEALLOCATE ALL` to clean up orphaned prepared statements from previous shim instances. Eliminates PG log spam.
- **METADATA_DESCRIBE cache lookup** — the column metadata path now checks the local stmt cache before calling `PQprepare`, avoiding unnecessary round-trips and PG-side errors.

### Added
- **Prepared statement cache unit tests** — 21 new tests covering hash function, cache add/lookup/clear, SQLSTATE 42P05/26000 detection, edge cases, and cache eviction. Total: 299 tests.

## [0.9.39] - 2026-02-22

### Fixed
- **Stale prepared statement recovery after PG restart** — after a PostgreSQL restart, the shim's prepared statement cache could reference statements that no longer exist on the server. Now detects SQLSTATE `26000` (`invalid_sql_statement_name`), clears the local cache (no DEALLOCATE round-trips), and lets the retry wrapper re-prepare and re-execute. Covers all 6 error handlers in step and exec paths.

## [0.9.38] - 2026-02-22

### Fixed
- **`sqlite3_exec` retry + reconnect (Issue #8)** — `sqlite3_exec` now has the same pre-flight connection health check and retry wrapper that `sqlite3_step` already had. Dead connections are detected immediately via `PQstatus`, reconnected inline, and retried with `PLEX_PG_RETRY_DELAYS` backoff. Previously, `sqlite3_exec` would silently swallow connection errors.

## [0.9.37] - 2026-02-21

### Changed
- **Docs: add `PLEX_PG_IDLE_TIMEOUT` everywhere** — added idle timeout env var to Dockerfile.standalone, INSTALL.md (all platform sections), and Linux install wrapper script.

## [0.9.36] - 2026-02-21

### Added
- **Pool auto-grow (Issue #9)** — Connection pool now automatically grows from configured size up to `POOL_SIZE_MAX` (200) when Plex creates more threads than available slots. Prevents permanent thread lockout when `PLEX_PG_POOL_SIZE` is set below peak thread count. The existing reaper closes idle connections when demand drops.
- **`PLEX_PG_IDLE_TIMEOUT` environment variable** — configures how long idle connections are kept before the reaper closes them (default: 300s, minimum: 10s).
- **Stress test suite** — `test_pool_autogrow`, `test_stress_load`, `test_pool_exhaustion`, `test_pool_modes` for pool behavior validation under load.
- **Makefile targets** — `test-stress` and `test-pool-exhaustion` for running pool stress tests.

### Changed
- `configured_pool_size` is now atomic (`_Atomic int`) for lock-free auto-grow via CAS.

## [0.9.35] - 2026-02-21

### Fixed
- **Docker standalone: chown -R delay on large libraries** — removed two `chown -R plex:plex` calls from `standalone-entrypoint.sh` that caused massive delays on multi-TB libraries. Plex handles ownership itself via `40-plex-first-run`. Also fixes triple-chown issue when `PLEX_UID`/`PLEX_GID` are set. (PR #7 by @sjdaws)

## [0.9.34] - 2026-02-21

### Added
- **`PLEX_PG_RETRY_DELAYS` environment variable** — configures the retry backoff schedule for both pool-level and step-level PG reconnection. Comma-separated list of delays in milliseconds (default: `500,1000,2000,3000,4000`). Example: `PLEX_PG_RETRY_DELAYS=200,500,1000` for faster recovery on a local PG.

### Fixed
- **Plex doesn't recover after PostgreSQL restart (Issue #8)** — Two-layer fix ensures zero endpoint failures after PG restarts:
  1. **Pool-level retry** (`pg_client.c`): `pool_get_connection()` Phase 5 retries with exponential backoff (500ms→4s, 5 retries, ~10.5s total) instead of returning NULL when all slots are unavailable. This covers threads needing new connections.
  2. **Step-level retry** (`db_interpose_step.c`): New `my_sqlite3_step()` wrapper catches `SQLITE_ERROR` from any PG connection failure (flagged via thread-local `step_pg_conn_error`), resets statement state with `pg_stmt_clear_result()`, waits with exponential backoff, and retries. This covers threads whose existing connections died mid-query (PQsend failures, CONNECTION_BAD). All existing mutex/lock patterns are preserved — no deadlock risk.
- **Blobs UNIQUE index** — `blobs` table was missing `UNIQUE INDEX idx_blobs_linked_type_id_blob_type ON blobs(linked_type, linked_id, blob_type)`, causing ON CONFLICT upsert errors. Added to schema and doctor.sh.

## [0.9.33] - 2026-02-18

### Fixed
- **Docker fresh-install crash** — `blobs.db` was excluded from the PG dummy-shadow path by `!is_blobs_db_path()`, causing a "no such table: schema_migrations" crash on first start. Removed the exclusion so blobs.db uses the PG dummy shadow like all other databases.
- **Docker blobs schema_migrations rewrite** — `rewrite_blobs_schema_migrations()` renamed the table to `blobs_schema_migrations` which doesn't exist in PG. Disabled with `#if 0` since both databases share the same `schema_migrations` table.
- **Docker claim flow crash (linuxserver)** — `init-plex-claim` started Plex temporarily without `LD_PRELOAD`, causing immediate crash. Fixed by patching the claim script at build time to include the shim.
- **Docker migration: generated columns** — PG `subtype` on `metadata_items` is a generated column; COPY fails. Fixed: filter `is_generated = 'ALWAYS'` columns from COPY target list.
- **Docker migration: check constraints** — `chk_not_orphan` blocked COPY for orphaned records. Fixed: drop constraints before COPY, restore with NOT VALID after.
- **Docker migration: script path** — `$(dirname "$0")` resolved wrong in standalone container. Fixed: `SHIM_DIR` fallback.
- **Docker: missing python3 + migrate_table.py** in both Docker images. Added to Dockerfile and Dockerfile.standalone.
- **Docker: missing source files in Dockerfile.standalone** — gcc command was out of sync. Synced with Dockerfile.
- **SQL: GROUP BY / NULLS FIRST corrupted non-SELECT** — `add_nulls_first_ordering()` and `fix_group_by_strict_complete()` added ORDER BY/GROUP BY rewrites to DELETE/UPDATE statements. Both now skip non-SELECT statements.
- **`streaming_active` race condition** — Changed from `volatile int` to `_Atomic int` for correct cross-thread visibility.

### Added
- **Docker claim detection** — `check_plex_claim()` in docker-entrypoint.sh warns if PLEX_CLAIM is set but server is already claimed.
- **PLEX_CLAIM example** in docker-compose.yml.
- **Diagnostic logging** for real SQLite prepare failures (helps debug shadow issues).
- **17 connection isolation tests** updated for `_Atomic int` semantics.
- Total: 278 tests (220 SQL + 41 shadow elimination + 17 connection isolation).

### Changed
- Log level fixes: "Result from different connection" → DEBUG, "finalize: BUG" → INFO, "LOOP DETECTED" → INFO. Removed PREPARE INSERT debug dump.

## [0.9.32] - 2026-02-17

### Fixed
- **Aggregate decltype returns NULL** — `sqlite3_column_decltype()` for aggregate expressions (`count(*)`, `sum()`, `min()`, `max()`, `avg()`) now returns NULL instead of `"INTEGER"`, matching real SQLite behavior. This fixes `std::bad_cast` crashes in SyncCollections (`MetadataCollection.cpp:522`), "Saving activity history aborted", and "ViewStateSync exception".
- **camelCase alias quoting** — PostgreSQL lowercases unquoted identifiers; aliases like `blankKeyTaggingId`, `nonblankKeyId`, `grandparentsSettings` are now auto-quoted. Two-pass approach excludes SQL type keywords (INTEGER, TEXT, etc.) in CAST expressions.
- **Logging fd leak after fork** — child processes forked by Plex no longer close the parent's log file descriptor on exit.
- **Log noise** — "STREAM: zero rows returned", "RESOLVE_TABLES: alternate connection", "drained N results after cancel" downgraded from ERROR to DEBUG.

### Added
- **Dummy prepare with named parameters** — PG-routed queries build a dummy SQLite statement using actual named parameters from the SQL translator, removing more shadow SQLite dependency.
- **PQdescribePrepared for column metadata** — `column_count()` and `column_name()` use PostgreSQL's describe protocol instead of shadow SQLite.
- **Decltype cache from PG catalog** — column types resolved from `information_schema.columns` cache.
- **Transaction commit guards** in connection pool release.
- **blobs.db schema_migrations routing** to PostgreSQL.
- 11 new camelCase alias quoting tests. Total: 261 tests (220 SQL + 41 shadow elimination).

## [0.9.31] - 2026-02-16

### Fixed
- **Docker build: missing source files** — `Dockerfile` and `build_shim_musl.sh` were missing `db_interpose_value.c`, `db_interpose_common.c`, `platform_backtrace.c`, `pg_mem_telemetry.c`, and `shim_alloc.c`, causing symbol lookup errors at runtime in Docker containers.
- **Windows Docker: CRLF line endings** — added `.gitattributes` to enforce LF line endings for shell scripts, Dockerfiles, and source files. Windows git converts LF→CRLF by default, breaking shebangs inside containers (fixes #6).

## [0.9.30] - 2026-02-16

### Added
- **Shim memory tracker** — opt-in allocation tracking via `PLEX_PG_ALLOC_TRACK=1` (summary every 60s) and `PLEX_PG_ALLOC_TRACE=1` (top 15 unfreed allocation sites with file:line). Zero overhead when disabled.

## [0.9.29] - 2026-02-16

### Fixed
- **Connection isolation during streaming** — `resolve_column_tables()` and `preload_decltype_cache()` called `PQexec()` on the streaming connection, consuming pending results. Next `PQgetResult` returned NULL, making Plex think no migrations had run, triggering full re-migration and `std::bad_cast` crash. Both functions now acquire an alternate pool connection when the passed connection has `streaming_active=1`.
- **Pool connection acquisition skips streaming connections** — fast path (TLS cached slot) and PHASE 1 loop both check `streaming_active` flag before returning a connection.
- **`PQcancel` before drain loops** — 6 drain loops (4 in `db_interpose_step.c`, 2 in `pg_statement.c`) now cancel the server-side query before draining, preventing hangs on large result sets.

### Added
- **`streaming_active` flag** on `pg_connection_t` — `volatile int` set when streaming starts, cleared on all completion/error/reset/finalize paths.
- **Dummy shadow statement fallback** — when shadow SQLite prepare fails for READ queries, builds a dummy `SELECT 1 WHERE ? IS NOT NULL AND ...` with matching parameter count so `sqlite3_bind_*` calls succeed and the query runs purely on PostgreSQL.
- **DDL `IF NOT EXISTS` injection** — shadow SQLite `CREATE TABLE`/`CREATE INDEX` statements get `IF NOT EXISTS` added automatically.
- **17 connection isolation tests** (`test_connection_isolation.c`) — streaming_active lifecycle, pool isolation, resolve/decltype guards, regression, multi-threaded.
- **20 shadow fallback tests** (`test_shadow_fallback.c`) — parameter counting, dummy generation, edge cases, end-to-end.
- Total: 798 tests across 24 suites.

## [0.9.28] - 2026-02-15

### Added
- **Single-row streaming mode** — READ queries use `PQsetSingleRowMode` for row-by-row streaming instead of fetching entire result sets into memory. Reduces memory pressure for large queries.

### Fixed
- **SQL translation bugs** — placeholder counting missed parameters after string literals; upsert translation failed when column list was absent; string quoting edge cases.

## [0.9.27] - 2026-02-14

### Fixed
- **Removed SyncCollections COMPAT skips** — the blank-key cleanup and tag aggregation queries were being intercepted and replaced with empty results to avoid `std::bad_cast` crashes. The root causes (`dt_integer(8)` decltype mapping and column alias fixes) were already resolved in v0.9.23, making these skips unnecessary. Removing them restores collection data and eliminates all 223 "Failed to generate a query" LPE errors at startup.

## [0.9.26] - 2026-02-13

### Fixed
- **JSON `->>` operator rewritten correctly** — `col ->> '$.key'` now translates to `col::json->>'key'` (native PostgreSQL JSON extraction). Previous LIKE-based hack consumed bind parameters, causing "bind message supplies N parameters, but prepared statement requires M" errors on Plex v1.43.0.10492 voice-activity-detection queries.
- **`instr()` function now translated** — SQLite's `instr(haystack, needle)` is translated to PostgreSQL's `STRPOS(haystack, needle)`. Fixes "function instr(text, unknown) does not exist" error on Last.fm blacklist queries.
- **Migration CSV truncation bug** — the `sqlite3 -csv` export silently truncated TEXT fields larger than ~8KB containing embedded quotes. Replaced with Python bridge (`migrate_table.py`) using `COPY FROM STDIN` with tab-delimited data. Affected 133 rows in `media_parts.extra_data` on a typical library.
- **CI `leaks` tool on Linux** — `test-stmt-free` and `test-bind-mismatch` targets now skip macOS `leaks` tool on Linux instead of failing with "leaks: not found".

### Added
- **`scripts/migrate_table.py`** — Python bridge for lossless SQLite-to-PostgreSQL data transfer via COPY protocol.
- **Truncated JSON detection in `doctor.sh`** — checks `extra_data` columns across media_parts, media_items, metadata_items, metadata_item_settings for invalid JSON and auto-repairs by trimming the redundant `url` field.
- **Data integrity check in migration** — `migrate_lib.sh` verifies JSON integrity after migration completes.
- 3 new tests: `instr()` translation (2), real Plex VAD query with 3 bind params (1). Total: 738 tests.

### Changed
- All `TRACE_BADCAST` and `TRACE_PREPARE` diagnostic messages downgraded from `LOG_ERROR` to `LOG_DEBUG` — they are opt-in debug traces, not errors.

## [0.9.25] - 2026-02-12

### Added
- **Optional memory telemetry** — set `PLEX_PG_MEM_TELEMETRY=1` to log per-subsystem allocation stats every 60s. Tracks bind_text, bind_hex, bind_value_blob, column cached_blob, column decoded_blob, and statement sweep frees. Default off, zero overhead when disabled.
- Telemetry passed through `make run` via `PLEX_PG_MEM_TELEMETRY` env var.

### Confirmed
- 30-minute production measurement confirmed **shim allocates only 14KB total** under normal Plex load — memory growth is Plex-internal, not shim-caused.

## [0.9.24] - 2026-02-12

### Fixed
- **Statement cleanup leak window** in `pg_stmt_free` — captured bind values are now freed across all `MAX_PARAMS` slots, not only up to `param_count`.

### Added
- **`test_stmt_free_param_sweep`** regression test to verify full parameter slot cleanup at statement teardown.
- **`test_bind_index_mismatch_cleanup`** regression test to cover cleanup safety when bind index usage diverges from translated `param_count`.

### Changed
- Included both new regression tests in `unit-test` and `ci-test` targets.

## [0.9.23] - 2026-02-10

### Fixed
- **`LPE: only library URIs are allowed right now` errors on startup** (142-221 per startup)
  - Root cause: Plex's `extra_data` column stores JSON blobs containing `"pv:uri":"server://<machineId>/com.plexapp.plugins.library/library/..."` URIs. Plex's LPE parser only accepts `library://` scheme.
  - Solution: Rewrote `rewrite_server_library_uri()` to scan text values for embedded `server://` URIs and rewrite them to `library://` inline. Handles both standalone URIs and JSON-embedded URIs.
  - The data in PostgreSQL is correct (identical to original SQLite); the rewrite happens at read-time only.
- **Off-by-one in `needle_len` constant** — hardcoded 36 instead of actual 37. Found by new unit tests. Replaced all hardcoded string lengths with `sizeof() - 1`.
- **`/library/metadata/<id>` returning HTTP 500** with `std::bad_cast` — return `dt_integer(8)` for OID=20 timestamp columns.
- **`/library/metadata/<id>/related` returning HTTP 500** with `std::bad_cast` — return `SQLITE_NULL` for `metadata_type=18` (collection/folder) in related-items queries.
- **`DatabaseFixups/SyncCollections` throwing `std::bad_cast`** — skip two problematic query patterns with empty-result dummy statements.

### Added
- **13 unit tests** (`test_uri_rewrite.c`) — standalone URIs, JSON-embedded URIs, multiple URIs, edge cases (NULL, empty, small buffer, no match, partial match).
- Total: 777 tests across 24 suites.

### Changed
- Removed `LPE_URI_READ` diagnostic trace (was ERROR-level, spammed 884 lines per startup).
- Cleaned up dead `col_name_for_log` variable and redundant comments.

## [0.9.22] - 2026-02-09

### Changed
- **Extracted `db_interpose_value.c`** from `db_interpose_column.c` — all 7 `sqlite3_value_*` functions (type, text, int, int64, double, bytes, blob) now in separate module. Column.c: 2065 → 1769 lines.

## [0.9.21] - 2026-02-09

### Fixed
- **macOS `sqlite3_column_decltype` not intercepted** — was missing from fishhook rebindings, so Plex's SOCI type-mapping logic (`my_sqlite3_column_decltype`, 150+ lines) was never called on macOS.
- **Linux `sqlite3_column_decltype` wrapper bypassed SOCI type mapping** — routed to `orig_sqlite3_column_decltype` instead of `my_sqlite3_column_decltype`.
- **macOS fallback `load_sqlite_fallback()` only loaded ~11 of ~60 symbols** — replaced with shared `common_load_sqlite_symbols()` covering all functions.

### Changed
- **Extracted `common_load_sqlite_symbols()`** into `db_interpose_common.c` — single source of truth for all ~60 `dlsym` lookups, used by both macOS fallback and Linux `load_original_functions()`.
- **Extracted `platform_backtrace.c`** — unified backtrace module with `#ifdef __APPLE__` for platform-specific frame collection and symbol resolution. Removed ~300 lines of duplicated code.

### Added
- **66 new platform parity tests** (`test_platform_parity.c`) — symbol loading completeness, if-not-set pattern, idempotency, callable pointer verification, backtrace output format.
- Total: 764 tests across 23 suites (CI: 722 tests, 19 suites).

## [0.9.20] - 2026-02-09

### Added
- **GitHub Actions unit test pipeline**
  - New `unit-tests` job in `.github/workflows/ci.yml` runs 657 tests across 18 suites on every push and PR.
  - New `ci-test` Makefile target for CI-safe test subset (excludes LD_PRELOAD tests).
  - Fixes for Linux/GCC portability: `pthread_getattr_np` for stack tests, `stddef.h` for `ptrdiff_t`, graceful `__cxa_demangle` skip.

- **~160 new unit tests for SQL translator and upsert** (540 -> 698 total)
  - Upsert: 6 -> 59 tests covering all 28 conflict targets, schema prefix stripping, special column handling.
  - Case booleans: 2 -> 14 tests. Integer/text mismatch: 9 tests. DDL types: 12 tests. Keywords: 18 tests.
  - Forward reference joins: 5 tests. Null sorting: 6 tests. Plex pipeline: 3 tests.
  - `fix_group_by_strict_complete`: 15 direct tests. `add_nulls_first_ordering`: 4 tests.
  - typeof remapping, strftime, unixepoch, json_each, placeholder edge cases, operator spacing, COLLATE NOCASE.

### Fixed
- **sql_tr_upsert.c**: schema prefix not stripped before `metadata_item_settings` special case comparison.
- **sql_tr_query.c**: fast-path in `translate_case_booleans` missing `" 0)"` and `" 1)"` patterns.
- **sql_tr_types.c**: fast-path in `sql_translate_types` missing `" datetime"` check.

## [0.9.19] - 2026-02-09

### Fixed
- **Block junk metadata inserts** with both `library_section_id` and `metadata_type` NULL (orphan rows).
  - Added `chk_not_orphan` CHECK constraint to schema and `doctor.sh`.
- **schema_migrations conflict handling**: added `ON CONFLICT DO NOTHING` for INSERTs to prevent UNIQUE violation crash.
- **Placeholder translator**: only track single-quote strings, not double-quote identifiers.
- **Duplicate assignment dedup**: handle backtick-quoted columns, consume removed `$N` params with COALESCE.
- **NULLS FIRST ordering** added for GROUP BY queries (SOCI compatibility).
- Downgraded `COLUMN_TEXT_NO_STMT` from ERROR to DEBUG for non-PG databases.

## [0.9.18] - 2026-02-09

### Fixed
- **Auto-reconnect PostgreSQL after connection loss**
  - `step()` READ/WRITE retries once after 500ms if pool returns NULL connection.
  - If `PQreset` fails on `CONNECTION_BAD`, tries fresh `PQconnectdb` instead of giving up.
  - `pg_pool_check_connection_health` uses same fallback to fresh connection when reset fails.
  - Fixes HTTP 500 on all library endpoints after PostgreSQL restart or after Plex is killed with SIGKILL.

## [0.9.17] - 2026-02-09

### Changed
- **macOS: shim dylib installed into Plex.app bundle**
  - `install_wrappers.sh` copies dylib into `Plex.app/Contents/MacOS/` instead of referencing external paths.
  - Scanner uses `@loader_path` for `LC_LOAD_DYLIB` (portable, no absolute paths).
  - Server wrapper simplified (no more placeholder sed, no auto-build).
  - Uninstaller cleans up dylib from Plex.app.

## [0.9.16] - 2026-02-08

### Fixed
- **macOS wrapper portability and migration state correctness**
  - Removed hardcoded machine-specific paths from generated server wrapper.
  - Wrapper now uses install-time shim placeholders and user-home defaults.
  - SQLite shadow `schema_migrations` now syncs from PostgreSQL (instead of only inserting `pg_adapter_1.0.0`).

- **macOS scanner uninstall reliability**
  - Installer now keeps `Plex Media Scanner.original` backup before patching.
  - Uninstaller now restores scanner when backup exists and prints a clear warning when restore is impossible.
  - Prevents silent "uninstall succeeded" state while scanner stays patched.

## [0.9.15] - 2026-02-08

### Added
- **GitHub Actions Linux release pipeline**
  - Added `.github/workflows/release-linux-artifacts.yml` to build Linux release binaries on tag push.
  - Builds `db_interpose_pg-linux-x86_64.so` and `db_interpose_pg-linux-aarch64.so` and uploads them to the GitHub release.
  - Supports manual re-run via `workflow_dispatch` with a `tag` input.

### Fixed
- **CI tag checkout behavior for manual runs**
  - Workflow now checks out the requested tag ref instead of always building `main` during manual dispatch.

- **Architecture-specific PostgreSQL builder flags in Dockerfiles**
  - Made PostgreSQL build flags architecture-aware to improve release build stability in CI.
  - Files: `Dockerfile`, `Dockerfile.standalone`

## [0.9.14] - 2026-02-08

### Fixed
- **Linux: Plex crash loop with `Received unexpected async signal 17` (SIGCHLD)**
  - Added Linux `sigaction()` guard to keep `SIGCHLD` ignored in the main Plex Server/Scanner process.
  - Prevents child process exits (plugins/scanner helpers) from triggering the async signal crash path under `LD_PRELOAD`.
  - Files: `src/db_interpose_core_linux.c`

- **Linux child-process safety with `LD_PRELOAD` inheritance**
  - Added passthrough mode for non-target processes so plugin/helper processes keep original SQLite behavior.
  - Explicitly resolve and use original SQLite symbols in non-server/scanner processes.
  - File: `src/db_interpose_core_linux.c`, `src/pg_config.c`, `src/db_interpose.h`, `src/db_interpose_common.c`

- **Docker migration parity: prevent migration reruns from SQLite shadow DB**
  - Added `schema_migrations` sync from PostgreSQL to SQLite shadow databases during init.
  - Keeps SQLite and PostgreSQL migration state aligned, avoiding repeated migration attempts.
  - Files: `scripts/standalone-entrypoint.sh`, `scripts/docker-entrypoint.sh`

### Changed
- **Standalone compose defaults to production log level**
  - Switched `docker-compose.standalone.yml` to `PLEX_PG_LOG_LEVEL=ERROR` after stabilization.

- **Standalone Docker image hardening**
  - Updated `Dockerfile.standalone` to use build-time run-script injection and include schema/type metadata setup.
  - Replaced CrashUploader with a no-op binary in the standalone image to avoid unnecessary crash upload behavior in Docker.

## [0.9.13] - 2026-02-07

### Fixed
- **Makefile: `make install` on Linux tried to build `fishhook.o` (macOS-only)**
  - `$(OBJECTS)` always included `src/fishhook.o`, even on Linux where fishhook.c requires macOS headers (`mach/mach.h`)
  - `make install` depended on `$(TARGET)` which used the default `$(OBJECTS)` instead of `$(LINUX_OBJECTS)`
  - Solution: `$(OBJECTS)` is now platform-conditional — includes `fishhook.o` only on Darwin
  - Fixes [#5](https://github.com/cgnl/plex-postgresql/issues/5)

### Added
- **`Dockerfile.standalone` for `plexinc/pms-docker` users**
  - Multi-stage build: Alpine builder (musl) + plexinc/pms-docker runtime
  - Builds libpq from source without OpenSSL to avoid `ENGINE_*` symbol conflicts
  - Includes musl symlink setup and locale configuration
  - Closes [#5](https://github.com/cgnl/plex-postgresql/issues/5)

## [0.9.12] - 2026-02-06

### Fixed
- **CRITICAL: Excessive logging causing system freeze and kernel panic**
  - ROOT CAUSE: 18 debug/trace `LOG_ERROR` and `LOG_INFO` calls on hot paths fired on every database query
  - Even at `PLEX_PG_LOG_LEVEL=ERROR`, debug statements like `RACE_DEBUG`, `CACHED INSERT metadata_items`, `STEP metadata_items INSERT`, `play_queue_generators` params, `DEBUG_TRACE STEP_EXIT`, `PREPARED CHECK/PATH/STMT`, `EXEC_PREPARED`, `STEP_TRACE/DONE/ROW` were logged
  - Each log call: malloc(4KB) + mutex lock + unbuffered write syscall + mutex unlock + free
  - At thousands of queries/second this caused 34+ GB/day disk writes and severe mutex contention
  - Thread starvation led to 63 GB memory exhaustion, 29 swap files, WindowServer watchdog timeout, and kernel panic
  - Solution: Demoted all debug/trace statements to `LOG_DEBUG` so they are completely skipped at ERROR level (no malloc, no mutex, no syscall)
  - Files: `src/db_interpose_step.c`, `src/db_interpose_column.c`

## [0.9.11] - 2026-02-04

### Fixed
- **Stack overflow from circular parent_id references in metadata_items**
- **ORDER BY syntax error in GROUP BY query translation**

### Added
- Database triggers to prevent circular parent references
- Triggers to auto-fix orphan seasons on episode insert

## [0.9.10] - 2026-02-02

### Fixed
- **CRITICAL: Kernel panic caused by fflush(NULL) deadlock** - System crash prevention
  - ROOT CAUSE: `fflush(NULL)` in `db_interpose_step.c:653` flushed ALL stdio streams while holding log mutex
  - 14+ postgres processes blocked on `_fwalk → sflush_locked → flockfile`
  - Triggered WindowServer watchdog timeout (120s) and kernel panic
  - Solution: Removed `fflush(NULL)` call - logging already flushes per-line
  - File: `src/db_interpose_step.c`

- **CRITICAL: SOCI "Null value not allowed for this type" exceptions** - HTTP 500 errors
  - ROOT CAUSE: `column_type()` returned `SQLITE_NULL` for NULL column values
  - SOCI checks `column_type()` BEFORE calling `column_int()`, throws exception on NULL
  - Affected endpoints: `/library/all/top`, `/hubs/promoted`, `/library/metadata/*`
  - Specifically: MetadataCounterCache query with NULL `parent_id` values
  - Solution: Return declared column type (INTEGER, TEXT, etc) instead of `SQLITE_NULL`
  - `column_int()` already returns 0 for NULL (matching SQLite behavior)
  - File: `src/db_interpose_column.c` (both cached and non-cached paths)

### Technical Notes
- The NULL handling fix does NOT break existing behavior
- SQLite's `column_int()` returns 0 for NULL values - our shim does the same
- SOCI's strict type checking is the real issue, this is a workaround
- Similar to v0.8.12 aggregate function TEXT workaround

## [0.8.13] - 2026-01-13

### Changed
- Reduce shim log noise by downgrading high-frequency DECLTYPE/COLUMN_TYPE/COLUMN_TEXT_INTEGER diagnostics to DEBUG.

## [0.8.12] - 2026-01-13

### Fixed
- **CRITICAL: std::bad_cast exception in TV shows endpoint** - MetadataCounterCache rebuild crash
  - ROOT CAUSE: Plex's SOCI version has bug with BIGINT aggregate functions in row access
  - Sequence: count() returns BIGINT (OID 20) → declared as "BIGINT" → SOCI uses column_text() → parses as integer → row.get<int64_t>() → std::bad_cast
  - SOCI's SQLite backend in Plex uses column_text() for ALL integer types, not column_int64()
  - Type checking during text-to-int conversion fails for aggregate BIGINT values
  - Impact: TV shows endpoint returned HTTP 500, "Exception handled: std::bad_cast"
  - Solution: Force aggregate functions (count, sum, max, min, avg) to declare as TEXT type
  - SOCI accepts TEXT → integer conversion without strict type checking
  - Workaround in `column_decltype()` detects aggregate column names and returns "TEXT"
  - Files: `db_interpose_column.c` (line 1573), `pg_statement.c` (improved type mappings)
  - Related: SOCI Issue #1190 (identical bug, fixed in SOCI 4.1.0)
  
- **Improved PostgreSQL type mappings** - Correct BIGINT decltype declaration
  - INT2 (OID 21) → "INTEGER" (unchanged for SOCI compatibility)
  - INT4 (OID 23) → "INTEGER" (unchanged, correct)
  - INT8 (OID 20) → "BIGINT" (was "INTEGER", now correct)
  - File: `pg_statement.c` (pg_oid_to_sqlite_decltype function)
  - Note: SMALLINT not used due to SOCI compatibility issues

## [0.8.10] - 2026-01-12

### Fixed
- **CRITICAL: INSERT...RETURNING lastval() transaction boundary bug** - playQueues 500 errors (final fix)
  - ROOT CAUSE: `lastval()` only works within the same transaction, but libpq uses autocommit mode
  - Sequence: INSERT...RETURNING executes in transaction T1 → commits → lastval() queries in transaction T2 → fails
  - PostgreSQL closes transaction after each PQexec() in autocommit mode
  - `lastval()` error: "lastval is not yet defined in this session" or returns stale values
  - Solution: Capture RETURNING id immediately and store in `pg_connection_t->last_insert_rowid`
  - Modified `last_insert_rowid()` to return stored value instead of calling `lastval()`
  - Stores ID in all three paths: prepared statements, cached statements, and direct exec
  - Files: `db_interpose_step.c` (2 locations), `db_interpose_exec.c`, `db_interpose_metadata.c`

- **CRITICAL: Explicit transaction handling implementation** - Root cause fix for transaction data loss
  - ROOT CAUSE: BEGIN/COMMIT/ROLLBACK were skipped as no-ops, PostgreSQL never received them
  - Plex sends: BEGIN → INSERT → COMMIT, but shim executed: (skip) → INSERT → (skip)
  - PostgreSQL used implicit transaction mode, transactions never committed
  - Data appeared to succeed (lastval() worked) but was rolled back on connection reuse
  - Solution: Removed transaction commands from skip patterns, implemented explicit execution
  - Added `is_transaction_command()` to detect BEGIN/COMMIT/ROLLBACK
  - Execute transaction commands on PostgreSQL in `db_interpose_exec.c`
  - Track transaction state in `pg_connection_t.in_transaction` field
  - Files: `pg_config.c`, `pg_config.h`, `db_interpose_exec.c`, `db_interpose_prepare.c`

- **CRITICAL: Connection mismatch in lastval()** - Wrong sequence values returned from different connection
  - Root cause: INSERT uses `pg_get_thread_connection()` but `lastval()` used `pg_find_connection()`
  - Between INSERT and lastval(), pool state can change (thread steals slot, cache invalidated, etc.)
  - Result: INSERT on connection A succeeds, `lastval()` queries connection B, returns wrong ID
  - Solution: Use `pg_get_thread_connection()` for metadata functions on library.db
  - Modified `my_sqlite3_last_insert_rowid()`, `my_sqlite3_changes()`, `my_sqlite3_changes64()`
  - Guarantees same thread-local connection for INSERT and metadata retrieval

### Changed
- Transaction commands (BEGIN/COMMIT/ROLLBACK) now executed on PostgreSQL instead of skipped
- Transaction state tracking via `in_transaction` field in connection structure
- Metadata functions (`lastval()`, `changes()`) now use thread-local connection for library.db
- Ensures transaction consistency across all operations in a single thread

### Technical Notes
- v0.8.10 implements explicit transaction handling (ROOT CAUSE fix)
- Complements v0.8.9.6 (pool reuse) and v0.8.9.7 (connection mismatch) fixes
- All three fixes work together for complete transaction correctness

## [0.8.9.6] - 2026-01-12

### Fixed
- **CRITICAL: Uncommitted transactions lost on connection pool reuse** - playQueues 500 errors
  - Root cause: PQreset() in PHASE 2 of `pool_get_connection()` aborts uncommitted transactions
  - Sequence: Thread A INSERTs -> releases connection -> Thread B reuses -> PQreset() rolls back
  - lastval() succeeds (sequence persists) but actual INSERT data is rolled back
  - Result: 404 on subsequent GET requests despite successful lastval() return
  - Solution: Check PQtransactionStatus() and COMMIT before releasing connection (pg_close_pool_for_db)
  - Defense-in-depth: Also check and COMMIT before PQreset() in PHASE 2 reuse
  - PostgreSQL implicit transactions now properly committed before pool slot release

### Changed
- `pg_close_pool_for_db()` now commits pending transactions before marking slot as SLOT_FREE
- `pool_get_connection()` PHASE 2 now commits pending transactions before PQreset()

## [0.8.9.5] - 2026-01-12

### Fixed
- **Row index -1 out of bounds error** - libpq "row number -1 is out of range" error
  - Root cause: WRITE statements with RETURNING set `current_row = -1`
  - Column functions using fake values could access libpq with invalid row index
  - Added `row_idx >= 0` check to all fake value access points
  - Column functions now handle all PostgreSQL statements properly (not just those with results)

- **INSERT...RETURNING result storage causing issues**
  - Don't store RETURNING result for WRITE statements
  - SOCI uses `lastval()` via SQL translation, not the RETURNING columns
  - Prevents confusion from mixing WRITE and READ result handling

### Changed
- Column functions now use simpler `pg_stmt->is_pg` check instead of `is_pg == 2 || (is_pg == 1 && result)`
- This ensures proper fallback behavior for all PostgreSQL-intercepted statements

## [0.8.9.1] - 2026-01-12

### Fixed
- **Memory corruption when clearing metadata results** - Race condition in PQclear()
  - Root cause: v0.8.9's `clear_metadata_result_if_needed()` called `PQclear()` during bind operations
  - This caused race conditions when multiple threads accessed the same prepared statement result
  - Crash in libpq's `resetPQExpBuffer` with corrupted address `0x4d55545a00000000` (ASCII "MUTZ")
  - Solution: Don't call `PQclear()` in bind functions - set `metadata_only_result = 2` instead
  - Actual cleanup now handled safely in `step()` where proper locking is in place

### Changed
- `clear_metadata_result_if_needed()` now sets flag to 2 instead of calling PQclear()
- `step()` checks for `metadata_only_result == 2` to safely cleanup and re-execute

## [0.8.9] - 2026-01-11

### Fixed
- **Metadata-only results blocking step() re-execution** - "Step didn't return row" errors
  - Root cause: `ensure_pg_result_for_metadata()` executed queries BEFORE parameters were bound
  - This cached 0-row results, and `step()` saw the cached result instead of re-executing
  - Solution: Added `metadata_only_result` flag to track pre-step execution
  - Bind functions now clear this cached result via `clear_metadata_result_if_needed()`
  - `step()` properly re-executes with bound parameters

### Changed
- All 9 bind functions now call `clear_metadata_result_if_needed()` before binding
- `ensure_pg_result_for_metadata()` sets `metadata_only_result = 1` flag
- `step()` clears the flag after successful execution

## [0.8.8] - 2026-01-11

### Fixed
- **Bind functions not checking cached statement registry** - Race condition for cached statements
  - Root cause: `pg_find_stmt()` only checked primary registry, returning NULL for cached statements
  - This caused bind operations on cached statements to have no mutex protection
  - Solution: Use `pg_find_any_stmt()` which checks BOTH primary and cached registries
  - Applied to all 9 bind functions for consistent thread-safety

- **Auto-reset busy statements before binding**
  - Added `ensure_stmt_not_busy()` helper to auto-reset statements that are still in-use
  - Prevents SQLITE_MISUSE (21) "bind on busy prepared statement" errors
  - Called before every bind operation

## [0.8.7] - 2026-01-11

### Fixed
- **Deadlock when bind/reset trigger column functions** - std::exception crashes
  - Root cause: Non-recursive mutex caused deadlock when bind/reset internally triggered column operations
  - Solution: Use `PTHREAD_MUTEX_RECURSIVE` for statement mutex
  - Allows same thread to re-lock mutex without deadlock

## [0.8.6] - 2026-01-11

### Fixed
- **Thread-safety race condition in reset/clear_bindings** - Additional "bind on busy prepared statement" fix
  - Root cause: `sqlite3_reset()` and `sqlite3_clear_bindings()` released mutex BEFORE calling original SQLite
  - Solution: Hold mutex during entire `orig_sqlite3_reset()` and `orig_sqlite3_clear_bindings()` calls
  - Completes thread-safety fix started in v0.8.5

## [0.8.5] - 2026-01-11

### Fixed
- **Thread-safety race condition in bind operations** - "bind on busy prepared statement" errors
  - Root cause: Mutex was acquired AFTER calling SQLite, not before
  - Solution: Lock mutex BEFORE calling `orig_sqlite3_bind_*()` in all 9 bind functions
  - Prevents concurrent access when Thread A is stepping while Thread B is binding

- **lastval() error causing 500 on playQueues** - PostgreSQL error when no INSERT done yet
  - Root cause: `sqlite3_last_insert_rowid()` called `SELECT lastval()` which fails if no INSERT
  - Solution: Gracefully return 0 (like SQLite does) instead of propagating error

### Changed
- `make macos` now auto-cleans before building to prevent corrupt object files

## [0.8.1] - 2026-01-10

### Fixed
- **std::bad_cast exceptions** - SOCI ORM type conversion failures caused 500 errors
  - Root cause: `column_decltype()` returned NULL, causing SOCI type mismatch
  - Solution: Map PostgreSQL OIDs to SQLite-compatible type strings (INTEGER, REAL, TEXT, BLOB)
  - Types now match what `column_type()` returns, ensuring SOCI consistency

### Added
- **Robust C++ exception handler** (Linux only):
  - Per-exception-type tracking with stack traces for first occurrence of each type
  - Automatic source detection: "SHIM-RELATED" vs "external C++ code"
  - Library identification via `dladdr()` runtime linker
  - C++ symbol demangling via `__cxa_demangle`
  - Manual `/proc/self/maps` parsing (musl-compatible, no sscanf)
  - Throttling after 50 exceptions with type summary
- **musl build script** (`build_shim_musl.sh`) for Alpine/musl-based containers

### Changed
- Exception context tracking uses volatile globals instead of TLS (musl compatibility)
- Stack frame collection works on both ARM64 and x86_64

## [0.8.0] - 2026-01-10

### Added
- `sqlite3_column_decltype` interception for SOCI ORM compatibility
- `sqlite3_bind_parameter_index` for named parameter support
- Thread-local SQL translation cache with 512 entries per thread
- `ensure_pg_result_for_metadata()` for pre-step metadata access
- Comprehensive benchmark suite:
  - `tests/bench_cache.c` - Cache implementation comparison
  - `tests/bench_sqlite_vs_pg.py` - SQLite vs PostgreSQL latency
  - `tests/bench_translation.c` - SQL translation throughput
- Stack protection tests for macOS and Linux
- VERSION file for release tracking

### Changed
- SQL translation now uses lock-free thread-local cache (145x speedup)
- Updated README with detailed benchmark results
- Rewrote `docs/modules.md` with cache architecture documentation
- Reorganized debug documentation into `docs/debug/`

### Performance
- Cached SQL translation: 0.12 µs (was 17.5 µs uncached)
- Thread-local cache is 22x faster than mutex-protected cache
- Shim overhead is <1% of total query time
- Cache lookup: 22.6 ns per operation

### Fixed
- `sqlite3_column_value` now properly handles pre-step calls
- Column metadata functions work before `sqlite3_step()` is called

## [0.7.0] - 2026-01-08

### Added
- SQL normalization for parameterized query caching
- Prepared statement cache with O(1) hash table lookup
- Unix socket support for PostgreSQL connections
- `sqlite3_expanded_sql` implementation
- Boolean value conversions for PostgreSQL 't'/'f' values

### Fixed
- Double-free crash in connection cleanup
- Fork safety with pthread_atfork handlers

## [0.6.0] - 2026-01-06

### Added
- Stack overflow protection (multi-layer defense)
- Recursion guards with depth limiting
- OnDeck query special handling for low-stack conditions
- Loop detection for rapid repeated queries

### Fixed
- Stack overflow crash with 218 recursive frames
- Integer overflow in counter variables

## [0.5.0] - 2026-01-04

### Added
- COLLATE NOCASE translation to ILIKE/LOWER()
- FTS4 boolean search operators (AND, OR, NOT, phrases)
- Window functions support (ROW_NUMBER, RANK, DENSE_RANK)
- WHERE 0/1 to WHERE FALSE/TRUE translation

### Changed
- Improved GROUP BY expression rewriting

## [0.4.0] - 2026-01-02

### Added
- Connection pooling (50 connections default, max 100)
- Query result caching with TTL-based eviction
- Thread-local connection caching

### Fixed
- Connection exhaustion under heavy load

## [0.3.0] - 2025-12-30

### Added
- Full SQL translation pipeline
- Placeholder translation (? to $1, :name to $N)
- Function translations (iif, strftime, IFNULL, etc.)
- UPSERT translation (INSERT OR REPLACE to ON CONFLICT)

## [0.2.0] - 2025-12-28

### Added
- Linux support via LD_PRELOAD
- Docker support with docker-compose
- Schema auto-initialization

## [0.1.0] - 2025-12-25

### Added
- Initial release
- macOS support via DYLD_INTERPOSE + fishhook
- Basic SQLite to PostgreSQL interception
- Shadow database for SQLite-only queries
