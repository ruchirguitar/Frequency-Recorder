//! Speech to text for finished recordings, with whisper.cpp (whisper-rs).
//!
//! A background thread picks the newest recording that should be transcribed
//! and has no transcript yet, decodes it, and runs Whisper over each over
//! separately (from its segment log) so the text lines up with the overs and
//! silence between them can't make Whisper invent words. The result is written
//! next to the mp3 as `<stem>.transcript.json`, which deleting or cleaning up
//! the recording removes too.
//!
//! The engine's mp3s are 8 kHz (MP3_RATE); Whisper needs 16 kHz mono.

use crate::gujarati::Gujarati;
use crate::recordings::{Over, Recording};
use crate::station::Station;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const SAMPLE_RATE: u32 = 16_000;
pub const LANGUAGES: [&str; 4] = ["auto", "en", "gu", "hi"];
/// Recordings older than this are left alone, so switching transcription on
/// doesn't start on months of backlog.
pub const MAX_AGE_DAYS: f64 = 7.0;
/// Audio either side of an over, so the first and last words aren't clipped.
const PAD_SEC: f64 = 0.2;
/// The same where another over follows. The engine puts 0.4 s between overs
/// with a beep in the middle, which Whisper hears as "Thank you.". Decoded, the
/// beep runs from 0.14 s after one over to 0.05 s before the next.
const PAD_BEFORE_BEEP_SEC: f64 = 0.1;
/// Overs shorter than this are a key-up or a squelch tail, not speech.
const MIN_OVER_SEC: f64 = 0.4;
/// Up to this long, an over also has to have some voice in it (`has_voice`):
/// Whisper makes up words for a silent key-up.
const SHORT_OVER_SEC: f64 = 1.5;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct OverText {
    pub offset_sec: f64,
    pub duration_sec: f64,
    pub text: String,
    /// The language Whisper heard ("en", "gu", "hi"...), when it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Transcript {
    /// Model file name, so a better model can redo old transcripts later.
    pub model: String,
    pub language: String,
    /// Whether the audio was denoised before Whisper heard it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub denoised: bool,
    pub overs: Vec<OverText>,
    /// Set when the file couldn't be read; the recording is not retried.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn transcript_path(mp3: &Path) -> PathBuf {
    let stem = mp3.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    mp3.with_file_name(format!("{stem}.transcript.json"))
}

pub fn read(mp3: &Path) -> Option<Transcript> {
    serde_json::from_str(&std::fs::read_to_string(transcript_path(mp3)).ok()?).ok()
}

pub fn write(mp3: &Path, t: &Transcript) -> std::io::Result<()> {
    let path = transcript_path(mp3);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(t).unwrap())?;
    std::fs::rename(tmp, path)
}

// ---------- audio ----------

/// Decodes an mp3 to mono f32 at its own sample rate.
pub fn decode_mp3(path: &Path) -> Result<(Vec<f32>, u32), String> {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::errors::Error;
    use symphonia::core::formats::TrackType;

    let mut format = open_mp3(path)?;
    let track = format.default_track(TrackType::Audio).ok_or("no audio in the file")?;
    let track_id = track.id;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or("no audio in the file")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| e.to_string())?;

    let mut mono = Vec::new();
    let mut rate = 0;
    let mut frame: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            // a recording cut short (power loss) still gives what it has
            Err(Error::IoError(_)) => break,
            Err(e) => return Err(e.to_string()),
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buf) => {
                rate = buf.spec().rate();
                let ch = buf.spec().channels().count().max(1);
                frame.resize(buf.samples_interleaved(), 0.0);
                buf.copy_to_slice_interleaved(&mut frame);
                mono.extend(frame.chunks(ch).map(|c| c.iter().sum::<f32>() / ch as f32));
            }
            Err(Error::DecodeError(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    if rate == 0 {
        return Err("no audio in the file".into());
    }
    Ok((mono, rate))
}

fn open_mp3(path: &Path) -> Result<Box<dyn symphonia::core::formats::FormatReader>, String> {
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("mp3");
    symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| format!("not an mp3 the app can read: {e}"))
}

/// How long an mp3 plays, in seconds, counted from its frames without decoding
/// them. None when there's no audio in it.
pub fn mp3_seconds(path: &Path) -> Option<f64> {
    use symphonia::core::formats::TrackType;

    let mut format = open_mp3(path).ok()?;
    let track = format.default_track(TrackType::Audio)?;
    let (id, base) = (track.id, track.time_base?);
    let mut ticks = 0;
    // an error here is the cut-off end of the file
    while let Ok(Some(packet)) = format.next_packet() {
        if packet.track_id == id {
            ticks += packet.dur.get();
        }
    }
    (ticks > 0).then(|| ticks as f64 * base.numer.get() as f64 / base.denom.get() as f64)
}

/// Resamples mono audio to 16 kHz. 8 kHz (the engine's mp3 rate) doubles
/// through a windowed-sinc half-band filter; other rates interpolate linearly.
pub fn to_16k(x: &[f32], rate: u32) -> Vec<f32> {
    match rate {
        SAMPLE_RATE => x.to_vec(),
        8000 => upsample_2x(x),
        0 => Vec::new(),
        r => {
            let step = r as f64 / SAMPLE_RATE as f64;
            let n = ((x.len() as f64) / step).floor() as usize;
            (0..n)
                .map(|i| {
                    let pos = i as f64 * step;
                    let j = pos as usize;
                    let frac = (pos - j as f64) as f32;
                    let a = x[j];
                    let b = *x.get(j + 1).unwrap_or(&a);
                    a + (b - a) * frac
                })
                .collect()
        }
    }
}

