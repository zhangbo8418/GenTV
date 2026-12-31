use crate::util::keyed_digest;
use axum::http::HeaderMap;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Instant;

/// Ephemeral per-source quotas: no addresses written to analytics or logs.
pub struct RateLimiter {
    key: [u8; 32],
    windows: Mutex<HashMap<(String, [u8; 16]), VecDeque<Instant>>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        let mut key = [0u8; 32];
        fill_random(&mut key);
        Self { key, windows: Mutex::new(HashMap::new()) }
    }
    pub fn limited(&self, kind: &str, headers: &HeaderMap, peer: &str) -> bool {
        let source = if peer == "127.0.0.1" || peer == "::1" {
            headers.get("x-gentv-peer").and_then(|v| v.to_str().ok()).unwrap_or(peer)
        } else {
            peer
        };
        let key = (kind.to_string(), keyed_digest(&self.key, source));
        let limit = match kind {
            "events" => 120, "feedback" => 12, "stats" => 60,
            "location" => 12, "share" => 12, "share-lookup" => 30, _ => 60,
        };
        let now = Instant::now();
        let mut guard = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, w| w.back().map(|t| now.duration_since(*t).as_secs() < 60).unwrap_or(false));
        let window = guard.entry(key).or_insert_with(VecDeque::new);
        while window.front().map(|t| now.duration_since(*t).as_secs() >= 60).unwrap_or(false) {
            window.pop_front();
        }
        if window.len() >= limit {
            return true;
        }
        window.push_back(now);
        false
    }
}

pub fn fill_random(out: &mut [u8]) {
    use std::io::Read;
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(out).is_ok() { return; }
    }
    let mut seed = crate::util::now_ms() as u64 ^ (std::process::id() as u64);
    for byte in out.iter_mut() {
        seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
        *byte = (seed & 0xff) as u8;
    }
}
