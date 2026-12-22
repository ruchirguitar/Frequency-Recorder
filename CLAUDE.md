# CLAUDE.md

Guidance for Claude Code (and humans) working in this repo.

## Working norms

- Keep this file and BUILD-WINDOWS.md updated as things change.
- Ask rather than guess when requirements are unclear.
- Add tests with code changes where practical.

## What this is

A Windows desktop app for RTLSDR-Airband aimed at recording ham nets.

- `engine/`: git submodule of `ruchirguitar/RTLSDR-Airband`, tracking branch
  `claude/determined-lamport-0pugtu` for now. Engine changes go **in that repo**
  (Windows-only ones behind `#ifdef _WIN32`), never here. Its Linux web GUI in
  `engine/gui/` (Python/Flask) is the older design this app started from; the
  Windows app no longer mirrors it.
- `app/ui/`: the app's UI (`index.html`, `static/app.js`, `static/style.css`),
  vanilla JS, no build step. Screens: Monitor, Recordings, Nets, frequency
  editor, Settings, Help (hash routes). Design mock-ups live in a Claude Design canvas.
- `app/backend/`: Rust library (axum) with the app's JSON API and logic.
  Platform-neutral and testable on Linux: `cd app && cargo test -p airband-backend`.
  - `station.rs`: the user's setup (receiver, frequencies, nets, recording
    options, settings) saved as `station.json`, its validation, the receiver
    centre (`plan`) and the engine config generated from it (`engine_config`).
    Users never see engine config files.
  - `supervisor.rs`: every 2 s, makes the engine match the station: starts it,
    restarts it when the generated config changes (station edit, a net starting
    or ending), restarts after a crash or dongle replug with 5-60 s backoff,
    applies retention hourly. Nets run over their end time while the frequency
    is still busy (up to `net_overrun_max_min`).
  - `recordings.rs`: scans the recordings folder and reads each mp3's
    `.segments.tsv`; retention deletes old clips but never
    `Nets/`, nor files whose path and name aren't the engine's (`made_by_app`).
  - `live.rs`: UDP listeners for the engine's live audio (port 17300 + index);
    a packet in the last 0.6 s means the frequency is on air. Ports go by
    position, so `assign` (at each engine start) ties them to frequencies and
    `activity_of` looks up by frequency (`Frequency::live_key`), not port.
  - `spectrum.rs`: receives the engine's spectrum lines (port 17299) for the waterfall.
  - `process.rs`, `libconfig.rs` (parser, used to check generated configs;
    tests round-trip `engine/config/*.conf`), `system.rs` (disk space,
    Explorer, folder picker via `rfd`, start with Windows via `auto-launch`).
  - `own_page.rs`: the 127.0.0.1 listener has no password, so it refuses
    requests that aren't addressed to 127.0.0.1 or localhost (DNS rebinding) or
    that another site's page sent (`Origin`, `Sec-Fetch-Site`), and can't be
    framed. A proxy in front of it that keeps its own host name is refused
    too: use port 5055.
  - `remote.rs`: access from other devices on the network (password,
    sessions, the second listener on port 5055).
- `README.md` is for users (features, install, troubleshooting);
  `BUILD-WINDOWS.md` for building, data locations and ports. Keep both
  current when features change.
- `app/src-tauri/`: Tauri 2 shell. Starts the backend on 127.0.0.1:5050 (or a
  free port) and the supervisor, opens a window on it, adds a tray icon
  (Open / Switch to listen only-auto-record / Quit), shows notifications
  (tauri-plugin-notification), hides to the tray on close when
  `close_to_tray` is set, starts hidden with `--hidden` (used by autostart), and
  allows one instance only. Bundles `app/ui` and `src-tauri/engine-bin/` (the
  engine exe + DLLs, filled in by CI or by hand, not committed) and
  `src-tauri/speech-bin/` (the Gujarati speech program, same).
