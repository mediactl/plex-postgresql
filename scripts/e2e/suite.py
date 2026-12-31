"""suite.py: the checks of the end-to-end suite, in the order they run.

Each check holds one thing the shim has to get right for Plex Media Server
to work on PostgreSQL, most of them faults that were found on a live server
and fixed; `ref` names the CHANGELOG entry (".59" is v1.3.17-clusterplex.59).
README.md lists them by feature, and says what is not covered and why.

A check without `needs=("pg",)` asks only what Plex itself answers, so it
has to pass against a stock server too (`run.py all --stock <version>`):
that run is what shows an expectation here is Plex's behaviour and not the
shim's.
"""
import json
import os
import re
import shutil
import threading
import time
import urllib.parse

import fixtures
import rig
from harness import Skip, check, eq, expect, mc, q, qs, until

LIB = "com.plexapp.plugins.library"
MOVIES, TV, MUSIC, PHOTOS = "E2E Movies", "E2E TV", "E2E Music", "E2E Photos"


class Ctx:
    """What the checks share: the server, the rig, and what earlier checks
    made (sections, a collection, the DVR)."""

    def __init__(self, plex, media, tuner, stock=False, expect_version=None, expect_migrations=(), store=None, before=None):
        self.plex = plex
        self.store = store     # a file that keeps what the gate needs from one invocation to the next
        self.before = before   # what the server held before an upgrade (snapshot), or None
        self.media = media
        self.tuner = tuner
        self.stock = stock
        self.expect_version = expect_version
        self.expect_migrations = tuple(expect_migrations)
        self.windows = []      # (start, end, why): spans in which failures were induced on purpose
        self.pg_allow = []     # (regex, why): PostgreSQL errors a check provoked
        self.restarts = 0      # PMS starts the suite asked for
        self.pid = None
        self.keep = {}         # what a later check reads back
        self._net = None
        self.started = None    # when the suite last started the server
        self.crashes = []      # crash reports found before a restart: the image's entrypoint removes them
        if store and os.path.exists(store):
            with open(store) as f:
                kept = json.load(f)
            self.windows = [tuple(w) for w in kept.get("windows", [])]
            self.pg_allow = [tuple(a) for a in kept.get("pg_allow", [])]
            self.restarts = kept.get("restarts", 0)
            self.started = kept.get("started")
            self.crashes = kept.get("crashes", [])

    def save(self):
        if self.store:
            with open(self.store, "w") as f:
                json.dump({"windows": self.windows, "pg_allow": self.pg_allow, "restarts": self.restarts, "started": self.started,
                           "crashes": self.crashes}, f)

    def allow(self, pattern, why):
        """An error a check provokes on purpose and that may be logged long
        after it, by a pattern over a PostgreSQL error's message and
        statement and over a line of the shim's log or of Plex's."""
        if (pattern, why) not in self.pg_allow:
            self.pg_allow.append((pattern, why))
            self.save()

    def induced(self, at):
        return any(a <= at <= b for a, b, _ in self.windows)

    def has(self, need):
        """Whether this run has what a check needs."""
        if need == "pg":
            return not self.stock
        if need == "slow":
            return os.environ.get("E2E_SLOW") == "1"
        if need == "loads":
            return os.environ.get("E2E_GUIDE_LOADS") == "1" and not self.stock
        if need == "net":
            return self.net()
        raise ValueError("a check needs %r, which no run has" % need)

    def net(self):
        """Whether plex.tv's metadata provider answers this server."""
        if self._net is None:
            status, parsed, _ = self.plex.call("GET", "/media/providers")
            ids = [p.get("identifier") for p in mc(parsed).get("MediaProvider", [])]
            self._net = "tv.plex.provider.metadata" in ids
        return self._net

    def sections(self):
        return {s["title"]: s for s in self.plex.get("/library/sections").get("Directory", [])}

    def key(self, title):
        sec = self.sections().get(title)
        expect(sec, "no library named %s" % title)
        return sec["key"]

    def machine(self):
        return self.plex.get("/identity")["machineIdentifier"]

    def movies(self, extra=""):
        return self.plex.items("/library/sections/%s/all?type=1&sort=titleSort%s" % (self.key(MOVIES), extra))

    def movie(self, title):
        for m in self.movies():
            if m["title"] == title:
                return m
        raise AssertionError("no movie titled %r" % title)

    def induce(self, why):
        return _Window(self, why)

    def uri(self, path):
        return "server://%s/%s%s" % (self.machine(), LIB, path)


class _Window:
    """A span in which the check breaks something on purpose: 5xx answers and
    log errors inside it are not the suite's findings."""

    def __init__(self, ctx, why):
        self.ctx, self.why = ctx, why

    def __enter__(self):
        self.t0 = time.time()
        self.ctx.plex.tolerate += 1
        return self

    def __exit__(self, *exc):
        self.ctx.plex.tolerate -= 1
        self.ctx.windows.append((self.t0 - 1, time.time() + 2, self.why))
        self.ctx.save()
        return False


def titles(items):
    return [i.get("title") for i in items]


def release(ctx):
    """The server's release as numbers: (1, 43, 6, 11212)."""
    return tuple(int(n) for n in ctx.plex.get("/identity")["version"].split("-")[0].split("."))


# ================================================================ boot
@check("boot", "identity", critical=True)
def boot_identity(ctx):
    """The server came up, unclaimed, as the release the image says."""
    ident = ctx.plex.wait_up(420)
    expect(re.fullmatch(r"[0-9a-f]{40}", ident["machineIdentifier"]), "machineIdentifier %r" % ident["machineIdentifier"])
    eq(ident.get("claimed"), False, "claimed")
    if ctx.expect_version:
        eq(ident.get("version"), ctx.expect_version, "version")
    ctx.pid = rig.pms_pid()
    expect(ctx.pid, "no Plex Media Server process in the container")
    root = ctx.plex.get("/")
    eq(root.get("friendlyName"), "pgpe2e", "friendlyName, from the preferences the rig wrote")


@check("boot", "schema", ref=".59 .62", needs=("pg",))
def boot_schema(ctx):
    """A fresh database got the schema, the migrations Plex would have run,
    the seed rows and the helper functions, as role plex, not a superuser."""
    eq(rig.pg_scalar("select rolsuper from pg_roles where rolname = 'plex'"), "f", "plex is a superuser")
    tables = int(rig.pg_scalar("select count(*) from information_schema.tables where table_schema = 'plex' and table_type = 'BASE TABLE'"))
    expect(tables >= 55, "%d tables in schema plex" % tables)
    migrations = int(rig.pg_scalar("select count(*) from plex.schema_migrations"))
    expect(migrations >= 440, "%d rows in schema_migrations" % migrations)
    eq(rig.pg_scalar("select name from plex.accounts where id = 1"), "Administrator", "account 1, the seed row a first start crashes without")
    owners = rig.pg_admin("select distinct pg_get_userbyid(c.relowner) from pg_class c join pg_namespace n on n.oid = c.relnamespace where n.nspname = 'plex'")
    eq(sorted(o[0] for o in owners), ["plex"], "owners of schema plex's objects")
    for ext in ("pg_trgm", "unaccent"):
        expect(rig.pg_scalar("select 1 from pg_extension where extname = '%s'" % ext) == "1", "extension %s is not installed" % ext)
    # .62: Plex's upserts name their index, so each UNIQUE index has to exist.
    for index in ("index_blobs_on_linked_type_linked_guid_and_blob_type", "index_metadata_agent_providers_on_identifier",
                  "index_metadata_agent_provider_group_items_on_group_and_provider"):
        expect(rig.pg_scalar("select 1 from pg_indexes where schemaname = 'plex' and indexname = '%s'" % index) == "1",
               "unique index %s is missing" % index)
    rows = rig.pg_role("""
        BEGIN;
        INSERT INTO plex.blobs (blob, linked_type, linked_guid, blob_type, created_at) VALUES ('\\x00ff8950', 'e2e', 'plex://movie/e2e', 1, 1)
          ON CONFLICT (linked_type, linked_guid, blob_type) DO UPDATE SET blob = excluded.blob;
        INSERT INTO plex.blobs (blob, linked_type, linked_guid, blob_type, created_at) VALUES ('\\xcafe00', 'e2e', 'plex://movie/e2e', 1, 1)
          ON CONFLICT (linked_type, linked_guid, blob_type) DO UPDATE SET blob = excluded.blob;
        SELECT count(*), max(encode(blob, 'hex')) FROM plex.blobs WHERE linked_type = 'e2e';
        ROLLBACK;""")
    eq(rows[-1], ["1", "cafe00"], "a blob linked by guid, upserted twice")
    # .59: voice search's function folds case, as PMS's own does.
    eq(rig.pg_role("select levenshtein('ABCDEF', 'abcdef'), levenshtein('ABCDEF', 'ABCDEX'), levenshtein('abcdef', 'Abcdxx')")[0],
       ["0", "1", "2"], "levenshtein")


@check("boot", "shim-loaded", needs=("pg",))
def boot_shim(ctx):
    """Plex Media Server runs with the shim mapped and holds PostgreSQL
    sessions as role plex."""
    # As the server's own user: root in the container may not read another
    # user's maps without CAP_SYS_PTRACE.
    code, out, _ = rig.plex_exec("grep -c db_interpose_pg.so /proc/%d/maps" % ctx.pid, user="plex", check=False)
    expect(out.strip().isdigit() and int(out.strip()) > 0, "db_interpose_pg.so is not mapped in the server process")
    sessions = int(rig.pg_scalar("select count(*) from pg_stat_activity where usename = 'plex' and datname = 'plex'"))
    expect(sessions > 0, "role plex holds no session")


@check("boot", "migrations", needs=("pg",))
def boot_migrations(ctx):
    """Every migration this release runs is recorded, and its start logged
    no failure."""
    for version in ctx.expect_migrations:
        expect(rig.pg_scalar("select 1 from plex.schema_migrations where version = '%s'" % version) == "1",
               "migration %s is not recorded" % version)
    log = rig.pms_log()
    for bad in ("Unable to set up server", "Exception inside transaction", "error running migration"):
        expect(bad not in log, "the server's log says %r" % bad)


@check("boot", "probe")
def boot_probe(ctx):
    """cluster-plex's health probe: a 500 here makes the manager restart Plex."""
    for _ in range(50):
        ctx.plex.get("/library/sections")


# ================================================================ scan
SECTIONS = [
    (MOVIES, dict(type="movie", agent="tv.plex.agents.none", scanner="Plex Movie", language="xn", location="/media/movies")),
    (TV, dict(type="show", agent="tv.plex.agents.none", scanner="Plex TV Series", language="xn", location="/media/tv")),
    (MUSIC, dict(type="artist", agent="tv.plex.agents.music", scanner="Plex Music", language="en-US", location="/media/music")),
]
EPISODES = sum(n for _, _, seasons in fixtures.SHOWS for n in seasons.values())
SEASONS = sum(len(seasons) for _, _, seasons in fixtures.SHOWS)
TRACKS = sum(len(t) for _, _, _, t in fixtures.ALBUMS)
ARTISTS = len({a for a, _, _, _ in fixtures.ALBUMS})


def counts(ctx):
    """How many items of each type the three libraries hold."""
    out = {}
    for name, types in ((MOVIES, (1,)), (TV, (2, 3, 4)), (MUSIC, (8, 9, 10))):
        k = ctx.key(name)
        for t in types:
            out[t] = len(ctx.plex.items("/library/sections/%s/all?type=%d" % (k, t)))
    return out


WANT = {1: len(fixtures.MOVIES), 2: len(fixtures.SHOWS), 3: SEASONS, 4: EPISODES, 8: ARTISTS, 9: len(fixtures.ALBUMS), 10: TRACKS}


@check("scan", "sections", ref=".59", critical=True)
def scan_sections(ctx):
    """Three libraries are made and Plex's scanner fills them: every film,
    show, season, episode, artist, album and track of the fixtures, once."""
    have = ctx.sections()
    for name, params in SECTIONS:
        if name not in have:
            ctx.plex.ok("POST", "/library/sections?" + q(name=name, **params), statuses=(200, 201))
    time.sleep(3)
    ctx.plex.wait_idle("the first scan", 600)
    until(lambda: counts(ctx) == WANT or None, limit=240, every=5, what="every fixture scanned (%s)" % WANT)


def media_of(item):
    eq(len(item.get("Media", [])), 1, "media of %s" % item.get("title"))
    return item["Media"][0]


@check("scan", "analysis", ref=".59")
def scan_analysis(ctx):
    """Plex Media Scanner analysed each file with the shim loaded: duration,
    codecs, container and every stream, the subtitle beside one file too.
    Without the shim in the scanner, analysis finds an empty database and
    writes nothing."""
    def analysed():
        ms = ctx.movies()
        return ms if all(m.get("Media") and m["Media"][0].get("videoCodec") and m["Media"][0].get("duration") for m in ms) else None
    try:
        ms = until(analysed, limit=300, every=5, what="every film analysed")
    except AssertionError:
        ms = ctx.movies()
        raise AssertionError("not analysed: %s" % [m["title"] for m in ms if not (m.get("Media") and m["Media"][0].get("videoCodec"))])
    eq(sorted(titles(ms)), sorted(t for t, _, _, _ in fixtures.MOVIES), "films")
    by = {m["title"]: m for m in ms}
    for title, year, seconds, kinds in fixtures.MOVIES:
        m = by[title]
        med = media_of(m)
        expect(abs(med["duration"] - seconds * 1000) <= 1500, "duration of %s: %s ms for %d s" % (title, med["duration"], seconds))
        eq((med.get("videoCodec"), med.get("audioCodec"), med.get("container")), ("h264", "aac", "mkv"), "codecs of %s" % title)
        eq((med.get("width"), med.get("height")), (1280, 720) if "hd" in kinds else (320, 240), "frame of %s" % title)
        full = ctx.plex.items("/library/metadata/%s" % m["ratingKey"])[0]
        streams = full["Media"][0]["Part"][0].get("Stream", [])
        got = sorted((s["streamType"], s.get("codec"), s.get("languageCode")) for s in streams)
        want = [(1, "h264", "eng"), (2, "aac", "eng")]  # Matroska's default language is English
        if "audio2" in kinds:
            want.append((2, "aac", "jpn"))
        if "subs" in kinds or "srt" in kinds:
            want.append((3, "srt", "eng"))
        eq(got, sorted(want, key=lambda s: (s[0], s[1], s[2] or "")), "streams of %s" % title)
        if "srt" in kinds:
            sub = [s for s in streams if s["streamType"] == 3][0]
            expect(sub.get("key") or sub.get("file"), "the subtitle beside %s is not a file of its own: %s" % (title, sub))
    if release(ctx) >= (1, 43, 6):
        # 1.43.6 reads an AAC stream's profile, and its migration 202611021200
        # sends what an older release analysed back for analysis. A film that
        # has none yet is analysed here, as a client's "Analyze" asks.
        def unprofiled():
            return [m for m in ms for s in ctx.plex.items("/library/metadata/%s" % m["ratingKey"])[0]["Media"][0]["Part"][0].get("Stream", [])
                    if s["streamType"] == 2 and s.get("codec") == "aac" and not s.get("profile")]
        for m in unprofiled():
            ctx.plex.ok("PUT", "/library/metadata/%s/analyze" % m["ratingKey"])
        try:
            until(lambda: not unprofiled(), limit=300, every=5, what="every AAC stream given its profile")
        except AssertionError:
            raise AssertionError("AAC streams with no profile after analysis on %s: %s" % (ctx.plex.get("/identity")["version"], sorted(set(titles(unprofiled())))))


@check("scan", "jobs", ref=".59")
def scan_jobs(ctx):
    """Plex sees its child processes end (SIGCHLD is its own) and the scanner
    reads the database it wrote: an analysis request answers at once, and
    the log shows no job Plex could not account for."""
    m = ctx.movie("Alpha Dawn")
    t0 = time.time()
    ctx.plex.ok("PUT", "/library/metadata/%s/analyze" % m["ratingKey"], timeout=60)
    expect(time.time() - t0 < 20, "PUT analyze took %.0f s" % (time.time() - t0))
    t0 = time.time()
    ctx.plex.get("/library/metadata/%s" % m["ratingKey"], timeout=60)
    expect(time.time() - t0 < 10, "an item's page took %.0f s" % (time.time() - t0))
    ctx.plex.wait_idle("the analysis", 120)
    log = rig.pms_log()
    for bad in ("error reading match results", "Unexpected result when reading /proc"):
        expect(bad not in log, "the server's log says %r (%d times)" % (bad, log.count(bad)))


