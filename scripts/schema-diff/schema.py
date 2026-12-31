"""schema.py: what a Plex Media Server release leaves in its SQLite databases, as SQL.

extract() turns the databases a stock server made into four files under
schemas/<version>/, which are what run.py compares and what is committed:

    library.sql, dlna.sql   the schema as Plex wrote it
    migrations.sql          schema_migrations: each version and the SQL that would roll it back
    rows.sql                the rows a server has before anyone uses it, without times and ids
"""
import os
import re
import sqlite3

LIBRARY = "com.plexapp.plugins.library.db"
BLOBS = "com.plexapp.plugins.library.blobs.db"
DLNA = "com.plexapp.dlna.db"

# Filled by what the server happened to have started when it was stopped, not by a migration.
BOOT_TABLES = {"schema_migrations", "plugins", "plugin_prefixes", "activities", "devices"}
# FTS, rtree and spellfix keep their data in tables of their own.
SHADOW = re.compile(r"^(fts4_|locations_|spellfix_)")
# Columns that differ between two boots of one release.
VOLATILE = re.compile(r"(_at|^id|uuid|^online)$")


def squash(sql):
    """Quoting and spacing are not schema: releases differ in both."""
    sql = re.sub(r"[\"'`]", "", sql or "")
    return re.sub(r" ?([(),]) ?", r"\1", re.sub(r"\s+", " ", sql)).strip()


def connect(path):
    db = sqlite3.connect("file:%s?mode=ro" % path, uri=True)
    db.text_factory = lambda b: b.decode("utf-8", "backslashreplace")  # Plex keeps packed ids in text columns
    return db


def statements(path):
    """The statements of a .sql file; a trigger's own semicolons do not end it."""
    text = ""
    with open(path) as f:
        for line in f:
            text += line
            if sqlite3.complete_statement(text):
                yield text.strip().rstrip(";")
                text = ""


OBJECT = re.compile(r"create\s+(?:unique\s+)?(virtual\s+table|table|index|trigger)\s+(?:if\s+not\s+exists\s+)?[\"'`]?(\w+)", re.I)


def schema(sqls):
    """{"column tags.key": "#11 varchar(255)", ...}. SQLite reads the tables; a
    virtual table is read as its text, as only Plex's has the tokenizer it names."""
    out = {}
    db = sqlite3.connect(":memory:")
    for sql in sqls:
        kind, name = OBJECT.match(sql).groups()
        kind = kind.lower().split()[0]
        if name.startswith("sqlite_"):
            continue
        if kind != "table":
            out["%s %s" % (kind, name)] = squash(sql)
            continue
        db.execute(sql)
        out["table " + name] = ""
        for cid, col, typ, notnull, default, pk in db.execute('pragma table_info("%s")' % name):
            text = "#%d %s" % (cid, typ)
            text += " NOT NULL" if notnull else ""
            text += "" if default is None else " DEFAULT " + default.replace('"', "'")
            out["column %s.%s" % (name, col)] = text + (" PK" if pk else "")
        for m in re.finditer(r"[\"'](\w+)[\"'][^,]*?COLLATE (\w+)", sql, re.I):
            out["collate %s.%s" % (name, m.group(1))] = m.group(2)
    db.close()
    return out


def master(db):
    return [r[0] for r in db.execute("select sql from sqlite_master where sql is not null order by type desc, name")]


def insert(table, names, values):
    quoted = ["NULL" if v is None else str(v) if isinstance(v, (int, float)) else "'%s'" % str(v).replace("'", "''") for v in values]
    return 'INSERT INTO "%s" (%s) VALUES (%s)' % (table, ", ".join('"%s"' % n for n in names), ", ".join(quoted))


def rows(db):
    out = []
    tables = db.execute("select name from sqlite_master where type = 'table' and sql not like 'CREATE VIRTUAL%' order by name")
    for (table,) in tables.fetchall():
        if table in BOOT_TABLES or table.startswith("sqlite_") or SHADOW.match(table):
            continue
        cur = db.execute('select * from "%s"' % table)
        names = [d[0] for d in cur.description]
        for row in cur:
            kept = [(n, v) for n, v in zip(names, row) if v not in (None, "") and not VOLATILE.search(n)]
            out.append(insert(table, *zip(*kept)))
    return sorted(out)


def write(path, sqls):
    with open(path, "w") as f:
        f.writelines(sql + ";\n" for sql in sqls)


def extract(databases, out):
    """Reads the databases of one stopped server and writes its files."""
    os.makedirs(out, exist_ok=True)
    db = connect(os.path.join(databases, LIBRARY))
    library = master(db)
    write(os.path.join(out, "library.sql"), library)
    versions = db.execute("select version, rollback_sql from schema_migrations order by version").fetchall()
    write(os.path.join(out, "migrations.sql"), (insert("schema_migrations", ("version", "rollback_sql"), v) for v in versions))
    write(os.path.join(out, "rows.sql"), rows(db))
    db.close()
    db = connect(os.path.join(databases, DLNA))
    write(os.path.join(out, "dlna.sql"), master(db))
    db.close()
    db = connect(os.path.join(databases, BLOBS))
    if schema(master(db)) != schema(library):
        raise ValueError("the blobs database no longer has the library's schema: compare it on its own")
    db.close()


def read(directory, name):
    """One file as a dict to compare: a schema by object, the migrations by
    version, the first rows by their statement."""
    sqls = statements(os.path.join(directory, name + ".sql"))
    if name == "rows":
        return {sql: "" for sql in sqls}
    if name != "migrations":
        return schema(sqls)
    db = sqlite3.connect(":memory:")
    db.execute("create table schema_migrations (version text, rollback_sql text)")
    for sql in sqls:
        db.execute(sql)
    out = {v: squash(r) for v, r in db.execute("select version, rollback_sql from schema_migrations")}
    db.close()
    return out


def diff(old, new):
    """[(sign, key, old value, new value)]; a column that only moved is unchanged."""
    def still(value):
        return re.sub(r"^#\d+ ", "", value)
    out = []
    for key in sorted(set(old) | set(new)):
        if key not in old:
            out.append(("+", key, "", new[key]))
        elif key not in new:
            out.append(("-", key, old[key], ""))
        elif still(old[key]) != still(new[key]):
            out.append(("~", key, old[key], new[key]))
    return out
