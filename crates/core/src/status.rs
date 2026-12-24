//! Data for the live dashboard (the old status.bat) and the chat playground.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct ServerStatus {
    pub health: String,
    pub model: Option<String>,
    pub context: Option<u64>,
    pub prompt_tps: Option<f64>,
    pub generate_tps: Option<f64>,
    pub kv_ratio: Option<f64>,
    pub kv_tokens: Option<f64>,
    pub processing: Option<f64>,
    pub pending: Option<f64>,
    pub detail: String,
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .proxy(None)
        .build()
        .into()
}

fn get(a: &ureq::Agent, url: &str) -> Result<String> {
    Ok(a.get(url).call()?.body_mut().read_to_string()?)
}

pub fn metric(text: &str, name: &str) -> Option<f64> {
    text.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix([' ', '\t'])?.trim().parse().ok())
}

pub fn poll(base: &str) -> ServerStatus {
    let a = agent(Duration::from_secs(2));
    let mut s = ServerStatus {
        health: "OFFLINE".into(),
        ..Default::default()
    };
    let Ok(health) = get(&a, &format!("{base}/health")) else {
        s.detail = format!("Server unavailable at {base}");
        return s;
    };
    s.health = serde_json::from_str::<Value>(&health)
        .ok()
        .and_then(|v| v["status"].as_str().map(crate::util::clean))
        .unwrap_or_else(|| "READY".into());
    if let Some(p) = get(&a, &format!("{base}/props"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    {
        s.context = p["default_generation_settings"]["n_ctx"]
            .as_u64()
            .or_else(|| p["n_ctx"].as_u64());
        s.model = p["model_path"]
            .as_str()
            .or_else(|| p["model"].as_str())
            .map(crate::util::clean);
    }
    match get(&a, &format!("{base}/metrics")) {
        Ok(m) => {
            s.prompt_tps = metric(&m, "llamacpp:prompt_tokens_seconds");
            s.generate_tps = metric(&m, "llamacpp:predicted_tokens_seconds");
            s.kv_ratio = metric(&m, "llamacpp:kv_cache_usage_ratio");
            s.kv_tokens = metric(&m, "llamacpp:kv_cache_tokens");
            s.processing = metric(&m, "llamacpp:requests_processing");
            s.pending = metric(&m, "llamacpp:requests_deferred");
        }
        Err(_) => s.detail = "Metrics endpoint is unavailable. Enable metrics, then restart the server.".into(),
    }
    s
}

#[derive(Debug, Clone, Default)]
pub struct ChatStats {
    pub prompt_tps: Option<f64>,
    pub generate_tps: Option<f64>,
    pub tokens: Option<u64>,
}

/// Streaming chat against the local OpenAI-compatible endpoint. Tools are not
/// sent, so nothing here can run commands. `on_text` returns false to stop.
pub fn chat(
    base: &str,
    messages: &[(String, String)],
    temperature: f64,
    max_tokens: u32,
    on_text: &mut dyn FnMut(&str) -> bool,
) -> Result<ChatStats> {
    let msgs: Vec<Value> = messages.iter().map(|(r, c)| json!({"role": r, "content": c})).collect();
    let body = json!({"messages": msgs, "temperature": temperature, "max_tokens": max_tokens, "stream": true});
    let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    let res = agent
        .post(&format!("{base}/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .context("chat request failed (is the server running, and is the context large enough?)")?;
    let mut stats = ChatStats::default();
    for line in BufReader::new(res.into_body().into_reader()).lines() {
        let line = line?;
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }
        let v: Value = serde_json::from_str(data)?;
        if let Some(t) = v["timings"].as_object() {
            stats.prompt_tps = t.get("prompt_per_second").and_then(Value::as_f64);
            stats.generate_tps = t.get("predicted_per_second").and_then(Value::as_f64);
            stats.tokens = t.get("predicted_n").and_then(Value::as_u64);
        }
        let d = &v["choices"][0]["delta"];
        if let Some(t) = d["content"].as_str().or_else(|| d["reasoning_content"].as_str()) {
            if !on_text(t) {
                break;
            }
        }
    }
    Ok(stats)
}
