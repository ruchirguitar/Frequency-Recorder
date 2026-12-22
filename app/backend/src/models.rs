//! Downloading speech models into the app's models folder.
//!
//! Whisper models come from the whisper.cpp project's own Hugging Face
//! repository, the Gujarati one from a published conversion of AI4Bharat's.
//! Each is fetched into `<file>.part` (resumed with an HTTP range request after
//! a dropped connection or an app restart), checked against its published
//! SHA-256, and only then renamed to `<file>`, so a half-downloaded or damaged
//! model is never used.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct ModelInfo {
    pub file: &'static str,
    #[serde(skip)]
    pub url: &'static str,
    pub label: &'static str,
    pub bytes: u64,
    #[serde(skip)]
    pub sha256: &'static str,
    pub note: &'static str,
    pub recommended: bool,
    /// Set for a model used only for this language, beside the chosen one.
    pub language: Option<&'static str>,
}

/// Sizes and checksums from the repositories' file lists (2026-12-22).
pub const CATALOG: [ModelInfo; 4] = [
    ModelInfo {
        file: "ggml-base-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base-q5_1.bin",
        label: "Base",
        bytes: 59_707_625,
        sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
        note: "Fast on any PC. Fine for clear English; Hindi comes out poorly, often in the wrong script.",
        recommended: false,
        language: None,
    },
    ModelInfo {
        file: "ggml-small-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin",
        label: "Small",
        bytes: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        note: "Good English, fair Hindi. A few times slower than Base.",
        recommended: false,
        language: None,
    },
    ModelInfo {
        file: "ggml-large-v3-turbo-q5_0.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin",
        label: "Large v3 Turbo",
        bytes: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        note: "Best for Hindi and for callsigns. The slowest: about a minute for each over, more on a slower PC. Writes Gujarati as Hindi.",
        recommended: true,
        language: None,
    },
    // AI4Bharat's IndicConformer (MIT), converted for sherpa-onnx
    ModelInfo {
        file: crate::gujarati::MODEL_FILE,
        url: "https://huggingface.co/parismitaglobalsolutions/indicconformer-sherpa-onnx/resolve/9721eb71eea141fae0982cfcdb9dd2e3d4953c4a/gu/model.int8.onnx",
        label: "Gujarati (IndicConformer)",
        bytes: 197_595_461,
        sha256: "822ed7f0b809bbd479275bf91c913d05564b88c0d082bbcba2f37999b88cb598",
        note: "Used for frequencies and nets whose language is set to Gujarati. Quick: a second or two for each over. Writes everything in Gujarati script, English and Hindi words too.",
        recommended: false,
        language: Some("gu"),
    },
];

pub fn find(file: &str) -> Option<&'static ModelInfo> {
    CATALOG.iter().find(|m| m.file == file)
}

#[derive(Clone, Debug, Serialize, PartialEq, Default)]
pub struct Download {
    pub file: String,
    pub bytes: u64,
    pub total: u64,
    /// "downloading", "retrying", "checking", "done", "failed" or "cancelled".
    pub state: String,
    pub error: Option<String>,
}

/// Where the bytes come from: the web in the app, memory in tests.
pub trait Source: Send + Sync {
    /// Opens `url` from byte `from`. Returns the reader and whether it
    /// really starts there (false: the server sent the whole file again).
    fn open(&self, url: &str, from: u64) -> Result<(Box<dyn Read + Send>, bool), String>;
}

pub struct Web;

impl Source for Web {
    fn open(&self, url: &str, from: u64) -> Result<(Box<dyn Read + Send>, bool), String> {
        let tls = ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            // a stalled connection is dropped and resumed rather than waited on forever
            .timeout_per_read(Some(Duration::from_secs(60)))
            .user_agent("FrequencyRecorder")
            .build()
            .into();
        let mut req = agent.get(url);
        if from > 0 {
            req = req.header("Range", format!("bytes={from}-"));
        }
        let resp = req.call().map_err(|e| e.to_string())?;
        let partial = resp.status().as_u16() == 206;
        Ok((Box::new(resp.into_body().into_reader()), partial || from == 0))
    }
}

#[derive(Clone)]
pub struct Downloads {
    inner: Arc<Inner>,
}