@check("scan", "fields", critical=True)
def scan_fields(ctx):
    """Each film is given its year, which the later checks filter and sort
    on: sixteen small writes, read back."""
    k = ctx.key(MOVIES)
    by = {m["title"]: m for m in ctx.movies()}
    for title, year, _, _ in fixtures.MOVIES:
        ctx.plex.ok("PUT", "/library/sections/%s/all?type=1&id=%s&" % (k, by[title]["ratingKey"]) + q(**{"year.value": year, "year.locked": 1}))
    eq({m["title"]: m.get("year") for m in ctx.movies()}, {t: y for t, y, _, _ in fixtures.MOVIES}, "years")


@check("scan", "hierarchy")
def scan_hierarchy(ctx):
    """Shows, seasons and episodes hang together, and read alike through
    every route that walks them."""
    k = ctx.key(TV)
    shows = {s["title"]: s for s in ctx.plex.items("/library/sections/%s/all?type=2" % k)}
    eq(sorted(shows), sorted(s for s, _, _ in fixtures.SHOWS), "shows")
    for show, year, seasons in fixtures.SHOWS:
        s = shows[show]
        eq((s.get("childCount"), s.get("leafCount")), (len(seasons), sum(seasons.values())), "seasons and episodes of %s" % show)
        kids = ctx.plex.items("/library/metadata/%s/children" % s["ratingKey"])
        eq([c.get("index") for c in kids if c.get("type") == "season"], sorted(seasons), "season numbers of %s" % show)
        leaves = ctx.plex.items("/library/metadata/%s/allLeaves" % s["ratingKey"])
        eq([(e["parentIndex"], e["index"]) for e in leaves], [(sn, e) for sn in sorted(seasons) for e in range(1, seasons[sn] + 1)],
           "episodes of %s" % show)
        eq(len(ctx.plex.items("/library/metadata/%s/grandchildren" % s["ratingKey"])), sum(seasons.values()), "grandchildren of %s" % show)
        for c in kids:
            if c.get("type") != "season":
                continue
            eps = ctx.plex.items("/library/metadata/%s/children" % c["ratingKey"])
            eq(len(eps), seasons[c["index"]], "episodes of %s season %d" % (show, c["index"]))
            for e in eps:
                eq((e.get("grandparentTitle"), e.get("parentIndex")), (show, c["index"]), "parents of an episode")
                expect(media_of(e).get("videoCodec") == "h264", "episode not analysed: %s" % e.get("title"))


@check("scan", "music", ref=".63")
def scan_music(ctx):
    """Artists, albums and tracks from the files' tags."""
    k = ctx.key(MUSIC)
    albums = ctx.plex.items("/library/sections/%s/all?type=9" % k)
    eq(sorted((a["parentTitle"], a["title"]) for a in albums), sorted((ar, al) for ar, al, _, _ in fixtures.ALBUMS), "albums")
    for a in albums:
        want = next(t for ar, al, _, t in fixtures.ALBUMS if (ar, al) == (a["parentTitle"], a["title"]))
        tracks = ctx.plex.items("/library/metadata/%s/children" % a["ratingKey"])
        eq([(t.get("index"), t["title"]) for t in tracks], list(enumerate(want, 1)), "tracks of %s" % a["title"])
        for t in tracks:
            eq(media_of(t).get("audioCodec"), "flac", "codec of %s" % t["title"])


def photos(ctx, query=""):
    return ctx.plex.items("/library/sections/%s/all?type=13%s" % (ctx.key(PHOTOS), query))


@check("scan", "photos", ref=".31")
def scan_photos(ctx):
    """A photo library: its albums, its photos dated by their files, the
    timeline that clusters them by date, and a photo found by its title."""
    if PHOTOS not in ctx.sections():
        # the agent the server offers for photos: 1.43.6 takes no legacy agent (com.plexapp.agents.none) unless AllowLegacyAgents is on
        agents = [a["identifier"] for a in ctx.plex.get("/system/agents?mediaType=13").get("Agent", [])]
        expect(agents, "the server offers no agent for a photo library")
        ctx.plex.ok("POST", "/library/sections?" + q(name=PHOTOS, type="photo", agent=agents[0], scanner="Plex Photo Scanner",
                                                     language="xn", location="/media/photos"), statuses=(200, 201))
        time.sleep(3)
    ctx.plex.wait_idle("the photo scan", 600)
    want = sorted((t, day) for _, t, day in fixtures.PHOTOS)
    until(lambda: sorted((p.get("title"), p.get("originallyAvailableAt")) for p in photos(ctx, "&year=2024")) == want or None,
          limit=240, every=5, what="every photo scanned and dated")
    k = ctx.key(PHOTOS)
    eq(sorted(titles(ctx.plex.items("/library/sections/%s/all" % k))), sorted({a for a, _, _ in fixtures.PHOTOS}), "the albums")
    newest_first = [t for _, t, day in sorted(fixtures.PHOTOS, key=lambda x: x[2], reverse=True)]
    eq(titles(photos(ctx, "&clusterZoomLevel=1")), newest_first, "the timeline, newest first")
    eq(titles(photos(ctx, "&title=first")), ["First Light"], "a photo by its title")
    album = next(a for a in ctx.plex.items("/library/sections/%s/all" % k) if a["title"] == "Album Two")
    eq(sorted(titles(ctx.plex.items(album["key"]))), ["Fifth Element", "Fourth Wall"], "an album's photos")
    hubs = [h.get("title") for h in ctx.plex.get("/hubs/sections/%s" % k).get("Hub", [])]
    expect(any("Recently Added" in (h or "") for h in hubs), "the library's hubs: %s" % hubs)


@check("scan", "album-cover")
def scan_album_cover(ctx):
    """A photo album has a cover, one of its photos, chosen when its library
    is scanned. Plex finds an album's photos with the one statement it begins
    with WITH (a recursive walk from the album down), which the shim left to
    the shadow database, where the walk finds nothing."""
    k = ctx.key(PHOTOS)

    def covered():
        albums = ctx.plex.items("/library/sections/%s/all" % k)
        return albums if albums and all(a.get("thumb") and a.get("art") for a in albums) else None
    if not covered():
        # an album scanned by a build that found no photos is given its cover by the next scan
        ctx.plex.ok("GET", "/library/sections/%s/refresh" % k)
        time.sleep(3)
        ctx.plex.wait_idle("the photo scan", 300)
    try:
        albums = until(covered, limit=120, every=5, what="every album given a cover")
    except AssertionError:
        raise AssertionError("albums with no cover: %s" % [a["title"] for a in ctx.plex.items("/library/sections/%s/all" % k) if not a.get("thumb")])
    for a in albums:
        status, body = ctx.plex.call("GET", a["thumb"], raw=True)
        expect(status == 200 and body[:2] == b"\xff\xd8", "the cover of %s is no JPEG: %s, %d bytes" % (a["title"], status, len(body)))


@check("scan", "photo-add-remove")
def scan_photo_add_remove(ctx):
    """A photo that appears is scanned in, dated and given its place on the
    timeline; one that goes away leaves the library and the timeline. The
    timeline's clusters are rows Plex makes, updates and deletes with
    statements it builds as it runs from 1.43.6, where 1.43.5 held them
    whole."""
    k = ctx.key(PHOTOS)
    path = fixtures.photo_path(ctx.media, "Album Two", "Sixth Sense")
    listed = [t for _, t, day in sorted(fixtures.PHOTOS, key=lambda x: x[2], reverse=True)]
    shutil.copy(fixtures.photo_path(ctx.media, "Album Two", "Fifth Element"), path)
    try:
        fixtures.photo(path, "2024-06-15", 0)  # dated, as the others are, by the file's time
        ctx.plex.ok("GET", "/library/sections/%s/refresh" % k)
        until(lambda: [p.get("originallyAvailableAt") for p in photos(ctx, "&title=sixth")] == ["2024-06-15"] or None,
              limit=180, every=3, what="the new photo scanned and dated")
        until(lambda: titles(photos(ctx, "&clusterZoomLevel=1")) == ["Sixth Sense"] + listed or None,
              limit=120, every=3, what="the new photo first on the timeline")
    finally:
        os.remove(path)
    ctx.plex.ok("GET", "/library/sections/%s/refresh" % k)
    time.sleep(3)
    ctx.plex.wait_idle("the photo scan after a delete", 180)
    ctx.plex.ok("PUT", "/library/sections/%s/emptyTrash" % k)
    until(lambda: "Sixth Sense" not in titles(photos(ctx)) or None, limit=120, every=3, what="the removed photo gone")
    until(lambda: titles(photos(ctx, "&clusterZoomLevel=1")) == listed or None, limit=120, every=3, what="the timeline as it was")
    eq(sorted(titles(ctx.plex.items("/library/sections/%s/all" % k))), sorted({a for a, _, _ in fixtures.PHOTOS}), "the albums after it")


@check("scan", "rescan")
def scan_rescan(ctx):
    """A second scan of what is already there adds nothing and loses nothing."""
    for name in (MOVIES, TV, MUSIC):
        ctx.plex.ok("GET", "/library/sections/%s/refresh" % ctx.key(name))
    time.sleep(3)
    ctx.plex.wait_idle("the rescan", 300)
    eq(counts(ctx), WANT, "items after a rescan")
    eq(ctx.plex.items("/library/sections/%s/all?type=1&duplicate=1" % ctx.key(MOVIES)), [], "duplicates")


@check("scan", "add-remove")
def scan_add_remove(ctx):
    """A file that appears is scanned in and analysed; one that goes away is
    marked deleted, and emptying the trash removes it."""
    k = ctx.key(MOVIES)
    d = os.path.join(ctx.media, "movies", "Delta Late")
    os.makedirs(d, exist_ok=True)
    shutil.copy(os.path.join(ctx.media, "spare", "Delta Late.mkv"), os.path.join(d, "Delta Late.mkv"))
    try:
        ctx.plex.ok("GET", "/library/sections/%s/refresh" % k)
        new = until(lambda: next((m for m in ctx.movies() if m["title"] == "Delta Late" and m.get("Media")
                                  and m["Media"][0].get("videoCodec")), None), limit=180, every=3, what="the new film scanned and analysed")
        expect(abs(new["Media"][0]["duration"] - 5000) <= 1500, "duration of the new film: %s" % new["Media"][0]["duration"])
    finally:
        shutil.rmtree(d)
    ctx.plex.ok("GET", "/library/sections/%s/refresh" % k)
    time.sleep(3)
    ctx.plex.wait_idle("the scan after a delete", 180)
    gone = until(lambda: next((m for m in ctx.movies() if m["title"] == "Delta Late" and m.get("deletedAt")), None)
                 or ("Delta Late" not in titles(ctx.movies())), limit=120, every=3, what="the removed film marked deleted")
    ctx.plex.ok("PUT", "/library/sections/%s/emptyTrash" % k)
    until(lambda: "Delta Late" not in titles(ctx.movies()), limit=120, every=3, what="the trash emptied")
    eq(len(ctx.movies()), len(fixtures.MOVIES), "films after the trash was emptied")


# ================================================================ browse
# Every route a client reads a server through; none may answer a 5xx.
SERVER_ROUTES = [
    "/identity", "/", "/library", "/library/sections", "/library/sections/all", "/library/recentlyAdded", "/library/onDeck",
    "/hubs", "/hubs/continueWatching", "/hubs/promoted", "/playlists", "/playlists?playlistType=video", "/playlists?playlistType=audio",
    "/status/sessions", "/status/sessions/history/all",
    "/status/sessions/history/all?sort=viewedAt:desc&X-Plex-Container-Start=0&X-Plex-Container-Size=50",
    "/statistics/media?timespan=4", "/statistics/media?timespan=6", "/statistics/bandwidth?timespan=6", "/statistics/resources?timespan=6",
    "/butler", "/activities", "/accounts", "/devices", "/media/providers", "/livetv/dvrs", "/livetv/sessions", "/media/grabbers",
    "/media/grabbers/devices", "/media/subscriptions", "/media/subscriptions/scheduled", "/library/collections",
    "/library/all?type=1&X-Plex-Container-Start=0&X-Plex-Container-Size=30", "/library/all?type=2", "/library/all?type=4&sort=addedAt:desc",
    "/library/all?type=8", "/library/all?type=9", "/library/all?type=10", "/library/all?type=18", "/library/tags?type=1", "/library/tags?type=6",
    "/library/metadata/augmentations", "/sync/items", "/system/agents", "/:/prefs", "/security/resources", "/servers", "/transcode/sessions",
    "/updater/status", "/myplex/account", "/library/sections/prefs?type=1&agent=tv.plex.agents.movie",
    "/hubs/home/recentlyAdded?type=1", "/hubs/home/recentlyAdded?type=2", "/hubs/home/onDeck", "/library/parts/1",
    "/livetv/epg/countries", "/livetv/epg/languages",
]
SECTION_ROUTES = [
    "", "/all?X-Plex-Container-Start=0&X-Plex-Container-Size=50", "/all?type=%(t)d&sort=titleSort", "/all?type=%(t)d&sort=titleSort:desc",
    "/all?type=%(t)d&sort=addedAt:desc", "/all?type=%(t)d&sort=originallyAvailableAt:desc", "/all?type=%(t)d&sort=rating:desc",
    "/all?type=%(t)d&sort=audienceRating:desc", "/all?type=%(t)d&sort=duration", "/all?type=%(t)d&sort=lastViewedAt:desc",
    "/all?type=%(t)d&sort=viewCount:desc", "/all?type=%(t)d&sort=random", "/all?type=%(t)d&unwatched=1", "/all?type=%(t)d&year=2019&sort=titleSort",
    "/all?type=%(t)d&year>>=2012&sort=titleSort", "/all?type=%(t)d&title=the&sort=titleSort", "/all?type=%(t)d&title<=the&sort=titleSort",
    "/all?type=%(t)d&contentRating=PG-13", "/all?type=%(t)d&resolution=720", "/all?type=%(t)d&audioLanguage=en", "/all?type=%(t)d&hdr=1",
    "/all?type=%(t)d&duplicate=1", "/all?type=%(t)d&inProgress=1", "/all?type=%(t)d&addedAt>>=-90d&sort=addedAt:desc",
    "/all?type=%(t)d&push=1&genre=Action&or=1&genre=Comedy&pop=1&year>>=2000&sort=titleSort", "/all?type=%(t)d&includeCollections=1",
    "/all?type=%(t)d&includeMeta=1&includeAdvanced=1", "/all?type=%(t)d&includeGuids=1", "/all?type=%(t)d&unmatched=1",
    "/recentlyAdded", "/recentlyViewed", "/onDeck", "/newest", "/unwatched", "/firstCharacter", "/firstCharacter?type=%(t)d", "/firstCharacter/A",
    "/genre", "/year", "/decade", "/contentRating", "/collection", "/collections", "/collections?includeCollections=1", "/director", "/actor",
    "/country", "/studio", "/resolution", "/rating", "/filters", "/sorts", "/prefs", "/filterTypes", "/categories", "/cluster?type=%(t)d",
    "/audioLanguage", "/subtitleLanguage", "/audioLanguage?type=%(t)d", "/subtitleLanguage?type=%(t)d",
    "/common?type=%(t)d", "/search?type=%(t)d&query=the", "/albums", "/byFolder", "/folder", "/all?type=18", "/all?type=15", "/all?type=42",
    "/computePath?type=%(t)d", "/agents",
]
SHOW_ROUTES = [
    "/all?type=4&sort=addedAt:desc", "/all?type=3", "/all?type=4&episode.unwatched=1", "/all?type=2&show.unwatchedLeaves=1",
    "/all?type=4&episode.audioLanguage=ja", "/all?type=2&network=HBO", "/all?type=4&sort=episode.originallyAvailableAt:desc",
]
ITEM_ROUTES = [
    "", "?includeChildren=1&includeGuids=1&includeMarkers=1&includeChapters=1&includeRelated=1&includeExternalMedia=1&includeExtras=0"
    "&includeReviews=1&includeOnDeck=1&includePreferences=1&includePopularLeaves=1&asyncAugmentMetadata=0",
    "/children", "/related", "/similar", "/posters", "/arts", "/hubs", "/collections", "/matches?manual=1&title=x&agent=none",
    "/allLeaves", "/grandchildren", "/onDeck",
]
PHOTO_ROUTES = [
    "/all?type=14", "/all?type=14&sort=titleSort", "/all?type=13&clusterZoomLevel=1", "/all?type=13&clusterZoomLevel=2", "/timeline",
    "/all?type=13&sort=originallyAvailableAt:desc", "/all?type=13&year=2024", "/all?type=13&originallyAvailableAt>>=2024-03-01",
]
MAIN_TYPE = {"movie": 1, "show": 2, "artist": 8, "photo": 13}


