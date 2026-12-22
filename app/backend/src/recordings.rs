//! The recordings folder: listing what the engine wrote (with each file's
//! transmissions from its .segments.tsv), and deleting old clips.
//!
//! Layout written by the engine config from station.rs:
//!   <dir>/145.400/2026/11/12/145.400_20261112_070201.mp3 (+ .segments.tsv)
//!   <dir>/Nets/Morning net/2026/11/12/Morning net_20261112_070012.mp3

use crate::station::NETS_DIR;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Over {
    pub start_unix: f64,
    /// Where it starts in the file, seconds.
    pub offset_sec: f64,
    pub duration_sec: f64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Recording {
    /// Relative to the recordings folder, with '/'.
    pub path: String,
    /// The frequency folder ("145.400"), or the frequency the net was on.
    pub freq: String,
    pub net: Option<String>,
    pub start_unix: f64,
    pub duration_sec: Option<f64>,
    pub bytes: u64,
    pub overs: Vec<Over>,
}

/// Files that belong to a recording and go when it goes.
pub fn companions(mp3: &Path) -> [PathBuf; 2] {
    [segment_log_for(mp3), crate::transcribe::transcript_path(mp3)]
}

pub fn segment_log_for(mp3: &Path) -> PathBuf {
    let stem = mp3.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    mp3.with_file_name(format!("{stem}.segments.tsv"))
}

/// Reads an engine .segments.tsv: start_sec, end_sec, start_unix, start_utc, frequency_hz.
pub fn read_segments(text: &str) -> (Vec<Over>, Option<i64>) {
    let mut overs = Vec::new();
    let mut freq_hz = None;
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 3 {
            continue;
        }
        let (Ok(start), Ok(end), Ok(unix)) = (cols[0].parse::<f64>(), cols[1].parse::<f64>(), cols[2].parse::<f64>()) else { continue };
        if let Some(hz) = cols.get(4).and_then(|c| c.trim().parse::<i64>().ok()) {
            freq_hz = Some(hz);
        }
        overs.push(Over { start_unix: unix, offset_sec: start, duration_sec: (end - start).max(0.0) });
    }
    (overs, freq_hz)
}

fn walk(dir: &Path, ending: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => walk(&path, ending, out),
            Ok(_) if entry.file_name().to_string_lossy().to_ascii_lowercase().ends_with(ending) => out.push(path),
            _ => {}
        }
    }
}

/// Whether `rel` (relative to the recordings folder, with '/') is where and how
/// the engine saves recordings: `<freq>/YYYY/MM/DD/<freq>_YYYYMMDD_HHMMSS.mp3`,
/// or the same with a net's name under `Nets/`. The user may have picked a
/// folder with other files in it, and those must never be touched.
fn made_by_app(rel: &str) -> bool {
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<&str> = rel.split('/').collect();
    let (name, dated) = match parts.as_slice() {
        [nets, name, dated @ ..] if *nets == NETS_DIR => (*name, dated),
        [freq, dated @ ..] if freq.split_once('.').is_some_and(|(mhz, frac)| !mhz.is_empty() && digits(mhz, mhz.len()) && (3..=4).contains(&frac.len()) && digits(frac, frac.len())) => (*freq, dated),
        _ => return false,
    };
    let [y, m, d, file] = dated else { return false };
    let stamp = file.strip_prefix(name).and_then(|s| s.strip_prefix('_')).and_then(|s| s.strip_suffix(".mp3"));
    digits(y, 4) && digits(m, 2) && digits(d, 2) && stamp.and_then(|s| s.split_once('_')).is_some_and(|(day, time)| digits(day, 8) && digits(time, 6))
}

fn with_tmp(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".tmp");
    s.into()
}

