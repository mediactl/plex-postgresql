"""harness.py: what a check of the end-to-end suite is written with.

A check is a function registered with @check under a group. It asks the
server through `Plex`, which records every call, and says what it expects
with `expect` and `eq`; an AssertionError is its failure. Groups run in the
order they are registered and build on one another (a library has to be
scanned before it is browsed), so a `critical` check that fails blocks every
check after it; `critical="group"` blocks only the rest of its own group.

What a check `needs` decides whether it runs at all:

    pg      PostgreSQL and the shim: left out against a stock server
    net     plex.tv's metadata provider answering: left out when it is offline
    slow    minutes of waiting: left out unless E2E_SLOW=1
    loads   PLEX_PG_GUIDE_LOADS=1: left out otherwise

A check marked `gap` is a fault that is known and not fixed. It is expected
to fail and reported as such; when it passes the run fails, so the record is
corrected instead of going stale.
"""
import json
import os
import threading
import time
import traceback
import urllib.error
import urllib.parse
import urllib.request

CHECKS = []

# The order the groups run in, whatever order their checks are written in:
# what an upgrade must have kept is looked at before any check changes it.
ORDER = ["boot", "upgrade", "scan", "browse", "state", "edit", "livetv", "butler", "resilience", "gate"]


def ordered():
    return sorted(CHECKS, key=lambda c: ORDER.index(c.group))


class Check:
    def __init__(self, group, name, fn, ref, needs, gap, critical):
        self.group, self.name, self.fn, self.ref = group, name, fn, ref
        self.needs, self.gap, self.critical = tuple(needs), gap, critical

    @property
    def id(self):
        return "%s.%s" % (self.group, self.name)


def check(group, name, ref="", needs=(), gap=None, critical=False):
    """Registers a check. `ref` names the CHANGELOG entries it holds
    (".59" is v1.3.17-clusterplex.59)."""
    def deco(fn):
        CHECKS.append(Check(group, name, fn, ref, needs, gap, critical))
        return fn
    return deco


class Skip(Exception):
    """Raised by a check that finds it cannot run here, with the reason."""


def expect(cond, msg):
    if not cond:
        raise AssertionError(msg)


def eq(got, want, what):
    if got != want:
        raise AssertionError("%s: got %r, want %r" % (what, got, want))


def mc(parsed):
    return (parsed or {}).get("MediaContainer", {}) if isinstance(parsed, dict) else {}


def q(**kw):
    return urllib.parse.urlencode(kw, quote_via=urllib.parse.quote)


def qs(pairs):
    return urllib.parse.urlencode(pairs, quote_via=urllib.parse.quote)


class Plex:
    """The server's HTTP API. Every call is recorded with its status and
    time; a 5xx is remembered with the check that made it, for the gate that
    holds the whole run to none."""

    HEADERS = {
        "Accept": "application/json",
        "X-Plex-Client-Identifier": "pgpe2e-harness-0001",
        "X-Plex-Product": "pgpe2e",
        "X-Plex-Version": "1.0",
        "X-Plex-Platform": "Linux",
        "X-Plex-Device": "rig",
        "X-Plex-Device-Name": "pgpe2e harness",
        "X-Plex-Session-Identifier": "pgpe2e-session-0001",
    }

    def __init__(self, base, transcript=None):
        self.base = base.rstrip("/")
        self.transcript = transcript
        self.lock = threading.Lock()
        self.current = "setup"
        self.errors = []       # (check, method, path, status, body start)
        self.tolerate = 0      # >0 while a check induces failures on purpose
        self.calls = 0

    def fetch(self, path, headers=None, timeout=120):
        """A GET for a file: returns (status, the body's bytes)."""
        return self.call("GET", path, timeout=timeout, headers=headers, raw=True)

    def call(self, method, path, timeout=120, headers=None, raw=False):
        """Returns (status, parsed JSON or None, text), or with `raw`
        (status, the body's bytes). A failure to connect is status 0."""
        req = urllib.request.Request(self.base + path, method=method, headers={**self.HEADERS, **(headers or {})})
        if method in ("POST", "PUT"):
            req.data = b""
        t0 = time.time()
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                status, body = r.status, r.read()
        except urllib.error.HTTPError as e:
            status, body = e.code, e.read()
        except Exception as e:  # noqa: BLE001 - recorded as status 0
            status, body = 0, repr(e).encode()
        dt = time.time() - t0
        text = "" if raw else body.decode("utf-8", "replace")
        try:
            parsed = json.loads(body) if body and not raw else None
        except Exception:  # noqa: BLE001
            parsed = None
        with self.lock:
            self.calls += 1
            if (status >= 500 or status == 0) and not self.tolerate:
                self.errors.append((self.current, method, path, status, text[:300]))
            if self.transcript:
                self.transcript.write(json.dumps({"check": self.current, "method": method, "path": path, "status": status,
                                                  "seconds": round(dt, 3), "tolerated": bool(self.tolerate)}) + "\n")
        if raw:
            return status, body
        return status, parsed, text

    def get(self, path, **kw):
        """A GET that has to answer 200; returns its MediaContainer."""
        status, parsed, text = self.call("GET", path, **kw)
        expect(status == 200, "GET %s answered %s: %s" % (path, status, text[:200]))
        return mc(parsed)

    def ok(self, method, path, statuses=(200,), **kw):
        status, parsed, text = self.call(method, path, **kw)
        expect(status in statuses, "%s %s answered %s: %s" % (method, path, status, text[:200]))
        return mc(parsed)

    def items(self, path, **kw):
        return self.get(path, **kw).get("Metadata", [])

    def wait_idle(self, what="", limit=600, quiet_for=3):
        """Until /activities lists nothing three times running."""
        t0 = time.time()
        quiet = 0
        while time.time() - t0 < limit:
            status, parsed, _ = self.call("GET", "/activities")
            acts = mc(parsed).get("Activity", []) if status == 200 else [1]
            quiet = quiet + 1 if not acts else 0
            if quiet >= quiet_for:
                return
            time.sleep(2)
        raise AssertionError("still busy %ds after %s: %s" % (limit, what, [a.get("title") for a in acts if isinstance(a, dict)]))

    def wait_up(self, limit=300):
        """Until the server has started; returns /identity's MediaContainer."""
        t0 = time.time()
        self.tolerate += 1
        try:
            while time.time() - t0 < limit:
                status, parsed, _ = self.call("GET", "/identity", timeout=5)
                if status == 200 and mc(parsed).get("machineIdentifier"):
                    # /identity answers while the server is still starting
                    # its plug-ins, when a write is refused with "the server
                    # is still starting up": / says so in startState.
                    s2, root, _ = self.call("GET", "/", timeout=5)
                    if s2 == 200 and not mc(root).get("startState"):
                        return mc(parsed)
                time.sleep(2)
        finally:
            self.tolerate -= 1
        raise AssertionError("the server did not answer /identity in %ds" % limit)


