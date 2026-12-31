# The end-to-end suite

Starts Plex Media Server on a build of this tree's shim, against a PostgreSQL
of its own, and checks over Plex's HTTP API that each thing the shim has to
get right works: a library scanned, browsed, searched, watched and edited, a
Live TV guide loaded and served from PostgreSQL, the scheduled tasks, and what
happens when a statement, PostgreSQL or the password goes away. Every check
passes or fails; the run's exit status says which.

It differs from `scripts/upgrade-rig`, which compares two servers and leaves
the reading to a person. The upgrade rig finds what changed between two Plex
releases; this suite says whether a build works.

Nothing here is claimed with plex.tv: the preferences the rig writes carry no
account, and an unclaimed server answers every call without a token.

## Running it

Needs docker, python3 (standard library only) and ffmpeg, which makes the
sample media.

```sh
make e2e                    # build this tree, bring a rig up, run every check, remove the rig
make e2e-stock              # the same checks against a stock server of the pinned release

python3 scripts/e2e/run.py all [group...]     # what `make e2e` runs; groups limit it
python3 scripts/e2e/run.py up                 # a rig, left running on http://127.0.0.1:8095
python3 scripts/e2e/run.py test [group...]    # the checks against the rig that is up
python3 scripts/e2e/run.py list               # every check, the CHANGELOG entries it holds, what it needs
python3 scripts/e2e/run.py down
```

| Option | |
| --- | --- |
| `--image IMAGE` | test this image instead of building `Dockerfile.standalone` from the tree |
| `--plex-version V` | the build's `PLEX_VERSION`, to test the tree on another Plex release |
| `--stock VERSION` | `plexinc/pms-docker:VERSION` with no shim and no PostgreSQL: the reference. With `--from OLDVERSION` the stock server starts on that release first: what an upgrade does where there is no shim |
| `--from IMAGE` | start on this image, run the checks, then move to the image under test on the same database and configuration and run every check again: an upgrade |
| `--expect-migration V` | a `schema_migrations` version the server under test has to record (repeatable) |
| `--keep` | leave the rig up after `all` |

| Environment | |
| --- | --- |
| `E2E_NAME`, `E2E_PORT`, `E2E_HOME` | container prefix (`pgpe2e`), port (8095), and where media, the tuner's files and the output go (`.e2e/`); set all three to run a second rig beside the first |
| `E2E_GUIDE_LOADS=1` | start Plex with `PLEX_PG_GUIDE_LOADS=1`, so guide loads are staged in PostgreSQL, and run `livetv.staged` |
| `E2E_SLOW=1` | run the checks that wait for minutes (`resilience.idle-park`); the rig sets `PLEX_PG_PARK_TIMEOUT=600` |
| `E2E_PLEX_ENV="K=V ..."` | more environment for Plex, for a run under a setting: `PLEX_PG_STMT_CACHE_SIZE=16` |

A run writes `results.json`, every request it made (`calls.jsonl`) and the
logs of the server, the shim, PostgreSQL and the manager's stand-in under
`$E2E_HOME/out/<time>/`.

## The rig

`rig.py` runs three containers on a network of their own: PostgreSQL 15 with
every statement logged, Plex on the shim, and nginx serving the files of an
HDHomeRun tuner and its XMLTV guide (`fixtures.py` writes them, and the media:
eight films, two shows, four albums and five photos, each clip a few seconds
long).

The rig is set up as cluster-plex sets a pod up, not as the standalone image's
defaults are:

- the shim connects as a role that owns the database and nothing else, with
  the password in a file (`PLEX_PG_PASSWORD_FILE`);
- Plex's preferences are the ones cluster-plex forces: no scheduled task, no
  scan and no analysis runs on its own, so the server does what a check asks;
- `PLEX_PG_GUIDE_SOCKET` and `PLEX_PG_GUIDE_WRITER_FILE` are set, and
  `guides.py` answers the socket in the Plex container as cluster-plex's
  manager does (`pkg/plex/bootstrap/guides.go`): it clones the library's
  schema, copies a finished load into it and swaps it in as `epg_<DVR uuid>`,
  or stages the load when `PLEX_PG_GUIDE_LOADS=1`.

## What a result means