fn upsample_2x(x: &[f32]) -> Vec<f32> {
    // The in-between samples are a windowed sinc interpolation of the
    // neighbours (16 taps a side, Blackman window); the originals are kept.
    const HALF: usize = 16;
    let taps: Vec<f32> = (0..HALF)
        .map(|k| {
            let t = k as f64 + 0.5; // distance in input samples
            let sinc = (std::f64::consts::PI * t).sin() / (std::f64::consts::PI * t);
            let n = (HALF as f64 - 0.5 + t) / (2.0 * HALF as f64 - 1.0); // 0..1 across the window
            let w = 0.42 - 0.5 * (2.0 * std::f64::consts::PI * n).cos() + 0.08 * (4.0 * std::f64::consts::PI * n).cos();
            (sinc * w) as f32
        })
        .collect();
    let sum: f32 = taps.iter().sum::<f32>() * 2.0;
    let at = |i: isize| -> f32 { if i < 0 || i as usize >= x.len() { 0.0 } else { x[i as usize] } };
    let mut out = Vec::with_capacity(x.len() * 2);
    for i in 0..x.len() {
        out.push(x[i]);
        let mut acc = 0.0;
        for (k, &c) in taps.iter().enumerate() {
            acc += c * (at(i as isize - k as isize) + at(i as isize + 1 + k as isize));
        }
        out.push(acc / sum);
    }
    out
}

/// Windowed-sinc interpolation by a whole factor (16 taps a side, Blackman).
fn interpolate(x: &[f32], factor: usize) -> Vec<f32> {
    const HALF: isize = 16;
    let at = |i: isize| -> f32 { if i < 0 || i as usize >= x.len() { 0.0 } else { x[i as usize] } };
    let mut out = Vec::with_capacity(x.len() * factor);
    for j in 0..x.len() * factor {
        let t = j as f64 / factor as f64;
        let base = t.floor() as isize;
        if j % factor == 0 {
            out.push(x[base as usize]);
            continue;
        }
        let mut acc = 0.0f64;
        let mut norm = 0.0f64;
        for i in (base - HALF + 1)..=(base + HALF) {
            let d = t - i as f64;
            let h = sinc(d) * blackman(d, HALF as f64);
            acc += h * at(i) as f64;
            norm += h;
        }
        out.push((acc / norm) as f32);
    }
    out
}

/// Low-pass at the new Nyquist frequency, then keep every `factor`th sample.
fn decimate(x: &[f32], factor: usize) -> Vec<f32> {
    let half = 8 * factor as isize;
    let taps: Vec<f64> = (-half..=half).map(|k| sinc(k as f64 / factor as f64) * blackman(k as f64, half as f64 + 1.0)).collect();
    let sum: f64 = taps.iter().sum();
    let at = |i: isize| -> f32 { if i < 0 || i as usize >= x.len() { 0.0 } else { x[i as usize] } };
    (0..x.len() / factor)
        .map(|m| {
            let c = (m * factor) as isize;
            (taps.iter().enumerate().map(|(k, h)| h * at(c + k as isize - half) as f64).sum::<f64>() / sum) as f32
        })
        .collect()
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) }
}

/// Blackman window over -half..half.
fn blackman(d: f64, half: f64) -> f64 {
    if d.abs() >= half {
        return 0.0;
    }
    let n = (d + half) / (2.0 * half);
    0.42 - 0.5 * (2.0 * std::f64::consts::PI * n).cos() + 0.08 * (4.0 * std::f64::consts::PI * n).cos()
}

/// Removes steady hiss and noise from 16 kHz speech with RNNoise
/// (nnnoiseless), which works at 48 kHz on 480-sample frames.
pub fn denoise(x: &[f32]) -> Vec<f32> {
    use nnnoiseless::DenoiseState;
    const F: usize = DenoiseState::FRAME_SIZE;
    let mut up: Vec<f32> = interpolate(x, 3).into_iter().map(|s| s * 32767.0).collect();
    let n = up.len();
    // RNNoise's output lags its input by one frame: feed one more and drop the first
    up.resize(n.div_ceil(F) * F + F, 0.0);
    let mut state = DenoiseState::new();
    let mut out = Vec::with_capacity(up.len());
    let mut frame = [0.0f32; F];
    for chunk in up.chunks_exact(F) {
        state.process_frame(&mut frame, chunk);
        out.extend_from_slice(&frame);
    }
    let cleaned: Vec<f32> = out[F..F + n].iter().map(|s| s / 32767.0).collect();
    decimate(&cleaned, 3)
}

// ---------- recognising ----------

/// Turns 16 kHz mono audio into text. Whisper in the app; a fake in tests.
pub trait Recognizer {
    /// The text, and the language it was heard as when Whisper says.
    fn recognize(&mut self, audio: &[f32], language: &str) -> Result<(String, Option<String>), String>;
}

