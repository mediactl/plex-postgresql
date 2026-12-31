"""rig.py: the containers of the end-to-end suite (scripts/e2e/README.md).

One PostgreSQL, one Plex Media Server on the shim (a Dockerfile.standalone
build), and an HTTP server standing in for an HDHomeRun tuner, on a docker
network of their own. Nothing here is claimed with plex.tv: the preferences
written carry no account, and an unclaimed server answers every call without
a token.

The database is set up as a deployment's is, not as the upgrade rig's: a
superuser `postgres` the suite administers with, and a role `plex` that owns
the database and nothing else, which is what the shim and the entrypoint
connect as. The shim's environment is cluster-plex's (cmd/manager/shimenv.go):
the password file, the guide socket and the guide writer file are all set,
and guides.py answers the socket as the manager does.
"""
import calendar
import os
import re
import subprocess
import time

NAME = os.environ.get("E2E_NAME", "pgpe2e")
PORT = int(os.environ.get("E2E_PORT", "8095"))
PG_IMAGE = os.environ.get("E2E_PG_IMAGE", "postgres:15-alpine")
TUNER_IMAGE = os.environ.get("E2E_TUNER_IMAGE", "nginx:alpine")
HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))

NET = NAME
PG = NAME + "-pg"
PLEX = NAME + "-plex"
TUNER = NAME + "-tuner"
VOL_PG = NAME + "_pg"
VOL_CFG = NAME + "_cfg"

SUPPORT = "/config/Library/Application Support/Plex Media Server"
DATABASES = SUPPORT + "/Plug-in Support/Databases"
LOGS = SUPPORT + "/Logs"
STATE = "/config/e2e"
PASSWORD_FILE = STATE + "/pg-password"
GUIDE_SOCKET = STATE + "/guides.sock"
GUIDE_WRITER_FILE = STATE + "/guide-writer"
GUIDE_LOG = STATE + "/guides.log"
ROLE_PASSWORD = "plex"
MACHINE_ID = "e2e0e2e0-4111-4111-8111-e2e0e2e0e2e0"

# cluster-plex's forced preferences: no butler task and no scan runs on its
# own, so the server does only what the suite asks of it. No
# ProcessedMachineIdentifier: PMS derives it.
PREFS = {
    "OldestPreviousVersion": "1.43.0.10492-121068a07",
    "MachineIdentifier": MACHINE_ID,
    "AnonymousMachineIdentifier": MACHINE_ID,
    "AcceptedEULA": "1",
    "PublishServerOnPlexOnline": "0",
    "FriendlyName": "pgpe2e",
    "ButlerTaskAnalyzeMedia": "0",
    "ButlerTaskBackupDatabase": "0",
    "ButlerTaskCleanOldBundles": "0",
    "ButlerTaskCleanOldCacheFiles": "0",
    "ButlerTaskDeepMediaAnalysis": "0",
    "ButlerTaskGarbageCollectBlobs": "0",
    "ButlerTaskGenerateAutoTags": "0",
    "ButlerTaskGenerateChapterThumbs": "0",
    "ButlerTaskGenerateMediaIndexFiles": "0",
    "ButlerTaskOptimizeDatabase": "0",
    "ButlerTaskRefreshEpgGuides": "0",
    "ButlerTaskRefreshLibraries": "0",
    "ButlerTaskRefreshLocalMedia": "0",
    "ButlerTaskRefreshPeriodicMetadata": "0",
    "ButlerTaskUpgradeMediaAnalysis": "0",
    "FSEventLibraryPartialScanEnabled": "0",
    "FSEventLibraryUpdatesEnabled": "0",
    "GdmEnabled": "0",
    "GenerateAdMarkerBehavior": "never",
    "GenerateBIFBehavior": "never",
    "GenerateChapterThumbBehavior": "never",
    "GenerateCreditsMarkerBehavior": "never",
    "GenerateIntroMarkerBehavior": "never",
    "GenerateVADBehavior": "never",
    "LoudnessAnalysisBehavior": "never",
    "ManualPortMappingMode": "1",
    "MarkerSource": "cloud",
    "MusicAnalysisBehavior": "never",
    "RelayEnabled": "0",
    "ScheduledLibraryUpdatesEnabled": "0",
    "allowMediaDeletion": "1",
    "autoEmptyTrash": "0",
    "logDebug": "1",
    "DlnaEnabled": "0",
    "sendCrashReports": "0",
    "DvrIncrementalEpgLoader": "1",
}