def sweep(ctx, paths):
    """GETs each path and returns the ones that answered a 5xx or nothing."""
    bad = []
    for p in paths:
        status, _, text = ctx.plex.call("GET", p)
        if status >= 500 or status == 0:
            bad.append("%s %s %s" % (status, p, " ".join(text.split())[:120]))
    return bad


@check("browse", "routes", ref=".31 .33 .59 .63")
def browse_routes(ctx):
    """Every listing, sort, filter, hub and item route answers: Plex's whole
    read surface, each a different statement for the translator."""
    paths = list(SERVER_ROUTES)
    for term in ["the", "alpha", "o'brien", "café", "100%", "rig show", "a"]:
        e = urllib.parse.quote(term)
        paths += ["/hubs/search?query=%s&limit=10" % e, "/hubs/search?query=%s&limit=10&includeCollections=1&includeExternalMedia=0" % e,
                  "/search?query=%s" % e, "/library/search?query=%s&limit=20&searchTypes=movies,tv,music" % e, "/hubs/search/voice?query=%s" % e]
    for sec in ctx.sections().values():
        if not sec["title"].startswith("E2E "):
            continue
        k, t = sec["key"], MAIN_TYPE[sec["type"]]
        b = "/library/sections/%s" % k
        paths += [b + r % {"t": t} for r in SECTION_ROUTES]
        paths += ["/hubs/sections/%s" % k, "/hubs/sections/%s?count=12&includeMeta=1" % k, "/hubs/sections/%s/manage" % k,
                  "/hubs/promoted?contentDirectoryID=%s" % k]
        if sec["type"] == "show":
            paths += [b + r for r in SHOW_ROUTES]
        if sec["type"] == "artist":
            paths += [b + "/all?type=9", b + "/all?type=10", b + "/all?type=10&sort=titleSort", b + "/all?type=9&sort=year:desc"]
        if sec["type"] == "photo":
            paths += [b + r for r in PHOTO_ROUTES]
        # every kind of item the library holds, through every item route: a
        # film; a show, a season and an episode; an artist, an album and a
        # track; a photo album and a photo
        top = 14 if sec["type"] == "photo" else t
        items = ctx.plex.items(b + "/all?type=%d&sort=titleSort" % top)[:3]
        for it in list(items):
            kids = ctx.plex.items("/library/metadata/%s/children" % it["ratingKey"])[:1] if top != 1 else []
            items += kids
            for kid in kids:
                if top != 14:
                    items += ctx.plex.items("/library/metadata/%s/children" % kid["ratingKey"])[:1]
        for it in items:
            m = "/library/metadata/%s" % it["ratingKey"]
            paths += [m + r for r in ITEM_ROUTES]
            paths += ["/hubs/metadata/%s/related" % it["ratingKey"], "/hubs/metadata/%s/postplay" % it["ratingKey"]]
            for med in it.get("Media", [])[:1]:
                for part in med.get("Part", [])[:1]:
                    paths.append("/library/parts/%s" % part["id"])
    bad = sweep(ctx, paths)
    expect(not bad, "%d of %d routes answered a 5xx:\n%s" % (len(bad), len(paths), "\n".join(bad[:12])))


@check("browse", "sorts", ref=".31")
def browse_sorts(ctx):
    """A library sorts as Plex sorts it: by title under ICU's rules (case and
    accents folded, the article dropped), by duration, by year."""
    k = ctx.key(MOVIES)
    b = "/library/sections/%s/all?type=1&sort=" % k
    eq(titles(ctx.plex.items(b + "titleSort")), fixtures.MOVIES_BY_TITLE_SORT, "by title")
    eq(titles(ctx.plex.items(b + "titleSort:desc")), fixtures.MOVIES_BY_TITLE_SORT[::-1], "by title, descending")
    eq(titles(ctx.plex.items(b + "duration")), [t for t, _, _, _ in sorted(fixtures.MOVIES, key=lambda m: m[2])], "by duration")
    eq([m.get("year") for m in ctx.plex.items(b + "year:desc")], sorted((y for _, y, _, _ in fixtures.MOVIES), reverse=True), "by year, descending")
    eq(sorted(titles(ctx.plex.items(b + "random"))), sorted(fixtures.MOVIES_BY_TITLE_SORT), "in random order")
    eq(sorted(titles(ctx.plex.items(b + "addedAt:desc"))), sorted(fixtures.MOVIES_BY_TITLE_SORT), "by date added")
    page = ctx.plex.get(b + "titleSort&X-Plex-Container-Start=2&X-Plex-Container-Size=3")
    eq((titles(page.get("Metadata", [])), page.get("totalSize")), (fixtures.MOVIES_BY_TITLE_SORT[2:5], len(fixtures.MOVIES)), "a page of three from the third")
    tk = ctx.key(MUSIC)
    eq(titles(ctx.plex.items("/library/sections/%s/all?type=9&sort=year:desc" % tk)),
       [al for _, al, _, _ in sorted(fixtures.ALBUMS, key=lambda a: -a[2])], "albums by year")


@check("browse", "numeric-sort", gap="a title sort reads digits one by one, so \"Zz 10\" comes before \"Zz 2\": Plex's icu_root collation "
       "compares a run of digits as a number, and the schema's plex.icu_root is ICU's root locale without that (und, not und-u-kn)")
def browse_numeric_sort(ctx):
    """Titles that differ in a number sort by the number."""
    k = ctx.key(MOVIES)
    films = {"Alpha Dawn": "Zz 1", "Beta Station": "Zz 2", "Gamma Ray": "Zz 10"}
    by = {m["title"]: m["ratingKey"] for m in ctx.movies()}
    try:
        for t, ts in films.items():
            ctx.plex.ok("PUT", edit_url(ctx, MOVIES, 1, by[t]) + q(**{"titleSort.value": ts, "titleSort.locked": 1}))
        got = titles(ctx.plex.items("/library/sections/%s/all?type=1&sort=titleSort" % k))
    finally:
        for t in films:
            ctx.plex.ok("PUT", edit_url(ctx, MOVIES, 1, by[t]) + q(**{"titleSort.value": t, "titleSort.locked": 0}))
    eq(titles(ctx.movies()), fixtures.MOVIES_BY_TITLE_SORT, "titles restored")
    eq(got[-3:], list(films), "the three films, by the number in their sort title")


@check("browse", "filters", ref=".31")
def browse_filters(ctx):
    """Filters select what they name: a year, a range, a title, a frame
    size, a stream's language."""
    b = "/library/sections/%s/all?type=1&sort=titleSort&" % ctx.key(MOVIES)

    def got(query):
        return titles(ctx.plex.items(b + query))
    year = {t: y for t, y, _, _ in fixtures.MOVIES}
    order = fixtures.MOVIES_BY_TITLE_SORT
    eq(got("year=2019"), [t for t in order if year[t] == 2019], "year=2019")
    eq(got("year>>=2012"), [t for t in order if year[t] > 2012], "year after 2012")
    eq(got("year<<=2012"), [t for t in order if year[t] < 2012], "year before 2012")
    eq(got("year!=2019"), [t for t in order if year[t] != 2019], "year not 2019")
    eq(got("title=alpha"), ["alpha centauri", "Alpha Dawn"], "title contains alpha")
    eq(got("title=ALPHA"), ["alpha centauri", "Alpha Dawn"], "title contains ALPHA")
    eq(got("title<=the"), ["The Zebra Crossing"], "title begins with the")
    eq(got("resolution=720"), ["The Zebra Crossing"], "720p")
    eq(got("audioLanguage=ja"), ["Beta Station"], "with Japanese audio")
    eq(got("subtitleLanguage=en"), ["Alpha Dawn", "Gamma Ray"], "with English subtitles")
    # the languages a library offers to filter by, each once, and each one's own key selects its films
    listed = {kind: ctx.plex.get("/library/sections/%s/%s?type=1" % (ctx.key(MOVIES), kind)).get("Directory", [])
              for kind in ("audioLanguage", "subtitleLanguage")}
    eq(sorted(titles(listed["audioLanguage"])), ["English", "日本語"], "audio languages listed")
    eq(titles(listed["subtitleLanguage"]), ["English"], "subtitle languages listed")
    japanese = next(d for d in listed["audioLanguage"] if d["title"] == "日本語")
    eq(got("audioLanguage=%s" % japanese["key"]), ["Beta Station"], "with the listed Japanese audio (%s)" % japanese["key"])
    eq(got("subtitleLanguage=%s" % listed["subtitleLanguage"][0]["key"]), ["Alpha Dawn", "Gamma Ray"], "with the listed English subtitles")
    eq(got("push=1&year=2019&or=1&year=1999&pop=1"), [t for t in order if year[t] in (2019, 1999)], "2019 or 1999")
    eq(got("unmatched=1"), [], "unmatched")
    eq(len(ctx.plex.items("/library/sections/%s/all?type=4&episode.unwatched=1" % ctx.key(TV))) <= EPISODES, True, "unwatched episodes")


@check("browse", "first-character", ref=".31")
def browse_first_character(ctx):
    """The jump bar: one entry per first letter of the sort title, accents
    folded, digits and symbols under #."""
    k = ctx.key(MOVIES)
    got = [(d.get("title"), d.get("size")) for d in ctx.plex.get("/library/sections/%s/firstCharacter" % k).get("Directory", [])]
    eq(got, [("#", 1), ("A", 2), ("B", 1), ("E", 1), ("G", 1), ("O", 1), ("Z", 1)], "first characters")
    # Plex states no order for this listing: SQLite gives it by date added, from the index it reads, PostgreSQL in the order of its heap
    eq(sorted(titles(ctx.plex.items("/library/sections/%s/firstCharacter/A" % k))), ["Alpha Dawn", "alpha centauri"], "under A")


def search(ctx, term, kind):
    hubs = ctx.plex.get("/hubs/search?" + q(query=term, limit=10)).get("Hub", [])
    return sorted(t for h in hubs if h.get("type") == kind for t in titles(h.get("Metadata", [])))


@check("browse", "search", ref=".31 .33 .44")
def browse_search(ctx):
    """Search finds a title by a word, a prefix, without its accents and
    through an apostrophe or a percent sign, in every kind of library."""
    for term, want in [("alpha", ["Alpha Dawn", "alpha centauri"]), ("ALPHA", ["Alpha Dawn", "alpha centauri"]), ("alpha da", ["Alpha Dawn"]),
                       ("eclair", ["Éclair au Café"]), ("cafe", ["Éclair au Café"]), ("café", ["Éclair au Café"]),
                       ("o'brien", ["O'Brien's Law"]), ("zebra", ["The Zebra Crossing"]), ("zeb", ["The Zebra Crossing"]),
                       ("100%", ["100% Wolf Moon"]), ("wolf moon", ["100% Wolf Moon"]), ("nothing-like-this", [])]:
        eq(search(ctx, term, "movie"), want, "films for %r" % term)
    eq(search(ctx, "rig show", "show"), ["Rig Show One"], "shows for 'rig show'")
    eq(search(ctx, "second band", "artist"), ["Second Band"], "artists for 'second band'")
    eq(search(ctx, "debut", "album"), ["Debut"], "albums for 'debut'")
    eq(search(ctx, "shared title", "track"), ["Shared Title", "Shared Title"], "tracks for 'shared title'")
    k = ctx.key(MOVIES)
    eq(sorted(titles(ctx.plex.items("/library/sections/%s/search?type=1&" % k + q(query="alpha")))), ["Alpha Dawn", "alpha centauri"], "a library's own search")
    for path in ("/search?" + q(query="alpha"), "/library/search?" + q(query="alpha", limit=20, searchTypes="movies")):
        ctx.plex.get(path)


@check("browse", "voice", ref=".59")
def browse_voice(ctx):
    """Voice search orders by edit distance, case folded: PMS calls a
    function of its own, levenshtein(), that PostgreSQL has to have."""
    k = ctx.key(MOVIES)
    picks = [ctx.movie(t) for t in ("Gamma Ray", "O'Brien's Law", "100% Wolf Moon")]
    edit = "/library/sections/%s/all?type=1&id=%%s&" % k
    try:
        for m, t in zip(picks, ["abcdef", "ABCDEX", "Abcdxx"]):
            ctx.plex.ok("PUT", edit % m["ratingKey"] + q(**{"title.value": t, "title.locked": 1}))
        for term in ("ABCDEF", "abcdef"):
            hubs = ctx.plex.get("/hubs/search/voice?" + q(query=term)).get("Hub", [])
            got = {m["title"]: m.get("distance") for h in hubs if h.get("type") == "movie" for m in h.get("Metadata", [])}
            for t, d in (("abcdef", 0), ("ABCDEX", 1), ("Abcdxx", 2)):
                eq(got.get(t), d, "distance from %r to %r (%s)" % (term, t, got))
        for term in ("ABCDEF zzzzzzzzzz", "x" * 300, "caf\u00e9 o'brien 100%"):
            ctx.plex.get("/hubs/search/voice?" + q(query=term))
    finally:
        for m in picks:
            ctx.plex.ok("PUT", edit % m["ratingKey"] + q(**{"title.value": m["title"], "title.locked": 0}))
    eq(titles(ctx.movies()), fixtures.MOVIES_BY_TITLE_SORT, "titles restored")


@check("browse", "music", ref=".63")
def browse_music(ctx):
    """An artist's page opens, and tracks and albums list grouped by title
    or guid: Plex orders those by columns its GROUP BY does not name."""
    k = ctx.key(MUSIC)
    artists = ctx.plex.items("/library/sections/%s/all?type=8" % k)
    eq(len(artists), ARTISTS, "artists")
    for a in artists:
        page = ctx.plex.items("/library/metadata/%s?includePopularLeaves=1&includeChildren=1" % a["ratingKey"])[0]
        eq(page["title"], a["title"], "the artist's page")
        eq(len(ctx.plex.items("/library/metadata/%s/children" % a["ratingKey"])), 2, "albums of %s" % a["title"])
        eq(len(ctx.plex.items("/library/metadata/%s/allLeaves" % a["ratingKey"])), 6, "tracks of %s" % a["title"])
    b = "/library/sections/%s/all?" % k
    for query in ("type=10&group=title", "type=10&group=guid", "type=9&group=title"):
        expect(ctx.plex.items(b + query), "nothing listed for %s" % query)
    eq(len(ctx.plex.items(b + "type=10&sort=titleSort")), TRACKS, "tracks by title")


@check("browse", "grouped-tracks", gap="a listing grouped by title lists every track: the rewriter adds metadata_items.id to "
       "Plex's GROUP BY lower(title) to make the statement valid, which groups nothing (groupby.rs)")
def browse_grouped_tracks(ctx):
    """Tracks grouped by title list one row a title: the two tracks named
    alike, on two albums of one artist, are one entry."""
    got = titles(ctx.plex.items("/library/sections/%s/all?type=10&group=title" % ctx.key(MUSIC)))
    eq((len(got), got.count("Shared Title")), (TRACKS - 1, 1), "rows, and rows titled Shared Title")


# ================================================================ state
NOMINAL = 1200000  # the duration the client states: twenty minutes, so a few minutes in is a resume point


def timeline(ctx, rk, state, at, client="pgpe2e-harness-0001"):
    return ctx.plex.ok("GET", "/:/timeline?" + q(ratingKey=rk, key="/library/metadata/%s" % rk, identifier=LIB, duration=NOMINAL,
                                                 hasMDE=1, state=state, time=at),
                       headers={"X-Plex-Client-Identifier": client, "X-Plex-Session-Identifier": client})


def item(ctx, rk):
    return ctx.plex.items("/library/metadata/%s" % rk)[0]


def unwatch(ctx, rk):
    ctx.plex.ok("GET", "/:/unscrobble?" + q(key=rk, identifier=LIB))


