# shellcheck shell=bash disable=SC2034,SC2154 # read by Yggdrasil's scripts/screenshots.sh, never run by itself
# Apollo's pictures in docs/screenshots, made again from an Yggdrasil checkout, on its headless compositor in a sandbox without a
# network:
#
#   scripts/screenshots.sh --from ../Apollo
#
# The channels and videos are made up (videos.json) and their pictures drawn for this (pictures/: no photo, nothing taken from
# anywhere); library.py puts them where Apollo keeps its own, and bin/yt-dlp answers in yt-dlp's place. Needs python3 and ffmpeg.
shots() {
    shot home                           desktop app apollo
    shot home-light                     desktop app apollo
    shot playing                        desktop app apollo --play "https://www.youtube.com/watch?v=example0011"
    shot search                         desktop app apollo --search garden
    shot channel                        desktop app apollo --mini "https://www.youtube.com/watch?v=example0011"
    shot subscriptions                  desktop app apollo
}

WINDOW="window 320 130 1280 800; wait 3"
ACTIONS=(
    [home]="$WINDOW"
    [home-light]="$WINDOW"
    # half-way along the seek bar, paused first so its controls stay; scrolled to the chapters (a window's first scroll does nothing)
    [playing]="$WINDOW; key space; wait 1; tap 1057 666; wait 1; pointer 1200 780; pointer-move 4 4; wait 1; scroll 5; wait 1; scroll 160; wait 1; pointer 1750 600; wait 1"
    [search]="$WINDOW"
    # a channel in the sidebar, while the video plays on in the corner
    [channel]="$WINDOW; tap 380 602; pointer 1750 600; wait 2"
    [subscriptions]="$WINDOW; tap 386 242; pointer 1750 600; wait 1"
)

# Each picture starts from the same library, whatever the one before did to it.
before_app() {
    local here=$APP/tests/screenshots
    case ":$PATH:" in *":$here/bin:"*) ;; *) export PATH=$here/bin:$PATH ;; esac
    python3 -B "$here/library.py"
}