- `.github/workflows/windows.yml`: builds the engine with MSYS2, runs backend
  tests and produces the NSIS/MSI installers as artifacts.

## How recording works

Every frequency gets a `file` output with `split_on_transmission`, gap tones,
normalization and a segment log (engine features), plus a `udp_stream` for live
audio. Outside nets: `<recordings>/<freq>/YYYY/MM/DD/<freq>_<time>.mp3`, overs
less than `clip_join_sec` apart joined. While a net is active its frequency
writes `<recordings>/Nets/<net name>/...` with `net_join_sec`. Switching costs
an engine restart (~2 s). The engine runs hidden with stdin piped; closing the
pipe makes it finish its recordings and exit (killed after 5 s). Data lives in
`%APPDATA%\org.frequencyrecorder.app` (`station.json`, `state.json` for the
Auto-record / Listen only switch, `remote.json` for the network password
hash, generated `engine.conf`).

## Engine build

See BUILD-WINDOWS.md. Must be built with `-DNFM=TRUE` (FM voice) and
`-DPULSEAUDIO=OFF`. The engine sends live audio as 32-bit float mono UDP at
16 kHz (NFM builds).

## Naming

The app is called **Frequency Recorder** in everything a user sees (installer,
window title, Start menu, default `Documents\Frequency Recordings` folder,
`%APPDATA%\org.frequencyrecorder.app`). Don't use "airband" in user-facing names:
recording aviation traffic is illegal in some countries and the app is meant for
ham nets and similar. Crediting the engine as RTLSDR-Airband is fine (and needed
for the GPL). Don't use "repeater" in anything a user sees either (screens, hints,
README, release notes): recording repeater traffic may be illegal in some
regions. Say "frequency" or "net". Aviation stays out of hints for the same
reason. Test fixtures don't matter.

## Status

- Engine builds on Windows (MSYS2/UCRT64) and its unit tests run and pass
  there (they did not before 2026-11-12: a missing `fft_size` and `/tmp`).
  Windows changes are on branch `claude/determined-lamport-0pugtu` of the
  engine fork.
- Tested on real hardware (RTL-SDR Blog V4, 2026-11-12): the engine opens the
  dongle, records and stops cleanly on stdin close. It creates the output
  `directory` itself (one level only: the parent must exist).
- Fixed 2026-11-12: the engine opened mp3 files in text mode, so every
  recording made on Windows before then is corrupt (decodes to a fraction of
  its length).
- Net recording is in the engine: `split_gap_tone`, `split_normalize`,
  `split_normalize_target`, `split_segment_log` on split_on_transmission file
  outputs (see `engine/src/CLAUDE.md`, `engine/config/split_join_net.conf`).
- UI rebuilt 2026-11-12 (station model, supervisor, nets, tray, retention,
  autostart, silence warning, CTCSS, per-tile squelch). Checked through the dev
  server with the dongle: adding a frequency starts the engine, squelch changes
  reach the engine, Recordings lists and plays clips and nets with over marks.
  Checked 2026-12-22 in the installed app: upgrade from 0.2.0 keeps the setup,
  closing keeps it running, single instance, recording, the start-with-Windows
  registry entry. A real dongle unplug/replug recovers by itself (dev server).
  Not yet checked by hand: the tray menu, notifications, live listening speed,
  a scheduled net switching over, a real sign-in with start with Windows.
- Waterfall (2026-11-12): the engine's `spectrum` device output (512 bins,
  15 lines/s, UDP 17299) -> `spectrum.rs` (last 10 min, max 20000 lines, each
  with its arrival time) -> `/api/spectrum`
  -> Monitor draws a trace and a waterfall, auto-levelled from the noise
  floor, resizable by dragging its bottom edge (height kept in localStorage),
  click to add or open a frequency. Checked on the dongle.
