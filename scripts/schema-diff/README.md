# schema-diff

What a Plex Media Server release changes in its database, and whether this
tree's shim takes it. The first thing to run when a new release is out, before
`scripts/e2e` and `scripts/upgrade-rig`, which test behaviour.

```sh
python3 scripts/schema-diff/run.py <old version> <new version>            # all three steps
python3 scripts/schema-diff/run.py <old version> <new version> --no-shim  # the report alone
```

A version is a `plexinc/pms-docker` tag, `1.43.6.11212-fa660d0cd`. Needs docker
and python3 (standard library only). Nothing is claimed with plex.tv.

| Step | What it says | What to do |
| --- | --- | --- |
| 1. schema | tables, columns, indexes and triggers the release adds, drops or changes | carry them into `schema/plex_schema.sql`, `sqlite_schema.sql` and `sqlite_column_types.sql`, run `scripts/gen-schema-columns.sh`, add a file to `schema/migrations/` (`docs/migrations.md`) |
| 2. migrations | the migrations and first rows it adds | read each one that changes no schema: it still ran SQL the shim has to take |
| 3. shim | the new release started on the shim and an empty PostgreSQL | fix what is listed under `FAIL` |

Step 3 fails when the server does not come up, a migration starts and does not
finish or is not recorded, a stock column is missing from PostgreSQL, or
PostgreSQL refused a statement. A new index with no PostgreSQL counterpart is
a note, as some of Plex's are left out on purpose. It builds
`Dockerfile.standalone` for the new version; `--image` takes a build you have,
`--keep` leaves its containers up. It uses the end-to-end suite's rig under
names and a port of its own (`SCHEMA_DIFF_NAME`, `SCHEMA_DIFF_PORT`).

Steps 1 and 2 alone are not enough. 1.43.5's migration 202609141200 changed no
table, only added a preference with `INSERT ... RETURNING`, and every fresh
database on the shim failed on it until v1.3.25.

The exit status is 0, 1 when step 3 fails, or 2 when a stock server does not
come up. A difference found by steps 1 and 2 is not a failure.

## schemas/

One directory per version, written the first time the version is asked for (a
stock server started once, offline) and committed, so the next comparison
starts from it. Remove a directory to have it made again.

- `library.sql`, `dlna.sql`: the schema as Plex wrote it. Quoting and spacing
  are ignored when two are compared.
- `migrations.sql`: each version and its rollback SQL.
- `rows.sql`: the rows a new server has, without times and ids.

An empty server is enough. Checked on 1.43.3 to 1.43.5 (2026-12-30): with
libraries, plays and an XMLTV guide in use, `library.db` has the same schema
as an empty server's, and so has the guide database a DVR adds
(`tv.plex.providers.epg.xmltv-<uuid>.db`). The blobs database has it too, which
each run checks. The DLNA database is the one schema apart, and is made only
with DLNA on, so the stock server is started with it on. Guides of Plex's own
`cloud` provider were not checked.
