//! Gujarati speech to text with AI4Bharat's IndicConformer.
//!
//! Whisper hardly knows Gujarati: it writes it as Hindi. This model is trained
//! for it. It runs in sherpa-onnx's own small program (`speech-bin/`, bundled as
//! `speech/`), one run per over, so a crash there can't take the app down. The
//! program gets plain relative file names and the models folder as its working
//! folder, because it can't open paths with non-English letters.

use crate::transcribe::{Recognizer, SAMPLE_RATE};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const MODEL_FILE: &str = "indicconformer-gu-int8.onnx";
const TOKENS: &str = include_str!("../assets/indicconformer-tokens.txt");
const TOKENS_FILE: &str = "indicconformer-tokens.txt";
/// The model skips words in long audio (from about 15 s) and crashes on several
/// minutes of it, so an over is cut into pieces at its quietest moments.
const PIECE_SEC: usize = 10;

pub struct Gujarati {
    program: PathBuf,
    models: PathBuf,
    threads: usize,
}

impl Gujarati {
    /// None without the model or the program.
    pub fn find(program: &str, models: &Path) -> Option<Gujarati> {
        let program = PathBuf::from(program);
        if !program.is_file() || !models.join(MODEL_FILE).is_file() {
            return None;
        }
        // leave half the cores to the receiver, as for Whisper
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
        Some(Gujarati { program, models: models.to_path_buf(), threads: (cores / 2).clamp(1, 4) })
    }

    fn run(&self, folder: &Path, count: usize) -> Result<String, String> {
        let io = |e: std::io::Error| format!("the Gujarati model could not run: {e}");
        let mut cmd = Command::new(&self.program);
        cmd.current_dir(folder)
            .arg(format!("--nemo-ctc-model=../{MODEL_FILE}"))
            .arg(format!("--tokens=../{TOKENS_FILE}"))
            .arg(format!("--num-threads={}", self.threads))
            .args((0..count).map(|i| format!("{i}.wav")))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
            cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
        }
        let mut child = cmd.spawn().map_err(io)?;
        let mut out = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = out.read_to_end(&mut b);
            b
        });
        // about 0.1 s a piece here; a slow PC gets a hundred times that
        let limit = Instant::now() + Duration::from_secs(60 + 10 * count as u64);
        let status = loop {
            if let Some(s) = child.try_wait().map_err(io)? {
                break s;
            }
            if Instant::now() > limit {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the Gujarati model took too long".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let out = reader.join().unwrap_or_default();
        if !status.success() {
            return Err(format!("the Gujarati model stopped with an error ({status})"));
        }
        texts(&String::from_utf8_lossy(&out), count)
    }
}

impl Recognizer for Gujarati {
    fn recognize(&mut self, audio: &[f32], _language: &str) -> Result<(String, Option<String>), String> {
        let io = |e: std::io::Error| format!("could not prepare the audio: {e}");
        // same content each time; written here because the model comes without it
        std::fs::write(self.models.join(TOKENS_FILE), TOKENS).map_err(io)?;
        let folder = self.models.join("work");
        std::fs::create_dir_all(&folder).map_err(io)?;
        let parts = pieces(audio);
        let mut result = Ok(());
        for (i, p) in parts.iter().enumerate() {
            result = result.and_then(|_| std::fs::write(folder.join(format!("{i}.wav")), wav(p)).map_err(io));
        }
        let text = result.and_then(|_| self.run(&folder, parts.len()));
        for i in 0..parts.len() {
            let _ = std::fs::remove_file(folder.join(format!("{i}.wav")));
        }
        Ok((text?, Some("gu".into())))
    }
}

/// The text of each piece, from the program's one line of JSON per file.
fn texts(out: &str, count: usize) -> Result<String, String> {
    let found: Vec<String> = out
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l.trim()).ok())
        .filter_map(|v| v["text"].as_str().map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")))
        .collect();
    if found.len() != count {
        return Err("the Gujarati model gave no result".into());
    }
    Ok(found.into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" "))
}

/// Cuts at the quietest 0.2 s in the second half of each piece.
fn pieces(audio: &[f32]) -> Vec<&[f32]> {
    let max = PIECE_SEC * SAMPLE_RATE as usize;
    let quiet = SAMPLE_RATE as usize / 5;
    let energy = |i: usize| audio[i..i + quiet].iter().map(|v| v * v).sum::<f32>();
    let mut out = Vec::new();
    let mut at = 0;
    while audio.len() - at > max {
        let cut = (at + max / 2..=at + max - quiet).step_by(quiet / 8).min_by(|a, b| energy(*a).total_cmp(&energy(*b))).unwrap() + quiet / 2;
        out.push(&audio[at..cut]);
        at = cut;
    }
    out.push(&audio[at..]);
    out
}