@check("state", "progress", ref=".31 .40")
def state_progress(ctx):
    """A film stopped part way keeps where it stopped and is on deck."""
    rk = ctx.movie("Beta Station")["ratingKey"]
    unwatch(ctx, rk)
    timeline(ctx, rk, "playing", 300000)
    eq([m["title"] for m in ctx.plex.items("/status/sessions")], ["Beta Station"], "now playing")
    timeline(ctx, rk, "paused", 340000)
    timeline(ctx, rk, "stopped", 345000)
    it = item(ctx, rk)
    eq((it.get("viewOffset"), it.get("viewCount")), (345000, None), "offset and view count")
    expect(it.get("lastViewedAt"), "lastViewedAt is not set")
    expect("Beta Station" in titles(ctx.plex.items("/library/onDeck")), "not on deck")
    hubs = ctx.plex.get("/hubs/continueWatching").get("Hub", [])
    expect("Beta Station" in [t for h in hubs for t in titles(h.get("Metadata", []))], "not in Continue Watching")
    eq(titles(ctx.plex.items("/library/sections/%s/all?type=1&inProgress=1" % ctx.key(MOVIES))), ["Beta Station"], "in progress")


@check("state", "finish", ref=".31")
def state_finish(ctx):
    """A film played to its end is watched once and has no resume point."""
    rk = ctx.movie("Gamma Ray")["ratingKey"]
    unwatch(ctx, rk)
    timeline(ctx, rk, "playing", NOMINAL - 30000)
    timeline(ctx, rk, "stopped", NOMINAL - 1000)
    it = item(ctx, rk)
    eq((it.get("viewCount"), it.get("viewOffset")), (1, None), "view count and offset")
    expect("Gamma Ray" not in titles(ctx.plex.items("/library/sections/%s/all?type=1&unwatched=1" % ctx.key(MOVIES))), "still listed unwatched")


@check("state", "scrobble", ref=".31")
def state_scrobble(ctx):
    """Marking watched and unwatched, a film and a whole show."""
    rk = ctx.movie("Alpha Dawn")["ratingKey"]
    ctx.plex.ok("GET", "/:/scrobble?" + q(key=rk, identifier=LIB))
    eq(item(ctx, rk).get("viewCount"), 1, "view count after scrobble")
    unwatch(ctx, rk)
    eq(item(ctx, rk).get("viewCount"), None, "view count after unscrobble")
    show = next(s for s in ctx.plex.items("/library/sections/%s/all?type=2" % ctx.key(TV)) if s["title"] == "Second Series")
    ctx.plex.ok("GET", "/:/scrobble?" + q(key=show["ratingKey"], identifier=LIB))
    s = item(ctx, show["ratingKey"])
    eq((s.get("viewedLeafCount"), s.get("leafCount")), (3, 3), "watched episodes of the show")
    eq([e.get("viewCount") for e in ctx.plex.items("/library/metadata/%s/allLeaves" % show["ratingKey"])], [1, 1, 1], "each episode")
    unwatch(ctx, show["ratingKey"])
    eq(item(ctx, show["ratingKey"]).get("viewedLeafCount"), 0, "watched episodes after unscrobble")


@check("state", "rating", ref=".31")
def state_rating(ctx):
    """A rating is kept, and a library filters and sorts on it."""
    rk = ctx.movie("The Zebra Crossing")["ratingKey"]
    ctx.plex.ok("PUT", "/:/rate?" + q(key=rk, identifier=LIB, rating=8))
    eq(item(ctx, rk).get("userRating"), 8.0, "userRating")
    eq(titles(ctx.plex.items("/library/sections/%s/all?type=1&userRating>>=5" % ctx.key(MOVIES))), ["The Zebra Crossing"], "rated above 5")


@check("state", "null-order", gap="a descending sort lists the items with no value first: SQLite sorts NULL below every value, "
       "PostgreSQL above, and the translator states the order of NULLs only in a GROUP BY statement")
def state_null_order(ctx):
    """Sorted by rating or by when it was last watched, descending, the
    items that have a value come first and the ones with none after them."""
    b = "/library/sections/%s/all?type=1&sort=" % ctx.key(MOVIES)
    eq(titles(ctx.plex.items(b + "userRating:desc"))[0], "The Zebra Crossing", "first by rating, the one film rated")
    watched = {"Beta Station", "Gamma Ray"}
    first = set(titles(ctx.plex.items(b + "lastViewedAt:desc"))[:2])
    expect(first <= watched | {"Alpha Dawn"}, "first by last viewed: %s, of which none was ever played" % sorted(first - watched))


@check("state", "history", ref=".31")
def state_history(ctx):
    """What was watched is in the history, newest first."""
    hist = ctx.plex.items("/status/sessions/history/all?sort=viewedAt:desc")
    expect("Gamma Ray" in titles(hist), "the film played to its end is not in the history: %s" % titles(hist)[:8])
    stamps = [h.get("viewedAt") for h in hist]
    eq(stamps, sorted(stamps, reverse=True), "history order")


@check("state", "next-episode", gap="On Deck never lists a show's next episode: max(viewed_at) is read back as a date (fixed on the unmerged branch upstream-compare-2026-11-26, 0997674)")
def state_next_episode(ctx):
    """After an episode is watched its show's next episode is on deck."""
    show = next(s for s in ctx.plex.items("/library/sections/%s/all?type=2" % ctx.key(TV)) if s["title"] == "Rig Show One")
    leaves = ctx.plex.items("/library/metadata/%s/allLeaves" % show["ratingKey"])
    unwatch(ctx, show["ratingKey"])
    ctx.plex.ok("GET", "/:/scrobble?" + q(key=leaves[0]["ratingKey"], identifier=LIB))
    deck = [(m.get("grandparentTitle"), m.get("parentIndex"), m.get("index")) for m in ctx.plex.items("/library/onDeck")]
    expect(("Rig Show One", 1, 2) in deck, "S01E02 is not on deck: %s" % deck)


@check("state", "streams", ref=".31")
def state_streams(ctx):
    """The audio and subtitle track a viewer picks is remembered."""
    def streams(title):
        m = item(ctx, ctx.movie(title)["ratingKey"])
        part = m["Media"][0]["Part"][0]
        return part["id"], part.get("Stream", [])
    part, ss = streams("Beta Station")
    jpn = next(s for s in ss if s["streamType"] == 2 and s.get("languageCode") == "jpn")
    ctx.plex.ok("PUT", "/library/parts/%s?" % part + q(audioStreamID=jpn["id"], allParts=1))
    eq([s.get("languageCode") for s in streams("Beta Station")[1] if s["streamType"] == 2 and s.get("selected")], ["jpn"], "selected audio")
    part, ss = streams("Gamma Ray")
    sub = next(s for s in ss if s["streamType"] == 3)
    ctx.plex.ok("PUT", "/library/parts/%s?" % part + q(subtitleStreamID=sub["id"], allParts=1))
    eq([s["id"] for s in streams("Gamma Ray")[1] if s["streamType"] == 3 and s.get("selected")], [sub["id"]], "selected subtitle")
    ctx.plex.ok("PUT", "/library/parts/%s?" % part + q(subtitleStreamID=0, allParts=1))
    eq([s["id"] for s in streams("Gamma Ray")[1] if s["streamType"] == 3 and s.get("selected")], [], "no subtitle selected")


@check("state", "auto-select", gap="a fresh server's first account has automatic audio and subtitle selection on: schema/seed_data.sql seeds "
       "accounts.auto_select_audio and auto_select_subtitle as 1 where Plex's own first start stores 't', which it reads as off; with the "
       "container's locale for a language (\"C.\") every audio track is foreign, so a subtitle is picked for every film that has one")
def state_auto_select(ctx):
    """A fresh server picks no track by itself: its first account's automatic
    audio and subtitle selection is off until someone turns it on, and a film
    nobody chose a subtitle for is shown with none."""
    acct = next(a for a in ctx.plex.get("/accounts").get("Account", []) if a["id"] == 1)
    eq((acct.get("autoSelectAudio") in (True, 1, "1"), int(acct.get("subtitleMode", 0))), (False, 0),
       "the first account's automatic audio selection and its subtitle mode")
    m = item(ctx, ctx.movie("Alpha Dawn")["ratingKey"])
    eq([s.get("displayTitle") for s in m["Media"][0]["Part"][0].get("Stream", []) if s["streamType"] == 3 and s.get("selected")], [],
       "the subtitle picked for a film nobody chose one for")


@check("state", "play", ref=".31 .59")
def state_play(ctx):
    """A film plays: the server sends the file it scanned, whole and by
    range, decides that a client able to play it gets it as it is, and
    serves its poster."""
    m = item(ctx, ctx.movie("Alpha Dawn")["ratingKey"])
    part = m["Media"][0]["Part"][0]
    with open(fixtures.movie_path(ctx.media, "Alpha Dawn"), "rb") as f:
        data = f.read()
    status, body = ctx.plex.fetch(part["key"])
    eq((status, len(body), body == data), (200, len(data), True), "the whole file")
    status, body = ctx.plex.fetch(part["key"], headers={"Range": "bytes=100-1123"})
    eq((status, body == data[100:1124]), (206, True), "a range of it")
    d = ctx.plex.get("/video/:/transcode/universal/decision?" + q(path="/library/metadata/%s" % m["ratingKey"], mediaIndex=0, partIndex=0,
                                                                   protocol="http", directPlay=1, directStream=1, videoQuality=100,
                                                                   maxVideoBitrate=20000, session="pgpe2e-play", hasMDE=1, subtitles="none"),
                     headers={"X-Plex-Platform": "Chrome"})  # a client PMS has a profile for: without one it answers 400
    # subtitles=none: a client that draws none. Without it a subtitle the server picked by itself (state.auto-select) makes the request a 400
    eq((d.get("mdeDecisionCode"), [x["Media"][0]["Part"][0].get("decision") for x in d.get("Metadata", [])]), (1000, ["directplay"]), "the decision")
    expect(m.get("thumb"), "the film has no poster")
    status, body = ctx.plex.fetch(m["thumb"])
    eq((status, body[:2]), (200, b"\xff\xd8"), "the poster, a JPEG")
    status, body = ctx.plex.fetch("/photo/:/transcode?" + q(url=m["thumb"], width=120, height=180, minSize=1))
    eq((status, body[:2]), (200, b"\xff\xd8"), "the poster resized")


@check("state", "statistics", ref=".58", needs=("pg",))
def state_statistics(ctx):
    """A playback statistics bucket is stored as Plex opens it, empty, and
    then updated in place. (Plex records statistics only on a claimed server
    with a Plex Pass, so this holds the database's half: no trigger drops the
    empty row.)"""
    eq(rig.pg_scalar("select count(*) from pg_trigger where tgname = 'statistics_media_reject_empty'"), "0", "the reject-empty trigger")
    rows = rig.pg_role("""
        BEGIN;
        INSERT INTO plex.statistics_media (account_id, device_id, timespan, at, metadata_type, count, duration) VALUES (1, 1, 4, 1, 1, 0, 0);
        UPDATE plex.statistics_media SET count = 1, duration = 5 WHERE account_id = 1 AND device_id = 1 AND at = 1;
        SELECT count, duration FROM plex.statistics_media WHERE account_id = 1 AND device_id = 1 AND at = 1;
        ROLLBACK;""")
    eq(rows[-1], ["1", "5"], "an empty bucket, then its update")


# ================================================================ edit
def edit_url(ctx, section, kind, rk):
    return "/library/sections/%s/all?type=%d&id=%s&" % (ctx.key(section), kind, rk)


def tag_names(it, kind):
    return sorted(t["tag"] for t in it.get(kind, []))


@check("edit", "fields", ref=".31")
def edit_fields(ctx):
    """An item's fields take what an editor types: quotes, a backslash, a
    percent sign, an underscore, accents and an emoji, read back as written
    and found by search."""
    m = ctx.movie("O'Brien's Law")
    rk, e = m["ratingKey"], edit_url(ctx, MOVIES, 1, m["ratingKey"])
    title = "E2E Title \u00e9\u00e8 'quoted' \"double\" 100% _x_"
    summary = "A summary with 'quotes', a backslash \\ and an emoji \U0001F600."
    try:
        ctx.plex.ok("PUT", e + q(**{"title.value": title, "title.locked": 1, "summary.value": summary, "summary.locked": 1}))
        ctx.plex.ok("PUT", e + q(**{"titleSort.value": "Zzz E2E", "titleSort.locked": 1, "contentRating.value": "PG", "studio.value": "E2E Studio",
                                    "originallyAvailableAt.value": "2015-03-31", "tagline.value": "a tagline"}))
        it = item(ctx, rk)
        eq((it["title"], it["summary"]), (title, summary), "title and summary")
        eq((it.get("titleSort"), it.get("contentRating"), it.get("studio"), it.get("originallyAvailableAt"), it.get("tagline")),
           ("Zzz E2E", "PG", "E2E Studio", "2015-03-31", "a tagline"), "the other fields")
        eq(titles(ctx.movies())[-1], title, "last by title, under its new sort title")
        eq(search(ctx, "e2e title", "movie"), [title], "search for the new title")
        eq(search(ctx, "o'brien", "movie"), [], "search for the old title")
        eq(titles(ctx.plex.items("/library/sections/%s/all?type=1&contentRating=PG" % ctx.key(MOVIES))), [title], "filter by content rating")
        eq(titles(ctx.plex.items("/library/sections/%s/all?type=1&studio=E2E%%20Studio" % ctx.key(MOVIES))), [title], "filter by studio")
    finally:
        ctx.plex.ok("PUT", e + q(**{"title.value": "O'Brien's Law", "title.locked": 0, "titleSort.value": "O'Brien's Law", "titleSort.locked": 0,
                                    "summary.locked": 0}))
    eq(titles(ctx.movies()), fixtures.MOVIES_BY_TITLE_SORT, "titles restored")
    eq(search(ctx, "o'brien", "movie"), ["O'Brien's Law"], "search for the title restored")


GENRE_FILMS = ["Alpha Dawn", "Beta Station", "Gamma Ray"]


@check("edit", "tags", ref=".31")
def edit_tags(ctx):
    """Genres, a label, a director and a country are added and removed, and
    a library lists and filters by them."""
    k = ctx.key(MOVIES)
    for t in GENRE_FILMS:
        m = ctx.movie(t)
        ctx.plex.ok("PUT", edit_url(ctx, MOVIES, 1, m["ratingKey"]) + q(**{"genre[0].tag.tag": "E2E Genre", "genre[1].tag.tag": "E2E O'Genre"}))
    m = ctx.movie("Alpha Dawn")
    e = edit_url(ctx, MOVIES, 1, m["ratingKey"])
    ctx.plex.ok("PUT", e + q(**{"label[0].tag.tag": "e2e-label", "director[0].tag.tag": "E2E Director", "country[0].tag.tag": "E2Eland"}))
    it = item(ctx, m["ratingKey"])
    eq((tag_names(it, "Genre"), tag_names(it, "Label"), tag_names(it, "Director"), tag_names(it, "Country")),
       (["E2E Genre", "E2E O'Genre"], ["E2e-label"], ["E2E Director"], ["E2Eland"]), "tags of Alpha Dawn (Plex capitalizes a label)")
    genres = {d["title"]: d["key"] for d in ctx.plex.get("/library/sections/%s/genre" % k).get("Directory", [])}
    eq(sorted(genres), ["E2E Genre", "E2E O'Genre"], "the library's genres")
    b = "/library/sections/%s/all?type=1&sort=titleSort&" % k
    eq(titles(ctx.plex.items(b + q(genre=genres["E2E Genre"]))), GENRE_FILMS, "filter by genre id")
    eq(titles(ctx.plex.items(b + q(genre="E2E O'Genre"))), GENRE_FILMS, "filter by genre name, with an apostrophe")
    eq(titles(ctx.plex.items(b + q(label="e2e-label"))), ["Alpha Dawn"], "filter by label")
    eq(titles(ctx.plex.items(b + "genre!=" + urllib.parse.quote(genres["E2E Genre"]))),
       [t for t in fixtures.MOVIES_BY_TITLE_SORT if t not in GENRE_FILMS], "filter by genre is not")
    eq(titles(ctx.plex.items(b + "label!=e2e-label")), [t for t in fixtures.MOVIES_BY_TITLE_SORT if t != "Alpha Dawn"], "filter by label is not")
    ctx.plex.ok("PUT", e + q(**{"label[].tag.tag-": "e2e-label", "director[].tag.tag-": "E2E Director"}))
    it = item(ctx, m["ratingKey"])
    eq((tag_names(it, "Label"), tag_names(it, "Director"), tag_names(it, "Genre")), ([], [], ["E2E Genre", "E2E O'Genre"]), "tags after the removal")
    eq(titles(ctx.plex.items(b + q(label="e2e-label"))), [], "filter by the removed label")