class RigError(Exception):
    pass


def run(args, check=True, input=None, timeout=600):
    """Runs a command and returns (exit code, stdout, stderr), text."""
    p = subprocess.run(args, input=input, capture_output=True, text=True, timeout=timeout, errors="replace")
    if check and p.returncode != 0:
        raise RigError("%s: exit %d: %s" % (" ".join(args[:6]), p.returncode, (p.stderr or p.stdout).strip()[-800:]))
    return p.returncode, p.stdout, p.stderr


def docker(*args, **kw):
    return run(["docker", *args], **kw)


def exists(container):
    code, out, _ = docker("ps", "-a", "--filter", "name=^%s$" % container, "--format", "{{.Names}}", check=False)
    return out.strip() == container


def running(container):
    code, out, _ = docker("ps", "--filter", "name=^%s$" % container, "--format", "{{.Names}}", check=False)
    return out.strip() == container


def image_exists(image):
    return docker("image", "inspect", image, check=False)[0] == 0


# ---------------------------------------------------------------- postgres
def pg_up():
    """A fresh PostgreSQL: every statement logged with its backend and role,
    role `plex` owning database `plex`, and `postgres` the superuser."""
    docker("network", "create", NET, check=False)
    docker("rm", "-f", PG, check=False)
    docker("volume", "rm", VOL_PG, check=False)
    docker("volume", "create", VOL_PG)
    docker("run", "-d", "--name", PG, "--network", NET, "--network-alias", "pg",
           "-e", "POSTGRES_USER=postgres", "-e", "POSTGRES_PASSWORD=e2e-admin", "-e", "POSTGRES_DB=postgres",
           "-v", VOL_PG + ":/var/lib/postgresql/data", PG_IMAGE, "postgres",
           "-c", "shared_buffers=256MB", "-c", "work_mem=16MB", "-c", "max_connections=300",
           # A database that is thrown away: no waiting on the disk, so a busy
           # host does not turn a schema clone into a minute.
           "-c", "fsync=off", "-c", "synchronous_commit=off", "-c", "full_page_writes=off",
           "-c", "log_statement=all", "-c", "log_min_error_statement=error", "-c", "log_min_messages=warning",
           "-c", "log_line_prefix=%m [%p] %u %a ")
    pg_wait()
    pg_admin("CREATE ROLE plex LOGIN PASSWORD '%s'" % ROLE_PASSWORD, db="postgres")
    pg_admin("CREATE DATABASE plex OWNER plex", db="postgres")


def pg_wait(limit=90):
    """Until the server answers over TCP: the image's first start runs a
    socket-only server while it initializes, which answers too early."""
    t0 = time.time()
    while time.time() - t0 < limit:
        code, out, _ = docker("exec", PG, "pg_isready", "-h", "127.0.0.1", "-U", "postgres", check=False)
        if code == 0:
            code, out, _ = docker("exec", PG, "psql", "-U", "postgres", "-d", "postgres", "-Atc", "select 1", check=False)
            if out.strip() == "1":
                return
        time.sleep(1)
    raise RigError("PostgreSQL did not come up in %ds" % limit)


SEP = "\x1f"


