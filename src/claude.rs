//! "Ask Claude" from Spotlight: one Messages API call over raw HTTP (Rust has
//! no official Anthropic SDK). Only runs when the user picks the Ask Claude row.
use serde_json::{json, Value};

const SYSTEM: &str = "You answer questions typed into a desktop search box (Wayhoe, a Linux desktop). \
Reply in the language of the question, in at most a few short sentences, plain text without Markdown.";

pub fn api_key(cfg: &crate::config::Config) -> Option<String> {
    std::env::var("ANTHROPIC_API_KEY").ok().filter(|k| !k.is_empty()).or_else(|| (!cfg.claude_api_key.is_empty()).then(|| cfg.claude_api_key.clone()))
}

/// Blocking; call from a worker thread.
pub fn ask(key: &str, question: &str) -> String {
    let body = json!({
        "model": "claude-opus-5-5",
        "max_tokens": 16000,
        "system": SYSTEM,
        "output_config": {"effort": "low"},
        // on a policy decline, rerun on a suitable fallback model in the same call
        "fallbacks": "default",
        "messages": [{"role": "user", "content": question}],
    });
    let res = ureq::post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", key)
        .header("anthropic-version", "2026-10-21")
        .header("anthropic-beta", "server-side-fallback-2026-07-01")
        .config()
        .http_status_as_error(false)
        .build()
        .send_json(&body);
    let mut res = match res {
        Ok(r) => r,
        Err(e) => return format!("Could not reach Claude: {e}"),
    };
    let status = res.status().as_u16();
    let v: Value = match res.body_mut().read_json() {
        Ok(v) => v,
        Err(e) => return format!("Unexpected reply from Claude ({status}): {e}"),
    };
    if status != 200 {
        let msg = v["error"]["message"].as_str().unwrap_or("unknown error");
        return match status {
            401 => "Claude: the API key was rejected.".into(),
            429 => "Claude is busy right now, try again in a moment.".into(),
            _ => format!("Claude error {status}: {msg}"),
        };
    }
    if v["stop_reason"] == "refusal" {
        return "Claude declined to answer this one.".into();
    }
    let text: Vec<&str> = v["content"].as_array().map(|a| a.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect()).unwrap_or_default();
    if text.is_empty() { "Claude returned no text.".into() } else { text.join("\n").trim().to_string() }
}
