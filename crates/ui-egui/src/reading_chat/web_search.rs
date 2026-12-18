//! Retrieve citable web passages from Exa's keyless hosted search tool.
//! The search query is the only reader-supplied input sent to the search service.

use std::collections::HashSet;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use ureq::http::Response;
use ureq::http::header::HeaderValue;
use ureq::tls::{RootCerts, TlsConfig};

const ENDPOINT: &str = "https://mcp.exa.ai/mcp";
const PROTOCOL: &str = "2025-06-18";
const MAX_RESULTS: usize = 5;
const MAX_BYTES: u64 = 512 * 1024;
pub(super) const MAX_QUERY_CHARS: usize = 2_000;

#[derive(Serialize)]
struct Source {
    title: String,
    url: String,
    excerpt: String,
}

pub(super) fn search(query: &str) -> Result<String, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err(tl!("Enter keywords for the web search.").to_owned());
    }
    if query.chars().nth(MAX_QUERY_CHARS).is_some() {
        return Err(tl!("The web search query is too long. Use a shorter question.").to_owned());
    }
    let client: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_global(Some(Duration::from_secs(20)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into();
    let mut session = SearchSession { client, id: None };
    let mut ready = session.post(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": PROTOCOL, "capabilities": {},
                   "clientInfo": {"name": "pdfcraft-reader", "version": env!("CARGO_PKG_VERSION")}}
    }))?;
    session.id = ready.headers().get("Mcp-Session-Id").cloned();
    if rpc_result(&mut ready, 1)?["protocolVersion"] != PROTOCOL {
        return Err(unreadable());
    }
    session.post(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}))?;
    let mut response = session.post(json!({
        "jsonrpc":"2.0", "id":2, "method":"tools/call",
        "params":{"name":"web_search_exa", "arguments":{
            "query": query, "numResults": MAX_RESULTS,
            "objective": "Find relevant public sources and passages that answer the search query."
        }}
    }))?;
    let result = rpc_result(&mut response, 2)?;
    sources(&result)
}

struct SearchSession {
    client: ureq::Agent,
    id: Option<HeaderValue>,
}

impl SearchSession {
    fn post(&self, body: Value) -> Result<Response<ureq::Body>, String> {
        let mut request =
            self.client.post(ENDPOINT).header("Accept", "application/json, text/event-stream").header("Content-Type", "application/json");
        if body["method"] != "initialize" {
            request = request.header("MCP-Protocol-Version", PROTOCOL);
            if let Some(id) = &self.id {
                request = request.header("Mcp-Session-Id", id);
            }
        }
        let response = request.send(body.to_string().as_bytes()).map_err(transport)?;
        match response.status().as_u16() {
            200..=299 => Ok(response),
            429 => Err(rate_limit()),
            status => Err(format!("{} (HTTP {status})", tl!("The web search service could not complete the request."))),
        }
    }
}

impl Drop for SearchSession {
    fn drop(&mut self) {
        if let Some(id) = &self.id {
            let _ = self
                .client
                .delete(ENDPOINT)
                .header("Mcp-Session-Id", id)
                .header("MCP-Protocol-Version", PROTOCOL)
                .config()
                .timeout_global(Some(Duration::from_secs(2)))
                .build()
                .call();
        }
    }
}

fn rate_limit() -> String {
    tl!("The web search service reached its rate limit. Try again later.").to_string()
}

fn unreadable() -> String {
    tl!("The web search service returned an unreadable response.").to_string()
}

fn transport(err: ureq::Error) -> String {
    match err {
        ureq::Error::Timeout(_) => tl!("The web search timed out. Try again.").to_string(),
        ureq::Error::BodyExceedsLimit(_) => tl!("The web search response was too large. Try a narrower query.").to_string(),
        _ => tl!("Could not reach the web search service. Check your connection and try again.").to_string(),
    }
}

fn rpc_result(response: &mut Response<ureq::Body>, id: u64) -> Result<Value, String> {
    let sse = response.body().mime_type() == Some("text/event-stream");
    let bytes = response.body_mut().with_config().limit(MAX_BYTES).read_to_vec().map_err(transport)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| unreadable())?;
    let mut value = if sse {
        // Ignore keep-alives and notifications. Multiple data lines form one SSE event.
        let normalized = text.replace("\r\n", "\n");
        normalized
            .split("\n\n")
            .filter_map(|event| {
                let data = event.lines().filter_map(|line| line.strip_prefix("data:")).collect::<Vec<_>>().join("\n");
                serde_json::from_str::<Value>(&data).ok()
            })
            .find(|message| message["id"].as_u64() == Some(id))
            .ok_or_else(unreadable)?
    } else {
        serde_json::from_str(text).map_err(|_| unreadable())?
    };
    if value["jsonrpc"] != "2.0" || value["id"].as_u64() != Some(id) {
        return Err(unreadable());
    }
    if let Some(error) = value.get("error") {
        return Err(tool_error(&error.to_string()));
    }
    value.get_mut("result").map(Value::take).ok_or_else(unreadable)
}