| Status | |
| --- | --- |
| `pass`, `FAIL` | |
| `gap` | a fault that is known and not fixed: the check failed, as recorded |
| `FIXED` | a known fault's check passed. The run fails, so the `gap=` is taken off the check with the fix |
| `skip` | the check needs something the run does not have: `pg` (the shim), `loads`, `slow` |
| `blocked` | a check the others build on failed first |
| `mended` | with `--from`: the check failed on the old image and passes on the image under test. Not counted against the run |

A check without `needs=("pg",)` asks only what Plex answers, so it runs
against a stock server too, where a `gap` is an ordinary check. **An
expectation is added to the suite only after it passed against stock**: that
run is what shows it is Plex's behaviour.

The `gate` group ends every run. It fails the run on any request answered
with a 5xx or not at all, any ERROR or FATAL PostgreSQL logged for the shim's
role, any error in the shim's log, a line in Plex's log that a broken database
causes, a crash report, or a server process that died and was started again.
A check that breaks something on purpose says so (`ctx.induce`, `ctx.allow`),
and the gate leaves that out.

## What it covers

`run.py list` is the full list. By group, with the CHANGELOG entries
(`.59` is `v1.3.17-clusterplex.59`):

| Group | What is checked | Entries |
| --- | --- | --- |
| `boot` | the server starts on the release the image pins; the schema is whole (tables, UNIQUE indexes, collations, the blobs table); the shim is loaded in the server process; every migration is recorded | .59 .62 |
| `scan` | film, show and music libraries are made and scanned: every film, show, season, episode, artist, album and track once, with its streams analysed, an AAC stream's profile too from 1.43.6; a photo library with its albums and its timeline, each album with a cover; a rescan adds nothing; a file added is scanned in, one removed is trashed and the trash emptied | .31 .59 .63 |
| `browse` | every route a client reads answers; sorts (title under ICU's rules, duration, year, pages); filters, and the languages a library lists to filter by; first characters; search, with accents and an apostrophe; voice search; a music library's pages | .31 .33 .44 .59 .63 |
| `state` | progress, finishing, scrobble and unscrobble, a rating, history, the chosen audio and subtitle track; a file played whole and by range, the direct-play decision, a poster and its resized copy; statistics rows as SQLite writes them | .31 .40 .58 .59 |
| `edit` | fields with quotes, a backslash and an emoji; tags added, removed and filtered by, an excluded label; a show's settings; playlists and play queues; collections made, reordered and renamed; a smart collection's `server://` filter; the three collection modes; server and library settings | .31 .34 .39 .40 .57 .60 |
| `livetv` | a tuner, a DVR and its channel map; the guide's grid, by type, by hour and by day; What's On; the guide as a library; search with an apostrophe; a reload that replaces the guide whole and leaves no descriptor on the old one; the guide served from `epg_<uuid>`; no statement timeout on a guide's connections; a load into a guide this server may not write; staged loads | .35 .36 .37 .41 .44 to .51 .53 .54 .56 |
| `butler` | each scheduled task run by hand, the libraries unchanged after, no statement refused | .31 .46 .59 |
| `resilience` | a refused statement fails its request and no other, under eight clients; a restart keeps everything; a held guide write (the purge of ended airings, with the guide denied, then allowed); PostgreSQL restarted under a running server, and what its first requests after that are answered; the password rotated, to one with a space, a quote and a backslash; PostgreSQL stopped for a minute under four clients, with no answer in that minute listing a library or the guide short and every route answering again after it, the guide's with what the guide held; the guide's own connection lost while the role may not log in, and made again when it may; sessions ended inside a transaction while a library is made and removed, with no half of one left; idle connections parked | .31 .33 .35 .54 .55 .57 .60 .61 .64 |
| `upgrade` | with `--from`: what the old server held is all there, and the new server's migrations are recorded in the library and in the guide; across 1.43.6's migration `202611021200`, the old server left analysed items with an AAC stream and no profile and the new one leaves none | |

## Known gaps

Faults the suite found on `main` that are not fixed. Each is a check marked
`gap=`, with the cause in its text:

| Check | Fault |
| --- | --- |
| `browse.numeric-sort` | a title sort reads digits one by one ("Zz 10" before "Zz 2"): Plex's `icu_root` compares a run of digits as a number, `plex.icu_root` is ICU's root locale without that |
| `browse.grouped-tracks` | a listing grouped by title lists every track: the rewriter adds `metadata_items.id` to Plex's `GROUP BY` |
| `state.null-order` | a descending sort lists the items with no value first: PostgreSQL sorts NULL above every value, SQLite below |
| `state.next-episode` | On Deck never lists a show's next episode (fixed on the unmerged branch `upstream-compare-2026-11-26`) |
| `state.auto-select` | a fresh server picks a subtitle for every film that has one: `schema/seed_data.sql` seeds the first account's `auto_select_audio` and `auto_select_subtitle` as `1`, where Plex's own first start stores `'t'` and reads it as off |
| `resilience.clean-stop` | the server never exits when its container is stopped and is killed when the grace runs out: `subreaper` forwards SIGTERM to its own process group, itself included, without end |
| `resilience.reconnect` | after PostgreSQL has come back, the first request on each pooled connection is answered 500: the shim finds the session gone while it steps the statement, reports that, and opens another for the next request. Sixteen clients at once find them all inside `resilience.postgres-restart`'s window, so no later check meets one |

## Not covered, and why

- **Anything a claimed server does**: sharing and a shared account's
  restrictions (the excluded labels of `.65`, whose statement shape only a
  share produces; `edit.tags` checks a label excluded by a filter),
  watchlists, Discover, a cloud guide and its incremental refresh, recording
  rules (`/media/subscriptions` answers 401 unclaimed), `/statistics/media`
  over HTTP. The rig must stay unclaimed.
- **Playing a channel and transcoding**: the tuner serves a guide and no
  stream. A file is fetched and the direct-play decision read (`state.play`);
  the transcoder is not run.
- **Writes to the blobs database**: Plex writes it for subtitles it downloads
  on demand and for intro, credits and sonic analysis, none of which a clip of
  a few seconds produces. The table and its indexes are checked.
- **A held INSERT on a guide** (`.55`): the write Plex makes on a guide's own
  connection here is the purge of ended airings, a DELETE. The inserts of a
  cloud guide's refresh need a claimed server.
- **The order of a listing Plex states no order for**: the items under one
  first character (`/library/sections/<id>/firstCharacter/<c>`) come from a
  statement with no ORDER BY. SQLite returns them by date added, from the
  index it reads; PostgreSQL in the order of its heap, which an update of a
  row changes. `browse.first-character` compares the members.
- **Speed and memory** on a library of real size: the rig holds a few dozen
  items. `scripts/upgrade-rig` with a copy of a real database is the tool.
- **A matched library**: the libraries use the Personal Media agent, so
  nothing depends on plex.tv answering.

## Writing a check

```python
@check("browse", "sorts", ref=".31")
def browse_sorts(ctx):
    """A library sorts as Plex sorts it: ..."""          # the first line is what `list` prints
    eq(titles(ctx.plex.items(path)), expected, "by title")
```

- `ctx.plex` is the server (`get`, `items`, `ok`, `call`, `fetch`); `rig`
  reaches PostgreSQL and the containers; `expect` and `eq` say what is
  expected.
- Run it against stock first. If it cannot run there it `needs=("pg",)`, and
  then the expectation needs another source: the CHANGELOG entry, a
  statement in PostgreSQL's log.
- Build what the check reads through Plex (a scan, an edit, a guide load),
  not by writing rows. Where a check does write a row (`livetv.in-postgres`,
  `resilience.guide-writer`), that write is the point of it.
- A check that provokes errors wraps the moment in `with ctx.induce(why):`
  and names what may be logged later with `ctx.allow(pattern, why)`.
- Then break what it guards and watch it fail.

## A new Plex release

```sh
# the release in use first, then the tree on the new release, on the same database
python3 scripts/e2e/run.py all --from <the image in use> --plex-version <new> --expect-migration <version>
# what the new release itself answers, fresh and on the old release's database
make e2e-stock E2E_STOCK=<new>
python3 scripts/e2e/run.py all --stock <new> --from <old>
```

The first is the upgrade as a deployment meets it: the old server's database
and configuration, the new server's migrations run through the shim, then
every check on the result. The second re-calibrates the suite: a check that
fails against the new stock server is an expectation to change, not a fault
in the shim. The third is the same upgrade with no shim: what its migrations
do to a library, to hold the first against.

Two things the checks do not say by themselves, and 1.43.6.11212 needed
both: which statements are new (PostgreSQL's log of a whole run on each
release, each statement reduced to its shape, and the two lists compared),
and what a statement that never reaches PostgreSQL costs. Plex's one
statement that begins with WITH ran on the shadow database for as long as the
shim has existed, and no log said so: `scan.album-cover` is what it took.
