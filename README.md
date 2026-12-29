# Apollo
[![License](https://img.shields.io/badge/license-MPL--2.0-blue.svg)](LICENSE)

> Built and installed from source (`cd pkgbuild && makepkg -si`); not offered in Agora or Labyrinth's package repository. It uses Yggdrasil's look and player from Yggdrasil's public repository.

Yggdrasil's video app: videos without an account, laid out like Agora. Named Apollo on 2026-11-25: short, easy to remember and
near the top of the app list. Its icon is a play button sending out waves.

![Home: the newest video from the subscribed channels on a wide card, and the next ones below it](docs/screenshots/home.png)

![A video paused half-way in the window, with the controls over the picture and its chapters below](docs/screenshots/playing.png)

The channels and videos in these pictures are made up; `scripts/screenshots.sh --from ../Apollo` in a checkout of Yggdrasil beside this
one takes them again, without a network ([tests/screenshots](tests/screenshots)).

History: called **Huginn** until 2026-11-15 (also the name of a large open-source project) and **Ratatoskr** until 2026-11-25. The
package `apollo-git` replaces `ratatoskr-git` and `huginn-git`, and on its first start the app moves the old names' files to the new
one (library, settings, picture cache, `~/Videos/Ratatoskr` or `~/Videos/Huginn` when the settings use it, a pinned dock entry): a
rename, never a copy, and nothing already in the new place is overwritten; `apollo --migrate` does only that and says what it moved.
The old `ratatoskr` and `huginn` commands still start it through the first release after 1.0.0; the release after that removes them.

- **Home:** the newest videos from your subscriptions (no account: they are kept on this computer).
- **Search, channels, saved videos, history.**
- **Play** inside the window, with the controls over the picture (Space, Left/Right 10 s, M, F full screen, Esc). Go elsewhere in the
  app and it keeps playing small in the corner, as on YouTube's phone apps; **pop out** moves it to yggdrasil-player's own window at
  the same second. **Listen** plays the sound only; **chapters** jump; a video watched before goes on where it stopped.
- **Downloads** of a video or its sound into `~/Videos/Apollo`.
- A channel's name on a video card opens the channel.
- **Bring your subscriptions** from NewPipe (its export), FreeTube or OpenTubeX (`profiles.db`) or Google Takeout
  (`subscriptions.csv`); export them for NewPipe again.
- `apollo LINK` opens a YouTube video or channel link (`--play` starts it, `--mini` starts it in the corner, `--mute` without sound);
  `apollo --search WORDS` searches.

How it works: `apollo-core` (no UI, so an iOS app can use it later) has the library and one small extractor interface; on the desktop
the extractor is [yt-dlp](https://github.com/yt-dlp/yt-dlp), which keeps up with YouTube's changes. The subscriptions feed comes from
each channel's RSS feed instead (its long-form uploads, so no Shorts), eight channels at a time, newest first by upload time across all
channels; a channel whose feed does not answer falls back to yt-dlp's listing, whose upload times are approximate ("3 days ago", as
the channel's page says it). RSS feeds give no video length: once the feed is shown, the lengths of Home's cards come from the
channels' listings in the background, one yt-dlp at a time. Pictures come only from YouTube's picture hosts, in 1280 x 720 where they
are drawn large and the video has one.
Playing: YouTube refuses stream requests that do not come from the kind of client the stream was issued to, so
yt-dlp downloads the streams into `~/.cache/yggdrasil-player/streams` and the player (libVLC, the same engine as yggdrasil-player)
plays from that file while it fills, through a relay on 127.0.0.1. A jump to a part not downloaded yet waits for it; the files are
deleted when playing stops. Your subscriptions, history and saved videos are in `~/.local/share/yggdrasil/apollo`; settings in
`~/.config/yggdrasil/apollo.conf`.

Two Apollos can be open at once (a YouTube link clicked elsewhere starts another one). What one of them saves is joined with what the
other has saved, channel by channel and video by video, and a window shows it once you go back to it. What you take off in one is gone
in both, unless you watched the same video again in the other meanwhile: then it stays in the history. An Apollo from before
2026-12-24 that is still open joins nothing: its saves go over the others'. Nor can Apollo join what a program brings that keeps this
folder the same on two computers: use one of them at a time.

No account keeps a copy of those lists, so Apollo never writes over one it could not read: a damaged file is kept beside the others
under a name that says so (`history.damaged-2026-12-05-170020Z.json`, the time in UTC), and its list starts empty, or goes on as the
window has it when that happened while Apollo was open. A mended one can go back under its old name, also while Apollo is open: the
list then goes on from there. A file that cannot be read at all stays as it is, and that list is not saved until Apollo starts again
and can read it. The window says which list it was, and says so too when one could not be saved.

Written from the features of NewPipe (GPL-3.0) and OpenTubeX (AGPL-3.0), not from their code.

Note: YouTube's terms do not allow third-party apps or downloading; like NewPipe, FreeTube and yt-dlp, Apollo is offered for people to
decide for themselves.

## Version

`VERSION` is Apollo's own version (1.0.0 since 2026-11-11, its first numbered release); its package is `apollo-git` `VERSION-<build number>` (pkgbuild/). How the numbers work and how to make a release: [Labyrinth_OS docs/VERSIONING.md](https://github.com/Artifex-Technologies/Labyrinth_OS/blob/main/docs/VERSIONING.md).