@check("edit", "show", ref=".31")
def edit_show(ctx):
    """A show's own fields and its settings."""
    show = next(s for s in ctx.plex.items("/library/sections/%s/all?type=2" % ctx.key(TV)) if s["title"] == "Second Series")
    rk = show["ratingKey"]
    ctx.plex.ok("PUT", edit_url(ctx, TV, 2, rk) + q(**{"summary.value": "An edited show.", "summary.locked": 1, "genre[0].tag.tag": "E2E Show Genre"}))
    def pref(name):
        it = ctx.plex.items("/library/metadata/%s?includePreferences=1" % rk)[0]
        return next(p_["value"] for p_ in it["Preferences"]["Setting"] if p_["id"] == name)
    for value in ("1", "-1"):
        ctx.plex.ok("PUT", "/library/metadata/%s/prefs?" % rk + q(episodeSort=value))
        eq(pref("episodeSort"), value, "the show's episode order setting")
    it = ctx.plex.items("/library/metadata/%s?includePreferences=1" % rk)[0]
    eq((it["summary"], tag_names(it, "Genre")), ("An edited show.", ["E2E Show Genre"]), "the show after its edit")


def delete_named(ctx, listing, base, prefix):
    for it in ctx.plex.items(listing):
        if it.get("title", "").startswith(prefix):
            ctx.plex.ok("DELETE", "%s/%s" % (base, it["ratingKey"]), statuses=(200, 204))


@check("edit", "playlist", ref=".31 .40")
def edit_playlist(ctx):
    """A playlist is made, added to, reordered, cut and renamed; a smart one
    lists what its filter names; a play queue is built from each."""
    delete_named(ctx, "/playlists", "/playlists", "E2E ")
    by = {m["title"]: m["ratingKey"] for m in ctx.movies()}
    ep = ctx.plex.items("/library/sections/%s/all?type=4" % ctx.key(TV))[0]
    first = ["100% Wolf Moon", "alpha centauri", "Alpha Dawn", "Beta Station"]
    pl = ctx.plex.ok("POST", "/playlists?" + q(type="video", title="E2E Playlist", smart=0,
                                              uri=ctx.uri("/library/metadata/" + ",".join(by[t] for t in first))))["Metadata"][0]["ratingKey"]
    items = ctx.plex.items("/playlists/%s/items" % pl)
    eq(titles(items), first, "the playlist as made")
    ctx.plex.ok("PUT", "/playlists/%s/items?" % pl + q(uri=ctx.uri("/library/metadata/%s,%s" % (by["Gamma Ray"], ep["ratingKey"]))))
    ctx.plex.ok("PUT", "/playlists/%s/items/%s/move?after=%s" % (pl, items[0]["playlistItemID"], items[2]["playlistItemID"]))
    ctx.plex.ok("DELETE", "/playlists/%s/items/%s" % (pl, items[1]["playlistItemID"]))
    ctx.plex.ok("PUT", "/playlists/%s?" % pl + q(title="E2E Playlist Renamed", summary="a summary with a 'quote'"))
    eq(titles(ctx.plex.items("/playlists/%s/items" % pl)), ["Alpha Dawn", "100% Wolf Moon", "Beta Station", "Gamma Ray", ep["title"]],
       "the playlist after an add, a move and a removal")
    got = ctx.plex.items("/playlists/%s" % pl)[0]
    eq((got["title"], got["summary"], got["leafCount"]), ("E2E Playlist Renamed", "a summary with a 'quote'", 5), "the playlist's own row")
    pq = ctx.plex.ok("POST", "/playQueues?" + q(type="video", playlistID=pl, shuffle=0, repeat=0, continuous=0, own=1))
    eq(pq.get("playQueueTotalCount"), 5, "a play queue from the playlist")
    ctx.plex.get("/playQueues/%s" % pq["playQueueID"])
    ctx.plex.ok("PUT", "/playQueues/%s/shuffle" % pq["playQueueID"])
    ctx.plex.ok("PUT", "/playQueues/%s/unshuffle" % pq["playQueueID"])
    one = ctx.plex.ok("POST", "/playQueues?" + q(type="video", uri=ctx.uri("/library/metadata/" + by["Beta Station"]), shuffle=0, repeat=0, continuous=1, own=1))
    expect(one.get("playQueueID"), "no play queue from one item")
    smart = ctx.plex.ok("POST", "/playlists?" + q(type="video", title="E2E Smart Playlist", smart=1,
                                                 uri=ctx.uri("/library/sections/%s/all?type=1&sort=titleSort&year>>=2012" % ctx.key(MOVIES))))["Metadata"][0]["ratingKey"]
    year = {t: y for t, y, _, _ in fixtures.MOVIES}
    eq(titles(ctx.plex.items("/playlists/%s/items" % smart)), [t for t in fixtures.MOVIES_BY_TITLE_SORT if year[t] > 2012], "the smart playlist's items")
    tracks = ctx.plex.items("/library/sections/%s/all?type=10&sort=titleSort" % ctx.key(MUSIC))[:3]
    audio = ctx.plex.ok("POST", "/playlists?" + q(type="audio", title="E2E Audio Playlist", smart=0,
                                                 uri=ctx.uri("/library/metadata/" + ",".join(t["ratingKey"] for t in tracks))))["Metadata"][0]["ratingKey"]
    eq(titles(ctx.plex.items("/playlists/%s/items" % audio)), titles(tracks), "an audio playlist")
    eq(sorted(p["title"] for p in ctx.plex.items("/playlists") if p["title"].startswith("E2E ")),
       ["E2E Audio Playlist", "E2E Playlist Renamed", "E2E Smart Playlist"], "the playlists")
    ctx.plex.ok("DELETE", "/playlists/%s" % audio, statuses=(200, 204))
    expect("E2E Audio Playlist" not in titles(ctx.plex.items("/playlists")), "a deleted playlist is still listed")


def collections(ctx):
    return {c["title"]: c for c in ctx.plex.items("/library/sections/%s/collections" % ctx.key(MOVIES))}


@check("edit", "collection", ref=".31 .34")
def edit_collection(ctx):
    """A collection is made, added to, reordered, cut and renamed."""
    k = ctx.key(MOVIES)
    delete_named(ctx, "/library/sections/%s/collections" % k, "/library/collections", "E2E ")
    by = {m["title"]: m["ratingKey"] for m in ctx.movies()}
    col = ctx.plex.ok("POST", "/library/collections?" + q(type=1, title="E2E Collection", smart=0, sectionId=k,
                                                         uri=ctx.uri("/library/metadata/" + ",".join(by[t] for t in GENRE_FILMS))))["Metadata"][0]["ratingKey"]
    eq(sorted(titles(ctx.plex.items("/library/collections/%s/children" % col))), GENRE_FILMS, "the collection as made")
    ctx.plex.ok("PUT", "/library/collections/%s/items?" % col + q(uri=ctx.uri("/library/metadata/" + by["alpha centauri"])))
    ctx.plex.ok("PUT", "/library/collections/%s/prefs?" % col + q(collectionSort=2))  # custom order
    ctx.plex.ok("PUT", "/library/collections/%s/items/%s/move?after=%s" % (col, by["Alpha Dawn"], by["Gamma Ray"]))
    ctx.plex.ok("DELETE", "/library/collections/%s/items/%s" % (col, by["alpha centauri"]))
    ctx.plex.ok("PUT", "/library/sections/%s/all?type=18&id=%s&" % (k, col) + q(**{"summary.value": "a collection's summary", "titleSort.value": "!e2e"}))
    eq(titles(ctx.plex.items("/library/collections/%s/children" % col)), ["Beta Station", "Gamma Ray", "Alpha Dawn"], "the collection in its custom order")
    got = ctx.plex.items("/library/collections/%s" % col)[0]
    eq((got["title"], got["summary"], got["childCount"]), ("E2E Collection", "a collection's summary", 3), "the collection's own row")
    eq(tag_names(item(ctx, by["Beta Station"]), "Collection"), ["E2E Collection"], "the collection named on its item")
    eq(titles(ctx.plex.items("/library/sections/%s/all?type=1&sort=titleSort&" % k + q(collection="E2E Collection"))), GENRE_FILMS, "filter by collection")
    # A rename, on a collection of its own: a collection's name is a tag, and
    # Plex refuses a name an earlier run left behind (409).
    stamp = time.strftime("%H%M%S")
    tmp = ctx.plex.ok("POST", "/library/collections?" + q(type=1, title="E2E Temp " + stamp, smart=0, sectionId=k,
                                                         uri=ctx.uri("/library/metadata/" + by["100% Wolf Moon"])))["Metadata"][0]["ratingKey"]
    ctx.plex.ok("PUT", "/library/sections/%s/all?type=18&id=%s&" % (k, tmp) + q(**{"title.value": "E2E Renamed " + stamp}))
    expect("E2E Renamed " + stamp in collections(ctx), "the renamed collection is not listed: %s" % sorted(collections(ctx)))
    ctx.plex.ok("DELETE", "/library/collections/%s" % tmp, statuses=(200, 204))
    expect("E2E Renamed " + stamp not in collections(ctx), "a deleted collection is still listed")


@check("edit", "smart-collection", ref=".57")
def edit_smart_collection(ctx):
    """A smart collection keeps the server:// address it was made with and
    lists what that names. Rewritten to library:// on the way out, as the
    shim once did, PMS refuses it at every start and an edit saves it."""
    k = ctx.key(MOVIES)
    for c in collections(ctx).values():
        if c["title"] == "E2E Smart":
            ctx.plex.ok("DELETE", "/library/collections/%s" % c["ratingKey"], statuses=(200, 204))
    uri = ctx.uri("/library/sections/%s/all?type=1&sort=titleSort&year>>=2012" % k)
    made = ctx.plex.ok("POST", "/library/collections?" + q(type=1, title="E2E Smart", smart=1, sectionId=k, uri=uri))["Metadata"][0]
    year = {t: y for t, y, _, _ in fixtures.MOVIES}
    want = [t for t in fixtures.MOVIES_BY_TITLE_SORT if year[t] > 2012]
    got = ctx.plex.items("/library/collections/%s" % made["ratingKey"])[0]
    eq((got.get("content"), got.get("smart"), got.get("childCount")), (uri, "1", len(want)), "the smart collection's address, kind and size")
    eq(titles(ctx.plex.items("/library/collections/%s/children" % made["ratingKey"])), want, "what the smart collection lists")
    # A film that comes to match is listed without the collection being touched.
    m = ctx.movie("Gamma Ray")
    e = edit_url(ctx, MOVIES, 1, m["ratingKey"])
    try:
        ctx.plex.ok("PUT", e + q(**{"year.value": 2024}))
        expect("Gamma Ray" in titles(ctx.plex.items("/library/collections/%s/children" % made["ratingKey"])), "a film that now matches is not listed")
    finally:
        ctx.plex.ok("PUT", e + q(**{"year.value": year["Gamma Ray"]}))
    eq(titles(ctx.plex.items("/library/collections/%s/children" % made["ratingKey"])), want, "what the smart collection lists again")


@check("edit", "collection-modes", ref=".60")
def edit_collection_modes(ctx):
    """A library lists its collections among its items, each by its mode:
    hidden, shown in place of its items, or shown beside them. A smart
    collection never hides its items, which is Plex's own rule."""
    k = ctx.key(MOVIES)
    cols = collections(ctx)
    expect("E2E Collection" in cols and "E2E Smart" in cols, "the collections the earlier checks made are not there: %s" % sorted(cols))
    plain, smart = cols["E2E Collection"]["ratingKey"], cols["E2E Smart"]["ratingKey"]

    def listing():
        got = ctx.plex.items("/library/sections/%s/all?type=1&includeCollections=1&sort=titleSort" % k)
        return [("[%s]" % m["title"]) if m.get("type") == "collection" else m["title"] for m in got]
    films = fixtures.MOVIES_BY_TITLE_SORT
    both = sorted(films + ["[E2E Collection]", "[E2E Smart]"], key=lambda t: films.index(t) if t in films else -1)
    want = {
        0: films,                                                                       # hide the collection
        1: [t for t in films if t not in GENRE_FILMS] + ["[E2E Collection]", "[E2E Smart]"],  # show it, hide its items
        2: films + ["[E2E Collection]", "[E2E Smart]"],                                  # show it and its items
        -1: films + ["[E2E Collection]", "[E2E Smart]"],                                 # as the library says, which is 2
    }
    del both
    for mode in (0, 1, 2, -1, 1):
        for c in (plain, smart):
            ctx.plex.ok("PUT", "/library/collections/%s/prefs?" % c + q(collectionMode=mode))
        eq(sorted(listing()), sorted(want[mode]), "the library's listing with both collections in mode %d" % mode)
    # Left in mode 1: the plain collection stands in the library in place of its three films.
    eq(titles(ctx.movies()), films, "the library's own listing, which asks for no collections")


@check("edit", "prefs", ref=".39")
def edit_prefs(ctx):
    """A server setting and a library's settings are written and read back."""
    try:
        ctx.plex.ok("PUT", "/:/prefs?" + q(FriendlyName="pgpe2e renamed"))
        eq(ctx.plex.get("/").get("friendlyName"), "pgpe2e renamed", "friendlyName")
    finally:
        ctx.plex.ok("PUT", "/:/prefs?" + q(FriendlyName="pgpe2e"))
    k = ctx.key(MOVIES)
    ctx.plex.ok("PUT", "/library/sections/%s?" % k + q(agent="tv.plex.agents.none", name=MOVIES, **{"prefs[enableCinemaTrailers]": 0}), statuses=(200, 201))
    eq(ctx.sections()[MOVIES]["title"], MOVIES, "the library after its settings were saved")
    status, _, text = ctx.plex.call("GET", "/hubs/sections/%s/manage" % k)
    expect(status < 500, "GET /hubs/sections/%s/manage answered %s" % (k, status))


# ================================================================ livetv
TUNER_URL = "http://tuner/hdhr/x1"
LINEUP = "lineup://tv.plex.providers.epg.xmltv/" + TUNER_URL + "/xmltv.xml#e2e"
SHOWS_AIRED = [t for kind, t, _ in fixtures.AIRS_AS if kind == "episode"]


def dvr(ctx):
    """The suite's DVR as /livetv/dvrs lists it, or None."""
    for d in ctx.plex.get("/livetv/dvrs").get("Dvr", []):
        if d.get("lineup") == LINEUP:
            return d
    return None


def need_dvr(ctx):
    d = dvr(ctx)
    expect(d, "there is no DVR: livetv.dvr makes it")
    return d


def epg(ctx):
    return "/" + need_dvr(ctx)["epgIdentifier"]


def guide_schema(ctx):
    return "epg_" + need_dvr(ctx)["uuid"].replace("-", "").lower()


def guide_requests(ctx):
    """What the shim asked the manager's stand-in, and what it was answered:
    guides.py's log, one line a request."""
    code, out, _ = rig.plex_exec('cat "%s" 2>/dev/null; true' % rig.GUIDE_LOG, check=False)
    return [line for line in out.splitlines() if " -> " in line]


def load_guide(ctx, start, marker=""):
    """Writes the guide that begins at `start` where the tuner serves it and
    has PMS load it whole. Returns the seconds the load took."""
    d = need_dvr(ctx)
    fixtures.make_tuner(ctx.tuner, start, marker=marker)
    # Never while a load runs: a reload asked for during one costs the DVR.
    ctx.plex.wait_idle("before a guide reload", 900)
    before = d.get("refreshedAt", 0)
    t0 = time.time()
    ctx.plex.ok("POST", "/livetv/dvrs/%s/reloadGuide" % d["key"])
    until(lambda: (dvr(ctx) or {}).get("refreshedAt", 0) > before, limit=900, every=2, what="the guide reloaded")
    ctx.plex.wait_idle("the guide reload", 900)
    return time.time() - t0


def scheduled(ctx, kind=None):
    """Every airing of the guide the tuner serves: (channel, beginsAt,
    endsAt, type, the title it is listed under, an episode's own title)."""
    out = set()
    for ch, begins, ends, prog, n in fixtures.schedule(fixtures.tuner_start(ctx.tuner)):
        typ, title, sub = fixtures.AIRS_AS[prog]
        if kind in (None, typ):
            out.add((ch, begins, ends, typ, title % n if "%d" in title else title, sub % n if sub else None))
    return out


def aired(items):
    """The same of what a guide route answered, and how many airings it
    listed: more than the set holds when one is listed twice."""
    out, n = set(), 0
    for it in items:
        for m in it.get("Media", []):
            n += 1
            out.add((m["channelIdentifier"], m["beginsAt"], m["endsAt"], it["type"], it.get("grandparentTitle") or it["title"],
                     it["title"] if it.get("grandparentTitle") else None))
    return out, n