def until(fn, limit=120, every=2, what="condition"):
    """Calls fn until it returns something true, and returns that."""
    t0 = time.time()
    last = None
    while time.time() - t0 < limit:
        last = fn()
        if last:
            return last
        time.sleep(every)
    raise AssertionError("%s not reached in %ds (last: %r)" % (what, limit, last))


class Result:
    def __init__(self, chk, status, seconds, detail=""):
        self.check, self.status, self.seconds, self.detail = chk, status, seconds, detail


def run_checks(ctx, groups=None, out=None):
    """Runs the registered checks in order and returns their Results.
    Statuses: pass, FAIL, skip, gap (a known fault, still there), FIXED (a
    known fault that passed: the record is stale), blocked."""
    results = []
    blocked = None        # the critical check that failed: nothing after it runs
    blocked_group = {}    # group -> the check that stopped the rest of it
    for chk in ordered():
        if groups and chk.group not in groups and chk.id not in groups:
            continue
        # Asked check by check: whether plex.tv answers is a question for the
        # server, which the first check is the one to wait for.
        missing = [n for n in chk.needs if not ctx.has(n)]
        stop = (blocked if chk.group != "gate" else None) or blocked_group.get(chk.group)
        if stop:
            results.append(Result(chk, "blocked", 0, "after " + stop))
        elif missing:
            results.append(Result(chk, "skip", 0, "needs " + ", ".join(missing)))
        else:
            ctx.plex.current = chk.id
            # A gap is the shim's: against a stock server the check is an
            # ordinary one, and has to pass.
            gap = chk.gap if ctx.has("pg") else None
            t0 = time.time()
            try:
                chk.fn(ctx)
                status, detail = ("FIXED", "known gap passed: " + gap) if gap else ("pass", "")
            except Skip as e:
                status, detail = "skip", str(e)
            except AssertionError as e:
                status, detail = ("gap", "%s (%s)" % (gap, e)) if gap else ("FAIL", str(e))
            except Exception as e:  # noqa: BLE001 - a check that crashes has failed
                status, detail = "FAIL", "%s: %s\n%s" % (type(e).__name__, e, traceback.format_exc(limit=4))
            results.append(Result(chk, status, time.time() - t0, detail))
            if status == "FAIL" and chk.critical == "group":
                blocked_group[chk.group] = chk.id
            elif status == "FAIL" and chk.critical:
                blocked = chk.id
        r = results[-1]
        line = "%-7s %-34s %-10s %5.1fs  %s" % (r.status, chk.id, chk.ref, r.seconds, r.detail.splitlines()[0][:150] if r.detail else "")
        print(line.rstrip(), flush=True)
        if r.status == "FAIL" and "\n" in r.detail:
            print("        " + "\n        ".join(r.detail.splitlines()[1:8]), flush=True)
    if out:
        with open(os.path.join(out, "results.json"), "w") as f:
            json.dump([{"id": r.check.id, "ref": r.check.ref, "status": r.status, "seconds": round(r.seconds, 2),
                        "detail": r.detail} for r in results], f, indent=1)
    return results


def summary(results):
    counts = {}
    for r in results:
        counts[r.status] = counts.get(r.status, 0) + 1
    order = ["pass", "FAIL", "FIXED", "gap", "skip", "blocked"]
    return ", ".join("%d %s" % (counts[s], s) for s in order if s in counts)


def failed(results):
    return [r for r in results if r.status in ("FAIL", "FIXED", "blocked")]
