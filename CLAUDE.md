# Ratatoskr: notes for Claude Code

Push every commit as you make it; don't ask me first. Before pushing, check the diff names no host name, network address, SSID,
MAC address, account, cookie or token.

- This repository is **private** (2026-11-08: the app, then called Huginn, moved out of the public Yggdrasil repository; its three
  earlier commits stay in Yggdrasil's history). Ratatoskr stays out of Labyrinth's public package repository and Agora's catalog: it
  is built and installed on my own machines only (`cd pkgbuild && makepkg -si`), like Icarus.
- Yggdrasil's look and settings (`yggdrasil-ui`, `yggdrasil-conf`) and the player (`yggdrasil-player`) come from Yggdrasil's public
  repository, pinned by `rev` in `app/Cargo.toml`: move the rev (all three together) to take Yggdrasil's changes.
- `cargo test --release` must pass; no test needs the network or YouTube.
- Called Huginn until 2026-11-15 (repository Artifex-Technologies/Huginn, now redirected here). `app/src/migrate.rs` moves Huginn's
  files on every start until they are gone; it and the `huginn` link in `pkgbuild/PKGBUILD` are removed in the release after 1.0.0.
- `ratatoskr-core` has no UI and no desktop-only code, so an iOS app can use it later.
