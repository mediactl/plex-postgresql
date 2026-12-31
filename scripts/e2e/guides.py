#!/usr/bin/env python3
"""guides.py <socket>: cluster-plex's manager on the guide socket, for the suite.

The shim asks the manager two things over PLEX_PG_GUIDE_SOCKET, one line
each and one line back (rust/plex-pg-core/src/guide_swap.rs, guide_load.rs):

    swap  <...-loading.db>   before PMS renames a finished guide load onto its guide
    stage <...-loading.db>   at the open of a load file, when PLEX_PG_GUIDE_LOADS=1

and a Live TV guide is served from PostgreSQL only once its schema
`epg_<dvr uuid>` exists. This is what cluster-plex does for both, cut to what
the suite needs (cluster-plex's pkg/plex/bootstrap/guides.go is the real one:
CloneSchema, copyGuide, swapGuide, StageLoad):

    swap   the load's rows are copied into a fresh clone of the library's
           schema, `epg_<uuid>_next`, which then takes the guide's name; the
           guide it replaces is kept as `epg_<uuid>_old`
    stage  the clone is made empty and the load file is replaced by a shadow,
           so PMS fills PostgreSQL itself; the swap then only renames

It runs in the Plex container, where the load files are, as the manager does,
and connects as the shim's role. Standard library only, and nothing newer than
Python 3.8, which is what the Plex image's distribution ships.
"""
import os
import re
import socket
import sqlite3
import subprocess
import sys
import time

LIBRARY = os.environ.get("PLEX_PG_SCHEMA", "plex")
SQLITE_SCHEMA = "/usr/local/lib/plex-postgresql/sqlite_schema.sql"
SHADOW_MARK = 0x434C5058  # cluster-plex's ShadowMark, the application_id of a shadow it built
LOAD = re.compile(r"/tv\.plex\.providers\.epg\.[a-z0-9.]+-([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})-loading\.db$")


def log(msg):
    sys.stdout.write("%s %s\n" % (time.strftime("%Y-%m-%d %H:%M:%S", time.gmtime()), msg))
    sys.stdout.flush()


def password():
    path = os.environ.get("PLEX_PG_PASSWORD_FILE", "")
    try:
        with open(path) as f:
            value = f.read()
        if value:
            return value
    except OSError:
        pass
    return os.environ.get("PLEX_PG_PASSWORD", "")


