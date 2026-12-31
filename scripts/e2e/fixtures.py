#!/usr/bin/env python3
"""fixtures.py: the media and the tuner the end-to-end suite runs on.

    fixtures.py media <dir>     the library: movies/, tv/, music/ (made once, with ffmpeg)
    fixtures.py tuner <dir>     an HDHomeRun stub's files and an XMLTV guide starting now

The library is a few seconds of test pattern and tone per file, named so a
Plex library on the Personal Media agent reads every title, year, season and
episode from the path alone: nothing in the suite's core depends on what
plex.tv knows. What each file is for is in MOVIES, SHOWS and ALBUMS below;
suite.py asserts against these tables, so a title, a duration or a track
count is stated once.
"""
import calendar
import html
import json
import os
import shutil
import subprocess
import sys
import time

# (title, year, seconds, what makes the file particular); the year is set by
# an edit (scan.fields), the rest is read from the file.
#   audio2: a second audio track tagged Japanese
#   subs:   an embedded English subtitle track
#   srt:    an English .srt beside the file
#   hd:     1280x720 instead of 320x240
MOVIES = [
    ("100% Wolf Moon", 2022, 5, ()),
    ("alpha centauri", 2019, 6, ()),
    ("Alpha Dawn", 2001, 7, ("srt",)),
    ("Beta Station", 2019, 8, ("audio2",)),
    ("Éclair au Café", 2010, 9, ()),
    ("Gamma Ray", 1999, 10, ("subs",)),
    ("O'Brien's Law", 2015, 11, ()),
    ("The Zebra Crossing", 2020, 12, ("hd",)),
]

# Plex sorts on title_sort: the article dropped, case and accents folded
# (ICU), digits before letters.
MOVIES_BY_TITLE_SORT = ["100% Wolf Moon", "alpha centauri", "Alpha Dawn", "Beta Station", "Éclair au Café",
                        "Gamma Ray", "O'Brien's Law", "The Zebra Crossing"]

# (show, year, {season: episodes})
SHOWS = [
    ("Rig Show One", 2020, {1: 3, 2: 3}),
    ("Second Series", 2021, {1: 3}),
]
EPISODE_SECONDS = 5

# (artist, album, year, [track titles]); "Shared Title" is on two albums of
# one artist, which is what a listing grouped by title has to keep apart.
ALBUMS = [
    ("Rig Artist One", "First Album", 2001, ["Opening", "Shared Title", "Closing"]),
    ("Rig Artist One", "Second Album", 2005, ["Shared Title", "Middle Piece", "Finale"]),
    ("Second Band", "Debut", 2010, ["Hello", "World", "Again"]),
    ("Second Band", "Follow Up", 2012, ["One More", "Two More", "Three More"]),
]
TRACK_SECONDS = 4

SRT = "1\n00:00:01,000 --> 00:00:03,000\nA line of subtitle.\n\n2\n00:00:03,500 --> 00:00:04,500\nAnother line.\n"


def ffmpeg(args):
    subprocess.run(["ffmpeg", "-v", "error", "-y", *args], check=True)


def movie_path(root, title):
    """No year in the name: on the Personal Media agent Plex's movie scanner
    keeps a "(2001)" in the title and reads no year from it. The suite sets
    each film's year with an edit instead."""
    return os.path.join(root, "movies", title, title + ".mkv")


def episode_path(root, show, year, season, episode):
    name = "%s (%d)" % (show, year)
    return os.path.join(root, "tv", name, "Season %02d" % season, "%s - S%02dE%02d.mkv" % (name, season, episode))


def track_path(root, artist, album, index, title):
    return os.path.join(root, "music", artist, album, "%02d - %s.flac" % (index, title))


def video(path, seconds, kinds=(), tone=440):
    if os.path.exists(path):
        return
    os.makedirs(os.path.dirname(path), exist_ok=True)
    size = "1280x720" if "hd" in kinds else "320x240"
    args = ["-f", "lavfi", "-i", "testsrc2=size=%s:rate=24:duration=%d" % (size, seconds),
            "-f", "lavfi", "-i", "sine=frequency=%d:duration=%d" % (tone, seconds)]
    maps = ["-map", "0:v", "-map", "1:a"]
    meta = ["-metadata:s:a:0", "language=eng"]
    n = 2
    if "audio2" in kinds:
        args += ["-f", "lavfi", "-i", "sine=frequency=%d:duration=%d" % (tone * 2, seconds)]
        maps += ["-map", "%d:a" % n]
        meta += ["-metadata:s:a:1", "language=jpn"]
        n += 1
    srt = path[:-4] + ".tmp.srt"
    if "subs" in kinds:
        with open(srt, "w") as f:
            f.write(SRT)
        args += ["-i", srt]
        maps += ["-map", "%d:s" % n]
        meta += ["-c:s", "srt", "-metadata:s:s:0", "language=eng"]
    tmp = path + ".tmp.mkv"
    ffmpeg(args + maps + ["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", "24",
                          "-c:a", "aac", "-b:a", "64k"] + meta + [tmp])
    os.replace(tmp, path)
    if os.path.exists(srt):
        os.remove(srt)
    if "srt" in kinds:
        with open(path[:-4] + ".en.srt", "w") as f:
            f.write(SRT)


