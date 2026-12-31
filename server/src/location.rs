use crate::util::keyed_digest;
use axum::http::HeaderMap;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn is_public_ipv4(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    !(o[0] == 0 || o[0] == 10 || o[0] == 127
        || o[0] == 169 && o[1] == 254
        || o[0] == 172 && (16..=31).contains(&o[1])
        || o[0] == 192 && o[1] == 168
        || o[0] == 100 && (64..=127).contains(&o[1])
        || o[0] >= 224)
}

pub struct LocationCache {
    salt: [u8; 32],
    entries: Mutex<HashMap<[u8; 16], (Instant, Value)>>,
}

impl LocationCache {
    pub fn new() -> Self {
        let mut salt = [0u8; 32];
        crate::rate_limit::fill_random(&mut salt);
        Self { salt, entries: Mutex::new(HashMap::new()) }
    }
    pub fn source_ip(&self, headers: &HeaderMap, peer: &str) -> Option<String> {
        let value = if peer == "127.0.0.1" || peer == "::1" {
            headers.get("x-gentv-peer").and_then(|v| v.to_str().ok()).unwrap_or(peer)
        } else { peer };
        let addr: IpAddr = value.parse().ok()?;
        match addr {
            IpAddr::V4(v4) if is_public_ipv4(v4) => Some(v4.to_string()),
            _ => None,
        }
    }
    pub fn lookup(&self, address: &str, key: &str) -> Result<Value, ()> {
        let cache_key = keyed_digest(&self.salt, address);
        let now = Instant::now();
        {
            let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((until, value)) = guard.get(&cache_key) {
                if *until > now { return Ok(value.clone()); }
            }
        }
        let url = format!("https://restapi.amap.com/v3/ip?key={key}&ip={address}&output=json");
        let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(5)).build().map_err(|_| ())?;
        let raw = client.get(&url).header("User-Agent", "GenTV-Location/1").send().map_err(|_| ())?
            .bytes().map_err(|_| ())?;
        if raw.len() > 16384 { return Err(()); }
        let data: Value = serde_json::from_slice(&raw).map_err(|_| ())?;
        if data.get("status").and_then(Value::as_str) != Some("1")
            || data.get("infocode").and_then(Value::as_str) != Some("10000") { return Err(()); }
        let province = data.get("province").and_then(Value::as_str).unwrap_or("");
        let city = data.get("city").and_then(Value::as_str).unwrap_or("");
        let adcode = data.get("adcode").and_then(Value::as_str).unwrap_or("");
        if province.is_empty() || city.is_empty() || province.len() > 80 || city.len() > 80
            || adcode.len() != 6 || !adcode.bytes().all(|b| b.is_ascii_digit()) { return Err(()); }
        let result = json!({"province": province, "city": city, "adcode": adcode, "source": "amap-ip"});
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, (until, _)| *until > now);
        if guard.len() >= 4096 { guard.clear(); }
        guard.insert(cache_key, (now + Duration::from_secs(6 * 3600), result.clone()));
        Ok(result)
    }
}
