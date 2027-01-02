# Developing Cinevale

Read `AGENTS.md` first: the rules every change follows (ownership of tasks, the UI thread, trust boundaries, tests).
This page is the map: where things are, the one way a feature plugs in, and how to add one. `docs/build.md` covers
building, the checks and the fuzz targets.

## Layout

```
crates/
  cv-core          the shared basics: the home folder (`home`), atomic and stoppable file writes (`fs`), errors and
                   the secret scrubber (`error`), owned threads (`task`), generation numbers for work that can be
                   overtaken (`generation`), ids, time, names, and settings and secrets (`settings`)
  cv-db            SQLite on one thread, every call async; per-feature migrations, an integrity check at open
  cv-net           HTTP: replies capped as they arrive, checked redirects, public hosts only for requests nobody aimed
  cv-player-rules  the player's rules as pure functions: links, header text, recording names, times and track
                   labels, picture shapes, the live clock, when the controls hide, the mini player's frame
  cv-ui            the look: the theme, the font, icons and the shared components (button, text field, dialog, toast)
  cv-app-api       the feature contract: the `Feature` trait, `Services`, UI contributions
  cv-test-hooks    the test hooks' protocol, socket server and Rust client (feature `test-hooks`)
  room-protocol    `cv-room-protocol`, the watch-party protocol's rules: the canonical codec, signature domains,
                   invite codes, room keys, the signed room ledger and its limits, tickets and re-keys, the takeover
                   and election rules, wire messages and their checks, text cleaning, drift; no I/O
  watch-party      `cv-watch-party`, the watch-party feature: so far its network (`transport`: the trait the room
                   engine runs on, peeroxide over our fork, an in-memory test network), the install identity, each
                   link's state machine (`link`) and the room engine (`engine`: create, join, approve, chat, leave;
                   the host's kicks with their re-keys, catch-up, new invite codes, closing invitations, ending,
                   handing over; succession: rosters, elections, the fallback, takeovers judged against who is linked;
                   playback: the host's state placed on each member's clock, control requests, ready states; shared
                   titles), the playback controller (`sync`, pure), sharing and following (`share`: checks, the
                   follower, `party_share`), the app side (`app`: the feature, its room service, the player's
                   `PlaybackSync`, the `RoomShare` service), the dock's panel (`panel`) and Settings ▸ Profile
                   (`profile`); hook commands `watch-party.create|join|approve|decline|chat|kick|handover|mute|unmute|
                   share|new-code|close-invites|end|sync-to-host|leave` in test builds; their state includes the
                   sync controller's last drift (`followed`) and the free-play catch-up (`catching_up`)
  cv-app           the `cinevale` binary: starts the shared parts and the features, the window, the quit order
fuzz/              fuzz targets for parsers of untrusted input (`scripts/fuzz.sh`)
scripts/           check.sh (every check a change passes), fuzz.sh
tests/hooks.py     a Python driver for the test hooks
```

A crate that parses untrusted input does no I/O. Features will each be their own crate (`cv-<feature>`), depending on
`cv-app-api` and the shared crates, never on each other: they meet through services.

## Who owns what

- **The app** (`cv-app`, `main.rs`) owns the tokio runtime, the database, the HTTP client, the single-copy listener,
  the started features and their services, in one global it drops at quit.
- **The quit order:** the features in reverse start order (`Feature::shutdown`), the runtime (in-flight async work
  is dropped, bounded at 2 s), the database (its queue drains, bounded at 5 s), then the log. It runs on Cmd+Q, on
  closing the last window and on SIGTERM, SIGINT or SIGHUP; a second signal or 10 s ends the process anyway.
- **A feature** owns the work it starts (threads through `cv_core::task::Tasks`, GPUI `Task`s, runtime join handles)
  and stops it in `shutdown`. Nothing is detached.

## The feature contract

A feature implements `cv_app_api::Feature`:

| Method | What it's for |
|---|---|
| `id` | its name, as in the build's feature list (`watch-party`) |
| `implies` | features it needs: they start first, and if one can't start, neither does this one |
| `migrations` | its database changes, ids `<feature>/<nnnn>-<what>`, never changed once merged |
| `init` | starts it on the main thread with an `InitContext`: the home, settings, secrets, services, database, HTTP client and runtime. An error leaves it out; the app runs without it and says why in Settings |
| `ui` | what it adds to the window, after every `init`: pages, header buttons, Settings tabs |
| `keeps_running` | whether closing the window hides it instead of quitting (downloads, the tray) |
| `quit_guard` | a question to ask before quitting ("Stop playing on the TV?") |
| `shutdown` | stops its work at quit, quickly |
| `hook_state`, `hook_command` | its part of the test hooks' state (`features.<id>`) and its commands (`<id>.<name>`); `test-hooks` builds only |

- **Settings:** a feature's section of `settings.toml` is a type implementing `SettingsSection` (`NAME`, and
  `validate` fixing out-of-range values and saying so). Read it with `settings.section::<T>()`, save it with
  `settings.save_section(&value)`. Comments and unknown sections in the file survive a save.
- **Secrets** (API keys) live in `secrets.toml`, owner-only, and are wrapped in `Secret`, which never prints its value.
- **Services:** a feature offers something to others by registering a trait object in `init`
  (`services.provide::<dyn Trait>(rc)`), and others find it by the trait (`services.get::<dyn Trait>()`). The trait
  lives in `cv-app-api`, so users don't depend on the provider's crate.
- **Playing video** goes through `cv_app_api::player::PlayerApi`: open a `Source` with `OpenOptions`, control it, read
  its `PlayerState`, subscribe to its events. Every open has an `OpenId`; a call with an older one is refused
  (`Overtaken`), so a late answer can't act on the next video. Tests use `player::fake::FakePlayer` (dev-dependency
  feature `fake-player`). Rooms take the bar's play, pause, seek and speed by providing `PlaybackSync`.
- **Requests** go through `Net::fetch` with a `Request` that states its size limit, timeout and reach
  (`Reach::PublicOnly` for anything the user didn't aim at a server of their own).

The `demo` feature (`crates/cv-app/src/demo.rs`, development only) uses every part of the contract and is the
example to copy.

In test builds (`demo` + `test-hooks`), setting `CINEVALE_DEMO_MEDIA=<a clip>` also gives rooms stand-ins for the
features they share and follow through (`crates/cv-app/src/demo_media.rs`): web videos, live channels, a linked title
(movie 603) and downloads are all that clip. Hook commands `demo.webvideo <id>`, `demo.channel <id>`, `demo.title`,
`demo.finish` (downloads count as finished; or `CINEVALE_DEMO_FINISHED=1` at start); `CINEVALE_DEMO_NO_TITLE=1` makes
this copy not have the title. The end-to-end room tests use them.

## Adding a feature

1. A crate `crates/cv-<feature>` with a type implementing `Feature`, and its tests.
2. In `crates/cv-app/Cargo.toml`: the crate as an optional dependency, and a Cargo feature that turns it on
   (`watch-party = ["dep:cv-watch-party"]`), named as in `communications/plans/app/README.md`.
3. One line in `crates/cv-app/src/features.rs`, `built()`: `#[cfg(feature = "...")] Rc::new(...)`.
4. A line in the README's feature list, and in `docs/` what it does, where its data lives and its security notes.

`scripts/check.sh` then checks the new feature on its own (`cargo hack --each-feature`).

## Testing

Unit and property tests live with the code; end-to-end tests (`crates/cv-app/tests/hooks.rs`) start the real app with
a scratch home and drive it through the test hooks. Wait on state (`wait page==settings 5s`), never sleep. Every bug
fix gets a test seen failing without the fix. Parsers of untrusted input get a fuzz target in `fuzz/`.
