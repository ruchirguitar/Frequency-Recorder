//! Receives the engine's spectrum lines (UDP, see engine/src/spectrum.h) and
//! keeps the latest ones for the waterfall.

use std::collections::VecDeque;
use std::net::UdpSocket;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How far back the waterfall can be scrolled.
pub const MAX_AGE_SEC: f64 = 600.0;
/// A cap on top of the age, in case lines come faster than they should: a
/// little over 10 minutes at the top speed of 30 lines a second, about 41 MB.
pub const MAX_LINES: usize = 20_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub centre_hz: u32,
    pub sample_rate: u32,
    pub db: Vec<f32>,
    pub channels: Vec<ChannelLevel>,
    /// When the app received it (Unix seconds); 0 until then.
    pub at_unix: f64,
}

/// A channel's squelch as the engine sees it, in the line's dB scale.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ChannelLevel {
    pub freq_hz: u32,
    pub noise_db: f32,
    pub threshold_db: f32,
    pub signal_db: f32,
    pub open: bool,
}

/// "FRSP", u8 version, 3 zero bytes, u32 centre_hz, u32 sample_rate, u32 bins, f32 dB[bins], little-endian.
/// Version 2 adds u32 channel count and per channel u32 freq_hz, f32 noise_db, threshold_db, signal_db, u8 open, 3 zero bytes.
pub fn parse_packet(p: &[u8]) -> Option<Line> {
    if p.len() < 20 || &p[0..4] != b"FRSP" || !(1..=2).contains(&p[4]) {
        return None;
    }
    let u32_at = |i: usize| u32::from_le_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]);
    let f32_at = |i: usize| f32::from_le_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]);
    let bins = u32_at(16) as usize;
    let line_end = 20 + bins * 4;
    if bins == 0 || bins > 65536 || p.len() < line_end {
        return None;
    }
    let db = (0..bins).map(|i| f32_at(20 + i * 4)).collect();
    let mut channels = Vec::new();
    if p[4] == 1 {
        if p.len() != line_end {
            return None;
        }
    } else {
        if p.len() < line_end + 4 {
            return None;
        }
        let count = u32_at(line_end) as usize;
        if p.len() != line_end + 4 + count * 20 {
            return None;
        }
        for i in 0..count {
            let c = line_end + 4 + i * 20;
            channels.push(ChannelLevel { freq_hz: u32_at(c), noise_db: f32_at(c + 4), threshold_db: f32_at(c + 8), signal_db: f32_at(c + 12), open: p[c + 16] != 0 });
        }
    }
    Some(Line { centre_hz: u32_at(8), sample_rate: u32_at(12), db, channels, at_unix: 0.0 })
}

#[derive(Default)]
struct Store {
    lines: VecDeque<Line>,
    /// Sequence number of lines[0].
    first_seq: u64,
    last_at: Option<Instant>,
}

impl Store {
    fn push(&mut self, line: Line) {
        // a new tuning or FFT size makes the old lines meaningless
        if self.lines.back().is_some_and(|l| l.centre_hz != line.centre_hz || l.db.len() != line.db.len()) {
            self.first_seq += self.lines.len() as u64;
            self.lines.clear();
        }
        let oldest = line.at_unix - MAX_AGE_SEC;
        self.lines.push_back(line);
        while self.lines.len() > MAX_LINES || self.lines.front().is_some_and(|l| l.at_unix < oldest) {
            self.lines.pop_front();
            self.first_seq += 1;
        }
        self.last_at = Some(Instant::now());
    }

    /// Lines with sequence numbers in [from, to), clipped to what's kept.
    fn range(&self, from: u64, to: u64) -> Update {
        let next = self.next_seq();
        let from = from.max(self.first_seq).min(next);
        let to = to.min(next).max(from);
        let skip = (from - self.first_seq) as usize;
        Update {
            lines: self.lines.iter().skip(skip).take((to - from) as usize).cloned().collect(),
            start: from,
            first: self.first_seq,
            next,
            live: self.last_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2)),
        }
    }

    fn next_seq(&self) -> u64 {
        self.first_seq + self.lines.len() as u64
    }
}

