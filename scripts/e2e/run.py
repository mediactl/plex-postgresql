#!/usr/bin/env python3
"""run.py: the end-to-end suite's entry point (README.md beside it).

    run.py all [group...]       a fresh rig, every check, the logs, the rig removed
    run.py up                   a fresh rig, left running
    run.py test [group...]      the checks against the rig that is up; a check's id (group.name) asks for that one
    run.py logs                 the rig's logs, into the output directory
    run.py down                 remove the rig and its volumes
    run.py list                 every check, with the CHANGELOG entries it holds

Options (before or after the command's arguments):

    --image IMAGE        the shim image to test; default: build Dockerfile.standalone from this tree
    --plex-version V     the PLEX_VERSION build argument of that build (1.43.6.11212-fa660d0cd)
    --from IMAGE         start on this image first (the release in use), then move to --image on the
                         same database and configuration: the upgrade, and every check again after it
    --stock VERSION      run against plexinc/pms-docker:VERSION with no shim and no PostgreSQL; only the
                         checks that ask what Plex itself answers run, which is what shows they are Plex's.
                         With --from VERSION it starts on that stock release first: what Plex's own
                         upgrade does, on SQLite
    --apply FILE         with --from: a migration applied by hand (docs/migrations.md), run on the database
                         between the two servers, with neither up (repeatable, in the order given)
    --expect-migration V a schema_migrations version the server under test must have recorded (repeatable)
    --keep               leave the rig up after `all`

Environment: E2E_NAME (container prefix, pgpe2e), E2E_PORT (8095), E2E_HOME (media, tuner and output,
<repo>/.e2e), E2E_SLOW=1 (the checks that wait minutes), E2E_GUIDE_LOADS=1 (guide loads staged in
PostgreSQL), E2E_PLEX_ENV="K=V ..." (more environment for Plex, e.g. PLEX_PG_STMT_CACHE_SIZE=16).

The exit status is 0 only when no check failed, none was blocked, and no known gap passed unnoticed.
"""
import json
import os
import re
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import fixtures  # noqa: E402
import harness  # noqa: E402
import rig  # noqa: E402
import suite  # noqa: E402

HOME = os.environ.get("E2E_HOME", os.path.join(rig.REPO, ".e2e"))
MEDIA = os.path.join(HOME, "media")
TUNER = os.path.join(HOME, "tuner")
STATE = os.path.join(HOME, "state.json")
STORE = os.path.join(HOME, "induced.json")


def parse(argv):
    opts = {"image": None, "plex_version": None, "from": None, "stock": None, "keep": False, "migrations": [], "apply": []}
    rest = []
    it = iter(argv)
    for a in it:
        if a == "--keep":
            opts["keep"] = True
        elif a == "--expect-migration":
            opts["migrations"].append(next(it))
        elif a == "--apply":
            opts["apply"].append(os.path.abspath(next(it)))
        elif a in ("--image", "--plex-version", "--from", "--stock"):
            opts[a[2:].replace("-", "_")] = next(it)
        elif a.startswith("--"):
            raise SystemExit("unknown option %s\n%s" % (a, __doc__))
        else:
            rest.append(a)
    if opts["apply"] and (opts["stock"] or not opts["from"]):
        raise SystemExit("--apply goes with --from, on the shim's PostgreSQL")
    for f in opts["apply"]:
        if not os.path.isfile(f):
            raise SystemExit("no migration %s" % f)
    return opts, rest


def build(opts):
    """The image under test: the one named, or a build of this tree."""
    if opts["stock"]:
        return "plexinc/pms-docker:" + opts["stock"]
    if opts["image"]:
        return opts["image"]
    tag = "pgpe2e:tree"
    args = ["build", "-q", "-f", os.path.join(rig.REPO, "Dockerfile.standalone"), "-t", tag]
    if opts["plex_version"]:
        args += ["--build-arg", "PLEX_VERSION=" + opts["plex_version"]]
    print("building %s from %s ..." % (tag, rig.REPO), flush=True)
    rig.docker(*args, rig.REPO, timeout=7200)
    return tag


def image_version(image):
    """The Plex release an image carries, read from the server binary's own
    version file, or None."""
    code, out, _ = rig.docker("run", "--rm", "--entrypoint", "sh", image, "-c",
                              "cat /version.txt 2>/dev/null || dpkg-query -W -f='${Version}' plexmediaserver 2>/dev/null", check=False)
    for line in out.splitlines():
        line = line.strip()
        if line.startswith("version="):
            line = line[len("version="):]
        if re.match(r"\d+\.\d+\.\d+\.\d+", line):
            return line
    return None


def up(opts, image=None):
    os.makedirs(HOME, exist_ok=True)
    print("fixtures: media in %s ..." % MEDIA, flush=True)
    fixtures.make_media(MEDIA)
    n = fixtures.make_tuner(TUNER, fixtures.guide_start())
    print("fixtures: a guide of %d programmes" % n, flush=True)
    image = image or build(opts)
    stock = bool(opts["stock"])
    rig.down()
    rig.docker("network", "create", rig.NET, check=False)
    if not stock:
        rig.pg_up()
    rig.config_init()
    rig.tuner_up(TUNER)
    env = {}
    if os.environ.get("E2E_GUIDE_LOADS") == "1":
        env["PLEX_PG_GUIDE_LOADS"] = "1"
    if os.environ.get("E2E_SLOW") == "1":
        env["PLEX_PG_PARK_TIMEOUT"] = "600"  # the least the shim takes: resilience.idle-park waits it out
    started = time.time()
    rig.plex_up(image, MEDIA, stock=stock, env=env)
    state = {"image": image, "stock": stock, "version": image_version(image), "migrations": opts["migrations"]}
    with open(STATE, "w") as f:
        json.dump(state, f)
    with open(STORE, "w") as f:
        json.dump({"windows": [], "pg_allow": [], "restarts": 0, "started": started}, f)
    print("rig up: %s (Plex %s) on http://127.0.0.1:%d" % (image, state["version"], rig.PORT), flush=True)
    return state


