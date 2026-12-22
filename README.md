# Frequency Recorder

A Windows app that turns an RTL-SDR dongle into a recorder for radio
frequencies: ham voice channels, simplex and scheduled nets. It records
every transmission on the frequencies you choose, shows a live waterfall of
the band, lets you listen live, and keeps the recordings sorted by frequency,
day and net. It's built on the
[RTLSDR-Airband](https://github.com/rtl-airband/RTLSDR-Airband) receiver
engine, and you never need to edit config files or use Linux.

**Status: early, but usable.** It's tested on an RTL-SDR Blog V4 with two
frequencies. Some parts haven't been tried by hand yet (see
[Known gaps](#known-gaps)).

## What it does

- **Frequencies as tiles.** Add a frequency (for example the one your
  club's net uses) and it's watched from then on. All frequencies have to fit in one
  dongle's window of about 2 MHz; the app tunes the dongle for you and warns
  you when a frequency is near the edge or too far out.
- **Auto-record or Listen only.** In *Auto-record* every transmission that
  opens a frequency's squelch is saved. The header shows "Armed" while it
  waits and turns red ("Recording 145.400") only while a file is being
  written. *Listen only* keeps the waterfall and live listening running but
  saves nothing.
- **Waterfall.** A live spectrum and waterfall of the whole band, with:
  - Floor, ceiling and contrast controls, plus Auto levels.
  - Peak hold, zoom and pan.
  - A choice of scroll speed.
  - A gain slider.
  - Pause, then scroll back through the last 10 minutes.
  - A choice of colour schemes, including a red one for night use.
  - A strip under it showing the 2 m band plan (IARU Region 3).

  Zoom, levels and colours are saved on the PC, so your phone and the PC
  show the same view.

  Each frequency has its own colour and a squelch line you can drag. A
  coloured bar beside it marks each time it was on air; click the waterfall
  there to hear that moment. The time, frequency and level show under the
  pointer. Click an empty spot to add a frequency there.
- **Squelch per frequency**, 0 to 9 like the SQL knob on a handheld. Changes
  apply immediately without interrupting recording. An optional CTCSS tone
  ignores other stations on the same frequency.
- **CTCSS hum filter.** Removes the low tone some stations send from
  recordings and live listening. Choosing a CTCSS tone turns it on for that
  tone.
- **Nets.** Give a net a name, a frequency, days and times. While it's on,
  every over goes into one recording with the silences cut out:
  - Optional soft beeps mark where each cut was.
  - Loudness is evened out.
  - A list of the time of every over is saved next to the recording, for
    transcripts.

  A net that runs late keeps recording while the frequency is still busy.
- **Recordings.** A day timeline per frequency, a summary of the day (overs
  and time on air), filters by frequency, a player with marks between overs,
  "Show in folder" and delete. Old everyday recordings can be deleted
  automatically; net recordings never are.
- **Activity.** For each frequency: when it was last heard, overs today and
  this week, a bar chart of the last 14 days (click a day to open it) and the
  busiest hours of the day.
- **Transcription.** Turns nets, and any frequency you choose, into text on
  this PC (nothing is sent anywhere): English and Hindi with Whisper,
  Gujarati with AI4Bharat's IndicConformer. Auto detects English and Hindi
  over by over; each frequency and net can have its own language. The text appears under
  each recording, with a progress bar while it's being made; click a time to
  hear that over. Download a model in
  Settings → Transcription: Large v3 Turbo (574 MB) is the one for English
  and Hindi; Base (60 MB) is quick but only good for English. For Gujarati,
  also download the Gujarati model (198 MB) and set the frequency's or net's
  language to Gujarati; everything said there is then written in Gujarati
  script. Downloads
  carry on where they stopped if the connection drops. An optional hiss
  clean-up runs before Whisper; it's off by default because it made little
  difference in testing.
- **Search.** Find who said what: search the transcripts for a callsign, a
  name or a word, in English, Gujarati or Hindi, and click a result to hear
  that over.
- **Other devices on your network.** Phones, tablets and other PCs on the
  same Wi-Fi can open the app with a password, optionally as *watch and
  listen only*.
- **Windows extras:**
  - A tray icon, and keeping running when the window is closed.
  - Start with Windows.
  - A notification when a frequency becomes active.
  - A warning when nothing has been heard for a long time.
  - Light, dark or same-as-Windows theme.

## Install

1. **Get the installer.** Download the `.exe` from the
   [latest release](https://github.com/ruchirguitar/Frequency-Recorder/releases/latest)
   and run it. It's a per-user install and doesn't need administrator rights.
   It isn't signed, so Windows SmartScreen may warn you. Installing over an
   older version keeps your frequencies, nets and recordings.
2. **Install the USB driver for the dongle, once per PC.** Windows doesn't
   let programs talk to an RTL-SDR until it uses the WinUSB driver:
   1. Plug in the dongle.
   2. Run [Zadig](https://zadig.akeo.ie/).
   3. Choose **Options → List All Devices** and select **Bulk-In, Interface
      (Interface 0)**.
   4. Pick **WinUSB** and click **Replace Driver**.
3. **Start Frequency Recorder** and add your first frequency.

Only one program can use the dongle at a time. Close SDR#, SDR++ or any
other copy of the app first.

## Using it

- **Squelch:** 5 suits most frequencies. Raise it if noise gets recorded; lower
  it if weak stations are missed. Squelch 0 is always open, so the frequency
  records constantly.
- **Gain:** 25–35 dB suits most antennas. The waterfall shows a hint if
  the gain looks too high or too low. Changing the gain restarts the receiver
  for about 2 seconds.
- **Recordings folder:** `Documents\Frequency Recordings` by default. You can
  change it in Settings. Files are organised like this:
  ```
  145.400\2026\11\12\145.400_20261112_070201.mp3
  Nets\Morning net\2026\11\12\Morning net_20261112_070012.mp3
  ```
  Each recording has a `.segments.tsv` file next to it with the time of every over.
- **From another device:**
  1. In **Settings → Other devices on your network**, set a password and
     turn the switch on.
  2. Settings shows the address to open, such as `http://192.168.1.20:5055`.
  3. If Windows asks about the firewall, allow **Private networks**.

  A change made on one device shows on the others within a couple of seconds.

  This works on your own network only. It isn't meant to be opened to the
  internet.
- **Closing the window** keeps it recording in the tray when "Keep recording
  when the window is closed" is on. To stop, right-click the tray icon and
  choose **Quit**. That finishes any open recording and releases the dongle.

## Troubleshooting

The app has a Help page too (the **?** in the header) that works offline.

| Problem | What to try |
|---|---|
| "Receiver not running" | Is the dongle plugged in and on the WinUSB driver (Zadig)? Is another SDR program or another copy of the app using it? |
| Nothing gets recorded | Is the header on *Auto-record*? Is squelch too high (watch the dot on the waterfall reach the squelch line)? Is "Save recordings" on for that frequency? |
| Recordings are hissy | Weak signals sound hissy in FM; raise squelch a step, check the antenna and gain. |
| Other devices can't connect | Same Wi-Fi? Network set to *Private* in Windows? Firewall allowed for Frequency Recorder? |
| Settings → "Recorder log" | Shows what the engine is doing, and the config the app wrote for it. |

## Known gaps

- Not yet tried by hand:
  - The tray menu.
  - Notifications.
  - Signing in to Windows with "Start with Windows" on.
  - A scheduled net switching on by itself.
- If the PC loses power or the receiver crashes, up to the last 30 seconds of
  the transmission being recorded can be lost.
- Auto-detect never picks Gujarati: set the language on the frequency or net.
  The Gujarati model writes English and Hindi words in Gujarati letters.
- Only one dongle is supported at a time.
- Background hiss on weak signals isn't filtered yet. A voice filter and
  squelch-tail trimming are planned.

## How it fits together

```
engine/          git submodule -> ruchirguitar/RTLSDR-Airband (C++ receiver/recorder),
                 built for Windows with MSYS2 into rtl_airband.exe + DLLs
app/backend/     Rust (axum): the app's JSON API, the engine supervisor, recordings,
                 live audio, waterfall data, network access
app/ui/          the interface: plain HTML/CSS/JS, no build step
app/src-tauri/   the Windows shell (Tauri 2): window, tray, notifications, installer
```

The app writes the engine's config itself from your setup and keeps the
engine running. The engine's Windows changes and its new features live in the
fork. Windows-only changes are behind `_WIN32`, so the Linux build keeps working:
- spectrum output for the waterfall
- live squelch control
- gap tones, loudness evening and segment logs for nets

## Building from source

See [BUILD-WINDOWS.md](BUILD-WINDOWS.md). Notes for contributors (and AI
coding assistants) are in [CLAUDE.md](CLAUDE.md).

## Legal

Recording radio traffic is regulated differently in each country. It's up to
you to follow the rules where you are. The app is meant for amateur radio nets
and similar.

## License

The app is [GPL-3.0](LICENSE) or later. The engine is RTLSDR-Airband by its
authors, mostly under the GPL version 2 or later. Anyone you give a build to must be
able to get the source of both. The engine fork and the Windows app are by
Ruchir (VU22PR).

Gujarati transcription uses AI4Bharat's [IndicConformer](https://huggingface.co/ai4bharat)
(MIT; [conversion](https://huggingface.co/parismitaglobalsolutions/indicconformer-sherpa-onnx)
under Apache-2.0), run with [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) (Apache-2.0)
and ONNX Runtime (MIT).