def pg_admin(sql, db="plex", check=True):
    """Runs SQL as the superuser and returns its rows, each a list of text
    columns. NULL reads as the empty string."""
    code, out, err = docker("exec", "-i", PG, "psql", "-U", "postgres", "-d", db, "-At", "-F", SEP, "-q",
                            "-v", "ON_ERROR_STOP=1", "-f", "-", input=sql, check=False)
    if code != 0 and check:
        raise RigError("psql: %s\n%s" % (err.strip()[-600:], sql[:300]))
    return [line.split(SEP) for line in out.splitlines() if line != ""]


def pg_role(sql, password=None, check=True):
    """Runs SQL as role `plex` over TCP, as the shim connects."""
    code, out, err = docker("exec", "-i", "-e", "PGPASSWORD=" + (password or ROLE_PASSWORD), PG, "psql", "-h", "127.0.0.1",
                            "-U", "plex", "-d", "plex", "-At", "-F", SEP, "-q", "-v", "ON_ERROR_STOP=1", "-f", "-",
                            input=sql, check=False)
    if code != 0 and check:
        raise RigError("psql as plex: %s\n%s" % (err.strip()[-600:], sql[:300]))
    return [line.split(SEP) for line in out.splitlines() if line != ""]


def pg_scalar(sql, db="plex"):
    rows = pg_admin(sql, db=db)
    return rows[0][0] if rows and rows[0] else None


def pg_log():
    """PostgreSQL's whole log so far."""
    code, out, err = docker("logs", PG, check=False, timeout=300)
    return out + err


def pg_restart():
    """Stops PostgreSQL and starts it again: every session of the shim's is
    gone, as at a failover."""
    docker("restart", "-t", "20", PG)
    pg_wait()


def pg_stop():
    """PostgreSQL gone, and its name with it: nothing answers at its address
    until pg_start."""
    docker("stop", "-t", "20", PG)


def pg_start():
    docker("start", PG)
    pg_wait()


# ---------------------------------------------------------------- plex
def prefs_xml(extra=None):
    attrs = dict(PREFS)
    attrs.update(extra or {})
    return '<?xml version="1.0" encoding="utf-8"?>\n<Preferences %s/>\n' % " ".join('%s="%s"' % kv for kv in attrs.items())


def config_init(extra_prefs=None):
    """A fresh config volume holding the preferences and the suite's state
    directory: the password file and an open guide writer file."""
    docker("volume", "rm", VOL_CFG, check=False)
    docker("volume", "create", VOL_CFG)
    script = (
        'd="%s"; mkdir -p "$d" %s && cat > "$d/Preferences.xml" && printf %%s "%s" > %s && '
        'printf "*\\n" > %s && chown -R 1000:1000 /config' % (SUPPORT, STATE, ROLE_PASSWORD, PASSWORD_FILE, GUIDE_WRITER_FILE)
    )
    docker("run", "--rm", "-i", "-v", VOL_CFG + ":/config", "alpine", "sh", "-c", script, input=prefs_xml(extra_prefs))


def shim_env(extra=None):
    env = {
        "TZ": "UTC",
        "PLEX_PG_HOST": "pg",
        "PLEX_PG_PORT": "5432",
        "PLEX_PG_DATABASE": "plex",
        "PLEX_PG_USER": "plex",
        "PLEX_PG_PASSWORD": ROLE_PASSWORD,
        "PLEX_PG_PASSWORD_FILE": PASSWORD_FILE,
        "PLEX_PG_SCHEMA": "plex",
        "PLEX_PG_POOL_SIZE": "50",
        "PLEX_PG_POOL_MAX": "100",
        "PLEX_PG_DISABLE_SIGCHLD_IGNORE": "1",
        "PLEX_PG_LOG_LEVEL": "INFO",
        "PLEX_PG_LOG_FILE": "stderr",
        "PLEX_PG_GUIDE_SOCKET": GUIDE_SOCKET,
        "PLEX_PG_GUIDE_WRITER_FILE": GUIDE_WRITER_FILE,
    }
    for pair in os.environ.get("E2E_PLEX_ENV", "").split():
        k, _, v = pair.partition("=")
        env[k] = v
    env.update(extra or {})
    return env