# A photo library: (album, title, the day it was taken). The day is the
# file's modification time, which is what Plex dates a photo by when the
# file says nothing itself.
PHOTOS = [
    ("Album One", "First Light", "2024-01-15"),
    ("Album One", "Second Glance", "2024-02-15"),
    ("Album One", "Third Time", "2024-03-15"),
    ("Album Two", "Fourth Wall", "2024-04-15"),
    ("Album Two", "Fifth Element", "2024-05-15"),
]


def photo_path(root, album, title):
    return os.path.join(root, "photos", album, title + ".jpg")


def photo(path, day, hue):
    if not os.path.exists(path):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        tmp = path + ".tmp.jpg"
        ffmpeg(["-f", "lavfi", "-i", "testsrc2=size=640x480:rate=1", "-vf", "hue=h=%d" % hue, "-frames:v", "1", tmp])
        os.replace(tmp, path)
    taken = calendar.timegm(time.strptime(day + " 12:00:00", "%Y-%m-%d %H:%M:%S"))
    os.utime(path, (taken, taken))


def track(path, artist, album, year, index, title, tone):
    if os.path.exists(path):
        return
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".tmp.flac"
    ffmpeg(["-f", "lavfi", "-i", "sine=frequency=%d:duration=%d" % (tone, TRACK_SECONDS), "-c:a", "flac",
            "-metadata", "artist=" + artist, "-metadata", "album_artist=" + artist, "-metadata", "album=" + album,
            "-metadata", "title=" + title, "-metadata", "track=%d" % index, "-metadata", "date=%d" % year, tmp])
    os.replace(tmp, path)


def make_media(root):
    if not shutil.which("ffmpeg"):
        raise SystemExit("fixtures: ffmpeg is not on PATH (it makes the sample media)")
    tone = 300
    for title, year, seconds, kinds in MOVIES:
        tone += 20
        video(movie_path(root, title), seconds, kinds, tone)
    for show, year, seasons in SHOWS:
        for season, count in seasons.items():
            for ep in range(1, count + 1):
                tone += 20
                video(episode_path(root, show, year, season, ep), EPISODE_SECONDS, (), tone)
    for artist, album, year, titles in ALBUMS:
        for i, title in enumerate(titles, 1):
            tone += 20
            track(track_path(root, artist, album, i, title), artist, album, year, i, title, tone)
    for i, (album, title, day) in enumerate(PHOTOS, 1):
        photo(photo_path(root, album, title), day, 60 * i)
    # A film for the scan checks to add and take away again.
    video(os.path.join(root, "spare", "Delta Late.mkv"), 5, (), 900)


# ---------------------------------------------------------------- tuner
CHANNELS = ["9001", "9002", "9003", "9004"]
DEVICE_ID = "E2E0CAFE"
HOURS = 24

# What each channel shows, hour after hour, cycled. A title with an
# apostrophe, a series with numbered episodes, films, a sports event and a
# title outside ASCII: the shapes PMS's loader and its lookups have tripped
# over (CHANGELOG, clusterplex.47 to .49).
PROGRAMMES = [
    '<title lang="en">America\'s Funniest Home Videos</title><sub-title>Episode %(n)d</sub-title><desc>Clips.</desc>'
    '<category>Comedy</category><category>Series</category><episode-num system="xmltv_ns">3.%(n)d.</episode-num>',
    '<title lang="en">Element Soup</title><sub-title>Part %(n)d</sub-title><desc>A description of the soup.</desc>'
    '<credits><director>Dir Ector</director><actor role="Lead">Act Orone</actor></credits><date>20190304</date>'
    '<category>Drama</category><category>Series</category><episode-num system="xmltv_ns">1.%(n)d.</episode-num>'
    '<rating system="VCHIP"><value>TV-14</value></rating>',
    '<title>Movie Typical %(n)d</title><desc>A film.</desc><date>1993</date><category>Movie</category><category>Comedy</category>',
    '<title>Sports Live</title><sub-title>Team %(n)d vs Team D</sub-title><category>Sports event</category>'
    '<category>Sports</category><live/><new/>',
    '<title>Ünïcødé — “Quoted” &amp; More</title><sub-title>Ep: ½ %(n)d</sub-title>'
    '<episode-num system="xmltv_ns">0.%(n)d.</episode-num>',
    '<title>Title Only %(n)d</title>',
]