/// The engine writes `x.mp3.tmp` and renames it when the recording ends. After a
/// crash or a power cut the .tmp stays, with everything up to that moment in
/// it: finish the rename so it is listed. Only call this while the engine is
/// stopped. Returns how many recordings came back.
pub fn recover_unfinished(base: &Path) -> usize {
    let mut files = Vec::new();
    walk(base, ".mp3.tmp", &mut files);
    let mut recovered = 0;
    for tmp in files {
        let mp3 = tmp.with_extension("");
        if !made_by_app(&relative(base, &mp3)) || mp3.exists() {
            continue;
        }
        let log = segment_log_for(&mp3);
        let log_tmp = with_tmp(&log);
        if std::fs::metadata(&tmp).map(|m| m.len() == 0).unwrap_or(false) {
            // cut off before any audio reached the disk
            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::remove_file(&log_tmp);
        } else if std::fs::rename(&tmp, &mp3).is_ok() {
            if log_tmp.is_file() && !log.exists() {
                let _ = std::fs::rename(&log_tmp, &log);
            }
            complete_log(base, &mp3, &log);
            recovered += 1;
        }
    }
    recovered
}

/// The engine logs an over when it ends, so the one that was cut off is missing
/// and the recording looks shorter than it is. Adds it, from the end of the last
/// logged over to the end of the audio.
fn complete_log(base: &Path, mp3: &Path, log: &Path) {
    let Some(length) = crate::transcribe::mp3_seconds(mp3) else { return };
    let mut text = std::fs::read_to_string(log).unwrap_or_default();
    let (overs, freq_hz) = read_segments(&text);
    let logged = overs.last().map_or(0.0, |o| o.offset_sec + o.duration_sec);
    // the encoder's padding and the beep between overs are less than this
    if length - logged < 1.0 {
        return;
    }
    // the file was last written when its last audio was
    let Some(written) = std::fs::metadata(mp3).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()) else { return };
    let after = overs.last().map_or(0.0, |o| o.start_unix + o.duration_sec);
    let start = (written.as_secs_f64() - (length - logged)).max(after);
    let hz = freq_hz.or_else(|| {
        // outside nets the folder is the frequency
        let rel = relative(base, mp3);
        rel.split('/').next()?.parse::<f64>().ok().map(|mhz| (mhz * 1e6).round() as i64)
    });
    if text.is_empty() {
        text.push_str("start_sec\tend_sec\tstart_unix\tstart_utc\tfrequency_hz\n");
    } else if !text.ends_with('\n') {
        text.push('\n');
    }
    let utc = chrono::DateTime::from_timestamp_millis((start * 1000.0) as i64).map(|t| t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()).unwrap_or_default();
    text.push_str(&format!("{logged:.3}\t{length:.3}\t{start:.3}\t{utc}\t{}\n", hz.map(|h| h.to_string()).unwrap_or_default()));
    let _ = std::fs::write(log, text);
}

fn relative(base: &Path, path: &Path) -> String {
    path.strip_prefix(base).unwrap_or(path).components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
}

/// Size and modified time: when neither changed, neither did the file.
type Stamp = (u64, Option<SystemTime>);

/// An mp3 as the folder listing shows it, with its segment log's stamp.
struct Found {
    path: PathBuf,
    mp3: Stamp,
    log: Option<Stamp>,
}

/// Lists every mp3 under `dir` from the folder listings alone, which on Windows
/// carry size and time: no file is opened.
fn list(dir: &Path, out: &mut Vec<Found>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut mp3s = Vec::new();
    let mut logs = HashMap::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            list(&path, out);
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let (is_mp3, is_log) = (name.ends_with(".mp3"), name.ends_with(".segments.tsv"));
        if !is_mp3 && !is_log {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let stamp = (meta.len(), meta.modified().ok());
        if is_mp3 {
            mp3s.push((path, stamp));
        } else {
            logs.insert(path, stamp);
        }
    }
    out.extend(mp3s.into_iter().map(|(path, mp3)| {
        let log = logs.get(&segment_log_for(&path)).copied();
        Found { path, mp3, log }
    }));
}

