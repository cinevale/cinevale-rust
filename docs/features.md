# What Cinevale does

What each part does, where it keeps its data, and what it guards against. The C++ app's `docs/features.md` is the
behaviour this one follows; VLC's menus are the model for the menu bar.

## The player (always built)

**Opening.** A file (File ▸ Open File…, ⌘O, or the Open dialog's Open video; the dialog lists videos first), a folder
(File ▸ Open Folder…, ⇧⌘O: its videos, in the order a person sorts them, as a playlist) or a link (File ▸ Open Link…,
⌘N, or paste it in the Open dialog). Links to playlists and `.ts` streams play as live. A link whose certificate
can't be checked says so, and offers Open anyway for that one open.

**Controls.** The bar under the picture: play, back and forward 10 s, the seek bar and time (click the time for
what's left), speed, audio and subtitle tracks, volume up to 125 % (the 100 % mark shows on the slider), playlist,
full screen, and More (aspect ratio, crop, record). They hide while playing and come back with the pointer, which
hides with them in full screen. Full screen has a floating panel; when the window shows something else, a small
player plays on in a corner and can be dragged.

**Keys** (while the player has the keyboard; not while typing): Space or K play/pause, ← → 10 s, ↑ ↓ volume, M mute,
F full screen (or a double click), R record, E next frame, Shift+E previous frame, G H subtitles earlier/later, Esc closes the topmost list or
dialog, then leaves full screen. Help ▸ Keyboard Shortcuts lists them.

**Menu bar** (VLC's): File, Edit, View, Playback, Audio, Video, Subtitles, Window, Help. On macOS it's the system's;
on Linux and Windows the window draws it (hidden in full screen), from the same menus, and F10 opens it for the
keyboard (arrows move, Enter runs, Esc closes). Items show their shortcut and check, and grey when they can't act.

- Playback: play/pause, stop, record, speed (presets, slower, faster), jump forward/back, Jump to Time… (⌘J: `1:02:03`,
  `2:03` or seconds), Next Frame, Previous Frame (one frame back, paused; at the first frame it says so), A→B Loop (set A, set B, clear), chapters (Chapter ▸, previous, next), Bookmarks
  (⌘B adds one where playback is, to the second, up to 50; each goes there; Clear Bookmarks; for this open), and the
  playlist's Previous, Next, Random, Repeat One/All and Quit after Playback.
- Audio: volume, mute, the track, Audio Device (System Default or a device; what's playing opens again on it where
  it was, with its delays; a device that's unplugged falls back to the default), and Audio Delay (the sound earlier or
  later in 50 ms steps, up to 10 s, for this open: later holds the sound back while the picture keeps time), and
  Equalizer (Off, Custom or one of VLC's 18 presets, VLC's own filter; Equalizer… opens the Equalizer window: the preamp and ten bands, each a slider with − and +, and Reset; moving one makes it Custom;
  kept in the settings as `equalizer` and `equalizer_custom`).
- Audio ▸ Stereo Mode (VLC's): Stereo, Mono (both channels mixed on both speakers), Left or Right (that channel on
  both: one language of a dual-language broadcast, a karaoke voice), Reverse (left and right swapped). At once, no
  reopen; on stereo sound (a mono device mixes both anyway); a bitstream passed to a receiver is left alone. Kept in
  the settings as `stereo_mode`. Greyed when more than two channels reach the device.
- Audio ▸ Mix Mode (VLC's): Original (the source's own channels, up to what the device takes), Stereo (the default:
  everything on two), Binaural (Headphones: 5.1 or 7.1 placed around you as speakers in a room, VLC's headphone model,
  with speech kept in time; stereo is unchanged), and 5.1 / 7.1 only when the device takes that many channels (no 4.0:
  the player has no such layout). Changing it opens what's playing again where it was; kept in the settings as
  `mix_mode`. Media Information's Sound row says what reaches the device ("5.1 → Stereo (binaural)").
- Video: Half/Normal/Double Size and Fit to Screen (the window to the video's pixels), full screen, Float on Top
  (macOS for now: the window stays above other apps', kept in the settings), Snapshot (⌥⌘S), Video Track (a file's
  video streams; choosing one opens it again on it where it was, for this open), Deinterlace (Off, Automatic, On; kept
  as `deinterlace`; done on the CPU, so a video it applies to decodes in software), Adjust Image… (its own window: brightness, contrast, saturation, hue, gamma and sharpen in VLC's ranges, drawn on the
  GPU; for the session; Reset leaves the transform), Transform (VLC's: rotate 90° either way or 180°, flip
  horizontally or vertically, transpose, anti-transpose; drawn on the GPU, a quarter turn fitting the picture standing
  up; subtitles stay upright; for the session), aspect ratio and crop.
- Tool windows: the Equalizer, Adjust Image and the Playlist each open in a window of their own beside the player's,
  any of them at once (the picture stays in full view). Close, Esc or the title bar's button closes one; each opens
  where it was last (kept in the settings as `equalizer_window`, `adjust_image_window` and `playlist_window`, screen
  points; a place on a screen unplugged since, or nonsense, is ignored and the window opens in the middle).
- Subtitles: add a file, the track, and Subtitle Delay (50 ms steps, for this open).
- Subtitles ▸ Subtitle Duration (VLC's): Normal; Longer by 0.5, 1, 2 or 3 s; Longer ×1.5, ×2 or ×3; or By Length of
  Text (slow, normal or fast reader: each word's length counted as VLC does). Text subtitles only (bitmap ones and
  closed captions keep their times), both tracks, at once; VLC's rules keep at most three on screen, fill gaps under
  a second to the next line and cut overlaps under a second, and each ends 0.1 s before its new end. Kept in the
  settings as `subtitle_duration` (`"normal"`, `"plus:500"`… `"times:2"`… `"text:1"`…); another value goes back to
  Normal.
- A secondary subtitle track (VLC's): Subtitles ▸ Secondary Subtitle Track shows a second track at the same time (two
  languages at once); the primary's own track is greyed there, and choosing the secondary's track as the primary
  turns the secondary off. Its text shows just above the primary's (Secondary Position ▸ Above the Primary, the
  default) or at the top (Top), kept in the settings as `secondary_subtitle_position` (`"above"` or `"top"`); a
  bitmap track (PGS, DVD, DVB) keeps the place its stream gives it. Secondary Subtitle Delay moves it on its own (50 ms
  steps, no key, for this open; kept when the same video opens again on another device or video track, the track
  itself isn't). Text size, font, colour and background apply to both. A secondary track on a stream reads the stream
  once more, as the primary's does.
- A stream with more than one quality (HLS) shows a quality button on the bar with the quality playing ("720p"); its
  list has Auto (chosen from the connection) and each quality, best first ("2160p (4K)", "1440p (2K)", "1080p"…). The
  choice is this viewer's own (never sent to a room) and lasts for this open. Sizes the stream's playlist declares are
  used for qualities not yet played. MPEG-TS and fMP4 segments, AES-128 encrypted ones, and sound in renditions of
  its own (each language an audio track; a recording keeps them all) open quickly through lumina's own HLS; byte
  ranges, other encryption and subtitle renditions go through FFmpeg's, slower to open.
- The bar's caret (More controls) opens a row of buttons above it: Record, Aspect ratio and Crop (each with VLC's
  list) and Open video; the caret again (Fewer controls) or the controls hiding closes it, and so does starting a
  recording (the REC badge takes its place).
- View: Previous/Next and Shuffle/Repeat on the bar, Show Playlist (the Playlist window: the queue, the playing
  item marked; a click plays one, × takes it out; the bar's playlist button does the same). Window: Media Information… (⌘I: the file, size, length, picture, tracks, and how it's decoded: hardware and the backend, or software and why: deinterlacing on, hardware decoding off in Settings, no hardware decoder for the video, or the hardware decoder failing), Playlist….

**In a room** (when a part gives one): play, pause, seek and speed go to the room. Without a say over playback,
pause and play are this viewer's own (play catches up with the room); seek and speed are refused with why. The bar
shows the room's line (who the room waits for, a file that isn't the same size as the host's, a pause of one's own)
and, in free play, Sync to host.

**Live TV.** LIVE shows how far behind the edge playback is; a click goes back. What played stays cached (up to a
minute) so ← goes back within it; the minute bar shows how much. Settings ▸ Playback ▸ Live TV cushion plays about
10 s behind the edge with those seconds read ahead, for a slow connection.

**Recording** (R, or the bar's More): what plays is copied as it arrives, from the first keyframe after the press,
into `recordings/` in the app's home: `<title> <date time>.mkv`, a picture beside it (`.jpg`) and a note (`.json`, its
title and length) written last. A file's name is never taken: `(2)`, `(3)` and on. A toast says it's saved, with Show
in folder; stopping before anything was caught says so and leaves nothing.

**Snapshots** (Video ▸ Snapshot): the picture showing, as a PNG in `snapshots/` in the app's home, named as a
recording is.

**Settings ▸ Playback** (`[player]` in `settings.toml`): live TV cushion, hardware decoding (Auto or software), the
pause screen and its delay (when a part gives it a card), and the audio device chosen from the menu (`audio_device`).

### Where its data is

All under the app's home (`~/.cinevale-next`, or `$CINEVALE_HOME`): `settings.toml`, `recordings/`, `snapshots/`.
Folders are created owner-only. Files are written beside their final name and renamed, so none is ever half-written.
The playlist and the View switches last for the session.

### Security

- Links are checked before they open: `http`, `https` and the streaming protocols only; no user name or password in
  them; size-capped. Shown anywhere (Media Information, errors), a link's query values are hidden.
- A link's certificate is checked; Open anyway skips the check for that one open only, after saying why.
- Headers a part gives an open (referrer, user agent) are checked for line breaks before they're sent.
- Subtitle and media files are parsed by FFmpeg and libass; the player's own parsers (links, shapes, times) are
  fuzzed.
- The player writes only in the app's home, never over a file it didn't make.

## Rooms (build feature `watch-party`)

Watch together over the internet, peer to peer: no server of ours. The room's panel docks on the right of the window
(the door button in the header, or ⌘B / Ctrl+B; drag its left edge to resize it, 280 px to 60 % of the window; a
window under 780 px wide gives it the whole width; Esc closes it). Outside a room it joins with an invite code or
creates a room with three switches, fixed for the room's life: anyone may let people in, anyone may control playback,
free play. Inside one:

- **Join requests** wait in the panel, never in a dialog over the video, with the name the guest typed and 12
  characters of their key; the first Allow lets them in, one Decline doesn't end the request. With the panel closed,
  a toast says someone wants to join, and the door button counts them. Members who come back get straight in.
- **The room menu** (⋮): the invite code with Copy, who's here (hide someone's messages just for yourself), and the
  host's actions: make someone host, remove someone (and, where anyone lets people in, those they let in), a new
  invite code, close invitations, end the room. Each that can't be undone asks first.
- **Chat**, names shown as `name (a1b2c3)`, the last 500 lines; the room's notes (connected, disconnected) dim.
- **Synced playback:** everyone opens their own copy; the host's player is the room's clock, and the room waits while
  someone buffers (for half a second or more: shorter blips don't stop everyone). Late joiners land where the room is. Leaving the room or quitting the app tells the others at once (a goodbye, sent before the
  app stops); someone whose connection drops is noticed by timeouts.
- **Sharing a title** (with a part that downloads and one that links files to titles): a card in the chat with
  **You have it** or **Add to collection**; a file added is linked to its title once downloaded, even across a
  restart. Only whoever may control playback shares.
- **Following the host:** a member's player opens the host's web video, channel or linked title when it changes,
  each through the part that owns it (at most once every 2 s); in a room where anyone controls playback, a member who
  opens a web video or channel asks the host to open it for the room.

**Settings ▸ Profile** (`[profile]` in `settings.toml`): the name others see, up to 24 characters; without one they
see only the device ID.

### Where its data is

`identity.key` in the app's home (owner-only, never overwritten: a broken one is reported, not replaced); the
`party_share` table in the database (offers taken, until their file is linked); `[profile]` in `settings.toml`.
Rooms, chat, offers and members are kept in memory only.

### Security

- Room peers send IDs only, never a URL or a path; every message is checked as it arrives, with a rate per kind.
- Nobody gets in without a member's Allow (or the host's, where only the host lets people in), except a member of the
  room coming back with the same identity; a removed member can't come back with it.
- A name is the guest's own claim: the panel shows part of their key to check with them.