- Squelch is live: the supervisor compares the new config with the running
  one with squelch left out (`config_structure`); if only squelch changed it
  sends `squelch 0 <channel> <dB>` to the engine's stdin instead of
  restarting. Gain still restarts the engine: live gain fails on Windows
  (RTL-SDR tuner i2c error -9 while streaming). Squelch 0 = always open
  (records constantly; the UI warns).
- Each frequency has a colour (tile swatch, slider, waterfall marker and its
  squelch line). The squelch line on the trace is the engine's measured
  noise floor for that channel (spectrum packet v2) + 2 dB per slider step;
  the dot is its signal level, amber while open. Gain slider in the
  waterfall header saves on release.
- Header (2026-11-12): an `Auto-record | Listen only` switch replaced
  Start/Stop. Status states are `armed` / `listening` (were recording /
  monitoring); each frequency in /api/status has `recording` (on air, auto-record
  on, `record` set), so the pill turns red "Recording 145.400" and tiles show REC
  only while a file is written.
- Waterfall toolbar: Auto levels / Floor / Ceiling (dB) / Contrast (gamma) /
  Peak hold / Band plan / Colours (Classic, Heat, Grey, Night red) / Zoom
  (− + Fit Full, Ctrl+wheel, drag to pan) are kept in localStorage `wfOpts`
  and on the PC (`/api/view` -> data/view.json, an opaque JSON object of at
  most 4 KB that the UI owns), so every device shows the same view; Monitor
  fetches it on open and when the tab becomes visible. Read-only devices
  follow it but their own changes stay local (PUT is refused). Speed is `receiver.spectrum_rate` (5-30, engine
  restart). Squelch lines on the trace can be dragged. A gain hint shows when a
  peak is above −8 dB, the floor above −55 dB, or gain under 12 dB with a very
  low floor (thresholds are guesses, not tuned).
- Waterfall history (2026-12-22): `/api/spectrum?since=&before=&limit=` sends
  i16 tenths of a dB (base64), `times` (unix per line) and `open` (per line,
  the freq_hz of channels with squelch open). The UI keeps up to 20000 lines,
  draws time labels and an on-air bar beside each frequency (`#wf-marks`
  overlay), shows MHz · dB · time under the pointer, and has Pause: the
  wheel or a vertical drag then moves through time, fetching older lines with
  `before=`. Clicking a frequency's column plays the recording covering that
  moment (`/api/recordings?from=&to=` + segment offsets), also on read-only
  devices. Checked with a fake spectrum sender, not yet on the dongle.
- Waterfall drawing (2026-12-22): one canvas column per screen pixel. Zoomed
  in, a column blends the two nearest bins; zoomed out, it takes the
  strongest bin it covers. The engine swaps the FFT halves, so bin i is
  centred on low + i × (rate / bins) (the centre frequency is bin bins/2);
  the waterfall, trace and readout use that (they were half a bin high
  before). The band plan strip under the waterfall is IARU Region 3's 2 m
  plan (R3-004 rev. 2, Nov 2024: 144.000–144.025 narrowband digital,
  –144.035 EME, –145.800 all modes, –146.000 satellites; spots 144.100 DX
  calling, 144.489 WSPR, 144.800 APRS, 145.825 satellite APRS), with
  everything outside 144–146 MHz marked as outside the band. No official
  finer Indian plan was found; don't add segment names that suggest one.
- Theme: `settings.theme` system/light/dark (header button + Settings),
  mirrored to localStorage so index.html sets it before first paint. Colours
  are tokens in style.css; the waterfall stays dark.
- Per-frequency `notify`: the supervisor calls `AppState.notifier` (set by the
  Tauri shell via tauri-plugin-notification) when a frequency is heard after
  2 min of quiet. Not yet seen working in the installed app.
- CTCSS notch (2026-12-21): per-frequency `notch_hz` (a standard tone) ->
  engine `notch` (must be a float; Q 10 default). The engine applies it after
  squelch, so it affects recordings and live audio. Choosing a CTCSS tone in
  the editor pre-fills the notch with it if it was off.