struct Inner {
    status: Mutex<Option<Download>>,
    cancel: AtomicBool,
    source: Box<dyn Source>,
    /// Waits between attempts after a dropped connection.
    retry_delays: Vec<Duration>,
}

impl Default for Downloads {
    fn default() -> Self {
        let delays = [2, 5, 10, 20, 30, 60, 60, 60, 60, 60].map(Duration::from_secs).to_vec();
        Downloads::with_source(Box::new(Web), delays)
    }
}

pub fn part_path(dir: &Path, file: &str) -> PathBuf {
    dir.join(format!("{file}.part"))
}

impl Downloads {
    pub fn with_source(source: Box<dyn Source>, retry_delays: Vec<Duration>) -> Self {
        Downloads { inner: Arc::new(Inner { status: Mutex::new(None), cancel: AtomicBool::new(false), source, retry_delays }) }
    }

    pub fn status(&self) -> Option<Download> {
        self.inner.status.lock().unwrap().clone()
    }

    pub fn busy(&self) -> bool {
        matches!(self.status(), Some(d) if matches!(d.state.as_str(), "downloading" | "retrying" | "checking"))
    }

    pub fn cancel(&self) {
        self.inner.cancel.store(true, Ordering::SeqCst);
    }

    /// Starts downloading `model` into `dir` on its own thread.
    pub fn start(&self, dir: &Path, model: &'static ModelInfo) -> Result<(), String> {
        if self.busy() {
            return Err("Another model is downloading. Wait for it or cancel it first.".into());
        }
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let have = std::fs::metadata(part_path(dir, model.file)).map(|m| m.len()).unwrap_or(0);
        let free = fs2::available_space(dir).unwrap_or(u64::MAX);
        let need = model.bytes.saturating_sub(have) + 200 * 1024 * 1024;
        if free < need {
            return Err(format!("Not enough space: the model needs {} MB and the drive has {} MB free.", need / 1_000_000, free / 1_000_000));
        }
        self.inner.cancel.store(false, Ordering::SeqCst);
        *self.inner.status.lock().unwrap() = Some(Download { file: model.file.into(), bytes: have, total: model.bytes, state: "downloading".into(), error: None });
        let me = self.clone();
        let dir = dir.to_path_buf();
        std::thread::Builder::new().name("model-download".into()).spawn(move || me.run(&dir, model)).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn set(&self, f: impl FnOnce(&mut Download)) {
        if let Some(d) = self.inner.status.lock().unwrap().as_mut() {
            f(d);
        }
    }

    /// Runs on the download thread until done, failed or cancelled.
    pub fn run(&self, dir: &Path, model: &ModelInfo) {
        let part = part_path(dir, model.file);
        let mut attempt = 0;
        loop {
            match self.fetch(&part, model) {
                Ok(()) => break,
                Err(Stop::Cancelled) => {
                    self.set(|d| d.state = "cancelled".into());
                    return;
                }
                Err(Stop::Failed(e)) => {
                    let Some(wait) = self.inner.retry_delays.get(attempt).copied() else {
                        self.set(|d| {
                            d.state = "failed".into();
                            d.error = Some(format!("{e}. Click Download to carry on from where it stopped."));
                        });
                        return;
                    };
                    attempt += 1;
                    self.set(|d| {
                        d.state = "retrying".into();
                        d.error = Some(e.clone());
                    });
                    // sleep in small steps so Cancel answers quickly
                    let until = std::time::Instant::now() + wait;
                    while std::time::Instant::now() < until {
                        if self.inner.cancel.load(Ordering::SeqCst) {
                            self.set(|d| d.state = "cancelled".into());
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
        self.set(|d| {
            d.state = "checking".into();
            d.error = None;
        });
        match sha256_of(&part) {
            Ok(sum) if sum == model.sha256 => match std::fs::rename(&part, dir.join(model.file)) {
                Ok(()) => self.set(|d| d.state = "done".into()),
                Err(e) => self.set(|d| {
                    d.state = "failed".into();
                    d.error = Some(e.to_string());
                }),
            },
            Ok(_) => {
                let _ = std::fs::remove_file(&part);
                self.set(|d| {
                    d.state = "failed".into();
                    d.bytes = 0;
                    d.error = Some("The download was damaged (its checksum doesn't match). Click Download to fetch it again.".into());
                });
            }
            Err(e) => self.set(|d| {
                d.state = "failed".into();
                d.error = Some(e);
            }),
        }
    }

    fn fetch(&self, part: &Path, model: &ModelInfo) -> Result<(), Stop> {
        let mut have = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);
        if have > model.bytes {
            have = 0;
        }
        if have == model.bytes {
            return Ok(());
        }
        let (mut reader, resumed) = self.inner.source.open(model.url, have).map_err(Stop::Failed)?;
        if !resumed {
            have = 0;
        }
        let mut out = std::fs::OpenOptions::new().create(true).write(true).truncate(have == 0).append(have > 0).open(part).map_err(|e| Stop::Failed(e.to_string()))?;
        self.set(|d| {
            d.state = "downloading".into();
            d.bytes = have;
        });
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            if self.inner.cancel.load(Ordering::SeqCst) {
                return Err(Stop::Cancelled);
            }
            let n = reader.read(&mut buf).map_err(|e| Stop::Failed(e.to_string()))?;
            if n == 0 {
                break;
            }
            if have + n as u64 > model.bytes {
                return Err(Stop::Failed("the server sent more than the model's size".into()));
            }
            out.write_all(&buf[..n]).map_err(|e| Stop::Failed(e.to_string()))?;
            have += n as u64;
            self.set(|d| d.bytes = have);
        }
        out.flush().map_err(|e| Stop::Failed(e.to_string()))?;
        if have < model.bytes {
            return Err(Stop::Failed("the connection closed early".into()));
        }
        Ok(())
    }
}

enum Stop {
    Cancelled,
    Failed(String),
}

fn sha256_of(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// Serves `data`; the first `drop_after.len()` connections break after that many bytes.
    struct Flaky {
        data: Vec<u8>,
        drop_after: Vec<usize>,
        calls: AtomicUsize,
        ranges: Mutex<Vec<u64>>,
        honours_range: bool,
    }

    struct Cut<R: Read> {
        inner: R,
        left: Option<usize>,
    }
    impl<R: Read> Read for Cut<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.left {
                Some(0) => Err(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "connection reset")),
                Some(left) => {
                    let take = buf.len().min(left);
                    let n = self.inner.read(&mut buf[..take])?;
                    self.left = Some(left - n);
                    Ok(n)
                }
                None => self.inner.read(buf),
            }
        }
    }

    impl Source for Flaky {
        fn open(&self, _file: &str, from: u64) -> Result<(Box<dyn Read + Send>, bool), String> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            self.ranges.lock().unwrap().push(from);
            let start = if self.honours_range { from as usize } else { 0 };
            let body = std::io::Cursor::new(self.data[start..].to_vec());
            Ok((Box::new(Cut { inner: body, left: self.drop_after.get(call).copied() }), self.honours_range || from == 0))
        }
    }