def live(airings, at, margin=120):
    """Those that end later than `margin` seconds after `at`. PMS drops an
    airing that has ended when it loads a guide and purges the others every
    five minutes, so one that has ended, or is about to, may be listed or
    not."""
    return {a for a in airings if a[2] > at + margin}


def same(got, want, what):
    if got != want:
        raise AssertionError("%s: %d missing, %d not expected: missing %s; not expected %s"
                             % (what, len(want - got), len(got - want), sorted(want - got)[:3], sorted(got - want)[:3]))


def settle(ctx):
    """Waits out the end of an hour of the guide. At the moment one airing
    ends and the next begins "on now" is two answers, and the What's On Now
    hub lists nothing in an airing's last minute: stock 1.43.5 and 1.43.6
    both emptied it 58 s before the hour and filled it on the hour."""
    into = (time.time() - fixtures.tuner_start(ctx.tuner)) % 3600
    if into > 3600 - 75:
        time.sleep(3600 - into + 8)
    elif into < 8:
        time.sleep(8 - into)


@check("livetv", "dvr", ref=".35 .45", critical="group")
def livetv_dvr(ctx):
    """A tuner is registered, a DVR is made on an XMLTV guide and its
    channels are mapped; PMS loads the guide and lists the DVR, its channels
    and its guide as a provider."""
    start = fixtures.guide_start()
    fixtures.make_tuner(ctx.tuner, start)
    if dvr(ctx):
        ctx.keep["load_seconds"] = load_guide(ctx, start)
    else:
        ctx.plex.ok("POST", "/media/grabbers/devices/discover?" + q(uri=TUNER_URL))
        dev = ctx.plex.ok("POST", "/media/grabbers/devices?" + q(uri=TUNER_URL)).get("Device", [])
        expect(dev and dev[0].get("deviceId") == fixtures.DEVICE_ID, "the tuner was not registered: %s" % dev)
        made = ctx.plex.ok("POST", "/livetv/dvrs?" + q(language="eng", device=dev[0]["uuid"], lineup=LINEUP), timeout=300).get("Dvr", [])
        expect(made, "no DVR was made")
        suggested = ctx.plex.get("/livetv/epg/channelmap?" + q(device=dev[0]["uuid"], lineup=LINEUP)).get("ChannelMapping", [])
        eq(sorted(m["channelKey"] for m in suggested), fixtures.CHANNELS, "the channel map PMS suggests")
        params = [("channelsEnabled", ",".join(fixtures.CHANNELS))]
        for c in fixtures.CHANNELS:
            params += [("channelMappingByKey[%s]" % c, c), ("channelMapping[%s]" % c, c)]
        t0 = time.time()
        ctx.plex.ok("PUT", "/media/grabbers/devices/%s/channelmap?" % dev[0]["key"] + qs(params))
        until(lambda: (dvr(ctx) or {}).get("refreshedAt"), limit=900, every=2, what="the first guide load")
        ctx.plex.wait_idle("the first guide load", 900)
        ctx.keep["load_seconds"] = time.time() - t0
    d = need_dvr(ctx)
    eq(sorted((m["channelKey"], m.get("enabled")) for m in d["Device"][0].get("ChannelMapping", [])),
       [(c, "1") for c in fixtures.CHANNELS], "the DVR's channels")
    providers = [p.get("identifier") for p in ctx.plex.get("/media/providers").get("MediaProvider", [])]
    expect(d["epgIdentifier"] in providers, "the guide is not a provider: %s" % providers)
    eq([c["title"] for c in ctx.plex.get(epg(ctx) + "/lineups/dvr/channels").get("Channel", [])],
       ["E2E " + c for c in fixtures.CHANNELS], "the guide's channels")
    eq(ctx.plex.get("/livetv/sessions").get("size"), 0, "live sessions")


def whole_grid(ctx):
    e = epg(ctx)
    films, n1 = aired(ctx.plex.items(e + "/grid?type=1&sort=beginsAt"))
    episodes, n4 = aired(ctx.plex.items(e + "/grid?type=4&sort=beginsAt"))
    return films | episodes, n1 + n4


@check("livetv", "grid", ref=".35 .36 .49")
def livetv_grid(ctx):
    """The guide lists every airing that has not ended, once: all of them, a
    page, the hour ahead, and a channel's day."""
    e = epg(ctx)
    at = time.time()
    got, n = whole_grid(ctx)
    same(live(got, at), live(scheduled(ctx), at), "the whole grid")
    eq(n, len(got), "airings listed, against airings that differ")
    page = ctx.plex.get(e + "/grid?type=4&sort=beginsAt&X-Plex-Container-Start=0&X-Plex-Container-Size=10")
    begins = [it["Media"][0]["beginsAt"] for it in page.get("Metadata", [])]
    eq((len(begins), begins == sorted(begins)), (10, True), "a page of ten, in the order they air")
    a, b = int(at) + 300, int(at) + 3900
    for kind, t in (("movie", 1), ("episode", 4)):
        got, _ = aired(ctx.plex.items(e + "/grid?type=%d&endsAt>=%d&beginsAt<=%d" % (t, a, b)))
        same(got, {x for x in scheduled(ctx, kind) if x[2] >= a and x[1] <= b}, "%ss in the hour ahead" % kind)
    for day in (int(at) - int(at) % 86400, int(at) - int(at) % 86400 + 86400):
        got, _ = aired(ctx.plex.items(e + "/grid?channelGridKey=%s&date=%s" % (fixtures.CHANNELS[0], time.strftime("%Y-%m-%d", time.gmtime(day)))))
        want = {x for x in scheduled(ctx) if x[0] == fixtures.CHANNELS[0] and x[2] > day and x[1] < day + 86400}
        same(live(got, at), live(want, at), "a channel's day (%s)" % time.strftime("%Y-%m-%d", time.gmtime(day)))


@check("livetv", "whats-on", ref=".37")
def livetv_whats_on(ctx):
    """What's On: the hubs PMS builds for the guide's first page, and what
    each channel is showing now."""
    e = epg(ctx)
    settle(ctx)
    at = time.time()
    now = {x for x in scheduled(ctx) if x[1] <= at < x[2]}
    hubs = {h["title"]: h for h in ctx.plex.get(e + "/hubs/discover").get("Hub", [])}
    expect("What's On Now" in hubs, "no What's On Now hub: %s" % sorted(hubs))
    eq(sorted(it.get("grandparentTitle") or it["title"] for it in hubs["What's On Now"].get("Metadata", [])),
       sorted(x[4] for x in now), "What's On Now")
    got, _ = aired(ctx.plex.items(e + "/grid?beginsAt<=%d&endsAt>=%d" % (at, at)))
    same(got, now, "on now, by the grid")
    expect(ctx.plex.get(e + "/hubs/discover?promoted=1").get("Hub"), "no promoted hub")


@check("livetv", "library", ref=".35 .47 .48")
def livetv_library(ctx):
    """The guide browses as a library does: its sections, its shows (one
    with an apostrophe in its title, one outside ASCII), a show's page and an
    airing's."""
    e = epg(ctx)
    eq([d["title"] for d in ctx.plex.get(e + "/sections").get("Directory", [])], ["Movies", "Shows"], "the guide's sections")
    shows = ctx.plex.items(e + "/sections/2/all?type=2&sort=titleSort")
    eq(titles(shows), SHOWS_AIRED, "the guide's shows, by title")
    films = set(titles(ctx.plex.items(e + "/sections/1/all?type=1")))
    at = time.time()
    want = {x[4] for x in live(scheduled(ctx, "movie"), at)}
    expect(want <= films <= {x[4] for x in scheduled(ctx, "movie")}, "the guide's films: %d listed, %d not ended" % (len(films), len(want)))
    genres = {d["title"] for d in ctx.plex.get(e + "/sections/1/genre").get("Directory", [])}
    expect({"Comedy", "Movie", "Sports"} <= genres, "the films' genres: %s" % sorted(genres))
    for it in ctx.plex.items(e + "/grid?type=4&sort=beginsAt"):
        if it["grandparentTitle"] == SHOWS_AIRED[0]:
            break
    page = ctx.plex.items(it["key"])
    eq((page[0]["title"], page[0]["grandparentTitle"]), (it["title"], SHOWS_AIRED[0]), "an airing's page")
    show = ctx.plex.items(it["grandparentKey"])
    eq((show[0]["type"], show[0]["title"]), ("show", SHOWS_AIRED[0]), "its show's page")
    kids = ctx.plex.items(it["grandparentKey"] + "/children")
    expect(kids, "the show lists no season")


@check("livetv", "search", ref=".33 .44 .48")
def livetv_search(ctx):
    """The guide is searched: a word, a title with an apostrophe, a word
    many films share."""
    e = epg(ctx)

    def hub(term):
        return {h["title"]: titles(h.get("Metadata", [])) for h in ctx.plex.get(e + "/hubs/search?" + q(query=term, limit=10)).get("Hub", []) if h.get("size")}
    eq(hub("soup").get("Shows"), ["Element Soup"], "search for soup")
    eq(hub("america's").get("Shows"), [SHOWS_AIRED[0]], "search for america's")
    eq(hub("funniest").get("Shows"), [SHOWS_AIRED[0]], "search for funniest")
    found = hub("typical").get("Movies", [])
    eq((len(found), all(t.startswith("Movie Typical") for t in found)), (10, True), "search for typical: %s" % found)
    eq(len(ctx.plex.get(e + "/search?type=2&" + q(query="america's")).get("SearchResult", [])), 1, "the show search")


def guide_fds(ctx):
    """The files of the guide the server process holds open: how many
    descriptors on the guide's database, and how many on a file that is gone."""
    uuid = need_dvr(ctx)["uuid"]
    code, out, _ = rig.plex_exec("pid=$(pgrep -o -x 'Plex Media Serv') && ls -l /proc/$pid/fd", user="plex", check=False)
    links = [line.split(" -> ", 1)[1] for line in out.splitlines() if " -> " in line and uuid in line]
    return {"database": sum(1 for x in links if x.endswith(".db")), "gone": sum(1 for x in links if "(deleted)" in x)}


@check("livetv", "reload", ref=".35 .41 .45")
def livetv_reload(ctx):
    """A guide loaded again takes the old one's place whole: what changed in
    the source is what PMS answers, no airing is listed twice, and PMS keeps
    no file of the guide it replaced open."""
    e = epg(ctx)
    start = fixtures.tuner_start(ctx.tuner)
    asked = len(guide_requests(ctx)) if not ctx.stock else 0
    held = []
    for marker in ("second", "third"):
        ctx.keep["load_seconds"] = load_guide(ctx, start, marker)
        at = time.time()
        said = {it.get("summary") for it in ctx.plex.items(e + "/grid?type=4&sort=beginsAt") if it["grandparentTitle"] == SHOWS_AIRED[0]}
        eq(said, {"Clips. " + marker}, "the description the reload brought")
        got, n = whole_grid(ctx)
        same(live(got, at), live(scheduled(ctx), at), "the grid after the reload")
        eq(n, len(got), "airings listed, against airings that differ")
        held.append(guide_fds(ctx))
    eq([h["gone"] for h in held], [0, 0], "descriptors on a guide file that was replaced")
    expect(0 < held[1]["database"] <= held[0]["database"] + 2, "descriptors on the guide's database, a reload apart: %s" % held)
    if not ctx.stock:
        answers = [line.split(" -> ", 1)[1].split()[0] for line in guide_requests(ctx)[asked:] if " swap " in line]
        eq(answers, ["ok", "ok"], "what the manager's stand-in answered the two swaps")
        eq(rig.pg_scalar("select count(*) from pg_namespace where nspname = '%s_old'" % guide_schema(ctx)), "1", "the guide before the last, kept")


@check("livetv", "in-postgres", ref=".35 .45", needs=("pg",))
def livetv_in_postgres(ctx):
    """The guide PMS serves is the schema epg_<DVR uuid> in the library's
    database: a row changed there changes what PMS answers."""
    e, schema = epg(ctx), guide_schema(ctx)
    eq(rig.pg_scalar("select count(*) from pg_namespace where nspname = '%s'" % schema), "1", "the guide's schema")
    got, n = whole_grid(ctx)
    eq(int(rig.pg_scalar("select count(*) from %s.media_items" % schema)), n, "airings in the schema, against airings PMS lists")
    change = "update %s.metadata_items set title = '%%s' where metadata_type = 2 and title = '%%s'" % schema
    rig.pg_admin(change % ("E2E From PostgreSQL", "Element Soup"))
    try:
        shows = titles(ctx.plex.items(e + "/sections/2/all?type=2"))
    finally:
        rig.pg_admin(change % ("Element Soup", "E2E From PostgreSQL"))
    expect("E2E From PostgreSQL" in shows and "Element Soup" not in shows, "PMS did not answer from the schema: %s" % shows)


@check("livetv", "no-timeout", ref=".46 .51 .56", needs=("pg",))
def livetv_no_timeout(ctx):
    """A guide's own connections run with no statement timeout: set to none
    once when each is opened and never again, where a library connection is
    given its five minutes before every read."""
    on_guide, set_on_guide, set_on_library, guides = {}, [], 0, set()
    for at, pid, user, app, sql in rig.pg_statements(rig.pg_log()):
        low = sql.lower()
        if user != "plex" or app == "psql":
            continue
        if low.startswith("set search_path"):
            on_guide[pid] = "epg_" in low
            if on_guide[pid]:
                guides.add(pid)
        elif low.startswith("set statement_timeout"):
            if on_guide.get(pid):
                set_on_guide.append(sql.strip().rstrip(";"))
            else:
                set_on_library += 1
    expect(guides, "no connection of a guide's own was opened")
    eq(sorted(set(set_on_guide)), ["SET statement_timeout = 0"], "statement timeouts set on a guide's connections")
    eq(len(set_on_guide), len(guides), "times a guide connection's timeout was set, against guide connections opened")
    expect(set_on_library > 0, "no library connection was given a statement timeout")


@check("livetv", "writer-file", ref=".54", needs=("pg",))
def livetv_writer_file(ctx):
    """A guide this server may not write is loaded and read all the same:
    the writer file holds the writes PMS makes on a guide's own connection
    (resilience.guide-writer), never a load, which the manager gates."""
    e, schema = epg(ctx), guide_schema(ctx)
    rig.write_file(rig.GUIDE_WRITER_FILE, "-%s\n" % schema)
    try:
        time.sleep(2)  # the shim looks at the file once a second
        load_guide(ctx, fixtures.tuner_start(ctx.tuner), "unwritable")
        at = time.time()
        said = {it.get("summary") for it in ctx.plex.items(e + "/grid?type=4&sort=beginsAt") if it["grandparentTitle"] == SHOWS_AIRED[0]}
        eq(said, {"Clips. unwritable"}, "the description the load brought")
        got, n = whole_grid(ctx)
        same(live(got, at), live(scheduled(ctx), at), "the grid of a guide that may not be written")
    finally:
        rig.write_file(rig.GUIDE_WRITER_FILE, "*\n")


@check("livetv", "staged", ref=".50 .51 .53", needs=("loads",))
def livetv_staged(ctx):
    """With PLEX_PG_GUIDE_LOADS=1 PMS fills PostgreSQL itself: each load is
    staged in a schema of its own and swapped in, and every id sequence
    stands past the ids PMS assigned."""
    schema = guide_schema(ctx)
    answers = [(line.split(" -> ")[0].split()[2], line.split(" -> ", 1)[1]) for line in guide_requests(ctx)]
    stages = [a for verb, a in answers if verb == "stage"]
    swaps = [a for verb, a in answers if verb == "swap"]
    expect(stages and all(a.startswith("ok staged") for a in stages), "what the stage requests were answered: %s" % stages)
    expect(swaps and swaps[-1].startswith("ok swapped"), "what the swap requests were answered: %s" % swaps)
    for table in ("metadata_items", "media_items", "media_parts", "tags", "taggings"):
        top, seq = rig.pg_admin("select coalesce(max(id), 0), (select last_value from %s.%s_id_seq) from %s.%s" % (schema, table, schema, table))[0]
        expect(int(seq) >= int(top), "%s: the sequence stands at %s, below the greatest id %s" % (table, seq, top))


