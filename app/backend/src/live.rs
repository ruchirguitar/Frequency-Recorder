//! Receives the engine's `udp_stream` output (raw 32-bit float mono PCM) on
//! localhost and buffers it so the browser can poll for new bytes.

use std::collections::HashMap;
use std::net::UdpSocket;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_BUFFERED_BYTES: usize = 16000 * 4 * 10; // ~10 s of mono float32 at 16 kHz
/// The engine sends a batch every 1/8 s while squelch is open.
const ON_AIR_TIMEOUT: Duration = Duration::from_millis(600);

#[derive(Default)]
struct Buffer {
    data: Vec<u8>,
    base_offset: u64, // stream offset of data[0]
    last_packet: Option<Instant>,
    last_heard_unix: Option<f64>,
    level_dbfs: f32,
    /// The frequency (station.rs `live_key`) the engine sends here.
    owner: Option<String>,
}

/// What a channel is doing, judged from the audio the engine sends.
#[derive(Clone, Debug, Default, serde::Serialize, PartialEq)]
pub struct Activity {
    pub on_air: bool,
    pub level_dbfs: Option<f32>,
    pub last_heard_unix: Option<f64>,
}

fn rms_dbfs(bytes: &[u8]) -> f32 {
    let samples: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    if samples.is_empty() {
        return -120.0;
    }
    let power = samples.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>() / samples.len() as f64;
    (10.0 * power.max(1e-12).log10()) as f32
}

impl Buffer {
    fn push(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        if self.data.len() > MAX_BUFFERED_BYTES {
            let trim = self.data.len() - MAX_BUFFERED_BYTES;
            self.data.drain(..trim);
            self.base_offset += trim as u64;
        }
        self.last_packet = Some(Instant::now());
        self.last_heard_unix = SystemTime::now().duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs_f64());
        self.level_dbfs = rms_dbfs(bytes);
    }

    fn activity(&self) -> Activity {
        let on_air = self.last_packet.is_some_and(|t| t.elapsed() < ON_AIR_TIMEOUT);
        Activity { on_air, level_dbfs: on_air.then_some(self.level_dbfs), last_heard_unix: self.last_heard_unix }
    }

    /// Hands the port to another frequency. Offsets carry on, so a listener's
    /// `since` stays valid.
    fn reassign(&mut self, owner: Option<String>, last_heard_unix: Option<f64>) {
        self.base_offset += self.data.len() as u64;
        self.data.clear();
        self.last_packet = None;
        self.last_heard_unix = last_heard_unix;
        self.level_dbfs = 0.0;
        self.owner = owner;
    }

    fn read_since(&self, since: u64) -> (Vec<u8>, u64) {
        let start = since.max(self.base_offset) - self.base_offset;
        let start = (start as usize).min(self.data.len());
        (self.data[start..].to_vec(), self.base_offset + self.data.len() as u64)
    }
}

pub struct LiveChannel {
    buffer: Arc<Mutex<Buffer>>,
    pub error: Option<String>,
}

impl LiveChannel {
    fn start(port: u16) -> Self {
        let buffer = Arc::new(Mutex::new(Buffer::default()));
        let error = match UdpSocket::bind(("127.0.0.1", port)) {
            Ok(sock) => {
                let _ = sock.set_read_timeout(Some(Duration::from_secs(1)));
                let buf = buffer.clone();
                std::thread::spawn(move || {
                    let mut packet = vec![0u8; 65536];
                    loop {
                        match sock.recv(&mut packet) {
                            Ok(n) => buf.lock().unwrap().push(&packet[..n]),
                            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                            // Windows reports ICMP "port unreachable" on UDP sockets as a recv error.
                            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                            Err(_) => break,
                        }
                    }
                });
                None
            }
            Err(e) => Some(e.to_string()),
        };
        LiveChannel { buffer, error }
    }

    pub fn read_since(&self, since: u64) -> (Vec<u8>, u64) {
        self.buffer.lock().unwrap().read_since(since)
    }

    #[cfg(test)]
    pub fn feed(&self, bytes: &[u8]) {
        self.buffer.lock().unwrap().push(bytes);
    }
}

#[derive(Clone, Default)]
pub struct LiveAudioManager {
    channels: Arc<Mutex<HashMap<u16, Arc<LiveChannel>>>>,
}

impl LiveAudioManager {
    /// Returns the listener for `port`, binding it the first time it is asked for.
    pub fn get(&self, port: u16) -> Arc<LiveChannel> {
        self.channels.lock().unwrap().entry(port).or_insert_with(|| Arc::new(LiveChannel::start(port))).clone()
    }

