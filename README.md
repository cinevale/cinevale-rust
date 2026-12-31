# Cinevale

A video player. Everything beyond the player is a build feature you choose when you build it; a part you leave out
isn't in the program at all. Free software under the GPL-3.0; source only, you build it yourself.

**Status: early.** This is a new program written in Rust. Today it plays a video file, with hardware decoding,
through its test hooks (`player.file <path>`); the player's controls and menus come next, then the other parts one by
one. Building it needs FFmpeg and libass: see `docs/build.md`.

## Building

```sh
cargo build --release          # the player
./target/release/cinevale
```

Build features will be listed here as they land (`cargo build --release --features ...`).

On macOS no Xcode is needed: the Command Line Tools are enough (GPUI's shaders are compiled when the app starts).

## Developing

Read `AGENTS.md` first: the rules every change follows. `docs/development.md` maps the code and the feature
contract (and how to add a feature); `docs/build.md` covers building, the checks and the fuzz targets.
`scripts/check.sh` runs every check a change must pass; `scripts/fuzz.sh` runs the fuzz targets.

Development-only features (never in a build for users):

- `test-hooks`: a socket in the app's home that drives the app as a user would, for tests: click or hover elements
  by id, press keys, type, read the state as JSON, wait on it, take screenshots. `tests/hooks.py` drives it from Python,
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