def out_dir():
    d = os.path.join(HOME, "out", time.strftime("%Y%m%d-%H%M%S"))
    os.makedirs(d, exist_ok=True)
    return d


def collect(out, stock):
    """The rig's logs, kept beside the results."""
    def put(name, text):
        with open(os.path.join(out, name), "w", errors="replace") as f:
            f.write(text)
    put("plex-container.log", rig.plex_log())
    put("pms.log", rig.pms_log())
    if not stock:
        put("postgres.log", rig.pg_log())
        put("guides.log", rig.plex_exec('cat "%s" 2>/dev/null; true' % rig.GUIDE_LOG, check=False)[1])


def context(state, out):
    transcript = open(os.path.join(out, "calls.jsonl"), "a")
    plex = harness.Plex("http://127.0.0.1:%d" % rig.PORT, transcript)
    return suite.Ctx(plex, MEDIA, TUNER, stock=state["stock"], expect_version=state.get("version"),
                     expect_migrations=state.get("migrations", ()), store=STORE, before=state.get("before"))


def test(groups, out=None, state=None):
    state = state or json.load(open(STATE))
    out = out or out_dir()
    ctx = context(state, out)
    t0 = time.time()
    results = harness.run_checks(ctx, groups or None, out)
    collect(out, state["stock"])
    print("\n%s in %.0f s, %d requests; results and logs in %s" % (harness.summary(results), time.time() - t0, ctx.plex.calls, out), flush=True)
    return results


def upgrade(opts, groups):
    """The release in use first, then the image under test on the same
    database and configuration, and every check again after the move."""
    new = build(opts)
    stock = bool(opts["stock"])
    if stock and "/" not in opts["from"]:
        opts["from"] = "plexinc/pms-docker:" + opts["from"]  # with --stock, --from is the stock release to start on
    state = up(opts, image=opts["from"])
    out = out_dir()
    for part in ("before", "after"):
        os.makedirs(os.path.join(out, part))
    print("\n== before the upgrade: %s (Plex %s)" % (opts["from"], state["version"]), flush=True)
    # The old server is not held to the migrations the new one adds.
    old = dict(state, migrations=[])
    before = test([g for g in suite.BEFORE_UPGRADE if not groups or g in groups] + ["gate"], os.path.join(out, "before"), old)
    kept = suite.snapshot(context(old, os.path.join(out, "before")))
    if opts["apply"]:
        rig.docker("stop", "-t", "90", rig.PLEX, timeout=200)
        for f in opts["apply"]:
            with open(f) as sql:
                rig.pg_admin(sql.read())
            print("applied %s" % os.path.basename(f), flush=True)
    started = time.time()
    rig.plex_up(new, MEDIA, stock=stock)
    with open(STORE) as f:
        store = json.load(f)
    store["started"] = started
    with open(STORE, "w") as f:
        json.dump(store, f)
    state.update(image=new, version=image_version(new), upgraded_from=opts["from"], before=kept)
    with open(STATE, "w") as f:
        json.dump(state, f)
    print("\n== after the upgrade: %s (Plex %s)" % (new, state["version"]), flush=True)
    harness.Plex("http://127.0.0.1:%d" % rig.PORT).wait_up(900)
    after = test(groups, os.path.join(out, "after"), state)
    # The verdict is on the image under test. What failed on the old image and
    # passes on the new one is what the upgrade mends: said, and not counted.
    passes = {r.check.id for r in after if r.status == "pass"}
    for r in before:
        if r.status == "FAIL" and r.check.id in passes:
            r.status = "mended"
            print("mended  %s: failed before the upgrade, passes after it: %s" % (r.check.id, r.detail.splitlines()[0][:200]), flush=True)
    return before + after


def main():
    opts, rest = parse(sys.argv[1:])
    cmd, groups = (rest[0] if rest else "help"), rest[1:]
    if cmd == "list":
        for c in harness.ordered():
            print("%-34s %-10s %-9s %s" % (c.id, c.ref, ",".join(c.needs), (c.fn.__doc__ or "").strip().splitlines()[0]))
        return 0
    if cmd == "up":
        up(opts)
        return 0
    if cmd == "down":
        rig.down()
        return 0
    if cmd == "logs":
        out = out_dir()
        collect(out, json.load(open(STATE))["stock"])
        print(out)
        return 0
    if cmd == "test":
        return 1 if harness.failed(test(groups)) else 0
    if cmd == "all":
        try:
            results = upgrade(opts, groups) if opts["from"] else test(groups, state=up(opts))
        finally:
            if not opts["keep"]:
                rig.down()
        bad = harness.failed(results)
        for r in bad:
            print("%s %s: %s" % (r.status, r.check.id, r.detail.splitlines()[0] if r.detail else ""))
        return 1 if bad else 0
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main())