/// Transcribes one recording over by over. A file without a segment log is
/// one over.
pub fn transcribe(r: &mut dyn Recognizer, mp3: &Path, overs: &[Over], model: &str, language: &str, clean: bool) -> Transcript {
    transcribe_with(r, mp3, overs, model, language, clean, &mut |_| {})
}

/// The same, telling `progress` how much of the speech is done (0 to 1) after each over.
pub fn transcribe_with(r: &mut dyn Recognizer, mp3: &Path, overs: &[Over], model: &str, language: &str, clean: bool, progress: &mut dyn FnMut(f64)) -> Transcript {
    let mut t = Transcript { model: model.into(), language: language.into(), denoised: clean, ..Default::default() };
    let audio = match decode_mp3(mp3) {
        Ok((x, rate)) if clean => denoise(&to_16k(&x, rate)),
        Ok((x, rate)) => to_16k(&x, rate),
        Err(e) => {
            t.error = Some(e);
            return t;
        }
    };
    let total = audio.len() as f64 / SAMPLE_RATE as f64;
    let spans: Vec<(f64, f64)> = if overs.is_empty() { vec![(0.0, total)] } else { overs.iter().map(|o| (o.offset_sec, o.duration_sec)).collect() };
    let speech: f64 = spans.iter().map(|s| s.1).sum();
    let mut done = 0.0;
    for (i, &(offset, duration)) in spans.iter().enumerate() {
        let mut text = String::new();
        let mut heard = None;
        if duration >= MIN_OVER_SEC {
            let before = if i == 0 { PAD_SEC } else { 0.0 };
            let after = if i + 1 == spans.len() { PAD_SEC } else { PAD_BEFORE_BEEP_SEC };
            let from = (((offset - before).max(0.0)) * SAMPLE_RATE as f64).round() as usize;
            let to = (((offset + duration + after) * SAMPLE_RATE as f64).round() as usize).min(audio.len());
            if to > from && (duration > SHORT_OVER_SEC || has_voice(&audio[from..to])) {
                match r.recognize(&audio[from..to], language) {
                    Ok((s, l)) => {
                        text = s;
                        heard = l;
                    }
                    Err(e) => t.error = Some(e),
                }
            }
        }
        t.overs.push(OverText { offset_sec: offset, duration_sec: duration, text, language: heard });
        done += duration;
        progress(if speech > 0.0 { done / speech } else { 1.0 });
    }
    t
}

/// Whether at least 0.2 s of `audio` is as loud as speech. Recordings are evened
/// out to about -20 dB; a carrier with nobody talking is around -48 dB.
fn has_voice(audio: &[f32]) -> bool {
    let frame = SAMPLE_RATE as usize / 20;
    let loud = audio.chunks_exact(frame).filter(|c| c.iter().map(|v| v * v).sum::<f32>() / frame as f32 > 2.5e-4).count(); // -36 dB
    loud >= 4
}

/// Whether the station wants this recording transcribed.
pub fn wanted(station: &Station, rec: &Recording) -> bool {
    if rec.net.is_some() {
        return station.settings.transcribe_nets;
    }
    station.frequencies.iter().any(|f| f.transcribe && crate::station::fmt_mhz(f.mhz) == rec.freq)
}

/// The language to transcribe a recording in: its net's, else its
/// frequency's, else the Settings default.
pub fn language_for(station: &Station, rec: &Recording) -> String {
    let own = match &rec.net {
        Some(folder) => station.nets.iter().find(|n| crate::station::safe_name(&n.name) == *folder).map(|n| n.language.clone()),
        None => station.frequencies.iter().find(|f| crate::station::fmt_mhz(f.mhz) == rec.freq).map(|f| f.language.clone()),
    };
    own.filter(|l| !l.is_empty()).unwrap_or_else(|| station.settings.transcribe_language.clone())
}

/// A few words in the language's own script as Whisper's starting prompt.
/// Without it Whisper often writes Hindi in Urdu script and Gujarati in
/// Latin letters.
pub fn prompt_for(language: &str) -> Option<&'static str> {
    match language {
        "hi" => Some("नमस्ते, यह हैम रेडियो नेट है।"),
        "gu" => Some("નમસ્તે, આ હેમ રેડિયો નેટ છે."),
        _ => None,
    }
}

/// Whether most letters in `text` are in the script `language` is written in.
pub fn in_script(text: &str, language: &str) -> bool {
    let range = match language {
        "hi" => '\u{0900}'..='\u{097F}',
        "gu" => '\u{0A80}'..='\u{0AFF}',
        _ => return true,
    };
    let letters: Vec<char> = text.chars().filter(|c| c.is_alphabetic()).collect();
    letters.is_empty() || letters.iter().filter(|c| range.contains(c)).count() * 2 > letters.len()
}

/// On Auto: the likeliest of the languages the app offers. Whisper knows 99,
/// and takes some Gujarati for Thai. Urdu counts as Hindi: in Indian ham nets it
/// is nearly always that.
fn pick_language(prob: impl Fn(&str) -> f32) -> &'static str {
    let hi = prob("hi") + prob("ur");
    let (en, gu) = (prob("en"), prob("gu"));
    if en >= hi && en >= gu {
        "en"
    } else if hi >= gu {
        "hi"
    } else {
        "gu"
    }
}

