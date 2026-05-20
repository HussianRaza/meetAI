use anyhow::{anyhow, Result};
use reqwest::Client;

/// Resolved provider config — built once from Settings at each call site.
pub struct LlmConfig {
    pub endpoint: String,
    pub token: Option<String>,
    pub model_live: String,
    pub model_post: String,
    pub timeout_live: u64,  // seconds
    pub timeout_post: u64,  // seconds
}

/// Single (non-streaming) LLM chat call. Returns the assistant reply text.
/// Works with any OpenAI-compatible endpoint (Groq, Ollama /v1/chat/completions, etc.).
pub async fn chat(
    client: &Client,
    endpoint: &str,
    token: Option<&str>,
    model: &str,
    messages: Vec<serde_json::Value>,
    max_tokens: u32,
) -> Result<String> {
    let body = serde_json::json!({
        "model": model,
        "messages": messages,
        "max_tokens": max_tokens,
        "temperature": 0.7,
        "stream": false,
    });

    let mut req = client
        .post(endpoint)
        .header("Content-Type", "application/json")
        .json(&body)
        .timeout(std::time::Duration::from_secs(180)); // outer tokio::timeout governs; this is a safety net

    if let Some(t) = token {
        req = req.header("Authorization", format!("Bearer {t}"));
    }

    let resp = req.send().await?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!("LLM API {status}: {body}"));
    }

    let json: serde_json::Value = resp.json().await?;
    let text = json
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("unexpected LLM response: {json}"))?
        .trim()
        .to_string();

    Ok(text)
}