    /// Says which frequency each port from `base` on carries. Call it when the
    /// engine is about to start with that order. Ports go by position in the
    /// list, so deleting a frequency moves the ones after it: each keeps its own
    /// last-heard time, and none takes over its predecessor's.
    pub fn assign(&self, base: u16, owners: &[String]) {
        let new: Vec<Arc<LiveChannel>> = (0..owners.len()).map(|i| self.get(base + i as u16)).collect();
        let all: Vec<(u16, Arc<LiveChannel>)> = self.channels.lock().unwrap().iter().filter(|(p, _)| **p >= base).map(|(p, c)| (*p, c.clone())).collect();
        let heard: HashMap<String, f64> = all
            .iter()
            .filter_map(|(_, c)| {
                let b = c.buffer.lock().unwrap();
                Some((b.owner.clone()?, b.last_heard_unix?))
            })
            .collect();
        for (i, c) in new.iter().enumerate() {
            let mut b = c.buffer.lock().unwrap();
            if b.owner.as_ref() != Some(&owners[i]) {
                b.reassign(Some(owners[i].clone()), heard.get(&owners[i]).copied());
            }
        }
        for (port, c) in all {
            if (port - base) as usize >= owners.len() {
                c.buffer.lock().unwrap().reassign(None, None);
            }
        }
    }

    /// What a frequency is doing, wherever in the list it was when the engine
    /// started. Silent when the engine hasn't been started with it.
    pub fn activity_of(&self, owner: &str) -> Activity {
        let channels: Vec<Arc<LiveChannel>> = self.channels.lock().unwrap().values().cloned().collect();
        channels
            .iter()
            .find_map(|c| {
                let b = c.buffer.lock().unwrap();
                (b.owner.as_deref() == Some(owner)).then(|| b.activity())
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_tracks_offsets_and_trims() {
        let mut b = Buffer::default();
        b.push(&[1, 2, 3]);
        assert_eq!(b.read_since(0), (vec![1, 2, 3], 3));
        assert_eq!(b.read_since(2), (vec![3], 3));
        assert_eq!(b.read_since(99), (vec![], 3));
        b.push(&vec![0u8; MAX_BUFFERED_BYTES]);
        let (chunk, next) = b.read_since(0);
        assert_eq!(chunk.len(), MAX_BUFFERED_BYTES);
        assert_eq!(next, 3 + MAX_BUFFERED_BYTES as u64);
    }

    #[test]
    fn receives_udp_packets() {
        let probe = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let mgr = LiveAudioManager::default();
        let ch = mgr.get(port);
        assert!(ch.error.is_none());
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(&[9, 8, 7, 6], ("127.0.0.1", port)).unwrap();
        for _ in 0..50 {
            if ch.read_since(0).1 == 4 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(ch.read_since(0), (vec![9, 8, 7, 6], 4));
        assert!(Arc::ptr_eq(&ch, &mgr.get(port)));
    }

    #[test]
    fn activity_belongs_to_the_frequency_not_the_port() {
        let base = 41870;
        let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mgr = LiveAudioManager::default();
        mgr.assign(base, &own(&["a", "b", "c"]));
        mgr.get(base).feed(&[1, 2, 3, 4]);
        mgr.get(base + 2).feed(&[1, 2, 3, 4]);
        let c = mgr.activity_of("c").last_heard_unix;
        assert!(mgr.activity_of("a").on_air && c.is_some());
        assert_eq!(mgr.activity_of("b"), Activity::default());

        // "a" is deleted: "b" and "c" move down a port
        mgr.assign(base, &own(&["b", "c"]));
        assert_eq!(mgr.activity_of("b"), Activity::default(), "b was never heard");
        assert_eq!(mgr.activity_of("c").last_heard_unix, c, "c keeps its own time");
        assert_eq!(mgr.activity_of("a"), Activity::default());
        assert_eq!(mgr.get(base).read_since(4), (vec![], 4), "a listener's position stays valid");

        // the same order again (an engine restart) changes nothing
        mgr.assign(base, &own(&["b", "c"]));
        assert_eq!(mgr.activity_of("c").last_heard_unix, c);
        mgr.assign(base, &own(&["b"]));
        mgr.assign(base, &own(&["b", "c"]));
        assert_eq!(mgr.activity_of("c"), Activity::default(), "deleted, then added again: starts afresh");
    }

    #[test]
    fn activity_follows_packets() {
        let mut b = Buffer::default();
        assert_eq!(b.activity(), Activity { on_air: false, level_dbfs: None, last_heard_unix: None });
        let half: Vec<u8> = [0.5f32; 100].iter().flat_map(|s| s.to_le_bytes()).collect();
        b.push(&half);
        let a = b.activity();
        assert!(a.on_air);
        assert!((a.level_dbfs.unwrap() - (-6.02)).abs() < 0.1);
        assert!(a.last_heard_unix.is_some());
        b.last_packet = Some(Instant::now() - Duration::from_secs(2));
        let a = b.activity();
        assert!(!a.on_air && a.level_dbfs.is_none() && a.last_heard_unix.is_some());
    }
}