fn read_recording(base: &Path, f: &Found) -> Recording {
    let rel = relative(base, &f.path);
    let mut parts = rel.split('/');
    let top = parts.next().unwrap_or_default().to_string();
    let (overs, freq_hz) = f.log.and_then(|_| std::fs::read_to_string(segment_log_for(&f.path)).ok()).map(|t| read_segments(&t)).unwrap_or_default();
    let (freq, net) = if top == NETS_DIR {
        let name = parts.next().unwrap_or_default().to_string();
        (freq_hz.map(|hz| crate::station::fmt_mhz(hz as f64 / 1e6)).unwrap_or_default(), Some(name))
    } else {
        (top, None)
    };
    let duration = overs.last().map(|o| o.offset_sec + o.duration_sec);
    let (bytes, modified) = f.mp3;
    let ended = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let start = overs.first().map(|o| o.start_unix).unwrap_or(ended - duration.unwrap_or(0.0));
    Recording { path: rel, freq, net, start_unix: start, duration_sec: duration, bytes, overs }
}

/// Remembers the recordings already read, so a scan opens only the segment
/// logs that are new or changed. Opening thousands of small files is what
/// takes the time, the more so with a virus scanner looking at each.
#[derive(Default)]
pub struct Index {
    known: Mutex<Known>,
}

#[derive(Default)]
struct Known {
    base: PathBuf,
    recordings: HashMap<PathBuf, (Stamp, Option<Stamp>, Recording)>,
    /// Segment logs opened so far, for tests.
    reads: usize,
}

impl Index {
    /// Every finished recording under `base`, newest first. Files the engine is
    /// still writing end in .tmp and are not listed.
    pub fn scan(&self, base: &Path) -> Vec<Recording> {
        // held throughout, so callers arriving during the first, slow scan share it.
        // A panic can't leave it half updated in a way that matters: it's only a cache.
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        if known.base != base {
            known.base = base.to_path_buf();
            known.recordings.clear();
        }
        let mut found = Vec::new();
        list(base, &mut found);

        let mut old = std::mem::take(&mut known.recordings);
        let mut now = HashMap::with_capacity(found.len());
        let mut unread = Vec::new();
        for f in found {
            match old.remove(&f.path) {
                Some(k) if k.0 == f.mp3 && k.1 == f.log => {
                    now.insert(f.path, k);
                }
                _ => unread.push(f),
            }
        }
        known.reads += unread.iter().filter(|f| f.log.is_some()).count();
        for (f, rec) in read_all(base, unread) {
            now.insert(f.path, (f.mp3, f.log, rec));
        }
        let mut out: Vec<Recording> = now.values().map(|(_, _, r)| r.clone()).collect();
        known.recordings = now;
        drop(known);
        out.sort_by(|a, b| b.start_unix.total_cmp(&a.start_unix).then_with(|| a.path.cmp(&b.path)));
        out
    }
}

/// Reads on a few threads when there are many, as on the first scan.
fn read_all(base: &Path, files: Vec<Found>) -> Vec<(Found, Recording)> {
    const THREADS: usize = 4;
    let read = |part: Vec<Found>| part.into_iter().map(|f| { let r = read_recording(base, &f); (f, r) }).collect::<Vec<_>>();
    if files.len() < 100 {
        return read(files);
    }
    let size = files.len().div_ceil(THREADS);
    let mut files = files.into_iter();
    let parts: Vec<Vec<Found>> = (0..THREADS).map(|_| files.by_ref().take(size).collect()).collect();
    std::thread::scope(|s| {
        let threads: Vec<_> = parts.into_iter().map(|p| s.spawn(move || read(p))).collect();
        threads.into_iter().flat_map(|t| t.join().unwrap_or_default()).collect()
    })
}

pub fn total_bytes(base: &Path) -> u64 {
    fn walk_size(dir: &Path) -> u64 {
        let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
        entries
            .flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => walk_size(&e.path()),
                _ => e.metadata().map(|m| m.len()).unwrap_or(0),
            })
            .sum()
    }
    walk_size(base)
}

