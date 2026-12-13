use crate::db::ProviderRow;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::Duration;

pub struct ExaResult {
    pub title: String,
    pub url: String,
    pub highlights: Vec<String>,
}

/// Query Exa /search with highlights. Returns clean results or empty on failure.
pub async fn exa_search(provider: &ProviderRow, query: &str, num_results: u32) -> Vec<ExaResult> {
    if !provider.enabled || provider.api_key.is_empty() {
        return Vec::new();
    }
    let client = Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| Client::new());

    let body = json!({
        "query": query,
        "type": "auto",
        "numResults": num_results.clamp(1, 10),
        "contents": { "highlights": true }
    });

    let resp = match client
        .post(format!("{}/search", provider.base_url.trim_end_matches('/')))
        .header("Authorization", format!("Bearer {}", provider.api_key))
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let v: Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };

    let mut out = Vec::new();
    if let Some(results) = v.get("results").and_then(|r| r.as_array()) {
        for r in results {
            let title = r
                .get("title")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
            let url = r
                .get("url")
                .and_then(|u| u.as_str())
                .unwrap_or("")
                .to_string();
            let highlights = r
                .get("highlights")
                .and_then(|h| h.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|h| h.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            out.push(ExaResult { title, url, highlights });
        }
    }
    out
}

/// Build a clean, citation-friendly context block from Exa results.
pub fn build_search_context(results: &[ExaResult]) -> String {
    if results.is_empty() {
        return String::new();
    }
    let mut s = String::from("[web search results]\n");
    for (i, r) in results.iter().enumerate() {
        s.push_str(&format!("{}. {}\n", i + 1, r.title));
        if !r.url.is_empty() {
            s.push_str(&format!("   {}\n", r.url));
        }
        for h in &r.highlights {
            s.push_str(&format!("   > {}\n", h.trim()));
        }
        s.push('\n');
    }
    s
}

/// Determine whether a search should run: explicit flag or "/search" prompt prefix.
pub fn search_requested(enable_search: Option<bool>, last_user: &str) -> Option<String> {
    if enable_search == Some(true) {
        return Some(last_user.to_string());
    }
    let trimmed = last_user.trim();
    if let Some(rest) = trimmed.strip_prefix("/search") {
        let q = rest.trim();
        if !q.is_empty() {
            return Some(q.to_string());
        }
    }
    None
}