# ================================================================ what a restart or an upgrade keeps
def snapshot(ctx):
    """What the server holds that a restart or an upgrade has to keep, in a
    form that compares and goes through JSON."""
    snap = {"machine": ctx.machine()}
    secs = ctx.sections()
    snap["sections"] = {t: [x["type"], x["agent"], x["scanner"], x["language"]] for t, x in sorted(secs.items())}
    if all(name in secs for name in (MOVIES, TV, MUSIC)):
        snap["counts"] = {str(k): v for k, v in counts(ctx).items()}
        snap["movies"] = [[m["title"], m.get("titleSort"), m.get("year"), m.get("viewCount", 0), m.get("userRating"), m.get("viewOffset", 0)]
                          for m in ctx.movies()]
        snap["episodes"] = sorted([x["grandparentTitle"], x["parentIndex"], x["index"], x.get("viewCount", 0)]
                                  for x in ctx.plex.items("/library/sections/%s/all?type=4" % ctx.key(TV)))
        snap["collections"] = {t: [c.get("smart", "0"), c.get("collectionMode"), sorted(titles(ctx.plex.items("/library/collections/%s/children" % c["ratingKey"])))]
                               for t, c in sorted(collections(ctx).items())}
    if PHOTOS in secs:
        snap["photos"] = sorted([p.get("title"), p.get("originallyAvailableAt")] for p in photos(ctx, "&year=2024"))
    snap["playlists"] = {}
    for p in ctx.plex.items("/playlists"):
        listed = titles(ctx.plex.items("/playlists/%s/items" % p["ratingKey"]))
        snap["playlists"][p["title"]] = [p.get("smart"), sorted(listed) if p.get("smart") else listed]
    d = dvr(ctx)
    if d:
        snap["dvr"] = [d["uuid"], d["lineup"], d["epgIdentifier"], sorted(m["channelKey"] for m in d["Device"][0].get("ChannelMapping", []))]
        snap["guide shows"] = sorted(titles(ctx.plex.items("/" + d["epgIdentifier"] + "/sections/2/all?type=2")))
    if not ctx.stock:
        snap["migrations"] = sorted(r[0] for r in rig.pg_admin("select version from plex.schema_migrations"))
        snap["aac unprofiled"] = aac_unprofiled()
    return json.loads(json.dumps(snap))


# What the upgrade is meant to change, and upgrade.migrations reads.
NOT_KEPT = ("migrations", "aac unprofiled")


def aac_unprofiled():
    """The analysed items with an AAC stream that has no profile: what
    1.43.6's migration 202611021200 sends back for analysis, counted with the
    predicate PostgreSQL received from it."""
    return int(rig.pg_scalar(
        "select count(*) from plex.media_items where media_analysis_version > 0 and id in ("
        "select distinct media_item_id from plex.media_streams where stream_type_id = 2 and codec = 'aac' and "
        "coalesce(case when json_valid(extra_data) then extra_data::text::jsonb ->> 'ma:profile' end, '') = '')"))


def differences(was, now):
    return ["%s: %s became %s" % (k, json.dumps(was.get(k))[:300], json.dumps(now.get(k))[:300])
            for k in sorted(set(was) | set(now)) if was.get(k) != now.get(k)]


# ================================================================ upgrade
BEFORE_UPGRADE = ["boot", "scan", "browse", "state", "edit", "livetv"]


@check("upgrade", "kept")
def upgrade_kept(ctx):
    """The server under test, started on the database and configuration the
    release before it left, holds everything that one held."""
    if ctx.before is None:
        raise Skip("not an upgrade (run.py all --from IMAGE)")
    was, now = dict(ctx.before), snapshot(ctx)
    for k in NOT_KEPT:
        was.pop(k, None)
        now.pop(k, None)
    changed = differences(was, now)
    expect(not changed, "%d things changed over the upgrade: %s" % (len(changed), "; ".join(changed)))


@check("upgrade", "migrations", needs=("pg",))
def upgrade_migrations(ctx):
    """The new server's migrations ran on PostgreSQL, in the library and in
    the guide: every version the old server recorded is still recorded, with
    the ones the new server adds."""
    if ctx.before is None:
        raise Skip("not an upgrade (run.py all --from IMAGE)")
    have = {r[0] for r in rig.pg_admin("select version from plex.schema_migrations")}
    lost = sorted(set(ctx.before.get("migrations", [])) - have)
    expect(not lost, "migrations the old server recorded are gone: %s" % lost)
    added = sorted(have - set(ctx.before.get("migrations", [])))
    eq(sorted(set(ctx.expect_migrations) - have), [], "expected migrations not recorded in the library (added: %s)" % added)
    if dvr(ctx):
        guide = {r[0] for r in rig.pg_admin("select version from %s.schema_migrations" % guide_schema(ctx))}
        eq(sorted(set(added) - guide), [], "migrations the library recorded and the guide's schema did not")
    if "202611021200" in added:
        # 1.43.6: every analysed item whose AAC stream has no profile is marked
        # not analysed. The old server has to have left some, or this says nothing.
        expect(ctx.before.get("aac unprofiled", 0) > 0, "the old server left no analysed item with an AAC stream and no profile: "
               "migration 202611021200 had nothing to do here")
        eq(aac_unprofiled(), 0, "analysed items with an AAC stream and no profile, of %d before the migration" % ctx.before["aac unprofiled"])


# ================================================================ butler
BUTLER_LEFT_OUT = {"AutomaticUpdates": "it would replace the server under test"}


@check("butler", "tasks", ref=".31 .46 .59")
def butler_tasks(ctx):
    """Every scheduled task of the server's runs when asked and leaves the
    libraries and their collections as they were; PostgreSQL refuses no
    statement of any."""
    status, parsed, text = ctx.plex.call("GET", "/butler")
    names = [t["name"] for t in ((parsed or {}).get("ButlerTasks") or {}).get("ButlerTask", [])]
    expect(len(names) > 10, "the server lists no scheduled tasks: %s %s" % (status, text[:200]))
    was = snapshot(ctx)
    ran = []
    for name in names:
        if name in BUTLER_LEFT_OUT:
            continue
        t0 = time.time()
        ctx.plex.ok("POST", "/butler/" + name, statuses=(200, 202))
        time.sleep(1)
        ctx.plex.wait_idle("the task " + name, 900, quiet_for=2)
        ran.append((name, t0, time.time()))
    changed = differences(was, snapshot(ctx))
    expect(not changed, "the tasks changed what the server holds: %s" % "; ".join(changed))
    if not ctx.stock:
        refused = {}
        for e in rig.pg_errors(rig.pg_log()):
            task = next((name for name, a, b in ran if a - 1 <= e["at"] <= b + 1), None)
            if task and e["app"] != "psql":
                refused.setdefault(task, []).append(e["message"][:160])
        expect(not refused, "PostgreSQL refused statements of %s" % json.dumps(refused)[:900])


# ================================================================ resilience
def restart_pms(ctx):
    """Stops and starts the server's container and waits for the server;
    returns when it was asked to."""
    ctx.crashes += rig.crash_reports()
    t0 = time.time()
    ctx.keep.setdefault("stops", []).append(rig.plex_restart(stock=ctx.stock))
    ctx.plex.wait_up(600)
    ctx.restarts += 1
    ctx.started = t0
    ctx.save()
    ctx.plex.wait_idle("the restart", 600)
    return t0


def need_libraries(ctx):
    """For a check that reads the libraries the scan group makes."""
    if MOVIES not in ctx.sections():
        raise Skip("needs the libraries the scan group makes")


def answering(ctx, paths):
    return all(ctx.plex.call("GET", p)[0] == 200 for p in paths)