    fn model_for(data: &[u8]) -> &'static ModelInfo {
        let sum: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
        Box::leak(Box::new(ModelInfo { file: "ggml-test.bin", url: "", language: None, label: "Test", bytes: data.len() as u64, sha256: Box::leak(sum.into_boxed_str()), note: "", recommended: false }))
    }

    fn flaky(data: &[u8], drop_after: Vec<usize>, honours_range: bool) -> Arc<Flaky> {
        Arc::new(Flaky { data: data.to_vec(), drop_after, calls: AtomicUsize::new(0), ranges: Mutex::new(vec![]), honours_range })
    }

    struct Shared(Arc<Flaky>);
    impl Source for Shared {
        fn open(&self, file: &str, from: u64) -> Result<(Box<dyn Read + Send>, bool), String> {
            self.0.open(file, from)
        }
    }

    fn data() -> Vec<u8> {
        (0..1_000_000u32).map(|i| (i * 7 % 251) as u8).collect()
    }

    #[test]
    fn resumes_after_dropped_connections_and_checks_the_sum() {
        let dir = tempfile::tempdir().unwrap();
        let d = data();
        let src = flaky(&d, vec![300_000, 250_000], true);
        let dl = Downloads::with_source(Box::new(Shared(src.clone())), vec![Duration::ZERO; 3]);
        let m = model_for(&d);
        dl.run(dir.path(), m);
        assert_eq!(dl.status(), None, "run() alone doesn't create a status; start() does");
        assert_eq!(std::fs::read(dir.path().join("ggml-test.bin")).unwrap(), d);
        assert!(!part_path(dir.path(), "ggml-test.bin").exists());
        assert_eq!(*src.ranges.lock().unwrap(), vec![0, 300_000, 550_000], "each retry asks for the rest only");
    }

    #[test]
    fn a_server_ignoring_ranges_restarts_from_zero() {
        let dir = tempfile::tempdir().unwrap();
        let d = data();
        let dl = Downloads::with_source(Box::new(Shared(flaky(&d, vec![400_000], false))), vec![Duration::ZERO]);
        dl.run(dir.path(), model_for(&d));
        assert_eq!(std::fs::read(dir.path().join("ggml-test.bin")).unwrap(), d);
    }

    #[test]
    fn a_damaged_download_is_thrown_away() {
        let dir = tempfile::tempdir().unwrap();
        let d = data();
        let mut m = *model_for(&d);
        m.sha256 = "0000";
        let m: &'static ModelInfo = Box::leak(Box::new(m));
        let dl = Downloads::with_source(Box::new(Shared(flaky(&d, vec![], true))), vec![]);
        *dl.inner.status.lock().unwrap() = Some(Download::default());
        dl.run(dir.path(), m);
        let s = dl.status().unwrap();
        assert_eq!(s.state, "failed");
        assert!(s.error.unwrap().contains("checksum"));
        assert!(!dir.path().join("ggml-test.bin").exists() && !part_path(dir.path(), "ggml-test.bin").exists());
    }

    #[test]
    fn gives_up_after_the_retries_and_keeps_the_part_for_later() {
        let dir = tempfile::tempdir().unwrap();
        let d = data();
        let dl = Downloads::with_source(Box::new(Shared(flaky(&d, vec![100_000, 0, 0], true))), vec![Duration::ZERO; 2]);
        *dl.inner.status.lock().unwrap() = Some(Download::default());
        dl.run(dir.path(), model_for(&d));
        let s = dl.status().unwrap();
        assert_eq!(s.state, "failed");
        assert!(s.error.unwrap().contains("carry on"));
        assert_eq!(std::fs::metadata(part_path(dir.path(), "ggml-test.bin")).unwrap().len(), 100_000);
        assert!(!dir.path().join("ggml-test.bin").exists());
    }

    #[test]
    fn start_runs_in_the_background_and_refuses_a_second() {
        let dir = tempfile::tempdir().unwrap();
        let d = data();
        // breaks once then waits a second before retrying: long enough to see it busy
        let dl = Downloads::with_source(Box::new(Shared(flaky(&d, vec![10], true))), vec![Duration::from_millis(500)]);
        let m = model_for(&d);
        dl.start(dir.path(), m).unwrap();
        assert!(dl.busy());
        assert!(dl.start(dir.path(), m).unwrap_err().contains("Another model"));
        for _ in 0..100 {
            if !dl.busy() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let s = dl.status().unwrap();
        assert_eq!((s.state.as_str(), s.bytes, s.total), ("done", d.len() as u64, d.len() as u64));
    }

    #[test]
    fn cancel_stops_while_waiting_to_retry() {
        let dir = tempfile::tempdir().unwrap();
        let d = data();
        let dl = Downloads::with_source(Box::new(Shared(flaky(&d, vec![10], true))), vec![Duration::from_secs(30)]);
        dl.start(dir.path(), model_for(&d)).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        dl.cancel();
        for _ in 0..50 {
            if !dl.busy() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(dl.status().unwrap().state, "cancelled");
    }

    #[test]
    fn catalog_is_sane() {
        assert_eq!(CATALOG.iter().filter(|m| m.recommended).count(), 1);
        for m in CATALOG {
            assert!(m.url.starts_with("https://huggingface.co/"));
            assert_eq!(m.language.is_none(), m.file.starts_with("ggml-") && m.file.ends_with(".bin") && m.url.ends_with(m.file));
            assert_eq!(m.sha256.len(), 64);
            assert!(find(m.file).is_some());
        }
        assert!(find("../../evil.bin").is_none());
    }
}