# What Plex makes of each of PROGRAMMES: its type, the title it is listed
# under (a show's for an episode) and the episode's own title.
AIRS_AS = [
    ("episode", "America's Funniest Home Videos", "Episode %d"),
    ("episode", "Element Soup", "Part %d"),
    ("movie", "Movie Typical %d", None),
    ("movie", "Sports Live", None),
    ("episode", "\u00dcn\u00efc\u00f8d\u00e9 \u2014 \u201cQuoted\u201d & More", "Ep: \u00bd %d"),
    ("movie", "Title Only %d", None),
]

BACK = 2  # hours of the guide that have ended when it is made: what PMS purges


def guide_start(now=None):
    """The hour a guide made now begins at, seconds since the epoch."""
    now = int(now if now is not None else time.time())
    return now - now % 3600 - BACK * 3600


def schedule(start):
    """Every airing of the guide that begins at `start`: (channel, begins,
    ends, programme, n), `programme` an index into PROGRAMMES."""
    return [(c, start + h * 3600, start + (h + 1) * 3600, (h + ci) % len(PROGRAMMES), h + 1)
            for ci, c in enumerate(CHANNELS) for h in range(HOURS)]


def tuner_start(root):
    """The start of the guide the stub under `root` serves now."""
    with open(os.path.join(root, "hdhr", "x1", "start")) as f:
        return int(f.read())


def make_tuner(root, start, base="http://tuner/hdhr/x1", marker=""):
    """Writes the stub under <root>/hdhr/x1 for the guide that begins at
    `start` and returns how many programmes it lists. `marker` is appended
    to the first series' description, so a second guide differs from the
    first in a way a load has to write."""
    out = os.path.join(root, "hdhr", "x1")
    os.makedirs(out, exist_ok=True)
    xml = ['<?xml version="1.0" encoding="UTF-8"?>', '<tv generator-info-name="pgpe2e" source-info-name="x1">']
    for c in CHANNELS:
        xml.append('<channel id="%s"><display-name>E2E %s</display-name></channel>' % (c, c))
    count = 0
    stamp = lambda t: time.strftime("%Y%m%d%H%M%S +0000", time.gmtime(t))  # noqa: E731
    for c, begins, ends, programme, n in schedule(start):
        body = PROGRAMMES[programme] % {"n": n}
        if marker:
            body = body.replace("<desc>Clips.</desc>", "<desc>Clips. %s</desc>" % html.escape(marker))
        xml.append('<programme start="%s" stop="%s" channel="%s">%s</programme>' % (stamp(begins), stamp(ends), c, body))
        count += 1
    xml.append("</tv>")
    # Replaced whole: PMS may be fetching the guide while a check rewrites it.
    with open(os.path.join(out, "xmltv.xml.tmp"), "w", encoding="utf-8") as f:
        f.write("\n".join(xml) + "\n")
    os.replace(os.path.join(out, "xmltv.xml.tmp"), os.path.join(out, "xmltv.xml"))
    with open(os.path.join(out, "start"), "w") as f:
        f.write("%d\n" % start)
    with open(os.path.join(out, "discover.json"), "w") as f:
        json.dump({"FriendlyName": "pgpe2e x1", "Manufacturer": "Silicondust", "ModelNumber": "HDTC-2US",
                   "FirmwareName": "hdhomeruntc_atsc", "FirmwareVersion": "20150826", "DeviceID": DEVICE_ID,
                   "DeviceAuth": "pgpe2e", "TunerCount": 2, "BaseURL": base, "LineupURL": base + "/lineup.json"}, f)
    with open(os.path.join(out, "lineup_status.json"), "w") as f:
        json.dump({"ScanInProgress": 0, "ScanPossible": 1, "Source": "Cable", "SourceList": ["Cable"]}, f)
    with open(os.path.join(out, "lineup.json"), "w") as f:
        json.dump([{"GuideNumber": c, "GuideName": "E2E " + c, "URL": base + "/stream/" + c} for c in CHANNELS], f)
    with open(os.path.join(out, "device.xml"), "w") as f:
        f.write('<?xml version="1.0" encoding="UTF-8"?><root xmlns="urn:schemas-upnp-org:device-1-0"><specVersion>'
                '<major>1</major><minor>0</minor></specVersion><URLBase>%s</URLBase><device><deviceType>'
                'urn:schemas-upnp-org:device:MediaServer:1</deviceType><friendlyName>pgpe2e x1</friendlyName>'
                '<manufacturer>Silicondust</manufacturer><modelName>HDTC-2US</modelName><modelNumber>HDTC-2US</modelNumber>'
                '<serialNumber>%s</serialNumber><UDN>uuid:%s</UDN></device></root>' % (base, DEVICE_ID, DEVICE_ID))
    return count


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in ("media", "tuner"):
        raise SystemExit(__doc__)
    if sys.argv[1] == "media":
        make_media(sys.argv[2])
    else:
        print(make_tuner(sys.argv[2], guide_start()), "programmes")