- Transcription (2026-12-21, `transcribe.rs`): whisper-rs 0.16 (whisper.cpp
  compiled into the backend) + symphonia for mp3. A thread started with the
  supervisor takes the newest recording from the last 7 days that's wanted
  (`settings.transcribe_nets` for nets, `Frequency.transcribe` otherwise) and
  has no `<stem>.transcript.json`, and runs Whisper on each over separately
  (from the segment log, 0.2 s padding but kept clear of the beep between overs,
  which Whisper hears as "Thank you."; overs under 0.4 s, and under 1.5 s with no
  voice in them, skipped) so silence
  can't make it invent text. mp3s are 8 kHz (engine MP3_RATE); `to_16k`
  doubles them with a windowed-sinc half-band filter. Uses half the cores
  (max 4) to leave the engine room. `recordings::companions` deletes the
  transcript with its recording (delete and retention). Settings has the
  switch, nets switch, language (`auto`/`en`/`gu`/`hi`) and model (files in
  `<data>/models/`); `/api/transcription` gives the worker's status.
  `app/.cargo/config.toml` sets GGML_NATIVE=OFF + AVX2: whisper.cpp otherwise
  optimises for the CI machine's CPU and would crash on older PCs;
  `cpu_supported()` refuses to load on CPUs without AVX2/FMA/F16C. It also
  sets whisper.cpp's release flags: without them the cmake crate drops /O2 on
  Windows (0.3.0 and 0.3.1 shipped that way); CI checks the generated project, and its Rust cache is
  keyed on that file because cargo keeps the old build when the flags change. Real-model
  test: `WHISPER_TEST_MODEL=… WHISPER_TEST_AUDIO=… cargo test -- --ignored`.
- Model download (2026-12-21, `models.rs`): Settings lists `CATALOG` (Base,
  Small, Large v3 Turbo from huggingface.co/ggerganov/whisper.cpp, with sizes
  and SHA-256 from the repo's file list) plus any other `.bin` in the models
  folder. `Downloads` fetches on its own thread with ureq (native-tls:
  SChannel on Windows, so no extra build tools; ureq's default TLS provider is
  rustls even with only native-tls on, so `Web` sets it explicitly) into
  `<file>.part`, resumes with a Range request after a drop (retries 10 times,
  2-60 s apart, then "failed" keeping the part), checks the SHA-256 and only
  then renames. Refuses to start without the space. Endpoints:
  `POST /api/transcription/download {file}` (catalog only),
  `.../download/cancel`, `DELETE /api/transcription/models/:file` (only files
  `installed_models` lists). A finished download becomes the model in use if
  none was chosen. Checked against the real server: cancel at 2.8 MB, resumed
  from 2,822,413 bytes, finished, checksum matched.
- Gujarati (2026-12-22, `gujarati.rs`): Whisper writes Gujarati as Hindi
  (Turbo gave it a 0-4% chance of being Gujarati on real recordings), so where
  `language_for` is `gu` and the model is installed, the worker uses
  AI4Bharat's IndicConformer (int8 ONNX, 198 MB, in `CATALOG` with
  `language: Some("gu")`; never `transcribe_model`). It runs in sherpa-onnx's
  `sherpa-onnx-offline.exe` (`speech-bin/` -> `speech/`, fetched by
  `fetch-speech.sh`, pinned by SHA-256), one run per over at low priority: the
  static library is built for another C runtime than ours, and a crash there
  can't take the app down. File names are relative because the program can't
  be relied on with non-English paths. The model drops words in audio over
  about 15 s and crashes on 4 minutes, so `pieces` cuts overs at the quietest
  moment, at most 10 s each. It writes only Gujarati script and Auto never
  picks it. Without it Whisper stands in; with only it, just recordings set to
  Gujarati are done (`Ready`). The vocabulary (`assets/indicconformer-tokens.txt`)
  is compiled in and must stay byte for byte (`.gitattributes`).