def plex_up(image, media, stock=False, env=None):
    """Starts Plex from `image` on the config volume as it is. A stock image
    takes no shim environment and no suite directory."""
    docker("rm", "-f", PLEX, check=False)
    args = ["run", "-d", "--name", PLEX, "--network", NET, "--network-alias", "plex",
            "-p", "127.0.0.1:%d:32400" % PORT, "-v", VOL_CFG + ":/config", "-v", media + ":/media:ro"]
    if stock:
        args += ["-e", "TZ=UTC"]
    else:
        args += ["-v", HERE + ":/e2e:ro"]
        for k, v in shim_env(env).items():
            args += ["-e", "%s=%s" % (k, v)]
    docker(*args, image)
    if not stock:
        guides_up()


GRACE = 30  # seconds a container gets to stop before it is killed


def plex_restart(stock=False):
    """Stops the server's container and starts it again, on the same
    configuration and database, and returns the seconds the stop took. The
    manager's stand-in goes with the container, so it is started again too."""
    t0 = time.time()
    docker("stop", "-t", str(GRACE), PLEX, timeout=GRACE + 120)
    took = time.time() - t0
    docker("start", PLEX)
    if not stock:
        guides_up()
    return took


def guides_up():
    """Starts guides.py in the Plex container, where the load files and the
    socket are: the manager's half of the guide protocol. The entrypoint
    waits for PostgreSQL first, so the stub is up long before PMS asks."""
    docker("exec", "-d", "-u", "plex", PLEX, "sh", "-c",
           "exec python3 /e2e/guides.py %s >> %s 2>&1" % (GUIDE_SOCKET, GUIDE_LOG))


def plex_exec(cmd, user=None, input=None, check=True, timeout=300, env=None):
    args = ["exec", "-i"] + (["-u", user] if user else [])
    for k, v in (env or {}).items():
        args += ["-e", "%s=%s" % (k, v)]
    args += [PLEX, "sh", "-c", cmd]
    return docker(*args, input=input, check=check, timeout=timeout)


def plex_log():
    """The Plex container's own output: the shim's log, the entrypoint's."""
    code, out, err = docker("logs", PLEX, check=False, timeout=300)
    return out + err


def pms_log():
    """Plex Media Server's log files, oldest first."""
    code, out, _ = plex_exec('cd "%s" 2>/dev/null && for f in "Plex Media Server.5.log" "Plex Media Server.4.log" '
                             '"Plex Media Server.3.log" "Plex Media Server.2.log" "Plex Media Server.1.log" '
                             '"Plex Media Server.log"; do [ -f "$f" ] && cat "$f"; done; true' % LOGS, check=False)
    return out


def pms_grep(needle):
    """The lines of Plex Media Server's logs that hold `needle`, oldest first."""
    code, out, _ = plex_exec('cd "%s" 2>/dev/null && for f in "Plex Media Server.5.log" "Plex Media Server.4.log" '
                             '"Plex Media Server.3.log" "Plex Media Server.2.log" "Plex Media Server.1.log" '
                             '"Plex Media Server.log"; do [ -f "$f" ] && grep -h -F -e "$NEEDLE" "$f"; done; true' % LOGS,
                             check=False, env={"NEEDLE": needle})
    return out.splitlines()


PMS_STAMP = re.compile(r"^(\w{3} \d\d, \d{4} \d\d:\d\d:\d\d)\.(\d+) ")


def pms_time(line):
    """When a line of Plex Media Server's log was written, or None."""
    m = PMS_STAMP.match(line)
    return calendar.timegm(time.strptime(m.group(1), "%b %d, %Y %H:%M:%S")) + float("0." + m.group(2)) if m else None


SHIM_STAMP = re.compile(r"^\[(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d)\] \[(\w+)\] (.*)$")


def shim_lines(log, level=None):
    """The shim's lines in the container's output: (seconds since the epoch,
    level, text)."""
    for line in log.splitlines():
        m = SHIM_STAMP.match(line)
        if m and level in (None, m.group(2)):
            yield log_time(m.group(1)), m.group(2), m.group(3)


