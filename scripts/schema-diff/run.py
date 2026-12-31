#!/usr/bin/env python3
"""run.py <old version> <new version> [--image IMAGE | --no-shim] [--keep]

What a Plex Media Server release changes in its database, and whether this
tree's shim takes it (README.md). Three steps:

  1. schema      tables, columns, indexes and triggers, old against new
  2. migrations  the migrations and first rows the new release adds
  3. shim        the new release on the shim and an empty PostgreSQL: every
                 migration has to finish and every column has to be there

A version with no directory under schemas/ is started once, stock and offline,
and its files are written there. Exits 1 when step 3 fails, 2 when a server
does not come up. Differences found by steps 1 and 2 are a report, not a failure.
"""
import argparse
import concurrent.futures
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
SCHEMAS = os.path.join(HERE, "schemas")

# The end-to-end suite's rig, under names of our own.
os.environ["E2E_NAME"] = os.environ.get("SCHEMA_DIFF_NAME", "pgschemadiff")
os.environ["E2E_PORT"] = os.environ.get("SCHEMA_DIFF_PORT", "8099")
sys.path.insert(0, os.path.join(REPO, "scripts", "e2e"))
import rig  # noqa: E402
import schema  # noqa: E402

FATAL = ("Unable to set up server", "Exception inside transaction", "error running migration")


def wait_up(container, version, limit=600, gave_up=lambda: False):
    """Until the server is the version asked for and has opened its library.
    The limit is long because on a busy host the shim's entrypoint alone, which
    fills Plex's shadow databases a row at a time, takes minutes."""
    t0 = time.time()
    body = ""
    while time.time() - t0 < limit:
        code, body, _ = rig.docker("exec", container, "curl", "-fsS", "-m", "5", "http://127.0.0.1:32400/identity", check=False)
        if code == 0 and 'version="' in body:
            if 'version="%s"' % version not in body:
                raise rig.RigError("%s runs %s, not %s" % (container, re.search(r'version="([^"]+)"', body).group(1), version))
            if rig.docker("exec", container, "curl", "-fsS", "-m", "10", "-o", "/dev/null",
                          "http://127.0.0.1:32400/library/sections", check=False)[0] == 0:
                return
        if not rig.running(container) or gave_up():
            break
        time.sleep(2)
    raise rig.RigError("%s did not come up on %s in %ds" % (container, version, time.time() - t0))


def stock(version):
    """The directory of a version's files, made by starting it if there is none."""
    out = os.path.join(SCHEMAS, version)
    if os.path.isdir(out):
        return out
    image, name = "plexinc/pms-docker:" + version, "%s-%s" % (rig.NAME, version)
    print("starting stock %s" % version, flush=True)
    if not rig.image_exists(image):
        rig.docker("pull", "-q", "--platform", "linux/amd64", image, timeout=1800)
    tmp = tempfile.mkdtemp(prefix="schema-diff-")
    try:
        # DLNA on, as its database is only made then. No network: nothing of a migration needs one.
        prefs = os.path.join(tmp, "config", rig.SUPPORT[len("/config/"):])
        os.makedirs(prefs)
        text = rig.prefs_xml({"DlnaEnabled": "1"})
        with open(os.path.join(prefs, "Preferences.xml"), "w") as f:
            f.write(re.sub(r'OldestPreviousVersion="[^"]*" ', "", text))
        rig.docker("rm", "-fv", name, check=False)
        rig.docker("create", "--name", name, "--network", "none", "-e", "TZ=UTC", image)
        rig.docker("cp", os.path.join(tmp, "config") + "/.", name + ":/config/")
        rig.docker("start", name)
        wait_up(name, version)
        for _ in range(60):
            if rig.docker("exec", name, "test", "-s", "%s/%s" % (rig.DATABASES, schema.DLNA), check=False)[0] == 0:
                break
            time.sleep(1)
        time.sleep(5)
        # Stopped, not killed: Plex then writes its write-ahead logs back.
        rig.docker("stop", "-t", "90", name, timeout=200)
        rig.docker("cp", name + ":" + rig.DATABASES, os.path.join(tmp, "db"))
        schema.extract(os.path.join(tmp, "db"), os.path.join(tmp, "out"))
        os.makedirs(SCHEMAS, exist_ok=True)
        shutil.move(os.path.join(tmp, "out"), out)
    finally:
        rig.docker("rm", "-fv", name, check=False)
        shutil.rmtree(tmp, ignore_errors=True)
    return out


def show(title, changes):
    print("\n%s: %s" % (title, "no change" if not changes else "%d changes" % len(changes)))
    for sign, key, old, new in changes:
        text = "%s  =>  %s" % (old, new) if sign == "~" else (new or old)
        print("  %s %s  %s" % (sign, key, text))


def index_columns(text):
    """The leading plain columns of an index definition, or None."""
    m = re.search(r"\((.*)\)", text)
    names = [re.split(r"[ (]", c.strip().strip('"'))[0].strip('"').lower() for c in m.group(1).split(",")] if m else []
    return names or None