/// On Auto: the language to redo an over in when the first try came out in
/// the wrong script.
pub fn redo_as(asked: &str, heard: &str, text: &str) -> Option<&'static str> {
    if asked != "auto" {
        return None;
    }
    match heard {
        "hi" if !in_script(text, "hi") => Some("hi"),
        "gu" if !in_script(text, "gu") => Some("gu"),
        _ => None,
    }
}

/// What can be transcribed with the models there are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ready {
    pub whisper: bool,
    pub gujarati: bool,
}

impl Ready {
    pub fn of(app: &crate::AppState, station: &Station) -> Ready {
        let models = models_dir(&app.paths.data_dir);
        let model = &station.settings.transcribe_model;
        Ready {
            whisper: !model.is_empty() && cpu_supported() && models.join(model).is_file(),
            gujarati: Gujarati::find(&app.paths.speech_binary, &models).is_some(),
        }
    }

    /// Whisper stands in for Gujarati when its own model isn't there.
    fn can(&self, language: &str) -> bool {
        self.whisper || (language == "gu" && self.gujarati)
    }
}

/// Recordings still to do, newest first.
pub fn pending<'a>(recs: &'a [Recording], station: &Station, base: &Path, now_unix: f64, ready: Ready) -> Vec<&'a Recording> {
    let mut out: Vec<&Recording> = recs
        .iter()
        .filter(|r| now_unix - r.start_unix <= MAX_AGE_DAYS * 86400.0)
        .filter(|r| wanted(station, r) && ready.can(&language_for(station, r)))
        .filter(|r| !transcript_path(&base.join(&r.path)).exists())
        .collect();
    out.sort_by(|a, b| b.start_unix.total_cmp(&a.start_unix));
    out
}

/// whisper.cpp is built for AVX2 (see app/.cargo/config.toml); older
/// processors would crash in it, so they get a message instead.
pub fn cpu_supported() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") && is_x86_feature_detected!("f16c")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        true
    }
}

pub struct Whisper {
    state: whisper_rs::WhisperState,
    threads: i32,
}

impl Whisper {
    pub fn load(model: &Path) -> Result<Whisper, String> {
        whisper_rs::install_logging_hooks(); // keeps whisper.cpp quiet on stderr
        let path = model.to_str().ok_or("the model's path is not valid text")?;
        let ctx = whisper_rs::WhisperContext::new_with_params(path, whisper_rs::WhisperContextParameters::default()).map_err(|e| format!("could not load the model: {e}"))?;
        let state = ctx.create_state().map_err(|e| e.to_string())?;
        // leave half the cores to the receiver: it drops audio if starved
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
        Ok(Whisper { state, threads: (cores / 2).clamp(1, 4) as i32 })
    }
}

impl Recognizer for Whisper {
    fn recognize(&mut self, audio: &[f32], language: &str) -> Result<(String, Option<String>), String> {
        if language != "auto" {
            return Ok((self.run(audio, language, prompt_for(language))?, Some(language.to_string())));
        }
        let heard = self.detect(audio)?;
        let text = self.run(audio, heard, None)?;
        match redo_as(language, heard, &text) {
            Some(again) => Ok((self.run(audio, again, prompt_for(again))?, Some(again.to_string()))),
            None => Ok((text, Some(heard.to_string()))),
        }
    }
}

impl Whisper {
    fn detect(&mut self, audio: &[f32]) -> Result<&'static str, String> {
        let threads = self.threads as usize;
        self.state.pcm_to_mel(audio, threads).map_err(|e| e.to_string())?;
        let (_, probs) = self.state.lang_detect(0, threads).map_err(|e| e.to_string())?;
        Ok(pick_language(|l| whisper_rs::get_lang_id(l).and_then(|i| probs.get(i as usize)).copied().unwrap_or(0.0)))
    }

    fn run(&mut self, audio: &[f32], language: &str, prompt: Option<&str>) -> Result<String, String> {
        // Whisper works on 30 s windows and gets unreliable on very short input
        let mut padded;
        let audio = if audio.len() < SAMPLE_RATE as usize {
            padded = audio.to_vec();
            padded.resize(SAMPLE_RATE as usize, 0.0);
            &padded[..]
        } else {
            audio
        };
        let mut p = whisper_rs::FullParams::new(whisper_rs::SamplingStrategy::Greedy { best_of: 1 });
        p.set_n_threads(self.threads);
        p.set_language(Some(language));
        p.set_no_context(true);
        if let Some(prompt) = prompt {
            p.set_initial_prompt(prompt);
        }
        p.set_suppress_blank(true);
        p.set_no_speech_thold(0.6);
        p.set_print_special(false);
        p.set_print_progress(false);
        p.set_print_realtime(false);
        p.set_print_timestamps(false);
        self.state.full(p, audio).map_err(|e| e.to_string())?;
        let mut words = Vec::new();
        for seg in self.state.as_iter() {
            if seg.no_speech_probability() > 0.6 {
                continue;
            }
            let s = seg.to_str_lossy().map_err(|e| e.to_string())?;
            let s = s.trim();
            if !s.is_empty() && !is_noise_marker(s) {
                words.push(s.to_string());
            }
        }
        Ok(words.join(" "))
    }
}

/// Whisper's labels for non-speech: "[BLANK_AUDIO]", "(static)", "[Music]".
fn is_noise_marker(s: &str) -> bool {
    let s = s.trim_matches(|c: char| c == '.' || c.is_whitespace());
    (s.starts_with('[') && s.ends_with(']')) || (s.starts_with('(') && s.ends_with(')')) || (s.starts_with('*') && s.ends_with('*'))
}