/// Clips older than `days` (none when `days` is 0). Net recordings never
/// expire, and neither do files the app didn't make.
fn expired(base: &Path, days: u32, now: SystemTime) -> Vec<PathBuf> {
    if days == 0 {
        return Vec::new();
    }
    let Some(cutoff) = now.checked_sub(std::time::Duration::from_secs(days as u64 * 86400)) else { return Vec::new() };
    let mut files = Vec::new();
    walk(base, ".mp3", &mut files);
    files
        .into_iter()
        .filter(|path| {
            let rel = relative(base, path);
            made_by_app(&rel) && rel.split('/').next() != Some(NETS_DIR)
        })
        .filter(|path| std::fs::metadata(path).and_then(|m| m.modified()).map(|t| t < cutoff).unwrap_or(false))
        .collect()
}

/// Deletes clips (and their segment logs) older than `days`. Net recordings
/// are kept. Returns how many recordings were deleted.
pub fn apply_retention(base: &Path, days: u32, now: SystemTime) -> usize {
    let mut deleted = 0;
    for path in expired(base, days, now) {
        if std::fs::remove_file(&path).is_ok() {
            for c in companions(&path) {
                let _ = std::fs::remove_file(c);
            }
            deleted += 1;
        }
    }
    deleted
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct RetentionPreview {
    pub recordings: usize,
    /// Including their segment logs and transcripts.
    pub bytes: u64,
}

/// What `apply_retention` would delete with this setting, so the user can see
/// it before saving.
pub fn retention_preview(base: &Path, days: u32, now: SystemTime) -> RetentionPreview {
    let paths = expired(base, days, now);
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let bytes = paths.iter().map(|p| size(p) + companions(p).iter().map(|c| size(c)).sum::<u64>()).sum();
    RetentionPreview { recordings: paths.len(), bytes }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn scan(base: &Path) -> Vec<Recording> {
        Index::default().scan(base)
    }

    const TSV: &str = "start_sec\tend_sec\tstart_unix\tstart_utc\tfrequency_hz\n0.000\t3.125\t1794431093.912\t2026-11-11T21:04:53.912Z\t145400000\n3.525\t6.150\t1794431095.829\t2026-11-11T21:04:55.829Z\t145400000\n";

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn reads_segment_logs() {
        let (overs, hz) = read_segments(TSV);
        assert_eq!(hz, Some(145_400_000));
        assert_eq!(overs.len(), 2);
        assert_eq!(overs[1], Over { start_unix: 1794431095.829, offset_sec: 3.525, duration_sec: 6.150 - 3.525 });
        assert_eq!(read_segments("start_sec\nbad\tline\n").0, vec![]);
    }

    #[test]
    fn scans_clips_and_nets() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        write(&base.join("145.400/2026/11/12/145.400_20261112_070201.mp3"), "mp3");
        write(&base.join("145.400/2026/11/12/145.400_20261112_070201.segments.tsv"), TSV);
        write(&base.join("145.400/2026/11/12/145.400_20261112_080000.mp3.tmp"), "in progress");
        write(&base.join("Nets/Morning net/2026/11/12/Morning net_20261112_070012.mp3"), "mp3");
        write(&base.join("Nets/Morning net/2026/11/12/Morning net_20261112_070012.segments.tsv"), &TSV.replace("1794431093.912", "1794431193.0"));
        write(&base.join("notes.txt"), "not audio");

        let recs = scan(base);
        assert_eq!(recs.len(), 2);
        let net = &recs[0];
        assert_eq!(net.net.as_deref(), Some("Morning net"));
        assert_eq!(net.freq, "145.400");
        assert_eq!(net.start_unix, 1794431193.0);
        let clip = &recs[1];
        assert_eq!(clip.path, "145.400/2026/11/12/145.400_20261112_070201.mp3");
        assert_eq!(clip.freq, "145.400");
        assert_eq!(clip.net, None);
        assert_eq!(clip.overs.len(), 2);
        assert_eq!(clip.duration_sec, Some(6.150));
        assert_eq!(clip.bytes, 3);
    }

    #[test]
    fn the_index_only_reads_what_changed() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let day = base.join("145.400/2026/11/12");
        let name = |i: usize| format!("145.400_20261112_{i:06}");
        for i in 0..250 {
            write(&day.join(format!("{}.mp3", name(i))), "x");
            write(&day.join(format!("{}.segments.tsv", name(i))), TSV);
        }
        let index = Index::default();
        let reads = || index.known.lock().unwrap().reads;
        let first = index.scan(base);
        assert_eq!((first.len(), reads()), (250, 250));
        assert!(first.iter().all(|r| r.overs.len() == 2));
        assert_eq!(index.scan(base), first);
        assert_eq!(reads(), 250, "nothing changed: nothing is opened");

        // one new, one deleted, one whose segment log arrives after its mp3
        write(&day.join("145.400_20261112_200000.mp3"), "new");
        std::fs::remove_file(day.join(format!("{}.mp3", name(0)))).unwrap();
        let recs = index.scan(base);
        assert_eq!((recs.len(), reads()), (250, 250));
        let new = |recs: &[Recording]| recs.iter().find(|r| r.path.ends_with("_200000.mp3")).unwrap().overs.len();
        assert_eq!(new(&recs), 0);
        write(&day.join("145.400_20261112_200000.segments.tsv"), TSV);
        let recs = index.scan(base);
        assert_eq!((new(&recs), reads()), (2, 251));

        // another folder, inside this one: paths are relative to it
        let recs = index.scan(&base.join("145.400"));
        assert_eq!(recs.len(), 250);
        assert!(recs[0].path.starts_with("2026/"));
    }

    #[test]
    fn retention_deletes_old_clips_but_keeps_nets() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let clip = base.join("145.400/2026/11/12/145.400_20261112_070201.mp3");
        let tsv = base.join("145.400/2026/11/12/145.400_20261112_070201.segments.tsv");
        let net = base.join("Nets/Morning net/2026/11/12/Morning net_20261112_070012.mp3");
        // the user's own files, in a folder they chose for recordings
        let own = ["song.mp3", "Album/01 song.mp3", "145.400/song.mp3", "145.400/2026/11/12/song.mp3", "Music/2026/11/12/Music_20261112_070201.mp3"];
        own.iter().for_each(|p| write(&base.join(p), "x"));
        write(&clip, "x");
        write(&tsv, TSV);
        write(&net, "x");

        let now = SystemTime::now();
        assert_eq!(apply_retention(base, 90, now), 0);
        assert_eq!(apply_retention(base, 0, now + Duration::from_secs(400 * 86400)), 0, "0 days keeps everything");
        assert_eq!(apply_retention(base, 90, now + Duration::from_secs(91 * 86400)), 1);
        assert!(!clip.exists() && !tsv.exists());
        assert!(net.exists());
        own.iter().for_each(|p| assert!(base.join(p).exists(), "{p} is not ours to delete"));
        assert!(total_bytes(base) >= 1);
    }

    #[test]
    fn retention_preview_counts_what_would_go_without_deleting() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let day = base.join("145.400/2026/11/12");
        write(&day.join("145.400_20261112_070201.mp3"), "12345");
        write(&day.join("145.400_20261112_070201.segments.tsv"), "123");
        write(&day.join("145.400_20261112_080000.mp3"), "1234567");
        write(&base.join("song.mp3"), "not ours");
        write(&base.join("Nets/Morning net/c.mp3"), "1234567890");

        let later = SystemTime::now() + Duration::from_secs(91 * 86400);
        assert_eq!(retention_preview(base, 90, later), RetentionPreview { recordings: 2, bytes: 15 }, "segment logs count, nets don't");
        assert_eq!(retention_preview(base, 90, SystemTime::now()), RetentionPreview { recordings: 0, bytes: 0 });
        assert_eq!(retention_preview(base, 0, later), RetentionPreview { recordings: 0, bytes: 0 }, "0 days keeps everything");
        assert!(day.join("145.400_20261112_070201.mp3").exists(), "a preview deletes nothing");
    }

    #[test]
    fn a_cut_off_recording_gets_its_real_length() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let tone = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tone_8k.mp3")).unwrap();
        let day = base.join("145.400/2026/11/12");
        let net = base.join("Nets/Morning net/2026/11/12");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::create_dir_all(&net).unwrap();
        let ended = 1_794_431_100.0;
        // a few seconds of audio, last written at `ended`
        let cut_off = |tmp: PathBuf| {
            std::fs::write(&tmp, tone.repeat(5)).unwrap();
            let f = std::fs::File::options().write(true).open(&tmp).unwrap();
            f.set_modified(UNIX_EPOCH + Duration::from_secs_f64(ended)).unwrap();
        };
        let head = "start_sec\tend_sec\tstart_unix\tstart_utc\tfrequency_hz\n";
        // the over in progress isn't logged; the last line may be cut off too
        cut_off(net.join("Morning net_20261112_070012.mp3.tmp"));
        write(&net.join("Morning net_20261112_070012.segments.tsv.tmp"), &format!("{head}0.000\t0.375\t1794431000.000\t2026-11-11T21:03:20.000Z\t145200000\n0.4"));
        // cut off in the first over: there's no log at all
        cut_off(day.join("145.400_20261112_080000.mp3.tmp"));

        assert_eq!(recover_unfinished(base), 2);
        let recs = scan(base);
        let find = |net: bool| recs.iter().find(|r| r.net.is_some() == net).unwrap();
        let near = |a: f64, b: f64| assert!((a - b).abs() < 0.15, "{a} is not about {b}");
        let (audio, rate) = crate::transcribe::decode_mp3(&base.join(&find(false).path)).unwrap();
        let length = audio.len() as f64 / rate as f64;
        assert!(length > 5.0);

        let n = find(true);
        assert_eq!((n.overs.len(), n.freq.as_str()), (2, "145.200"));
        near(n.duration_sec.unwrap(), length);
        assert_eq!(n.overs[1].offset_sec, 0.375);
        near(n.overs[1].start_unix + n.overs[1].duration_sec, ended);
        assert_eq!(n.start_unix, 1_794_431_000.0);

        let f = find(false);
        assert_eq!(f.overs.len(), 1);
        near(f.duration_sec.unwrap(), length);
        near(f.start_unix, ended - length);
        let log = std::fs::read_to_string(day.join("145.400_20261112_080000.segments.tsv")).unwrap();
        assert!(log.starts_with(head) && log.trim_end().ends_with("Z\t145400000"), "{log}");
    }

    #[test]
    fn recordings_cut_off_by_a_crash_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let net = base.join("Nets/સવાર નેટ/2026/11/12");
        write(&net.join("સવાર નેટ_20261112_070012.mp3.tmp"), "audio");
        write(&net.join("સવાર નેટ_20261112_070012.segments.tsv.tmp"), TSV);
        let day = base.join("145.400/2026/11/12");
        write(&day.join("145.400_20261112_080000.mp3.tmp"), "");
        write(&day.join("145.400_20261112_090000.mp3.tmp"), "newer");
        write(&day.join("145.400_20261112_090000.mp3"), "finished");
        write(&base.join("download.mp3.tmp"), "someone else's");

        assert_eq!(recover_unfinished(base), 1);
        let recs = scan(base);
        let rec = recs.iter().find(|r| r.net.is_some()).expect("the net is listed");
        assert_eq!(rec.overs.len(), 2, "with its segment log");
        assert!(!day.join("145.400_20261112_080000.mp3.tmp").exists(), "an empty file is dropped");
        assert_eq!(std::fs::read_to_string(day.join("145.400_20261112_090000.mp3")).unwrap(), "finished", "nothing is overwritten");
        assert!(day.join("145.400_20261112_090000.mp3.tmp").exists());
        assert!(base.join("download.mp3.tmp").exists(), "not ours");
        assert_eq!(recover_unfinished(base), 0);
    }
}