def pms_started():
    """When the server process was started, seconds since the epoch, or None."""
    code, out, _ = plex_exec("pid=$(pgrep -o -x 'Plex Media Serv') && ps -o etimes= -p $pid", check=False)
    out = out.strip()
    return time.time() - int(out) if out.isdigit() else None


def crash_reports():
    """The files Plex Media Server left of a crash."""
    code, out, _ = plex_exec('find "%s/Crash Reports" -type f 2>/dev/null; true' % SUPPORT, check=False)
    return out.splitlines()


def pms_pid():
    """The server process's id in its container, or None."""
    code, out, _ = plex_exec("pgrep -o -x 'Plex Media Serv' || pgrep -o -f '/usr/lib/plexmediaserver/Plex Media Server'", check=False)
    out = out.strip().splitlines()
    return int(out[0]) if out and out[0].isdigit() else None


def write_file(path, content, mode="644"):
    """Replaces a file in the Plex container whole, by a rename, as a kubelet
    or the manager does."""
    plex_exec('cat > "%s.tmp" && chmod %s "%s.tmp" && chown plex:plex "%s.tmp" && mv "%s.tmp" "%s"'
              % (path, mode, path, path, path, path), input=content)


def tuner_up(directory):
    docker("rm", "-f", TUNER, check=False)
    docker("run", "-d", "--name", TUNER, "--network", NET, "--network-alias", "tuner",
           "-v", directory + ":/usr/share/nginx/html:ro", TUNER_IMAGE)


def down(volumes=True):
    for c in (PLEX, PG, TUNER):
        docker("rm", "-f", c, check=False)
    if volumes:
        for v in (VOL_PG, VOL_CFG):
            docker("volume", "rm", v, check=False)
        docker("network", "rm", NET, check=False)


# ---------------------------------------------------------------- log reading
def log_time(stamp):
    """A log's "2026-12-31 02:48:08[.924]" in UTC, as seconds since the epoch."""
    return calendar.timegm(time.strptime(stamp[:19], "%Y-%m-%d %H:%M:%S")) + (float(stamp[19:]) if stamp[19:20] == "." else 0)


PG_LINE = re.compile(r"^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d+) UTC \[(\d+)\] (\S*) (.*?) ?(LOG|ERROR|FATAL|PANIC|WARNING|STATEMENT|DETAIL|HINT|CONTEXT):  (.*)$")


def pg_errors(log, role="plex"):
    """The ERROR, FATAL and PANIC entries of `role`'s sessions in a
    PostgreSQL log, each with the statement logged after it."""
    out = []
    last = None
    for line in log.splitlines():
        m = PG_LINE.match(line)
        if not m:
            if last is not None and last.get("open"):
                last["statement"] += "\n" + line
            continue
        when, pid, user, app, level, text = m.groups()
        if last is not None:
            last["open"] = False
        if level in ("ERROR", "FATAL", "PANIC") and user == role:
            last = {"when": when, "at": log_time(when), "pid": pid, "app": app, "level": level, "message": text, "statement": "", "open": False}
            out.append(last)
        elif level == "STATEMENT" and last is not None and last["pid"] == pid and not last["statement"]:
            last["statement"] = text
            last["open"] = True
        else:
            last = None if level not in ("DETAIL", "HINT", "CONTEXT") else last
    return out


PG_STATEMENT = re.compile(r"^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d+) UTC \[(\d+)\] (\S*) (.*?) ?LOG:  (?:statement|execute [^:]*): (.*)$")


def pg_statements(log):
    """Every statement PostgreSQL logged: (seconds since the epoch, backend
    pid, role, application name, the statement's first line)."""
    for line in log.splitlines():
        m = PG_STATEMENT.match(line)
        if m:
            when, pid, user, app, sql = m.groups()
            yield log_time(when), pid, user, app, sql