- Transcription progress (2026-12-22): `Status.progress` moves after each over
  (Whisper itself gives nothing useful within one), `/api/recordings` marks each
  recording `transcribing`: `working`, `waiting` or null, and Recordings polls
  `/api/transcription` every 2 s (`followTranscription`) for the bar and to load
  the text when it's ready.
- Transcript search (2026-12-22, `search.rs`): `GET /api/search?q=` scans the
  `.transcript.json` files (no index: transcripts only cover a week) and
  returns overs whose text has every query word as a substring, newest
  first, at most 200 (`total` counts all). Text is folded (lower case,
  punctuation incl. `।` to spaces) but Indic vowel signs and viramas are
  kept: SQLite FTS5's unicode61 tokenizer was rejected because it treats
  them as diacritics. UI: a search box on Recordings -> `#/search?q=`; a hit
  plays its recording from that over.
- Transcription languages (2026-12-21): `Frequency.language` and
  `Net.language` ("" follows `settings.transcribe_language`);
  `transcribe::language_for` picks the net's (matched by `safe_name` folder),
  else the frequency's, else Settings. Hindi and Gujarati get an initial
  prompt in their own script (`prompt_for`): without it Whisper wrote the
  Hindi sample in Urdu script (Base) or Latin letters (tiny). On Auto,
  `pick_language` takes the likeliest of English, Hindi (Urdu counts as Hindi)
  and Gujarati, never another language. An over that comes out as Hindi/Gujarati
  in the wrong script is redone in that language with its prompt (`redo_as`; about twice the time, only then). Each
  over stores the language heard (`OverText.language`), used as `lang=` in
  the UI.
- Help (2026-12-22): `#/help` (the ? in the header), offline, from `HELP` in
  app.js: getting started, dongle and gain, squelch, CTCSS, nets, recordings
  and disk, transcription, other devices, problems (the supervisor's own
  messages, quoted), responsible use. Uses the labels on screen word for
  word: when a label or message changes, change Help too.