def burst(ctx, paths, clients=16):
    """Every path from each of `clients` at once, which between them reach
    more of the pool's connections than one client does; returns how many
    answers were not a 200, and how many there were."""
    bad = []

    def client():
        bad.extend(p for p in paths if ctx.plex.call("GET", p)[0] != 200)
    threads = [threading.Thread(target=client) for _ in range(clients)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    return len(bad), clients * len(paths)


def everyday(ctx):
    """Routes that between them read every part of the library, and the guide."""
    k = ctx.key(MOVIES)
    paths = ["/library/sections", "/library/sections/%s/all?type=1&sort=titleSort" % k, "/hubs", "/library/onDeck", "/playlists",
             "/library/sections/%s/collections" % k, "/hubs/search?query=alpha&limit=10", "/library/recentlyAdded"]
    d = dvr(ctx)
    if d:
        paths += ["/%s/grid?type=4&sort=beginsAt" % d["epgIdentifier"], "/%s/hubs/discover" % d["epgIdentifier"]]
    return paths


@check("resilience", "failed-statement", ref=".31 .33", needs=("pg",))
def resilience_failed_statement(ctx):
    """A statement PostgreSQL refuses fails the request that made it and
    nothing else: with the search's view gone, searches are refused while
    eight clients go on browsing, and with it back they answer again."""
    need_libraries(ctx)
    k = ctx.key(MOVIES)
    browse = ["/library/sections/%s/all?type=1&sort=titleSort" % k, "/library/sections", "/library/onDeck", "/hubs",
              "/library/sections/%s/all?type=1&year=2019" % k]
    find = "/hubs/search?" + q(query="alpha", limit=10)
    ctx.allow(r"fts4_metadata_titles_icu", "resilience.failed-statement takes the search's view away")
    answers = {"browse": [], "search": []}
    lock = threading.Lock()

    def client(i):
        for n in range(12):
            for kind, path in ([("search", find)] if i % 2 else []) + [("browse", browse[(i + n) % len(browse)])]:
                status = ctx.plex.call("GET", path)[0]
                with lock:
                    answers[kind].append(status)
    with ctx.induce("the search's view renamed"):
        rig.pg_admin("alter view plex.fts4_metadata_titles_icu rename to fts4_metadata_titles_icu_e2e")
        try:
            clients = [threading.Thread(target=client, args=(i,)) for i in range(8)]
            for c in clients:
                c.start()
            for c in clients:
                c.join()
        finally:
            rig.pg_admin("alter view plex.fts4_metadata_titles_icu_e2e rename to fts4_metadata_titles_icu")
    eq(sorted(set(answers["search"])), [500], "what the searches were answered while the view was gone")
    eq(sorted(set(answers["browse"])), [200], "what browsing was answered meanwhile")
    eq(sorted(search(ctx, "alpha", "movie")), ["Alpha Dawn", "alpha centauri"], "search with the view back")
    eq(titles(ctx.movies()), fixtures.MOVIES_BY_TITLE_SORT, "the library after it")


@check("resilience", "restart", ref=".35 .57 .60")
def resilience_restart(ctx):
    """The server restarted finds what it had: the libraries and their
    items, what was watched and rated, the playlists, the collections (a
    smart one with its filter), and the DVR with its guide."""
    was = snapshot(ctx)
    restart_pms(ctx)
    changed = differences(was, snapshot(ctx))
    expect(not changed, "%d things changed over the restart: %s" % (len(changed), "; ".join(changed)))
    smart = collections(ctx).get("E2E Smart") if MOVIES in ctx.sections() else None
    if smart:
        expect(str(smart.get("content", "")).startswith("server://"), "the smart collection's filter: %s" % smart.get("content"))
    if not ctx.stock and dvr(ctx):
        eq(rig.pg_scalar("select count(*) from pg_namespace where nspname = '%s'" % guide_schema(ctx)), "1", "the guide's schema")


@check("resilience", "clean-stop", gap="the server does not exit when its container is stopped, and is killed when its grace runs out: "
       "the subreaper it runs under forwards SIGTERM to its own process group, itself included, so the signal never stops arriving "
       "(scripts/docker-build-shim.sh, `kill(0,s)` in the handler); a SIGTERM sent to the server alone ends it in a second")
def resilience_clean_stop(ctx):
    """The server exits when it is asked to: its container stops well
    inside the grace it is given, and the server says it shut its database
    down."""
    stops = ctx.keep.get("stops")
    if not stops:
        raise Skip("no restart in this run (resilience.restart makes one)")
    expect(max(stops) < rig.GRACE - 5, "the container took %.0f s to stop, of a grace of %d" % (max(stops), rig.GRACE))
    expect(rig.pms_grep("Database: Shutting down"), "the server never said it shut its database down")


@check("resilience", "guide-writer", ref=".54 .55", needs=("pg",))
def resilience_guide_writer(ctx):
    """A write PMS makes on a guide it may not write is held, and PMS is
    told it ran. PMS purges the airings that ended three hours ago each time
    it starts: with four airings aged and the guide denied, PMS purges them,
    the shim says it holds the writes and the rows stay; with the guide
    allowed, the next start deletes them."""
    e, schema = epg(ctx), guide_schema(ctx)
    aged = "select count(*) from %s.media_items where ends_at < extract(epoch from now()) - 10800" % schema
    rig.pg_admin("update %s.media_items set begins_at = begins_at - 108000, ends_at = ends_at - 108000 "
                 "where id in (select id from %s.media_items order by begins_at desc limit 4)" % (schema, schema))
    eq(rig.pg_scalar(aged), "4", "airings aged")
    rig.write_file(rig.GUIDE_WRITER_FILE, "-%s\n" % schema)
    try:
        t0 = restart_pms(ctx)
        until(lambda: [x for x in rig.pms_grep("airings which completed in the past") if (rig.pms_time(x) or 0) >= t0 and "Purging 4 " in x],
              limit=240, every=3, what="PMS purging the four airings as it starts")
        time.sleep(2)
        eq(rig.pg_scalar(aged), "4", "aged airings left by a purge that was held")
        said = [text for at, level, text in rig.shim_lines(rig.plex_log()) if at >= t0 - 1 and "GUIDE_WRITER: holding writes to " + schema in text]
        expect(said, "the shim did not say it holds the guide's writes")
        expect(ctx.plex.items(e + "/grid?type=4&sort=beginsAt"), "the guide lists nothing after the held purge")
    finally:
        rig.write_file(rig.GUIDE_WRITER_FILE, "*\n")
    restart_pms(ctx)
    until(lambda: rig.pg_scalar(aged) == "0", limit=240, every=3, what="the aged airings purged once the guide may be written")
    at = time.time()
    got, n = whole_grid(ctx)
    expect(live(got, at) <= live(scheduled(ctx), at) and n == len(got), "the grid after the purge lists what the guide does not")
    load_guide(ctx, fixtures.tuner_start(ctx.tuner), "restored")


GONE = (r"server closed the connection unexpectedly|terminating connection due to administrator command|no connection to the server|"
        r"connection to server .* failed|Connection refused|the database system is (starting up|shutting down)|PG conn error, retry|retry succeeded|"
        # A transaction that was open on a session the check ended is rolled
        # back, and the shim refuses the rest of it until Plex ends it.
        r"went with its connection|the transaction was lost with its PostgreSQL connection")


@check("resilience", "postgres-restart", ref=".31 .61", needs=("pg",))
def resilience_postgres_restart(ctx):
    """PostgreSQL gone and back, as at a failover: the server is not
    restarted, and every connection it held is made again, the guide's
    with the guide's schema."""
    need_libraries(ctx)
    started = rig.pms_started()
    paths = everyday(ctx)
    # A pooled connection finds its session gone when it is next used, which
    # may be long after this check: the shim says so and opens another.
    ctx.allow(GONE, "resilience.postgres-restart ends every session")
    with ctx.induce("PostgreSQL restarted"):
        rig.pg_restart()
        # PostgreSQL answers again: what the first requests get is resilience.reconnect's to judge
        ctx.keep["reconnect"] = burst(ctx, paths)
        streak = [0]

        def healed():
            streak[0] = streak[0] + 1 if answering(ctx, paths) else 0
            return streak[0] >= 3
        until(healed, limit=300, every=2, what="every route answering three times running after PostgreSQL came back")
        # A connection of the pool finds its session gone when it is next
        # used, and one client uses few of them: many at once use the rest
        # here, not in a later check.
        until(lambda: burst(ctx, paths)[0] == 0, limit=300, every=1, what="sixteen clients at once all answered after PostgreSQL came back")
    eq(titles(ctx.movies()), fixtures.MOVIES_BY_TITLE_SORT, "the library after it")
    m = ctx.movie("Gamma Ray")
    ctx.plex.ok("PUT", "/:/rate?" + q(identifier=LIB, key=m["ratingKey"], rating=6))
    eq(item(ctx, m["ratingKey"]).get("userRating"), 6.0, "a rating written after it")
    ctx.plex.ok("PUT", "/:/rate?" + q(identifier=LIB, key=m["ratingKey"], rating=-1))
    if dvr(ctx):
        at = time.time()
        got, n = whole_grid(ctx)
        same(live(got, at), live(scheduled(ctx), at), "the guide after it")
    expect(abs(rig.pms_started() - started) < 10, "the server process was started again")


@check("resilience", "reconnect", needs=("pg",),
       gap="the first request on each pooled connection after PostgreSQL has come back is answered 500: the shim finds the session gone "
           "while it steps the statement (CONNECTION_BAD in STEP READ), reports that and opens another connection for the next request, "
           "where a read outside a transaction could be run again on the new one. cluster-plex's probe restarts a Plex that answers 500")
def resilience_reconnect(ctx):
    """PostgreSQL restarted and answering again: no request after that is
    refused. Counted by resilience.postgres-restart, on its first requests
    once PostgreSQL took connections again, sixteen clients at once."""
    if "reconnect" not in ctx.keep:
        raise Skip("needs resilience.postgres-restart, in the same invocation")
    bad, of = ctx.keep["reconnect"]
    expect(bad == 0, "%d of the first %d requests after PostgreSQL came back were not answered" % (bad, of))


@check("resilience", "password", ref=".64", needs=("pg",))
def resilience_password(ctx):
    """The role's password is changed and the file that holds it rewritten:
    the connections made after that use the new one, with no restart. The
    new one holds a space, a quote and a backslash; then back to the old."""
    need_libraries(ctx)
    started = rig.pms_started()
    paths = everyday(ctx)
    ctx.allow(GONE, "resilience.password ends the role's sessions")
    for password in ("e2e pass'word\\ 2", rig.ROLE_PASSWORD):
        with ctx.induce("the role's password changed"):
            t0 = time.time()
            rig.pg_admin("alter role plex password '%s'" % password.replace("'", "''"))
            rig.write_file(rig.PASSWORD_FILE, password)
            rig.pg_admin("select count(pg_terminate_backend(pid)) from pg_stat_activity where usename = 'plex'")
            streak = [0]

            def healed():
                streak[0] = streak[0] + 1 if answering(ctx, paths) else 0
                return streak[0] >= 3
            until(healed, limit=300, every=2, what="every route answering three times running on the new password")
            until(lambda: burst(ctx, paths)[0] == 0, limit=300, every=1, what="sixteen clients at once all answered on the new password")
        opened = int(rig.pg_scalar("select count(*) from pg_stat_activity where usename = 'plex' and backend_start > to_timestamp(%f)" % t0))
        expect(opened > 0, "no session was opened with the new password")
        eq(titles(ctx.movies()), fixtures.MOVIES_BY_TITLE_SORT, "the library on the new password")
    expect(abs(rig.pms_started() - started) < 10, "the server process was started again")


@check("resilience", "postgres-outage", ref=".31 .61", needs=("pg",))
def resilience_postgres_outage(ctx):
    """PostgreSQL gone for a minute under requests, as at a failover that
    takes its time: a request in that minute is refused or waits, and is
    never answered as if the library or the guide were empty; the server is
    not restarted, and answers every route again once PostgreSQL is back,
    the guide's with what the guide held.

    A statement the server prepared before the outage and steps in it finds
    no connection to be had. The shim stepped it in SQLite, on the shadow:
    no rows, as a 200, and at the second such step a loop with no end, so
    the server answered nothing more (2026-12-31). What becomes of the
    guide's own connection is resilience.guide-connection's: a request for
    the guide in this minute fails on the library before it reaches it."""
    need_libraries(ctx)
    started = rig.pms_started()
    paths = everyday(ctx)
    d = dvr(ctx)
    grid = "/%s/grid?type=4&sort=beginsAt" % d["epgIdentifier"] if d else None
    films = "/library/sections/%s/all?type=1&sort=titleSort" % ctx.key(MOVIES)
    lists = [(films, len(fixtures.MOVIES_BY_TITLE_SORT)),
             ("/library/sections", len(ctx.plex.get("/library/sections").get("Directory", [])))]
    if grid:
        lists.append((grid, len(ctx.plex.get(grid).get("Metadata", []))))
        expect(lists[-1][1] > 0, "the guide lists nothing before the outage")
    ctx.allow(GONE, "resilience.postgres-outage ends every session")
    ctx.allow(r"no PostgreSQL connection available|could not translate host name|Pool: .*(failed|reconnect|no connection)|retries exhausted|"
              r"fresh connection also failed|PQreset failed|reconnection failed|PostgreSQL session for .* not made",
              "resilience.postgres-outage leaves no connection to be had")
    emptied, answered = [], [0]

    def listed(container):
        return len(container.get("Metadata", container.get("Directory", [])))

    def ask():
        """The library's lists and the guide's, as a client that gives up
        after ten seconds."""
        for path, want in lists:
            status, parsed, _ = ctx.plex.call("GET", path, timeout=10)
            if status == 200:
                answered[0] += 1
                if listed(mc(parsed)) != want:
                    emptied.append("%s listed %d of %d" % (path, listed(mc(parsed)), want))
    with ctx.induce("PostgreSQL stopped for a minute"):
        rig.pg_stop()
        t0 = time.time()
        while time.time() - t0 < 60:
            clients = [threading.Thread(target=ask) for _ in range(4)]
            for c in clients:
                c.start()
            for c in clients:
                c.join()
            time.sleep(1)
        rig.pg_start()
        streak = [0]

        def healed():
            streak[0] = streak[0] + 1 if answering(ctx, paths) else 0
            return streak[0] >= 3
        until(healed, limit=420, every=2, what="every route answering three times running after a minute without PostgreSQL")
        until(lambda: burst(ctx, paths)[0] == 0, limit=300, every=1, what="sixteen clients at once all answered after a minute without PostgreSQL")
    expect(not emptied, "%d of the %d answers given without PostgreSQL were short: %s" % (len(emptied), answered[0], "; ".join(emptied[:4])))
    eq(titles(ctx.movies()), fixtures.MOVIES_BY_TITLE_SORT, "the library after it")
    for path, want in lists:
        eq(listed(ctx.plex.get(path)), want, "%s after it" % path)
    expect(abs(rig.pms_started() - started) < 10, "the server process was started again")


@check("resilience", "guide-connection", ref=".31 .61", needs=("pg",))
def resilience_guide_connection(ctx):
    """A guide's own connection that is lost and cannot be made again at
    once is made again when PostgreSQL takes connections: the guide answers
    with what it held, and the server is not restarted.

    The library's statements run on the pool's connections, which the pool
    makes again. A guide's handle owns its one connection, and when the
    step that found it gone could not connect either, nothing made it again
    (until 2026-12-31): the guide answered 500, or from the shadow as a
    guide with nothing in it, until the server was restarted. Seen after
    three minutes without PostgreSQL, in which a statement of the server's
    own reached the guide; a request's does not while the library cannot be
    read. So here every session is ended, the library's are made again by
    asking for the library, and the role may not log in while the guide is
    asked for."""
    need_libraries(ctx)
    d = dvr(ctx)
    if not d:
        raise Skip("there is no DVR")
    started = rig.pms_started()
    grid = "/%s/grid?type=4&sort=beginsAt" % d["epgIdentifier"]
    films = "/library/sections/%s/all?type=1&sort=titleSort" % ctx.key(MOVIES)
    want = len(ctx.plex.get(grid).get("Metadata", []))
    expect(want > 0, "the guide lists nothing before it")
    ctx.allow(GONE, "resilience.guide-connection ends every session")
    ctx.allow(r"is not permitted to log in|no PostgreSQL connection available|Pool: .*(failed|reconnect|no connection)|retries exhausted|"
              r"fresh connection also failed|PQreset failed|reconnection failed|PostgreSQL session for .* not made",
              "resilience.guide-connection keeps the role from logging in")

    def guide():
        status, parsed, _ = ctx.plex.call("GET", grid, timeout=60)
        return status, len(mc(parsed).get("Metadata", []))
    lost = []
    with ctx.induce("the guide's sessions ended while the role may not log in"):
        rig.pg_admin("select count(pg_terminate_backend(pid)) from pg_stat_activity where usename = 'plex'")
        until(lambda: burst(ctx, [films, "/library/sections"])[0] == 0, limit=300, every=1,
              what="sixteen clients at once all answered by the library after its sessions were ended")
        rig.pg_admin("alter role plex nologin", db="postgres")
        try:
            for _ in range(6):
                answer = guide()
                if answer != (200, want) and ctx.plex.call("GET", films, timeout=60)[0] == 200:
                    lost.append(answer)
        finally:
            rig.pg_admin("alter role plex login", db="postgres")
        back = [None]

        def answers():
            back[0] = guide()
            return back[0] == (200, want)
        try:
            until(lambda: answers() and answers() and answers(), limit=180, every=2,
                  what="the guide listing its %d programmes three times running once the role could log in again" % want)
        except AssertionError as e:
            # What the checks after this one need, on a shim that fails it.
            restart_pms(ctx)
            raise AssertionError("%s; it answered %s, and the server was restarted to bring it back" % (e, back[0]))
        paths = everyday(ctx)
        until(lambda: burst(ctx, paths)[0] == 0, limit=300, every=1, what="sixteen clients at once all answered after it")
    if not lost:
        raise Skip("the guide answered with the role kept from logging in: its connection was not among those ended")
    expect(abs(rig.pms_started() - started) < 10, "the server process was started again")


KILL_OPEN_TRANSACTIONS = """
create temp table killed(n int);
do $$
declare
  n int := 0;
  k int;
  ends timestamptz := clock_timestamp() + interval '%d seconds';
begin
  while clock_timestamp() < ends loop
    perform pg_stat_clear_snapshot();
    select count(pg_terminate_backend(pid)) into k from pg_stat_activity where usename = 'plex' and state = 'idle in transaction';
    n := n + k;
    perform pg_sleep(0.001);
  end loop;
  insert into killed values (n);
end $$;
select n from killed;
"""


@check("resilience", "lost-transaction", ref=".31", needs=("pg",))
def resilience_lost_transaction(ctx):
    """A transaction whose session ends under it is rolled back whole: what
    Plex wrote in it before and what it goes on to write are both gone, the
    request is refused, and the next one is answered.

    The shim made the connection again and carried on (until 2026-12-31):
    the statements after the loss ran one by one in autocommit and the
    COMMIT was a no-op answered as done, so what came before the loss was
    gone, what came after was kept, and Plex was told all of it was
    committed. Asked with a library made and removed over and over -- Plex
    writes its row and its folder's row in one transaction -- while every
    session found idle inside a transaction is ended: no folder may be left
    without its library and no library without its folder."""
    need_libraries(ctx)
    paths = everyday(ctx)
    name = "e2e lost transaction"
    make = "/library/sections?" + q(name=name, type="movie", agent="tv.plex.agents.none", scanner="Plex Movie", language="xn", location="/tmp")
    halves = ("select (select count(*) from plex.section_locations l where not exists "
              "(select 1 from plex.library_sections s where s.id = l.library_section_id)), "
              "(select count(*) from plex.library_sections s where not exists "
              "(select 1 from plex.section_locations l where l.library_section_id = s.id))")

    def ours():
        return [d["key"] for d in ctx.plex.get("/library/sections").get("Directory", []) if d.get("title") == name]
    eq(rig.pg_admin(halves)[0], ["0", "0"], "folders without a library, libraries without a folder, before it")
    ctx.allow(GONE, "resilience.lost-transaction ends sessions that are inside a transaction")
    asked = {"made": 0, "refused": 0}
    killed = []
    with ctx.induce("sessions inside a transaction ended"):
        killer = threading.Thread(target=lambda: killed.append(int(rig.pg_admin(KILL_OPEN_TRANSACTIONS % 20)[0][0])))
        killer.start()
        while killer.is_alive():
            status, parsed, _ = ctx.plex.call("POST", make, timeout=60)
            made = mc(parsed).get("Directory", []) if status in (200, 201) else []
            asked["made" if made else "refused"] += 1
            for d in made:
                ctx.plex.call("DELETE", "/library/sections/%s" % d["key"], timeout=60)
        killer.join()
        until(lambda: burst(ctx, paths)[0] == 0, limit=300, every=1, what="sixteen clients at once all answered after it")
        # What a refused removal left, removed now that nothing ends its sessions.
        until(lambda: all(ctx.plex.call("DELETE", "/library/sections/%s" % k, timeout=120)[0] == 200 for k in ours()) and not ours(),
              limit=300, every=2, what="every library this check made removed")
        ctx.plex.wait_idle("the scans of the libraries it made", 300)
    if not killed or killed[0] == 0:
        raise Skip("no session was found inside a transaction in twenty seconds of making and removing a library")
    eq(rig.pg_admin(halves)[0], ["0", "0"],
       "folders without a library, libraries without a folder, after %d sessions ended inside a transaction (%d libraries made, %d requests refused)"
       % (killed[0], asked["made"], asked["refused"]))


@check("resilience", "idle-park", ref=".61", needs=("pg", "slow"))
def resilience_idle_park(ctx):
    """A pooled connection left unused has its PostgreSQL session closed and
    opens another when it is wanted (PLEX_PG_PARK_TIMEOUT=600, which a rig
    brought up with E2E_SLOW=1 sets)."""
    def sessions():
        return int(rig.pg_scalar("select count(*) from pg_stat_activity where usename = 'plex' and application_name <> 'psql'"))
    paths = everyday(ctx)
    clients = [threading.Thread(target=lambda: [answering(ctx, paths) for _ in range(3)]) for _ in range(16)]
    for c in clients:
        c.start()
    for c in clients:
        c.join()
    busy = sessions()
    time.sleep(840)
    idle = sessions()
    expect(idle < busy, "sessions after fourteen minutes with no request: %d, against %d before" % (idle, busy))
    expect(answering(ctx, paths), "a route failed on a connection that had been parked")


# ================================================================ gate
ENTRYPOINT_NOISE = [r'schema "plex" already exists', r'relation "plex\.sqlite_column_types" does not exist']
BROKEN_DATABASE = re.compile(r"Uncaught exception|std::exception|SQLITE_[A-Z]{3,}|sqlite3_\w+ failed|database is locked|constraint failed|"
                             r"malformed|Exception inside|soci::|Failed to begin transaction")


@check("gate", "http")
def gate_http(ctx):
    """No request of this run was answered with a server error, or not at
    all, outside the moments a check broke something on purpose."""
    bad = ctx.plex.errors
    expect(not bad, "%d requests failed: %s" % (len(bad), "; ".join("%s: %s %s -> %s" % e[:4] for e in bad[:8])))


@check("gate", "postgres", needs=("pg",))
def gate_postgres(ctx):
    """PostgreSQL refused nothing the shim sent: every ERROR and FATAL of
    the role's sessions since the rig came up is one a check provoked."""
    left = []
    for e in rig.pg_errors(rig.pg_log()):
        if e["app"] == "psql" and any(re.search(p, e["message"]) for p in ENTRYPOINT_NOISE):
            continue  # the image's entrypoint, loading a schema that is there
        if ctx.induced(e["at"]) or any(re.search(p, e["message"] + " " + e["statement"]) for p, _ in ctx.pg_allow):
            continue
        left.append("%s %s: %s [%s]" % (e["when"][11:19], e["level"], e["message"][:200], " ".join(e["statement"].split())[:200]))
    expect(not left, "%d statements refused: %s" % (len(left), " | ".join(left[:6])))


@check("gate", "shim-log", needs=("pg",))
def gate_shim_log(ctx):
    """The shim logged no error outside those moments."""
    left = ["%s %s" % (time.strftime("%H:%M:%S", time.gmtime(at)), text[:220])
            for at, level, text in rig.shim_lines(rig.plex_log(), "ERROR")
            if not ctx.induced(at) and not any(re.search(p, text) for p, _ in ctx.pg_allow)]
    expect(not left, "%d errors logged: %s" % (len(left), " | ".join(left[:6])))


@check("gate", "pms-log")
def gate_pms_log(ctx):
    """Plex Media Server logged nothing a broken database makes it log, and
    left no crash report."""
    left = []
    for line in rig.pms_log().splitlines():
        if not BROKEN_DATABASE.search(line) or ctx.induced(rig.pms_time(line) or 0):
            continue
        # What a check provoked may be met long after it: a thread of Plex's
        # own (its statistics, every thirty seconds or so) next uses a
        # connection whose session the check ended, and the server says here
        # what the shim says in its log.
        if any(re.search(p, line) for p, _ in ctx.pg_allow):
            continue
        left.append(line[:260])
    expect(not left, "%d lines: %s" % (len(left), " | ".join(left[:5])))
    eq(ctx.crashes + rig.crash_reports(), [], "crash reports")


@check("gate", "process")
def gate_process(ctx):
    """The server process is the one the suite started last: it did not die
    and come back on its own."""
    if ctx.started is None:
        raise Skip("the rig does not say when the server was started")
    running = rig.pms_started()
    expect(running is not None, "there is no server process")
    late = running - ctx.started
    expect(late < 300, "the server process started %d s after the suite last started the server: it died and was started again" % late)
