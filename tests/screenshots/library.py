"""Apollo's own files for its pictures, from videos.json: subscriptions, feed, history and saved videos with times relative to now
(so nothing looks old, whenever they are taken), the pictures in Apollo's cache under the names it looks for (app/src/jobs.rs,
`fetch_picture`), and the film of the video that plays. shots.sh runs it in the sandbox, as its made-up account, before each picture.
"""

import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent


def published(video, now):
    """A video's upload time (Unix seconds) and day (UTC, as yt-dlp writes it)."""
    at = int(now - video["hours_ago"] * 3600)
    return at, time.strftime("%Y%m%d", time.gmtime(at))


def thumbnail(video):
    return f"https://i.ytimg.com/vi/{video['id']}/hq720.jpg"


def avatar(key):
    return f"https://yt3.ggpht.com/example-{key}=s176"


def cached_name(url):
    """The file name Apollo gives a picture in its cache."""
    h = 1469598103934665603
    for b in url.encode():
        h = ((h ^ b) * 1099511628211) % 2**64
    return f"{h:016x}.jpg"


def main():
    if os.environ.get("USER") != "example":
        sys.exit("library.py: only for the made-up account in the sandbox (scripts/screenshots.sh runs it)")
    home, now = Path(os.environ["HOME"]), int(time.time())
    made_up = json.loads((HERE / "videos.json").read_text())
    channels = made_up["channels"]

    def channel(key):
        c = channels[key]
        return {"id": c["id"], "name": c["name"], "avatar": avatar(key), "followers": c["followers"]}

    def video(v, length):
        at, day = published(v, now)
        c = channels[v["channel"]]
        return {
            "id": v["id"], "title": v["title"], "channel": c["name"], "channel_id": c["id"], "duration": v["duration"] if length else None,
            "views": v["views"], "published": day, "published_at": at, "thumbnail": thumbnail(v), "live": False,
        }  # fmt: skip

    by_id = {v["id"]: v for v in made_up["videos"]}
    # one channel is not subscribed to, for the search to find
    subscribed = [k for k, c in channels.items() if c.get("subscribed", True)]
    # the feed as the channels' RSS feeds give it: no lengths (the README says so)
    latest = [v for v in made_up["videos"] if v["channel"] in subscribed]
    feed = [{"video": video(v, False), "seen": now - 600, "place": i} for i, v in enumerate(latest)]
    files = {
        "subscriptions": sorted((channel(k) for k in subscribed), key=lambda c: c["name"].lower()),
        # refreshed ten minutes ago, so Apollo does not look for new videos when it opens
        "feed": {"refreshed": now - 600, "items": feed},
        "history": [{"video": video(by_id[i], True), "at": now - 86400 * (n + 1), "position": None} for n, i in enumerate(made_up["watched"])],
        "saved": [video(by_id[i], True) for i in made_up["saved"]],
    }
    library = home / ".local/share/yggdrasil/apollo"
    shutil.rmtree(library, ignore_errors=True)
    library.mkdir(parents=True)
    for name, content in files.items():
        (library / f"{name}.json").write_text(json.dumps(content))

    pictures = home / ".cache/yggdrasil/apollo/img"
    pictures.mkdir(parents=True, exist_ok=True)
    for v in made_up["videos"]:
        shutil.copy(HERE / "pictures" / f"{v['picture']}.jpg", pictures / cached_name(thumbnail(v)))
    for key in channels:
        shutil.copy(HERE / "pictures" / f"channel-{key}.jpg", pictures / cached_name(avatar(key)))

    # the film: one still for the video's whole length, a picture a second, which the yt-dlp stand-in hands to the player
    films = home / ".cache/made-up-films"
    films.mkdir(parents=True, exist_ok=True)
    for v in made_up["videos"]:
        film = films / f"{v['id']}.mp4"
        if "film" in v and not film.exists():
            subprocess.run(
                ["ffmpeg", "-loglevel", "error", "-loop", "1", "-framerate", "1", "-i", HERE / "pictures" / f"{v['film']}.jpg",
                 "-t", str(v["duration"]), "-vf", "scale=1920:1080:flags=lanczos", "-c:v", "libx264", "-preset", "veryfast", "-tune", "stillimage", "-g", "10", "-pix_fmt", "yuv420p",
                 "-movflags", "+faststart", film],
                check=True, stdin=subprocess.DEVNULL,
            )  # fmt: skip


if __name__ == "__main__":
    main()
