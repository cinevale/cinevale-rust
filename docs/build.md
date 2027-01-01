# Building Cinevale

Cinevale is source only: you build it yourself. The Rust version is pinned in `rust-toolchain.toml`; `rustup` installs
it on the first build.

## What you need

- **Rust** through [rustup](https://rustup.rs).
- **The player's libraries:** FFmpeg (7 or newer) to decode, libass (0.17 or newer) for subtitles, and `pkg-config` to
  find them; hardware decoding (VideoToolbox, VA-API, NVDEC) is loaded at run time, nothing to install.
- **macOS:** the Command Line Tools (`xcode-select --install`), then `brew install ffmpeg libass pkgconf`. Xcode
  isn't needed: GPUI's shaders are compiled when the app starts, once.
- **Linux:** a C compiler, `pkg-config`, Fontconfig, the Wayland and X11 libraries and the Vulkan loader, plus your
  GPU's Vulkan driver; FFmpeg's and libass's development files, ALSA, and libclang (for FFmpeg's bindings). On Debian
  and Ubuntu:

  ```sh
  sudo apt install build-essential pkg-config libfontconfig-dev \
    libwayland-dev libxkbcommon-dev libxcb1-dev libxkbcommon-x11-dev libvulkan1 \
    libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev \
    libass-dev libasound2-dev libclang-dev
  ```

  Fedora and Arch: see [GPUI's Linux page](https://github.com/cinevale/gpui/blob/main/docs/src/platforms/linux.md).
- **Windows:** not built or tested yet.

## Build and run

```sh
cargo build --release
./target/release/cinevale
```

`cargo build` gives the player alone. Every other part is a build feature, off unless chosen
(`cargo build --release --features ...`); the README lists them as they land. A part left out isn't in the program.

The app keeps its files in `~/.cinevale-next` (the name is provisional), or in `$CINEVALE_HOME` when set. To try a
build without touching your own data, give it a scratch home:

```sh
CINEVALE_HOME=/tmp/cv-scratch ./target/release/cinevale
```

## Checks and tests

`scripts/check.sh` runs what every change must pass: `cargo fmt`, `clippy` with warnings as errors, every test (doc
tests included), `cargo deny`, each build feature on its own (`cargo hack`) and `cargo audit`. A check whose tool
isn't installed is skipped and named at the end, and the script exits 2: install it and run again before a pull
request.

```sh
cargo install --locked cargo-deny cargo-hack cargo-audit
```

The end-to-end tests start the real app and drive it through its test hooks, so they need a display. The player's
use the small clips in `crates/cv-app/tests/media`; one plays a 1080p reference clip with hardware decoding when
`CINEVALE_MEDIA` points at gpui-video's reference media (its `scripts/fetch-media.sh`), and says it skipped otherwise
(`CV_REQUIRE_MEDIA=1` makes that a failure). With `--features watch-party`, two apps meet in a room on a DHT node the
test starts on 127.0.0.1 (`CINEVALE_ROOM_DHT`, read only by test builds), and the guest follows the host's playback of
that clip. The 1,000-open test runs on purpose:
`cargo test -p cv-app --features test-hooks --test hooks -- --ignored opens_and_stops`. On Linux without
one, `check.sh` runs them under `xvfb-run` (Debian: `sudo apt install xvfb`).

`scripts/fuzz.sh [SECONDS] [TARGET...]` runs the fuzz targets in `fuzz/` (default: 10 minutes each) on the stable
toolchain; it needs a C++ compiler for libFuzzer. With nightly Rust and `cargo-fuzz` installed, `cargo fuzz run
<target>` from the repository root works too, adding the address sanitizer. A crash leaves its input in
`fuzz/artifacts/<target>/`: turn it into a regression test in the crate it found.