/// What the UI gets: a run of lines, oldest first.
pub struct Update {
    pub lines: Vec<Line>,
    /// Sequence number of lines[0].
    pub start: u64,
    /// The oldest sequence number still kept, for scrolling back.
    pub first: u64,
    /// The sequence number the next line will get.
    pub next: u64,
    pub live: bool,
}

#[derive(Clone, Default)]
pub struct SpectrumFeed {
    store: Arc<Mutex<Store>>,
    started: Arc<OnceLock<Option<String>>>,
}

impl SpectrumFeed {
    /// Binds the port the first time it is called; returns the bind error, if any.
    pub fn ensure_listening(&self, port: u16) -> Option<String> {
        self.started
            .get_or_init(|| match UdpSocket::bind(("127.0.0.1", port)) {
                Ok(sock) => {
                    let _ = sock.set_read_timeout(Some(Duration::from_secs(1)));
                    let store = self.store.clone();
                    std::thread::spawn(move || {
                        let mut buf = vec![0u8; 300_000];
                        loop {
                            match sock.recv(&mut buf) {
                                Ok(n) => {
                                    if let Some(mut line) = parse_packet(&buf[..n]) {
                                        line.at_unix = now_unix();
                                        store.lock().unwrap().push(line);
                                    }
                                }
                                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::ConnectionReset) => continue,
                                Err(_) => break,
                            }
                        }
                    });
                    None
                }
                Err(e) => Some(e.to_string()),
            })
            .clone()
    }

    /// How many lines have ever arrived, or None when the app can't receive them.
    pub fn received(&self) -> Option<u64> {
        match self.started.get() {
            Some(None) => Some(self.store.lock().unwrap().next_seq()),
            _ => None,
        }
    }

    /// The lines after `since`, at most the newest `limit` of them.
    pub fn since(&self, since: u64, limit: usize) -> Update {
        let s = self.store.lock().unwrap();
        let next = s.next_seq();
        s.range(since.max(next.saturating_sub(limit as u64)), next)
    }

    /// Up to `limit` lines just before `before`, for scrolling back.
    pub fn before(&self, before: u64, limit: usize) -> Update {
        self.store.lock().unwrap().range(before.saturating_sub(limit as u64), before)
    }

    #[cfg(test)]
    pub(crate) fn push(&self, line: Line) {
        self.store.lock().unwrap().push(line);
    }
}