def psql(sql, single_transaction=False):
    """Runs a script as the shim's role and returns its unaligned rows."""
    env = dict(os.environ, PGPASSWORD=password())
    env.pop("LD_PRELOAD", None)
    args = ["psql", "-h", os.environ.get("PLEX_PG_HOST", "pg"), "-p", os.environ.get("PLEX_PG_PORT", "5432"),
            "-U", os.environ.get("PLEX_PG_USER", "plex"), "-d", os.environ.get("PLEX_PG_DATABASE", "plex"),
            "-At", "-F", "\x1f", "-q", "-v", "ON_ERROR_STOP=1", "-f", "-"]
    if single_transaction:
        args.insert(1, "-1")
    p = subprocess.run(args, input=sql.encode("utf-8"), stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
    if p.returncode != 0:
        raise RuntimeError(p.stderr.decode("utf-8", "replace").strip()[-500:])
    return [line.split("\x1f") for line in p.stdout.decode("utf-8", "replace").splitlines() if line]


def schema_exists(name):
    return bool(psql("SELECT 1 FROM pg_namespace WHERE nspname = '%s'" % name))


# CloneSchema: every table of the library (LIKE ... INCLUDING ALL), a
# sequence of its own for each, the views and triggers pointed at the copy
# (but spellfix_vocab_add, which writes the library's vocabulary by name),
# the rows that tell the shim and PMS what the schema is, and the two rows
# PMS puts in a guide database it makes itself.
CLONE = r"""
DO $clone$
DECLARE
    src text := '%(src)s';
    dst text := '%(dst)s';
    tables text;
    r record;
BEGIN
    SET LOCAL search_path TO pg_catalog;
    EXECUTE format('CREATE SCHEMA %%I', dst);
    FOR r IN SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = src AND c.relkind IN ('r', 'p') ORDER BY 1 LOOP
        EXECUTE format('CREATE TABLE %%I.%%I (LIKE %%I.%%I INCLUDING ALL)', dst, r.relname, src, r.relname);
    END LOOP;
    SELECT string_agg(c.relname, '|') INTO tables FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
     WHERE n.nspname = src AND c.relkind IN ('r', 'p');
    FOR r IN SELECT c.relname, format_type(s.seqtypid, NULL) AS typ, s.seqstart, s.seqincrement, s.seqmin, s.seqmax,
                    s.seqcache, s.seqcycle
               FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = src LOOP
        EXECUTE format('CREATE SEQUENCE %%I.%%I AS %%s INCREMENT BY %%s MINVALUE %%s MAXVALUE %%s START WITH %%s CACHE %%s %%s',
                       dst, r.relname, r.typ, r.seqincrement, r.seqmin, r.seqmax, r.seqstart, r.seqcache,
                       CASE WHEN r.seqcycle THEN 'CYCLE' ELSE 'NO CYCLE' END);
    END LOOP;
    FOR r IN SELECT c.relname, a.attname, pg_get_expr(d.adbin, d.adrelid) AS expr
               FROM pg_attrdef d JOIN pg_class c ON c.oid = d.adrelid JOIN pg_namespace n ON n.oid = c.relnamespace
               JOIN pg_attribute a ON a.attrelid = d.adrelid AND a.attnum = d.adnum
              WHERE n.nspname = dst AND pg_get_expr(d.adbin, d.adrelid) LIKE '%%nextval(%%' LOOP
        EXECUTE format('ALTER TABLE %%I.%%I ALTER COLUMN %%I SET DEFAULT %%s', dst, r.relname, r.attname,
                       replace(r.expr, '''' || src || '.', '''' || dst || '.'));
    END LOOP;
    FOR r IN SELECT s.relname AS seq, t.relname AS tbl, a.attname AS col
               FROM pg_depend dep JOIN pg_class s ON s.oid = dep.objid AND s.relkind = 'S'
               JOIN pg_class t ON t.oid = dep.refobjid
               JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = dep.refobjsubid
               JOIN pg_namespace n ON n.oid = s.relnamespace
              WHERE n.nspname = src AND dep.deptype = 'a' LOOP
        EXECUTE format('ALTER SEQUENCE %%I.%%I OWNED BY %%I.%%I.%%I', dst, r.seq, dst, r.tbl, r.col);
    END LOOP;
    FOR r IN SELECT c.relname, pg_get_viewdef(c.oid) AS def FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = src AND c.relkind = 'v' ORDER BY 1 LOOP
        EXECUTE format('CREATE VIEW %%I.%%I AS %%s', dst, r.relname,
                       regexp_replace(rtrim(btrim(r.def), ';'), '\m' || src || '\.("?)(' || tables || ')("?)\M',
                                      dst || '.\1\2\3', 'g'));
    END LOOP;
    FOR r IN SELECT pg_get_triggerdef(t.oid) AS def FROM pg_trigger t
               JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace
               JOIN pg_proc p ON p.oid = t.tgfoid
              WHERE n.nspname = src AND NOT t.tgisinternal AND p.proname <> 'spellfix_vocab_add' ORDER BY t.tgname LOOP
        EXECUTE regexp_replace(r.def, '\m' || src || '\.("?)(' || tables || ')("?)\M', dst || '.\1\2\3', 'g');
    END LOOP;
    EXECUTE format('INSERT INTO %%I.schema_migrations SELECT * FROM %%I.schema_migrations', dst, src);
    EXECUTE format('INSERT INTO %%I.sqlite_column_types SELECT * FROM %%I.sqlite_column_types', dst, src);
    EXECUTE format('INSERT INTO %%I.accounts (id, name, created_at, updated_at) VALUES (1, ''Administrator'', 1289520473, 1289520473)', dst);
    EXECUTE format('INSERT INTO %%I.preferences (id, name, value) VALUES (2, ''SyncedNeedsChangedAtUpdate'', ''1'')', dst);
    FOR r IN SELECT s.relname AS seq, t.relname AS tbl, a.attname AS col
               FROM pg_depend dep JOIN pg_class s ON s.oid = dep.objid AND s.relkind = 'S'
               JOIN pg_class t ON t.oid = dep.refobjid
               JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = dep.refobjsubid
               JOIN pg_namespace n ON n.oid = s.relnamespace
              WHERE n.nspname = dst AND dep.deptype = 'a' LOOP
        EXECUTE format('SELECT setval(%%L, COALESCE((SELECT max(%%I) FROM %%I.%%I), 0) + 1, false)',
                       dst || '.' || r.seq, r.col, dst, r.tbl);
    END LOOP;
END
$clone$;
"""


def clone(dst):
    psql("DROP SCHEMA IF EXISTS %s CASCADE;" % dst + CLONE % {"src": LIBRARY, "dst": dst}, single_transaction=True)


def kind_of(pg_type):
    """How a PostgreSQL column is filled, and the SQLite CAST that reads it
    (cluster-plex's kindOf)."""
    if pg_type in ("integer", "bigint", "smallint"):
        return "int", "INTEGER"
    if pg_type in ("double precision", "real") or pg_type.startswith("numeric"):
        return "real", "REAL"
    if pg_type == "text" or pg_type.startswith("character"):
        return "text", "TEXT"
    if pg_type == "bytea":
        return "blob", "BLOB"
    if pg_type == "boolean":
        return "bool", "INTEGER"
    return None, None


def csv_field(kind, v):
    if v is None:
        return "\\N"
    if kind == "bool":
        return "t" if v else "f"
    if kind == "blob":
        if isinstance(v, str):
            v = v.encode("utf-8")
        return '"\\x' + bytes(v).hex() + '"'
    if kind == "text":
        if isinstance(v, bytes):
            v = v.decode("utf-8", "replace")
        return '"' + str(v).replace("\x00", "").replace('"', '""') + '"'
    return repr(v) if isinstance(v, float) else str(v)


def copy_load(path, staging):
    """copyGuide: each ordinary table of the load that the schema has too,
    its shared columns, in one transaction. Returns the rows copied."""
    cols = {}
    for table, column, typ in psql(
            "SELECT c.relname, a.attname, format_type(a.atttypid, a.atttypmod) FROM pg_attribute a "
            "JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace "
            "WHERE n.nspname = '%s' AND c.relkind = 'r' AND a.attnum > 0 AND NOT a.attisdropped AND a.attgenerated = ''" % staging):
        cols.setdefault(table, {})[column] = typ
    db = sqlite3.connect("file:%s?mode=ro" % path, uri=True)
    db.text_factory = bytes
    script = []
    copied = 0
    tables = [r[0].decode() for r in db.execute(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' "
        "AND sql NOT LIKE 'CREATE VIRTUAL TABLE%' ORDER BY name")]
    for table in tables:
        if table not in cols:
            continue  # SQLite's own: FTS and spellfix tables
        names, selects, kinds = [], [], []
        for row in db.execute('PRAGMA table_info("%s")' % table.replace('"', '""')):
            c = row[1].decode()
            if c not in cols[table]:
                continue
            kind, cast = kind_of(cols[table][c])
            if kind is None:
                raise RuntimeError("%s.%s: PostgreSQL type %s is not one a guide copies" % (table, c, cols[table][c]))
            names.append(c)
            kinds.append(kind)
            selects.append('CAST("%s" AS %s)' % (c.replace('"', '""'), cast))
        dst = '%s."%s"' % (staging, table)
        script.append("TRUNCATE %s;\nALTER TABLE %s DISABLE TRIGGER USER;" % (dst, dst))
        if names:
            script.append("COPY %s (%s) FROM STDIN WITH (FORMAT csv, NULL '\\N');" % (dst, ", ".join('"%s"' % n for n in names)))
            for row in db.execute('SELECT %s FROM "%s"' % (", ".join(selects), table.replace('"', '""'))):
                script.append(",".join(csv_field(k, v) for k, v in zip(kinds, row)))
                copied += 1
            script.append("\\.")
        script.append("ALTER TABLE %s ENABLE TRIGGER USER;" % dst)
    db.close()
    # resetSequences: each id sequence past what the copy brought.
    script.append("""
DO $seq$
DECLARE r record;
BEGIN
    FOR r IN SELECT s.relname AS seq, t.relname AS tbl, a.attname AS col
               FROM pg_depend dep JOIN pg_class s ON s.oid = dep.objid AND s.relkind = 'S'
               JOIN pg_class t ON t.oid = dep.refobjid
               JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = dep.refobjsubid
               JOIN pg_namespace n ON n.oid = s.relnamespace
              WHERE n.nspname = '%(s)s' AND dep.deptype = 'a' LOOP
        EXECUTE format('SELECT setval(%%L, COALESCE((SELECT max(%%I) FROM %%I.%%I), 0) + 1, false)',
                       '%(s)s.' || r.seq, r.col, '%(s)s', r.tbl);
    END LOOP;
END
$seq$;""" % {"s": staging})
    psql("\n".join(script) + "\n", single_transaction=True)
    return copied


def swap_schemas(schema, note):
    """swapGuide: the staging schema takes the guide's name, the guide it
    replaces is kept as _old, and the planner's statistics are gathered."""
    sql = ["SET LOCAL lock_timeout = '20s';", "DROP SCHEMA IF EXISTS %s_old CASCADE;" % schema]
    if schema_exists(schema):
        sql.append("ALTER SCHEMA %s RENAME TO %s_old;" % (schema, schema))
    sql.append("ALTER SCHEMA %s_next RENAME TO %s;" % (schema, schema))
    sql.append("COMMENT ON SCHEMA %s IS '%s';" % (schema, note.replace("'", "''")))
    psql("\n".join(sql), single_transaction=True)
    tables = psql("SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace "
                  "WHERE n.nspname = '%s' AND c.relkind = 'r'" % schema)
    psql("ANALYZE %s;" % ", ".join('%s."%s"' % (schema, t[0]) for t in tables))


def is_shadow(path):
    try:
        with open(path, "rb") as f:
            header = f.read(100)
    except OSError:
        return False
    return len(header) == 100 and header[:16] == b"SQLite format 3\x00" and int.from_bytes(header[68:72], "big") == SHADOW_MARK


def write_shadow(path):
    """WriteShadowFrom: the load file becomes a shadow, a database with
    Plex's tables and migrations and no rows, marked as the manager's."""
    tmp = path + ".e2e-tmp"
    for suffix in ("", "-wal", "-shm", "-journal"):
        try:
            os.remove(tmp + suffix)
        except OSError:
            pass
    db = sqlite3.connect(tmp)
    # As the manager does (cluster-plex, pkg/plex/bootstrap/shadow.go): the
    # schema is some 300 statements, and with a sync after each a busy disk
    # made this 89 s, past the minute the shim waits for an answer.
    db.execute("PRAGMA journal_mode = MEMORY")
    db.execute("PRAGMA synchronous = OFF")
    with open(SQLITE_SCHEMA) as f:
        for stmt in f.read().split(";\n"):
            try:
                db.execute(stmt)
            except sqlite3.Error:
                pass  # virtual tables and the triggers on them need Plex's modules
    for (version,) in psql("SELECT version FROM %s.schema_migrations" % LIBRARY):
        db.execute("INSERT OR IGNORE INTO schema_migrations (version) VALUES (?)", (version,))
    db.execute("PRAGMA application_id = %d" % SHADOW_MARK)
    db.commit()
    db.close()
    for suffix in ("-wal", "-shm", "-journal"):
        try:
            os.remove(path + suffix)
        except OSError:
            pass
    os.replace(tmp, path)


def handle(line):
    verb, _, path = line.partition(" ")
    m = LOAD.search(path)
    if verb not in ("swap", "stage"):
        return "fail unknown request"
    if not m:
        return "fail not a guide load"
    schema = "epg_" + m.group(1).replace("-", "").lower()
    if verb == "stage":
        clone(schema + "_next")
        write_shadow(path)
        return "ok staged %s_next" % schema
    if is_shadow(path):
        if not schema_exists(schema + "_next"):
            return "skip no load in the staging schema"
        rows = psql("SELECT count(*) FROM %s_next.media_items" % schema)[0][0]
        if rows == "0":
            return "skip no load in the staging schema"
        swap_schemas(schema, "staged load, %s airings" % rows)
        return "ok swapped %s airings" % rows
    db = sqlite3.connect("file:%s?mode=ro" % path, uri=True)
    try:
        airings = db.execute("SELECT count(*) FROM media_items").fetchone()[0]
    finally:
        db.close()
    if not airings:
        return "skip no newer load with airings"
    clone(schema + "_next")
    copied = copy_load(path, schema + "_next")
    swap_schemas(schema, "copied load, %d rows" % copied)
    return "ok copied %d rows" % copied


def main():
    path = sys.argv[1]
    try:
        os.remove(path)
    except OSError:
        pass
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(path)
    os.chmod(path, 0o600)
    server.listen(8)
    log("listening on %s" % path)
    while True:
        conn, _ = server.accept()
        try:
            conn.settimeout(10)
            line = conn.makefile("r", encoding="utf-8").readline().rstrip("\r\n")
            t0 = time.time()
            try:
                answer = handle(line)
            except Exception as e:  # noqa: BLE001 - the manager answers `fail <error>` whatever went wrong
                answer = "fail %s" % " ".join(str(e).split())[:300]
            log("%s -> %s (%.1fs)" % (line, answer, time.time() - t0))
            conn.sendall((answer + "\n").encode("utf-8"))
        except Exception as e:  # noqa: BLE001
            log("request failed: %r" % (e,))
        finally:
            conn.close()


if __name__ == "__main__":
    main()
