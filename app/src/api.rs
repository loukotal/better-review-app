//! Blocking client for the better-review API: tRPC v11 (non-batched, superjson envelope) plus
//! the review-session REST/SSE endpoints. Every call runs off the UI thread.

use std::io::{BufRead, BufReader};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Value, json};
use ureq::Agent;

use crate::types::{ReviewSnapshot, ReviewUpdate, apply_review_update};

const MAX_BODY: u64 = 512 * 1024 * 1024;

pub struct Api {
    pub base: String,
    token: String,
    agent: Agent,
    stream_agent: Agent,
}

pub type ApiResult<T> = Result<T, String>;

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

impl Api {
    pub fn new(base: String, token: String) -> Api {
        let agent: Agent = Agent::config_builder()
            .http_status_as_error(false)
            // Reading-view analysis and automatic review starts can take minutes.
            .timeout_global(Some(Duration::from_secs(15 * 60)))
            .build()
            .into();
        let stream_agent: Agent = Agent::config_builder().http_status_as_error(false).build().into();
        Api { base, token, agent, stream_agent }
    }

    fn auth(&self) -> String {
        format!("Bearer {}", self.token)
    }

    fn finish<T: DeserializeOwned>(&self, what: &str, mut resp: ureq::http::Response<ureq::Body>) -> ApiResult<T> {
        let status = resp.status().as_u16();
        let text = resp
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_string()
            .map_err(|e| format!("{what}: {e}"))?;
        let value: Value = serde_json::from_str(&text).map_err(|e| format!("{what}: HTTP {status}: {e}"))?;
        if let Some(err) = value.get("error") {
            let msg = err
                .pointer("/json/message")
                .or_else(|| err.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("request failed");
            return Err(format!("{what}: {msg}"));
        }
        let data = value.pointer("/result/data/json").cloned().unwrap_or(Value::Null);
        serde_json::from_value(data).map_err(|e| format!("{what}: decode: {e}"))
    }

    /// tRPC query: `GET /api/trpc/<proc>?input=<{"json": input}>`.
    pub fn query<T: DeserializeOwned>(&self, procedure: &str, input: impl Serialize) -> ApiResult<T> {
        let input = serde_json::to_value(input).map_err(|e| e.to_string())?;
        let mut url = format!("{}/api/trpc/{procedure}", self.base);
        if !input.is_null() {
            url.push_str("?input=");
            url.push_str(&encode(&json!({ "json": input }).to_string()));
        }
        let resp = self.agent.get(&url).header("Authorization", &self.auth()).call().map_err(|e| format!("{procedure}: {e}"))?;
        self.finish(procedure, resp)
    }

    /// tRPC mutation: `POST /api/trpc/<proc>` with `{"json": input}`.
    pub fn mutate<T: DeserializeOwned>(&self, procedure: &str, input: impl Serialize) -> ApiResult<T> {
        let input = serde_json::to_value(input).map_err(|e| e.to_string())?;
        let url = format!("{}/api/trpc/{procedure}", self.base);
        let body = if input.is_null() { "{}".to_string() } else { json!({ "json": input }).to_string() };
        let resp = self
            .agent
            .post(&url)
            .header("Authorization", &self.auth())
            .header("content-type", "application/json")
            .send(body)
            .map_err(|e| format!("{procedure}: {e}"))?;
        self.finish(procedure, resp)
    }

    fn rest<T: DeserializeOwned>(&self, path: &str, body: Option<Value>) -> ApiResult<T> {
        let url = format!("{}{path}", self.base);
        let resp = match body {
            None => self.agent.get(&url).header("Authorization", &self.auth()).call(),
            Some(b) => self
                .agent
                .post(&url)
                .header("Authorization", &self.auth())
                .header("content-type", "application/json")
                .send(b.to_string()),
        }
        .map_err(|e| format!("{path}: {e}"))?;
        let mut resp = resp;
        let status = resp.status().as_u16();
        let text = resp.body_mut().with_config().limit(MAX_BODY).read_to_string().map_err(|e| e.to_string())?;
        if !(200..300).contains(&status) {
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.pointer("/error/message").or_else(|| v.get("error")).and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(msg);
        }
        if text.trim().is_empty() {
            return serde_json::from_value(Value::Null).map_err(|e| e.to_string());
        }
        serde_json::from_str(&text).map_err(|e| format!("{path}: decode: {e}"))
    }

    pub fn post_json<T: DeserializeOwned>(&self, path: &str, body: Value) -> ApiResult<T> {
        self.rest(path, Some(body))
    }

    pub fn health(&self) -> bool {
        let url = format!("{}/api/sessions/healthcheck", self.base);
        let agent: Agent = Agent::config_builder().timeout_global(Some(Duration::from_secs(2))).build().into();
        agent.get(&url).call().map(|r| r.status().is_success()).unwrap_or(false)
    }

    // --- review sessions -------------------------------------------------------------------

    pub fn review_snapshot(&self, session: &str) -> ApiResult<ReviewSnapshot> {
        self.rest(&format!("/api/review/sessions/{}", encode(session)), None)
    }

    pub fn review_send(&self, session: &str, body: &str, request_id: &str, model: Option<Value>) -> ApiResult<Value> {
        let mut payload = json!({ "body": body, "requestId": request_id });
        if let Some(m) = model {
            payload["model"] = m;
        }
        self.post_json(&format!("/api/review/sessions/{}", encode(session)), payload)
    }

    pub fn review_abort(&self, session: &str) -> ApiResult<Value> {
        self.post_json(&format!("/api/review/sessions/{}/abort", encode(session)), json!({}))
    }

    pub fn review_compact(&self, session: &str) -> ApiResult<Value> {
        self.post_json(&format!("/api/review/sessions/{}/compact", encode(session)), json!({}))
    }

    /// Follows `/events` until `stop` is set, calling `on_snapshot` with every complete
    /// snapshot (patches are applied here, off the UI thread). Reconnects with backoff.
    pub fn follow_review(
        self: &Arc<Self>,
        session: &str,
        stop: Arc<AtomicBool>,
        mut on_snapshot: impl FnMut(ReviewSnapshot) + Send,
        mut on_status: impl FnMut(Option<String>) + Send,
    ) {
        let url = format!("{}/api/review/sessions/{}/events", self.base, encode(session));
        let mut backoff = 500u64;
        while !stop.load(Ordering::Relaxed) {
            let result = (|| -> Result<(), String> {
                let resp = self
                    .stream_agent
                    .get(&url)
                    .header("Authorization", &self.auth())
                    .header("accept", "text/event-stream")
                    .call()
                    .map_err(|e| e.to_string())?;
                if !resp.status().is_success() {
                    return Err(format!("Review stream failed ({})", resp.status().as_u16()));
                }
                let reader = BufReader::new(resp.into_body().into_with_config().limit(u64::MAX).reader());
                let mut current: Option<ReviewSnapshot> = None;
                let mut version = 0u64;
                let mut event = String::new();
                let mut data = String::new();
                for line in reader.lines() {
                    if stop.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    let line = line.map_err(|e| e.to_string())?;
                    if line.is_empty() {
                        if !data.is_empty() {
                            match event.as_str() {
                                "snapshot" => {
                                    let v: Value = serde_json::from_str(&data).map_err(|e| e.to_string())?;
                                    version = v.get("version").and_then(Value::as_u64).unwrap_or(0);
                                    let snap: ReviewSnapshot =
                                        serde_json::from_value(v.get("snapshot").cloned().unwrap_or_default()).map_err(|e| e.to_string())?;
                                    current = Some(snap.clone());
                                    on_snapshot(snap);
                                    on_status(None);
                                }
                                "update" => {
                                    let update: ReviewUpdate = serde_json::from_str(&data).map_err(|e| e.to_string())?;
                                    let next_version = update.version;
                                    let cur = current.as_ref().ok_or("Review stream needs an initial snapshot")?;
                                    let next = apply_review_update(cur, version, update)?;
                                    version = next_version;
                                    current = Some(next.clone());
                                    on_snapshot(next);
                                }
                                _ => {}
                            }
                        }
                        event.clear();
                        data.clear();
                        continue;
                    }
                    if let Some(e) = line.strip_prefix("event:") {
                        event = e.trim().to_owned();
                    } else if let Some(d) = line.strip_prefix("data:") {
                        if !data.is_empty() {
                            data.push('\n');
                        }
                        data.push_str(d.trim_start());
                    }
                }
                Err("Review stream disconnected; reconnecting…".into())
            })();
            if stop.load(Ordering::Relaxed) {
                break;
            }
            match result {
                Ok(()) => backoff = 500,
                Err(e) => {
                    on_status(Some(e));
                    std::thread::sleep(Duration::from_millis(backoff));
                    backoff = (backoff * 2).min(10_000);
                }
            }
        }
    }
}

pub fn uuid() -> String {
    let mut b = [0u8; 16];
    crate::sidecar::random_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}
