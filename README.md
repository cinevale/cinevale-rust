# Cinevale

A video player. Everything beyond the player is a build feature you choose when you build it; a part you leave out
isn't in the program at all. Free software under the GPL-3.0; source only, you build it yourself.

**Status: early.** This is a new program written in Rust. The player works: files, folders and links (live TV
too), hardware decoding, tracks and subtitles, recording, snapshots, a playlist and VLC's menus. The other parts come
next, one by one. Building it needs FFmpeg and libass: see `docs/build.md`.

- **Player:** files, folders as playlists, links and live streams; controls, keys and a menu bar (the system's on
  macOS, in the window on Linux and Windows); tracks, subtitle files, subtitle and audio delay; chapters, bookmarks, Jump to Time,
  A→B loop, next frame; recording and snapshots; audio device, equalizer with presets and
  sliders; video track, deinterlacing, picture adjustments; volume to 125 %. What each does: `docs/features.md`.

## Building

```sh
cargo build --release          # the player
./target/release/cinevale
```

Build features will be listed here as they land (`cargo build --release --features ...`):

- `watch-party`: rooms to watch together over the internet, peer to peer, with a docked panel, chat and synced
  playback.

On macOS no Xcode is needed: the Command Line Tools are enough (GPUI's shaders are compiled when the app starts).

## Developing

Read `AGENTS.md` first: the rules every change follows. `docs/development.md` maps the code and the feature
contract (and how to add a feature); `docs/build.md` covers building, the checks and the fuzz targets.
`scripts/check.sh` runs every check a change must pass; `scripts/fuzz.sh` runs the fuzz targets.

Development-only features (never in a build for users):

- `test-hooks`: a socket in the app's home that drives the app as a user would, for tests: click or hover elements
  by id, press keys, type, read the state as JSON, wait on it, take screenshots, place the window (`window x y w h`). `tests/hooks.py` drives it from Python,
  `cv_test_hooks::client` from Rust (`crates/cv-app/tests/hooks.rs`). Always run it with a scratch home:

  ```sh
  cargo build --features test-hooks
  CINEVALE_HOME=/tmp/cv-scratch ./target/debug/cinevale &
  python3 tests/hooks.py /tmp/cv-scratch click header-settings
  python3 tests/hooks.py /tmp/cv-scratch screenshot /tmp/cv-scratch/settings.png
  python3 tests/hooks.py /tmp/cv-scratch quit
  ```

  Its end-to-end tests run in `scripts/check.sh` and need a display (on Linux, `DISPLAY` or `WAYLAND_DISPLAY`, e.g.
  under Xvfb). On Linux without a display, `check.sh` runs them under `xvfb-run -a` if it's installed and names them
  as skipped if not; under `CI` (or `CV_REQUIRE_DISPLAY=1`) a missing display fails them instead of skipping.
- `demo`: a feature that uses every part of the feature contract.