fn now_unix() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(centre: u32, db: &[f32]) -> Vec<u8> {
        let mut p = b"FRSP\x01\0\0\0".to_vec();
        p.extend(centre.to_le_bytes());
        p.extend(2_560_000u32.to_le_bytes());
        p.extend((db.len() as u32).to_le_bytes());
        for v in db {
            p.extend(v.to_le_bytes());
        }
        p
    }

    #[test]
    fn parses_engine_packets_with_channel_levels() {
        let mut p = packet(145_300_000, &[-50.0]);
        p[4] = 2;
        p.extend(1u32.to_le_bytes());
        p.extend(145_400_000u32.to_le_bytes());
        for v in [-90.0f32, -80.0, -60.0] {
            p.extend(v.to_le_bytes());
        }
        p.extend([1, 0, 0, 0]);
        let line = parse_packet(&p).unwrap();
        assert_eq!(line.channels, vec![ChannelLevel { freq_hz: 145_400_000, noise_db: -90.0, threshold_db: -80.0, signal_db: -60.0, open: true }]);
        p.pop();
        assert!(parse_packet(&p).is_none());
    }

    #[test]
    fn parses_engine_packets() {
        let line = parse_packet(&packet(145_300_000, &[-50.0, -60.5])).unwrap();
        assert_eq!(line, Line { centre_hz: 145_300_000, sample_rate: 2_560_000, db: vec![-50.0, -60.5], channels: vec![], at_unix: 0.0 });
        assert!(parse_packet(b"nope").is_none());
        let mut short = packet(1, &[1.0, 2.0]);
        short.pop();
        assert!(parse_packet(&short).is_none());
    }

    fn line(centre: u32, at: f64) -> Line {
        Line { centre_hz: centre, sample_rate: 1, db: vec![0.0; 4], channels: vec![], at_unix: at }
    }

    #[test]
    fn keeps_recent_lines_and_resets_on_retune() {
        let feed = SpectrumFeed::default();
        for i in 0..(MAX_LINES + 10) {
            feed.push(line(1, 1000.0 + i as f64 * 0.01));
        }
        let u = feed.since(0, usize::MAX);
        assert_eq!(u.lines.len(), MAX_LINES);
        assert_eq!((u.start, u.first, u.next), (10, 10, MAX_LINES as u64 + 10));
        assert!(u.live);
        assert_eq!(feed.since(u.next - 3, usize::MAX).lines.len(), 3);
        assert!(feed.since(u.next, usize::MAX).lines.is_empty());

        feed.push(line(2, 1100.0));
        let u2 = feed.since(u.next, usize::MAX);
        assert_eq!(u2.lines.len(), 1, "only the line after the retune");
        assert_eq!(u2.lines[0].centre_hz, 2);
        assert_eq!(u2.first, u2.start);
    }

    #[test]
    fn keeps_ten_minutes_at_the_top_speed() {
        let feed = SpectrumFeed::default();
        for i in 0..20_000 {
            feed.push(line(1, 1000.0 + i as f64 / 30.1)); // what a dongle really sends at 30
        }
        let u = feed.since(0, usize::MAX);
        let kept = u.lines.last().unwrap().at_unix - u.lines[0].at_unix;
        assert!((599.0..=600.0).contains(&kept), "{kept} s");
    }

    #[test]
    fn keeps_ten_minutes() {
        let feed = SpectrumFeed::default();
        for i in 0..700 {
            feed.push(line(1, 1000.0 + i as f64)); // one a second
        }
        let u = feed.since(0, usize::MAX);
        assert_eq!(u.lines.len(), 601, "lines up to 600 s older than the newest");
        assert_eq!(u.lines[0].at_unix, 1099.0);
        assert_eq!(u.first, 99);
    }

    #[test]
    fn pages_newest_first_then_back() {
        let feed = SpectrumFeed::default();
        for i in 0..100 {
            feed.push(line(1, 1000.0 + i as f64 * 0.1));
        }
        let latest = feed.since(0, 30);
        assert_eq!((latest.start, latest.lines.len(), latest.next), (70, 30, 100), "a first look gets only the newest");
        let older = feed.before(latest.start, 50);
        assert_eq!((older.start, older.lines.len()), (20, 50));
        let oldest = feed.before(older.start, 50);
        assert_eq!((oldest.start, oldest.lines.len(), oldest.first), (0, 20, 0), "clipped at the oldest kept");
        assert!(feed.before(0, 50).lines.is_empty());
        assert_eq!(feed.since(95, 30).lines.len(), 5, "normal polling isn't cut");
    }

    #[test]
    fn receives_over_udp() {
        let probe = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let feed = SpectrumFeed::default();
        assert_eq!(feed.ensure_listening(port), None);
        UdpSocket::bind("127.0.0.1:0").unwrap().send_to(&packet(7, &[1.0]), ("127.0.0.1", port)).unwrap();
        for _ in 0..50 {
            if feed.since(0, 10).next == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let got = &feed.since(0, 10).lines[0];
        assert_eq!(got.centre_hz, 7);
        assert!((got.at_unix - now_unix()).abs() < 5.0, "stamped when received");
    }
}