// ---------- the background worker ----------

#[derive(Clone, Debug, Serialize, Default, PartialEq)]
pub struct Status {
    /// "off", "unsupported", "no_model", "loading", "idle" or "working".
    pub state: String,
    /// The recording being transcribed now, relative to the recordings folder.
    pub current: Option<String>,
    /// How much of its speech is done, 0 to 1. Moves after each over.
    pub progress: Option<f64>,
    /// When it was started.
    pub started_unix: Option<f64>,
    pub waiting: usize,
    pub done_today: usize,
    pub last_error: Option<String>,
}

pub fn models_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("models")
}

/// Model files present, by name.
pub fn installed_models(data_dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(models_dir(data_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter(|n| n.ends_with(".bin") || n == crate::gujarati::MODEL_FILE)
        .collect();
    out.sort();
    out
}

/// Runs forever on its own thread, one recording at a time.
pub fn spawn(app: Arc<crate::AppState>) {
    std::thread::Builder::new()
        .name("transcribe".into())
        .spawn(move || worker(app))
        .expect("could not start the transcription thread");
}

fn worker(app: Arc<crate::AppState>) {
    let set = |s: Status| *app.transcription.lock().unwrap() = s;
    let mut loaded: Option<(String, Whisper)> = None;
    let mut done_today = (0usize, 0i64);
    // kept until the next success, so the status line can show it
    let mut last_error: Option<String> = None;
    loop {
        let station = app.station();
        let st = &station.settings;
        let day = chrono::Local::now().timestamp() / 86400;
        if done_today.1 != day {
            done_today = (0, day);
        }
        let base = Status { done_today: done_today.0, last_error: last_error.clone(), ..Default::default() };
        if !st.transcription {
            loaded = None;
            set(Status { state: "off".into(), ..base });
            std::thread::sleep(Duration::from_secs(5));
            continue;
        }
        let ready = Ready::of(&app, &station);
        if !ready.whisper {
            loaded = None;
            if !ready.gujarati {
                set(Status { state: if cpu_supported() { "no_model" } else { "unsupported" }.into(), ..base });
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
        }
        let models = models_dir(&app.paths.data_dir);
        let dir = app.recordings_dir();
        let recs = app.index.scan(&dir);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        let todo = pending(&recs, &station, &dir, now, ready);
        let Some(rec) = todo.first() else {
            set(Status { state: "idle".into(), ..base });
            std::thread::sleep(Duration::from_secs(15));
            continue;
        };
        let language = language_for(&station, rec);
        let mut gujarati = if language == "gu" { Gujarati::find(&app.paths.speech_binary, &models) } else { None };
        if gujarati.is_none() && loaded.as_ref().map_or(true, |(name, _)| name != &st.transcribe_model) {
            loaded = None;
            set(Status { state: "loading".into(), ..base.clone() });
            match Whisper::load(&models.join(&st.transcribe_model)) {
                Ok(w) => loaded = Some((st.transcribe_model.clone(), w)),
                Err(e) => {
                    last_error = Some(e);
                    set(Status { state: "no_model".into(), last_error: last_error.clone(), ..base });
                    std::thread::sleep(Duration::from_secs(30));
                    continue;
                }
            }
        }
        let (model_name, recognizer): (&str, &mut dyn Recognizer) = match (&mut gujarati, &mut loaded) {
            (Some(g), _) => (crate::gujarati::MODEL_FILE, g),
            (None, Some((name, w))) => (name, w),
            (None, None) => continue, // the Gujarati model was deleted just now
        };
        set(Status { state: "working".into(), current: Some(rec.path.clone()), progress: Some(0.0), started_unix: Some(now), waiting: todo.len() - 1, ..base.clone() });
        let mp3 = dir.join(&rec.path);
        let t = transcribe_with(recognizer, &mp3, &rec.overs, model_name, &language, st.transcribe_denoise, &mut |p| {
            app.transcription.lock().unwrap().progress = Some(p);
        });
        if !mp3.exists() {
            continue; // deleted meanwhile
        }
        let error = t.error.clone();
        if let Err(e) = write(&mp3, &t) {
            // the folder is read-only or full: wait rather than spin on it
            last_error = Some(format!("could not save the transcript: {e}"));
            set(Status { state: "idle".into(), last_error: last_error.clone(), ..base });
            std::thread::sleep(Duration::from_secs(60));
            continue;
        }
        done_today.0 += 1;
        last_error = error.map(|e| format!("{}: {e}", rec.path));
    }
}

pub type Shared = Mutex<Status>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::station::{Frequency, Settings};

    fn sine(freq: f32, rate: u32, secs: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize).map(|i| (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin() * 0.5).collect()
    }

    fn crossings(x: &[f32]) -> usize {
        x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count()
    }

    #[test]
    fn upsampling_8k_keeps_pitch_and_level() {
        let x = sine(1000.0, 8000, 1.0);
        let y = to_16k(&x, 8000);
        assert_eq!(y.len(), 16000);
        assert!((crossings(&y) as i32 - 1000).abs() <= 1, "{}", crossings(&y));
        let peak = y[1000..15000].iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!((peak - 0.5).abs() < 0.02, "peak {peak}");
        // the new samples sit on the sine, not halfway to zero
        for i in (2001..2100).step_by(2) {
            let want = (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 16000.0).sin() * 0.5;
            assert!((y[i] - want).abs() < 0.01, "sample {i}: {} vs {want}", y[i]);
        }
    }

    #[test]
    fn other_rates_resample_linearly() {
        assert_eq!(to_16k(&sine(440.0, 16000, 0.5), 16000).len(), 8000);
        let y = to_16k(&sine(440.0, 22050, 1.0), 22050);
        assert!((y.len() as i32 - 16000).abs() <= 1);
        assert!((crossings(&y) as i32 - 440).abs() <= 1);
    }

    #[test]
    fn decodes_the_engines_8k_mp3s() {
        // 1 s of 440 Hz, 8 kHz mono, 16 kbit/s: what the engine writes
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tone_8k.mp3");
        let (x, rate) = decode_mp3(&path).unwrap();
        assert_eq!(rate, 8000);
        assert!((7000..9500).contains(&x.len()), "{} samples", x.len());
        let mid = &x[2000..6000];
        assert!((crossings(mid) as i32 - 220).abs() <= 3, "{}", crossings(mid));
        assert!(decode_mp3(Path::new("no such file.mp3")).is_err());
    }

    struct Fake(Vec<usize>);
    impl Recognizer for Fake {
        fn recognize(&mut self, audio: &[f32], language: &str) -> Result<(String, Option<String>), String> {
            self.0.push(audio.len());
            Ok((format!("{language} {}", audio.len()), Some(language.to_string())))
        }
    }

    #[test]
    fn transcribes_each_over_with_padding_and_skips_blips() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tone_8k.mp3");
        let overs = vec![
            Over { start_unix: 0.0, offset_sec: 0.0, duration_sec: 0.5 },
            Over { start_unix: 0.0, offset_sec: 0.6, duration_sec: 0.2 },
        ];
        let mut fake = Fake(vec![]);
        let t = transcribe(&mut fake, &path, &overs, "ggml-tiny.bin", "gu", false);
        assert_eq!(t.error, None);
        assert_eq!(t.overs.len(), 2);
        assert_eq!(fake.0, vec![(0.6 * 16000.0) as usize], "0.5 s + 0.1 s after it, clear of the beep; none before the start");
        assert_eq!(t.overs[0].text, "gu 9600");
        assert_eq!(t.overs[0].language.as_deref(), Some("gu"));
        assert_eq!(t.overs[1], OverText { offset_sec: 0.6, duration_sec: 0.2, text: String::new(), language: None });
        assert_eq!((t.model.as_str(), t.language.as_str()), ("ggml-tiny.bin", "gu"));

        let mut steps = vec![];
        transcribe_with(&mut Fake(vec![]), &path, &overs, "m", "en", false, &mut |p| steps.push((p * 100.0).round()));
        assert_eq!(steps, vec![71.0, 100.0], "by seconds of speech, skipped overs included");

        let whole = transcribe(&mut Fake(vec![]), &path, &[], "m", "en", false);
        let cleaned = transcribe(&mut Fake(vec![]), &path, &[], "m", "en", true);
        assert!(cleaned.denoised && cleaned.overs.len() == 1 && cleaned.error.is_none());
        assert_eq!(whole.overs.len(), 1, "no segment log: the whole file is one over");
        let bad = transcribe(&mut Fake(vec![]), Path::new("missing.mp3"), &overs, "m", "en", false);
        assert!(bad.error.is_some() && bad.overs.is_empty());
    }

    #[test]
    fn a_silent_key_up_has_no_voice() {
        let tone = |sec: f32, amp: f32| (0..(sec * 16000.0) as usize).map(move |i| amp * (i as f32 * 0.3).sin());
        assert!(!has_voice(&tone(0.8, 0.005).collect::<Vec<_>>()), "a bare carrier, about -49 dB");
        assert!(!has_voice(&tone(0.6, 0.005).chain(tone(0.05, 0.1)).collect::<Vec<_>>()), "with the click of the key");
        assert!(has_voice(&tone(0.3, 0.005).chain(tone(0.3, 0.1)).collect::<Vec<_>>()), "a short word");
        assert!(!has_voice(&[]));
    }

    fn rec(path: &str, freq: &str, net: Option<&str>, start: f64) -> Recording {
        Recording { path: path.into(), freq: freq.into(), net: net.map(String::from), start_unix: start, duration_sec: None, bytes: 0, overs: vec![] }
    }

    #[test]
    fn picks_wanted_recordings_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let now = 2_000_000_000.0;
        let mut station = Station { frequencies: vec![Frequency { mhz: 145.4, transcribe: true, ..Default::default() }, Frequency { mhz: 145.5, ..Default::default() }], settings: Settings::default(), ..Default::default() };
        let recs = vec![
            rec("145.400/a.mp3", "145.400", None, now - 3600.0),
            rec("145.400/b.mp3", "145.400", None, now - 60.0),
            rec("145.500/c.mp3", "145.500", None, now - 60.0),
            rec("Nets/Morning/d.mp3", "145.500", Some("Morning"), now - 120.0),
            rec("145.400/old.mp3", "145.400", None, now - 8.0 * 86400.0),
            rec("145.400/done.mp3", "145.400", None, now - 30.0),
        ];
        std::fs::create_dir_all(dir.path().join("145.400")).unwrap();
        std::fs::write(transcript_path(&dir.path().join("145.400/done.mp3")), "{}").unwrap();

        let all = Ready { whisper: true, gujarati: false };
        let paths = |s: &Station| pending(&recs, s, dir.path(), now, all).iter().map(|r| r.path.clone()).collect::<Vec<_>>();
        assert_eq!(paths(&station), vec!["145.400/b.mp3", "Nets/Morning/d.mp3", "145.400/a.mp3"]);
        station.settings.transcribe_nets = false;
        assert_eq!(paths(&station), vec!["145.400/b.mp3", "145.400/a.mp3"]);

        // with only the Gujarati model, only what's set to Gujarati
        let only_gujarati = |s: &Station| pending(&recs, s, dir.path(), now, Ready { whisper: false, gujarati: true }).len();
        assert_eq!(only_gujarati(&station), 0);
        station.frequencies[0].language = "gu".into();
        assert_eq!(only_gujarati(&station), 2);
        assert!(pending(&recs, &station, dir.path(), now, Ready { whisper: false, gujarati: false }).is_empty());
    }

    #[test]
    fn each_recording_gets_its_nets_or_frequencys_language() {
        use crate::station::Net;
        let mut station = Station {
            frequencies: vec![Frequency { mhz: 145.4, language: "gu".into(), ..Default::default() }, Frequency { mhz: 145.5, ..Default::default() }],
            nets: vec![Net { name: "Morning net".into(), mhz: 145.4, language: "hi".into(), ..Default::default() }, Net { name: "Evening/net".into(), mhz: 145.4, ..Default::default() }],
            ..Default::default()
        };
        station.settings.transcribe_language = "en".into();
        let lang = |r: Recording| language_for(&station, &r);
        assert_eq!(lang(rec("x", "145.400", None, 0.0)), "gu");
        assert_eq!(lang(rec("x", "145.500", None, 0.0)), "en", "no language of its own: Settings");
        assert_eq!(lang(rec("x", "146.000", None, 0.0)), "en", "a frequency since removed");
        assert_eq!(lang(rec("x", "145.400", Some("Morning net"), 0.0)), "hi");
        assert_eq!(lang(rec("x", "145.400", Some("Evening_net"), 0.0)), "en", "net folders use safe_name; this net has none of its own");
        assert_eq!(lang(rec("x", "145.400", Some("Deleted net"), 0.0)), "en");
    }

    #[test]
    fn scripts_and_redoing_auto_in_the_right_one() {
        assert!(in_script("नमस्ते, आज का मौसम", "hi"));
        assert!(!in_script("نمسٹے, سبی کو", "hi"));
        assert!(!in_script("Namaste sabhi ko", "gu"));
        assert!(in_script("નમસ્તે, આજે", "gu"));
        assert!(in_script("VU22PR नमस्ते आज का मौसम बहुत अच्छा", "hi"), "a callsign in Latin letters is fine");
        assert!(in_script("anything", "en"));

        let heard = |probs: &'static [(&str, f32)]| pick_language(move |l| probs.iter().find(|p| p.0 == l).map_or(0.0, |p| p.1));
        assert_eq!(heard(&[("en", 0.9), ("hi", 0.1)]), "en");
        assert_eq!(heard(&[("th", 0.7), ("hi", 0.1), ("en", 0.05)]), "hi", "only languages the app offers");
        assert_eq!(heard(&[("ur", 0.5), ("en", 0.3), ("hi", 0.1)]), "hi", "Urdu counts as Hindi");
        assert_eq!(heard(&[("gu", 0.5), ("hi", 0.4)]), "gu");
        assert_eq!(redo_as("auto", "hi", "Namaste sabhi"), Some("hi"));
        assert_eq!(redo_as("auto", "hi", "नमस्ते"), None);
        assert_eq!(redo_as("auto", "gu", "Kem cho"), Some("gu"));
        assert_eq!(redo_as("auto", "en", "Good morning"), None);
        assert_eq!(redo_as("hi", "hi", "Namaste"), None, "a chosen language already has its prompt");
        assert!(prompt_for("hi").is_some_and(|p| in_script(p, "hi")));
        assert!(prompt_for("gu").is_some_and(|p| in_script(p, "gu")));
        assert_eq!(prompt_for("en"), None);
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// Repeatable white noise, -1..1 scaled by `level`.
    fn noise(n: usize, level: f32, seed: u64) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((s >> 33) as f32 / (1u64 << 31) as f32 - 1.0) * level
            })
            .collect()
    }

    #[test]
    fn interpolate_and_decimate_round_trip_a_tone() {
        let x = sine(440.0, 16000, 1.0);
        let up = interpolate(&x, 3);
        assert_eq!(up.len(), 48000);
        assert!((crossings(&up) as i32 - 440).abs() <= 1);
        let back = decimate(&up, 3);
        assert_eq!(back.len(), 16000);
        let err = rms(&back[500..15500].iter().zip(&x[500..15500]).map(|(a, b)| a - b).collect::<Vec<_>>());
        assert!(err < 0.01, "round trip error {err}");
        // above the new Nyquist frequency is filtered out, not folded back
        let high = decimate(&sine(20000.0, 48000, 1.0), 3);
        assert!(rms(&high[100..15900]) < 0.02, "{}", rms(&high[100..15900]));
    }

    #[test]
    fn denoise_quietens_hiss_and_keeps_length() {
        let hiss = noise(32000, 0.1, 7);
        let out = denoise(&hiss);
        assert_eq!(out.len(), hiss.len());
        let before = rms(&hiss[8000..]);
        let after = rms(&out[8000..]);
        assert!(after < before / 2.5, "hiss {before} -> {after}: at least 8 dB quieter (measured about 10)");
    }

    /// Before/after for denoise on speech with added hiss, run by hand:
    /// WHISPER_TEST_MODEL=ggml-base.bin WHISPER_TEST_AUDIO=speech_8k.mp3 WHISPER_TEST_EXPECT="the words" cargo test denoise_before_after -- --ignored --nocapture
    #[test]
    #[ignore]
    fn denoise_before_after() {
        let model = std::env::var("WHISPER_TEST_MODEL").unwrap();
        let (x, rate) = decode_mp3(Path::new(&std::env::var("WHISPER_TEST_AUDIO").unwrap())).unwrap();
        let reference = std::env::var("WHISPER_TEST_EXPECT").unwrap();
        let clean = to_16k(&x, rate);
        let mut w = Whisper::load(Path::new(&model)).unwrap();
        println!("SNR dB | words wrong, raw | words wrong, denoised");
        for snr in [20.0f32, 10.0, 5.0, 0.0] {
            let speech = rms(&clean);
            let level = speech / 10f32.powf(snr / 20.0) * 3f32.sqrt(); // uniform noise rms = level / sqrt(3)
            let noisy: Vec<f32> = clean.iter().zip(noise(clean.len(), level, 11)).map(|(a, b)| a + b).collect();
            let raw = w.recognize(&noisy, "en").unwrap().0;
            let den = w.recognize(&denoise(&noisy), "en").unwrap().0;
            println!("{snr:>6} | {:>3} {raw:?} | {:>3} {den:?}", word_errors(&reference, &raw), word_errors(&reference, &den));
        }
    }

    /// Word-level edit distance, ignoring case and punctuation.
    fn word_errors(reference: &str, heard: &str) -> usize {
        let words = |s: &str| s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect::<Vec<_>>();
        let (a, b) = (words(reference), words(heard));
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        for i in 1..=a.len() {
            let mut cur = vec![i; b.len() + 1];
            for j in 1..=b.len() {
                cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + usize::from(a[i - 1] != b[j - 1]));
            }
            prev = cur;
        }
        prev[b.len()]
    }

    #[test]
    fn noise_markers_are_dropped() {
        for s in ["[BLANK_AUDIO]", "(static)", "[Music]", " *beep* ", "(  )."] {
            assert!(is_noise_marker(s), "{s}");
        }
        for s in ["VU22PR this is", "QSL (copy)", "73"] {
            assert!(!is_noise_marker(s), "{s}");
        }
    }

    #[test]
    fn transcripts_round_trip_and_list_installed_models() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = dir.path().join("145.400_20261221_070000.mp3");
        let t = Transcript { model: "m.bin".into(), language: "hi".into(), denoised: false, overs: vec![OverText { offset_sec: 1.0, duration_sec: 2.0, text: "नमस्ते".into(), language: Some("hi".into()) }], error: None };
        write(&mp3, &t).unwrap();
        assert!(dir.path().join("145.400_20261221_070000.transcript.json").is_file());
        assert_eq!(read(&mp3), Some(t));

        assert!(installed_models(dir.path()).is_empty());
        std::fs::create_dir_all(models_dir(dir.path())).unwrap();
        for n in ["ggml-small.bin", "ggml-base.bin", "notes.txt", "ggml-small.bin.part", crate::gujarati::MODEL_FILE, "other.onnx"] {
            std::fs::write(models_dir(dir.path()).join(n), "x").unwrap();
        }
        assert_eq!(installed_models(dir.path()), vec!["ggml-base.bin", "ggml-small.bin", crate::gujarati::MODEL_FILE]);
    }

    /// Real Whisper, run by hand:
    /// WHISPER_TEST_MODEL=ggml-tiny.bin WHISPER_TEST_AUDIO=speech_8k.mp3 cargo test -- --ignored --nocapture
    #[test]
    #[ignore]
    fn whisper_transcribes_real_speech() {
        let model = std::env::var("WHISPER_TEST_MODEL").unwrap();
        let audio = std::env::var("WHISPER_TEST_AUDIO").unwrap();
        let expect = std::env::var("WHISPER_TEST_EXPECT").unwrap_or_default().to_lowercase();
        let lang = std::env::var("WHISPER_TEST_LANG").unwrap_or_else(|_| "en".into());
        let mut w = Whisper::load(Path::new(&model)).unwrap();
        let started = std::time::Instant::now();
        let t = transcribe(&mut w, Path::new(&audio), &[], "test", &lang, std::env::var("WHISPER_TEST_DENOISE").is_ok());
        println!("{:.1} s: {:?}", started.elapsed().as_secs_f64(), t);
        assert!(t.error.is_none());
        for word in expect.split_whitespace() {
            assert!(t.overs[0].text.to_lowercase().contains(word), "missing {word:?} in {:?}", t.overs[0].text);
        }
    }
}
