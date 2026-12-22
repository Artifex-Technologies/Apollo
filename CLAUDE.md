# Apollo: notes for Claude Code

Work lands through pull requests: one per finished item, on a branch named after its ID, merged with a merge commit once CI is green (`gh pr merge --merge --delete-branch`); don't ask me first. Small doc fixes may go straight to main. Before pushing, check the diff names no host name, network address, SSID,
MAC address, account, cookie or token.

- This repository is **public** since 2026-12-11 (2026-11-08: the app, under its first name, moved out of the Yggdrasil repository; its
  three earlier commits stay in Yggdrasil's history). Apollo stays out of Labyrinth's public package repository and Agora's catalog: it
  is built and installed on my own machines only (`cd pkgbuild && makepkg -si`), like Icarus.
- Yggdrasil's look and settings (`yggdrasil-ui`, `yggdrasil-conf`) and the player (`yggdrasil-player`) come from Yggdrasil's public
  repository, pinned by `rev` in `app/Cargo.toml`: move the rev (all three together) to take Yggdrasil's changes.
- `cargo test --release` must pass; no test needs the network or YouTube.
- The app had two earlier names (the README's history note). `app/src/migrate.rs` moves their files on every start until they are
  gone; it and the old commands' links in `pkgbuild/PKGBUILD` stay through the first release after 1.0.0 and go in the one after.
- `apollo-core` has no UI and no desktop-only code, so an iOS app can use it later.
