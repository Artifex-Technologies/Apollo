<p align="center"><img src="apollo.svg" width="112" alt="Apollo icon"></p>

<h1 align="center">Apollo</h1>

<p align="center">Watch the channels you like, without an account.</p>

<p align="center">
  <a href="#try-it">Try it</a> ·
  <a href="docs/DETAILS.md">How it works</a>
</p>

<p align="center"><a href="LICENSE"><img src="https://img.shields.io/badge/license-MPL--2.0-blue.svg" alt="License"></a></p>

<p align="center"><img src="docs/pictures/home.png" width="860" alt="Home: the newest video from the subscribed channels on a wide card, and the next ones below it"></p>

Apollo is the video app of the [Yggdrasil](https://github.com/Artifex-Technologies/Yggdrasil) desktop. **Your subscriptions, your history,
and your saved videos stay on this computer.** Nobody else keeps a copy.

## What it does

- **Home** shows the newest videos of your channels, in order, with no suggestions in between.
- **Plays in the window,** goes on small in the corner while you look around, or moves to a window of its own.
- **Listen** plays only the sound. Chapters jump, and a video goes on where you stopped.
- **Downloads** a video or its sound into `~/Videos/Apollo`.
- **Brings your subscriptions** from NewPipe, FreeTube, OpenTubeX, or Google Takeout, and gives them back for NewPipe.

## What it looks like

<p align="center"><img src="docs/pictures/playing.png" width="860" alt="A video paused halfway, with the controls over the picture and its chapters below"></p>
<p align="center"><sub>A video with its chapters. The channels and videos in these pictures are made up.</sub></p>

## Try it

Apollo is not in Agora or a package repository. On Labyrinth OS or another Arch system, build it from a checkout:

```sh
cd pkgbuild && makepkg -si
apollo                      # or: apollo LINK, apollo --search WORDS
```

## Good to know

- YouTube's terms do not allow other apps or downloading. Like NewPipe, FreeTube, and yt-dlp, Apollo leaves that decision to you.
- [yt-dlp](https://github.com/yt-dlp/yt-dlp) does the fetching. When YouTube changes something, it needs an update first.
- A jump to a part that is not loaded yet waits for it.

Apollo was written from the features of NewPipe (GPL-3.0) and OpenTubeX (AGPL-3.0), not from their code.