/// 16-bit mono WAV.
fn wav(audio: &[f32]) -> Vec<u8> {
    let bytes = 2 * audio.len() as u32;
    let mut w = Vec::with_capacity(44 + bytes as usize);
    w.extend(b"RIFF");
    w.extend((36 + bytes).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    w.extend(1u16.to_le_bytes()); // PCM
    w.extend(1u16.to_le_bytes()); // mono
    w.extend(SAMPLE_RATE.to_le_bytes());
    w.extend((2 * SAMPLE_RATE).to_le_bytes());
    w.extend(2u16.to_le_bytes());
    w.extend(16u16.to_le_bytes());
    w.extend(b"data");
    w.extend(bytes.to_le_bytes());
    for v in audio {
        w.extend(((v * 32767.0).round().clamp(-32768.0, 32767.0) as i16).to_le_bytes());
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_overs_are_cut_where_it_is_quiet() {
        let sec = SAMPLE_RATE as usize;
        let mut x = vec![0.3f32; 24 * sec];
        x[8 * sec..8 * sec + sec / 2].fill(0.0);
        let p = pieces(&x);
        assert_eq!(p.iter().map(|p| p.len()).sum::<usize>(), x.len(), "nothing lost");
        assert!(p.iter().all(|p| p.len() <= PIECE_SEC * sec));
        assert!((8 * sec..=8 * sec + sec / 2).contains(&p[0].len()), "cut in the pause: {}", p[0].len());
        assert_eq!(pieces(&x[..10 * sec]).len(), 1);
        assert_eq!(pieces(&[]).len(), 1);
    }

    #[test]
    fn writes_plain_wav() {
        let w = wav(&[0.0, 1.0, -2.0]);
        assert_eq!(w.len(), 50);
        assert_eq!((&w[..4], &w[8..16], &w[36..40]), (&b"RIFF"[..], &b"WAVEfmt "[..], &b"data"[..]));
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 16000);
        assert_eq!(&w[44..], &[0, 0, 0xff, 0x7f, 0, 0x80]);
    }

    #[test]
    fn reads_one_line_per_piece() {
        let two = "{\"text\": \"એટલે  મને\", \"tokens\": []}\r\n{\"text\": \"ચાલો\"}\n";
        assert_eq!(texts(two, 2).unwrap(), "એટલે મને ચાલો");
        assert_eq!(texts("{\"text\": \"\"}\n", 1).unwrap(), "");
        assert!(texts("Failed to read\n", 1).is_err());
        assert!(texts(two, 3).is_err(), "a piece went missing");
    }

    #[test]
    fn needs_both_the_program_and_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("speech.exe");
        let find = || Gujarati::find(&program.to_string_lossy(), dir.path());
        assert!(find().is_none());
        std::fs::write(dir.path().join(MODEL_FILE), "x").unwrap();
        assert!(find().is_none());
        std::fs::write(&program, "not a program").unwrap();
        let mut g = find().unwrap();
        assert!(g.recognize(&[0.0; 16000], "gu").unwrap_err().contains("Gujarati model"));
        assert_eq!(std::fs::read_dir(dir.path().join("work")).unwrap().count(), 0, "leaves no audio behind");
        assert_eq!(TOKENS.lines().count(), 5633);
        assert!(!TOKENS.contains('\r'));
    }

    /// The real model, run by hand:
    /// GU_TEST_PROGRAM=….exe GU_TEST_MODELS=<folder with the .onnx> GU_TEST_AUDIO=clip.mp3 cargo test -- --ignored --nocapture
    #[test]
    #[ignore]
    fn writes_real_gujarati() {
        let var = |n: &str| std::env::var(n).unwrap();
        let mut g = Gujarati::find(&var("GU_TEST_PROGRAM"), Path::new(&var("GU_TEST_MODELS"))).unwrap();
        let started = Instant::now();
        let t = crate::transcribe::transcribe(&mut g, Path::new(&var("GU_TEST_AUDIO")), &[], MODEL_FILE, "gu", false);
        println!("{:.1} s: {}", started.elapsed().as_secs_f64(), t.overs[0].text);
        assert!(t.error.is_none() && crate::transcribe::in_script(&t.overs[0].text, "gu"));
    }
}