fn tool_error(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    if lower.contains("rate limit") || lower.contains("rate_limit") || lower.contains("too many requests") || lower.contains("429") {
        rate_limit()
    } else {
        tl!("The web search service could not complete the request.").to_string()
    }
}

fn sources(result: &Value) -> Result<String, String> {
    let content = result["content"].as_array().ok_or_else(unreadable)?;
    if result["isError"].as_bool() == Some(true) {
        return Err(tool_error(&result["content"].to_string()));
    }
    let mut seen = HashSet::new();
    let mut sources = Vec::new();
    'blocks: for text in content.iter().filter(|item| item["type"] == "text").filter_map(|item| item["text"].as_str()) {
        // Exa returns one or more titled records in each text block. A Markdown horizontal
        // rule can also occur in the page excerpt, so split only if a new title follows.
        let normalized = text.trim().replace("\r\n", "\n");
        let Some(records) = normalized.strip_prefix("Title: ") else { continue };
        for record in records.split("\n\n---\n\nTitle: ") {
            let Some((title, rest)) = record.split_once('\n') else { continue };
            let mut rest = rest.lines();
            let Some(raw) = rest.next().and_then(|line| line.strip_prefix("URL: ")) else { continue };
            let Some(url) = source_url(raw) else { continue };
            if title.trim().is_empty() || !seen.insert(url.clone()) {
                continue;
            }
            let body = rest.skip_while(|line| !matches!(line.trim(), "Highlights:" | "Text:" | "Snippet:")).skip(1);
            let excerpt: String = body.flat_map(|line| line.chars().chain(std::iter::once(' '))).take(1_200).collect();
            sources.push(Source { title: title.trim().chars().take(250).collect(), url, excerpt: excerpt.trim().to_owned() });
            if sources.len() == MAX_RESULTS {
                break 'blocks;
            }
        }
    }
    if sources.is_empty() {
        return Err(tl!("The web search returned no usable sources. Try different keywords.").to_owned());
    }
    serde_json::to_string(&sources).map_err(|_| unreadable())
}

fn source_url(raw: &str) -> Option<String> {
    let checked = pdfcraft_engine::links::document_url(raw).ok()?;
    let url = url::Url::parse(&checked).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().len() <= pdfcraft_engine::links::MAX_DOCUMENT_URL)
        .then(|| url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_result(text: &str) -> Value {
        json!({"content":[{"type":"text","text":text}]})
    }

    #[test]
    fn returns_only_bounded_web_sources_with_distinct_usable_links() {
        let mut records = vec![
            "Title: Local\nURL: file:///example.pdf\nText:\nnot a web page".to_owned(),
            "Title: Has credentials\nURL: https://name:key@example.org/\nText:\nshould not appear".to_owned(),
            "Title: Source one\nURL: https://example.org/one\nHighlights:\nFirst line\n\n---\n\nStill the same passage".to_owned(),
            "Title: Repeated\nURL: https://example.org/one\nText:\nduplicate".to_owned(),
        ];
        for n in 0..8 {
            records.push(format!("Title: Page {n}\nURL: https://example.org/p{n}\nText:\n{}", "文".repeat(2000)));
        }
        let output: Value = serde_json::from_str(&sources(&text_result(&records.join("\n\n---\n\n"))).unwrap()).unwrap();
        let items = output.as_array().unwrap();
        assert!(items.len() < 8 && items.len() > 1);
        assert!(items[0]["excerpt"].as_str().unwrap().contains("Still the same passage"));
        assert_eq!(items[0]["url"], "https://example.org/one");
        assert!(items[1]["excerpt"].as_str().unwrap().chars().count() < 2000);
        assert_eq!(items[1]["title"], "Page 0");
    }

    #[test]
    fn matches_the_requested_rpc_response_and_reports_provider_failures() {
        let wire = concat!(
            ": keep-alive\r\n\r\n",
            "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\n",
            "event: message\r\ndata: {\"id\":2,\"jsonrpc\":\"2.0\",\r\ndata: \"result\":{\"isError\":true,\"content\":[{\"type\":\"text\",\"text\":\"rate limit\"}]}}\r\n\r\n",
        );
        let mut response = Response::builder()
            .header("Content-Type", "text/event-stream")
            .body(ureq::Body::builder().mime_type("text/event-stream").data(wire.as_bytes()))
            .unwrap();
        assert_eq!(sources(&rpc_result(&mut response, 2).unwrap()).unwrap_err(), rate_limit());
        assert!(sources(&text_result("No results found.")).unwrap_err().contains("no usable sources"));
        let json = r#"{"jsonrpc":"2.0","id":3,"result":{"content":[]}}"#;
        let mut response = Response::new(ureq::Body::builder().data(json.as_bytes()));
        assert_eq!(rpc_result(&mut response, 2).unwrap_err(), unreadable());
        let mut response = Response::new(ureq::Body::builder().data(vec![b' '; MAX_BYTES as usize + 1]));
        assert!(rpc_result(&mut response, 1).unwrap_err().contains("too large"));
    }
}