- Denoise before Whisper (2026-12-21): `settings.transcribe_denoise` (off by
  default) runs `transcribe::denoise` on the whole file first: 16 kHz ->
  48 kHz (`interpolate`, windowed sinc) -> RNNoise (nnnoiseless, pure Rust,
  480-sample frames, output one frame late so it's realigned) -> low-pass and
  back to 16 kHz (`decimate`). About 10 dB less white hiss. Measured with
  `denoise_before_after` (ignored test; Base model, English sample plus white
  noise): words wrong out of 21, raw vs denoised, 7/6 at 20 dB, 7/8 at 10 dB,
  9/9 at 5 dB, 10/9 at 0 dB. No clear gain, so it stays off; worth trying
  on real weak-signal FM recordings. Transcripts record `denoised`.
- Recordings index (2026-12-22): `recordings::Index` (`AppState.index`) keeps
  every recording read so far in memory. `scan` still lists the folders each
  time, so files changed outside the app are noticed, but opens only segment
  logs whose size or time changed. Use it rather than reading the folder again.
- Recordings shows a day summary (overs, time on air, per frequency, nets).
- Activity (2026-12-21): `activity.rs` counts overs (segment-log starts;
  a clip without a log counts once) per frequency by local day and hour.
  `/api/activity?utc_offset_min=&days=` takes the viewer's UTC offset because
  the backend has no time zone database and a phone may be in another zone.
  The Recordings page shows, per frequency: last heard, today / 7 days, a
  14-day bar chart (click a day to open it) and busiest hours this week.
- Other devices on the network (`remote.rs`): the app's own window stays on
  127.0.0.1 with no password. With `settings.remote_access` and a password
  (salted, iterated SHA-256 in `remote.json`, never in station.json), the
  supervisor opens a second listener on 0.0.0.0:5055 that serves the same
  router behind `guard`: sign-in page `/login`, 30-day in-memory sessions
  (cookie `fr_session`), 10 wrong passwords a minute max. Remote devices can't
  use `/api/reveal`, `/api/pick-folder` or `/api/remote*`, can't change
  remote access, the recordings folder or autostart, and get download
  buttons (`/audio/...?download=1`) instead of folder buttons. With
  `remote_read_only` they can only GET (and `/api/plan`). `/api/station`
  returns `client: {remote, read_only}`; the UI hides `.rw` controls for
  read-only devices, and a remote device's theme is its own (localStorage).
  Checked 2026-11-12 through the dev server: sign-in, wrong password,
  downloads, read-only refusals, LAN address answering, switching off closes
  the port. Not yet tried from a real second device or with the Windows
  firewall prompt.
- Stalled dongle (2026-12-22): the supervisor counts ticks in which no
  waterfall line arrived (`note_lines`). After 4 (about 8 s) the status is
  "waiting" with a message; after 10 the engine is stopped and started again
  with the usual backoff. Not counted when port 17299 couldn't be opened.
  Tested with a fake engine, not yet with a dongle that really hangs.
- Several pages open at once (2026-12-22): the setup has a version, a hash of
  its JSON (`station_rev`; `rev` in `/api/station`, `station_rev` in
  `/api/status`). `PUT /api/station?rev=` answers 409 with the current setup
  when `rev` is old; `saveStation` then merges its change in (`merge`, three
  ways, lists by id) and tries again. Before this, any save from an old page
  silently undid what another device had saved. `followStation` fetches a new
  version seen in the status poll and redraws, but not while the pointer is
  down or a form has unsaved input.
- Phones (2026-12-21): under 640 px wide the side menu becomes a bottom tab
  bar and everything goes one column; inputs are 16 px so phones don't zoom.
  `.app` has `grid-template-columns: minmax(0, 1fr)`; without it the page grows
  to its widest content (the Settings form) instead of the window. Checked at
  375 px through the dev server on every screen.
- Explorer "show in folder" passes `/select,"path"` raw: Rust's own quoting
  made Explorer open Documents for paths with spaces.
- "Listen only" only stops saving: the engine keeps running without file
  outputs (state "listening"), so live listening and the waterfall go on.
  Quitting the app releases the dongle.
- Recordings can be hissy on weak signals; that's FM demodulation in the
  channel, not wideband noise. Discussed 2026-11-17, not built: set the
  engine's per-channel `highpass`/`lowpass` (~300-3000 Hz), trim squelch
  tails, expose NFM de-emphasis (`tau`), optional speech denoiser.
- Recording safety (2026-12-22): `recover_unfinished` renames `.mp3.tmp` /
  `.segments.tsv.tmp` left by a crash or power cut, before an engine start, at
  app start and whenever the engine didn't stop cleanly
  (`SupervisorState.stopped_cleanly`). The engine logs an over only when it
  ends, so `complete_log` adds the one that was cut off, measured from the mp3
  (`mp3_seconds`). The engine holds up to the first 30 s of each over in
  memory to even out its loudness, so a crash still loses that much of a new
  over. `station.backup.json` is the last good
  setup: `load_station` sets an unreadable `station.json` aside as
  `station.damaged-<unix>.json`, uses the backup and warns. "Output disabled"
  in the engine log also shows a warning. Paths in `engine.conf` are UTF-8:
  the engine needs the UTF-8 manifest (engine branch
  `fix/windows-utf8-paths`) or non-English folders and net names fail.
- To debug the app locally without Tauri:
  `cd app && cargo run -p airband-backend --example dev_server [engine exe]`
  (defaults to `src-tauri/engine-bin/rtl_airband.exe`, data in
  `%TEMP%\frequency-recorder-dev`), then open http://127.0.0.1:5050
  (`PORT` env picks another port). It can't share the dongle or port 5050
  with a running installed app.