def shim(version, image, new, changes, keep):
    """Boots the new release on the shim and an empty database. Returns the failures."""
    bad = []
    if not image:
        image = "%s:%s" % (rig.NAME, version)
        print("\nbuilding %s" % image, flush=True)
        subprocess.run(["docker", "build", "-q", "-f", os.path.join(REPO, "Dockerfile.standalone"),
                        "--build-arg", "PLEX_VERSION=" + version, "-t", image, REPO], check=True)
    media = tempfile.mkdtemp(prefix="schema-diff-media-")
    rig.down()
    try:
        rig.pg_up()
        rig.config_init()
        rig.plex_up(image, media)
        try:
            wait_up(rig.PLEX, version, gave_up=lambda: any(rig.pms_grep(text) for text in FATAL))
        except rig.RigError as e:
            bad.append(str(e))
        log = rig.pms_log()
        # Once each: a server that fails is started again, and tries again.
        started = list(dict.fromkeys(re.findall(r"Running forward migration ([\d.]+?)\.?$", log, re.M)))
        done = set(re.findall(r"Completed forward migration ([\d.]+?)\.?$", log, re.M))
        print("\nshim: Plex ran %d migrations itself: %s" % (len(started), ", ".join(started) or "none"))
        bad += ["migration %s started and did not finish" % v for v in started if v not in done]
        bad += ["Plex's log says %r" % text for text in FATAL if text in log]
        have = {r[0] for r in rig.pg_admin("select version from plex.schema_migrations", check=False)}
        bad += ["migration %s is not recorded in PostgreSQL" % v for v in schema.read(new, "migrations") if "." not in v and v not in have]
        columns = {"%s.%s" % tuple(r) for r in rig.pg_admin(
            "select table_name, column_name from information_schema.columns where table_schema = 'plex'", check=False)}
        for key in schema.read(new, "library"):
            kind, _, name = key.partition(" ")
            # The FTS, rtree and spellfix tables have PostgreSQL forms of their own.
            if kind == "column" and not schema.SHADOW.match(name) and name not in columns:
                bad.append("column %s is not in PostgreSQL" % name)
        indexes = [(r[0], index_columns(r[1])) for r in rig.pg_admin(
            "select tablename, indexdef from pg_indexes where schemaname = 'plex'", check=False)]
        for sign, key, _, text in changes:
            if sign == "-" or not key.startswith("index "):
                continue
            m = re.search(r" on (\w+)\(", text, re.I)
            want = index_columns(text)
            if m and want and not any(t == m.group(1) and c and c[:len(want)] == want for t, c in indexes):
                # Not a failure: some of Plex's indexes are left out of plex_schema.sql.
                print("  note: no PostgreSQL index starts with the columns of new %s" % text)
        for e in rig.pg_errors(rig.pg_log()):
            text = "PostgreSQL: %s: %s [%s]" % (e["level"], e["message"], " ".join(e["statement"].split())[:200])
            if e["app"] == "psql":  # the entrypoint loading plex_schema.sql, not Plex
                print("  note: loading the schema: " + text)
            else:
                bad.append(text)
    finally:
        if keep:
            print("\nleft up: %s and %s, http://127.0.0.1:%d" % (rig.PLEX, rig.PG, rig.PORT))
        else:
            rig.down()
        if not keep:
            shutil.rmtree(media, ignore_errors=True)
    return list(dict.fromkeys(bad))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("old")
    ap.add_argument("new")
    ap.add_argument("--image", help="a Dockerfile.standalone build of the new version; built from this tree when not given")
    ap.add_argument("--no-shim", action="store_true", help="steps 1 and 2 only")
    ap.add_argument("--keep", action="store_true", help="leave step 3's containers up")
    a = ap.parse_args()
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))  # so that the containers are removed
    for v in (a.old, a.new):
        if not re.fullmatch(r"\d+(\.\d+){3}-[0-9a-f]{9}", v):
            ap.error("%r is no pms-docker version, such as 1.43.6.11212-fa660d0cd" % v)
    try:
        with concurrent.futures.ThreadPoolExecutor() as pool:
            old, new = pool.map(stock, (a.old, a.new))
        changes = schema.diff(schema.read(old, "library"), schema.read(new, "library"))
        show("library, blobs and guide databases", changes)
        show("dlna database", schema.diff(schema.read(old, "dlna"), schema.read(new, "dlna")))
        show("migrations (version, rollback SQL)", schema.diff(schema.read(old, "migrations"), schema.read(new, "migrations")))
        show("first rows", schema.diff(schema.read(old, "rows"), schema.read(new, "rows")))
        if a.no_shim:
            return 0
        bad = shim(a.new, a.image, new, changes, a.keep)
    except (rig.RigError, subprocess.CalledProcessError) as e:
        print("schema-diff: %s" % e, file=sys.stderr)
        return 2
    print("\nshim: %s" % ("PASS" if not bad else "FAIL"))
    for line in bad:
        print("  " + line)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
