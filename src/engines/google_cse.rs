// SPDX-License-Identifier: AGPL-3.0-or-later
//! Google Custom Search Engine widget endpoint engine, modeled on
//! `searx/engines/google_cse.py` (no API key).
// engine-id: google_cse
//!
//! The public CSE widget first fetches `cse.js` for a short-lived `cse_token`
//! (and `cselibVersion` / `exp`) and then queries the JSONP endpoint
//! `cse.google.com/cse/element/v1` with that token. Because the token has to be
//! fetched before the search request can be built, this runs as an offline
//! engine (like `pubmed`): it owns its reqwest client and caches the token in
//! memory for about an hour.
//!
//! By default it rotates round-robin over a list of public whole-web `cx`
//! values and falls back to the remaining ones when one fails. The `cx` option
//! may be a single string or an array of strings to replace the defaults.
//! The endpoint, third-party `cx`, and terms of use are unreviewed; the shipped
//! settings entry is disabled (see docs/PROVIDERS.md).

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "web"],
    shortcut: "g",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 8.0,
};

const DEFAULT_CXS: &[&str] = &[
    "partner-pub-8993703457585266:4862972284",
    "d4e68b99b876541f0",
    "partner-pub-5956360965567042:8627692578",
    "partner-pub-5956360965567042:9380749580",
    "partner-pub-7364574998956639:7193898547",
];
const TOKEN_URL: &str = "https://www.google.com/cse/cse.js";
const SEARCH_URL: &str = "https://cse.google.com/cse/element/v1";
const BROWSER_UA: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0";
const TOKEN_TTL: Duration = Duration::from_secs(3600);
const PAGE_SIZE: u32 = 20;

#[derive(Debug, Clone)]
struct CachedToken {
    token: String,
    cselib_version: String,
    exp: Vec<String>,
    expires_at: Instant,
}

/// Google Custom Search Engine widget search.
pub struct GoogleCse {
    meta: EngineMeta,
    cxs: Vec<String>,
    tokens: Mutex<HashMap<String, CachedToken>>,
    next_cx: AtomicUsize,
}

impl GoogleCse {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let cxs = config_cxs(config);
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            cxs,
            tokens: Mutex::new(HashMap::new()),
            next_cx: AtomicUsize::new(0),
        }))
    }

    fn next_cx_index(&self) -> usize {
        self.next_cx.fetch_add(1, Ordering::Relaxed) % self.cxs.len()
    }

    fn cached_token(&self, cx: &str) -> Option<CachedToken> {
        let guard = self.tokens.lock().ok()?;
        guard
            .get(cx)
            .filter(|token| token.expires_at > Instant::now())
            .cloned()
    }

    fn store_token(&self, cx: &str, token: CachedToken) {
        if let Ok(mut guard) = self.tokens.lock() {
            guard.insert(cx.to_string(), token);
        }
    }
}

/// Resolve the configured `cx` values: a string is one id, an array is a list,
/// and an absent (or empty) value uses the built-in defaults.
fn config_cxs(config: &EngineConfig) -> Vec<String> {
    if let Some(cx) = config.opt_str("cx").filter(|cx| !cx.is_empty()) {
        return vec![cx.to_string()];
    }
    let list: Vec<String> = config
        .opt_str_list("cx")
        .into_iter()
        .filter(|cx| !cx.is_empty())
        .collect();
    if !list.is_empty() {
        return list;
    }
    DEFAULT_CXS.iter().map(|cx| cx.to_string()).collect()
}

/// The `cx` values to try, starting at `start` and wrapping around.
fn rotate_order(cxs: &[String], start: usize) -> Vec<&str> {
    (0..cxs.len())
        .map(|offset| cxs[(start + offset) % cxs.len()].as_str())
        .collect()
}

/// Run `attempt` over each `cx` in rotation order, stopping at the first
/// success and returning the most meaningful error if all fail.
fn try_cxs<T>(
    cxs: &[String],
    start: usize,
    mut attempt: impl FnMut(&str) -> Result<T, EngineError>,
) -> Result<T, EngineError> {
    let mut errors = Vec::new();
    for cx in rotate_order(cxs, start) {
        match attempt(cx) {
            Ok(value) => return Ok(value),
            Err(error) => errors.push(error),
        }
    }
    Err(final_error(errors))
}

fn final_error(errors: Vec<EngineError>) -> EngineError {
    if errors.is_empty() {
        return EngineError::Message("google_cse: no cx configured".into());
    }
    if errors
        .iter()
        .all(|error| matches!(error, EngineError::TooManyRequests))
    {
        return EngineError::TooManyRequests;
    }
    errors
        .into_iter()
        .rev()
        .find(|error| !matches!(error, EngineError::TooManyRequests))
        .unwrap_or(EngineError::TooManyRequests)
}

/// The JSONP search URL for one page.
fn search_url(cx: &str, query: &Query, pageno: u32, token: &CachedToken) -> String {
    let page = pageno.max(1);
    let mut url = format!(
        "{SEARCH_URL}?rsz=filtered_cse&num={PAGE_SIZE}&hl=ja&cselibv={}&cx={}&q={}&safe=off&cse_tok={}&callback=_&rurl=&searchtype=&gl=JP&exp={}",
        token.cselib_version,
        cx,
        encode(&query.query_text()),
        token.token,
        token.exp.join(","),
    );
    if page > 1 {
        url.push_str(&format!("&start={}", PAGE_SIZE * (page - 1)));
    }
    url
}

fn status_error(stage: &str, status: reqwest::StatusCode) -> EngineError {
    match status.as_u16() {
        429 => EngineError::TooManyRequests,
        403 => EngineError::AccessDenied,
        code => EngineError::Message(format!("google_cse: {stage} http status {code}")),
    }
}

async fn fetch_token_js(client: &reqwest::Client, cx: &str) -> Result<String, EngineError> {
    let url = format!("{TOKEN_URL}?cx={cx}");
    let response = client
        .get(&url)
        .header("Accept", "*/*")
        .send()
        .await
        .map_err(|error| {
            EngineError::Message(format!("google_cse: token request failed: {error}"))
        })?;
    if !response.status().is_success() {
        return Err(status_error("token", response.status()));
    }
    response
        .text()
        .await
        .map_err(|error| EngineError::Message(format!("google_cse: token body: {error}")))
}

async fn fetch_search(client: &reqwest::Client, url: &str) -> Result<String, EngineError> {
    let response = client
        .get(url)
        .header("Accept", "*/*")
        .header("Referer", "https://cse.google.com/")
        .header("Cookie", "CONSENT=YES+")
        .send()
        .await
        .map_err(|error| {
            EngineError::Message(format!("google_cse: search request failed: {error}"))
        })?;
    if !response.status().is_success() {
        return Err(status_error("search", response.status()));
    }
    response
        .text()
        .await
        .map_err(|error| EngineError::Message(format!("google_cse: search body: {error}")))
}

/// Parse the JSON options object from `cse.js` (`opts = ({...});`).
fn parse_token_js(js: &str) -> Option<CachedToken> {
    let starts: Vec<usize> = js.match_indices("({").map(|(index, _)| index).collect();
    for start in starts.into_iter().rev() {
        let tail = &js[start + 1..];
        let Some(end) = tail.find("});") else {
            continue;
        };
        let body = &tail[..=end];
        let Ok(json) = serde_json::from_str::<serde_json::Value>(body) else {
            continue;
        };
        let Some(token) = json
            .get("cse_token")
            .and_then(|value| value.as_str())
            .filter(|token| !token.is_empty())
        else {
            continue;
        };
        let cselib_version = json
            .get("cselibVersion")
            .map(|value| match value {
                serde_json::Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        let exp = json
            .get("exp")
            .and_then(|value| value.as_array())
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        return Some(CachedToken {
            token: token.to_string(),
            cselib_version,
            exp,
            expires_at: Instant::now() + TOKEN_TTL,
        });
    }
    None
}

fn first_str(value: &serde_json::Value, keys: &[&str]) -> String {
    for key in keys {
        let text = json_str(value, key);
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

/// Parse a `/*O_o*/ _({...});` JSONP response into results.
fn parse_results(body: &str) -> Result<Vec<EngineItem>, EngineError> {
    let Some(start) = body.find('{') else {
        return Err(EngineError::Parse(
            "google_cse: response has no JSON object".into(),
        ));
    };
    let Some(end) = body.rfind('}') else {
        return Err(EngineError::Parse(
            "google_cse: response has no JSON object".into(),
        ));
    };
    if end < start {
        return Err(EngineError::Parse(
            "google_cse: response has no JSON object".into(),
        ));
    }
    let json: serde_json::Value = serde_json::from_str(&body[start..=end])
        .map_err(|error| EngineError::Parse(format!("google_cse: invalid JSON: {error}")))?;
    if let Some(error) = json.get("error").filter(|value| !value.is_null()) {
        let code = error.get("code").and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse::<i64>().ok()))
        });
        if code == Some(429) {
            return Err(EngineError::TooManyRequests);
        }
        let message = error
            .get("message")
            .and_then(|value| value.as_str())
            .unwrap_or("unknown error");
        return Err(EngineError::Message(format!("google_cse: {message}")));
    }
    let items = json
        .get("results")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let mut results = Vec::new();
    for item in &items {
        let url = first_str(item, &["unescapedUrl", "url"]);
        let title = first_str(item, &["titleNoFormatting", "title"]);
        if url.is_empty() || title.is_empty() {
            continue;
        }
        let content = first_str(item, &["contentNoFormatting", "content"]);
        let visible_url = json_str(item, "visibleUrl");
        let mut builder = ResultBuilder::new(url, title)
            .content(content)
            .metadata("visibleUrl", visible_url);
        let thumbnail = first_str(
            item,
            &["richSnippet.cseThumbnail.src", "richSnippet.cseImage.src"],
        );
        if !thumbnail.is_empty() {
            builder = builder.thumbnail(thumbnail);
        }
        results.push(builder.build());
    }
    Ok(results)
}

impl Engine for GoogleCse {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, _query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        Err(EngineError::Message(
            "google_cse runs as an offline engine".into(),
        ))
    }

    fn parse(
        &self,
        _response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        Ok(Vec::new())
    }

    fn is_offline(&self) -> bool {
        true
    }

    fn search_offline(&self, query: &Query, pageno: u32) -> Result<Vec<EngineItem>, EngineError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| EngineError::Message(format!("google_cse: runtime: {error}")))?;
        let timeout = self.meta.timeout.max(Duration::from_secs(2));
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent(BROWSER_UA)
            .build()
            .map_err(|error| EngineError::Message(format!("google_cse: client: {error}")))?;
        let start = self.next_cx_index();
        try_cxs(&self.cxs, start, |cx| {
            let token = match self.cached_token(cx) {
                Some(token) => token,
                None => {
                    let js = runtime.block_on(fetch_token_js(&client, cx))?;
                    let token = parse_token_js(&js).ok_or_else(|| {
                        EngineError::Message("google_cse: could not parse cse.js token".into())
                    })?;
                    self.store_token(cx, token.clone());
                    token
                }
            };
            let url = search_url(cx, query, pageno, &token);
            let body = runtime.block_on(fetch_search(&client, &url))?;
            parse_results(&body)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN_JS: &str = r#"
    window.opts = ({"cse_token":"tok123","cselibVersion":"1.0","exp":["cc","apo"]});
    "#;

    const JSONP: &str = r#"/*O_o*/ _({"results":[
      {"titleNoFormatting":"Result One","title":"<b>Result One</b>",
       "unescapedUrl":"https://example.com/1","url":"https://example.com/1",
       "contentNoFormatting":"Snippet one","content":"<b>Snippet</b> one",
       "visibleUrl":"example.com",
       "richSnippet":{"cseThumbnail":{"src":"https://img.example/1.jpg"},"cseImage":{"src":"https://img.example/1-big.jpg"}}},
      {"title":"Result Two","url":"https://example.com/2",
       "content":"Snippet two","visibleUrl":"example.com"},
      {"titleNoFormatting":"No URL","contentNoFormatting":"skip"},
      {"unescapedUrl":"https://example.com/no-title","contentNoFormatting":"skip"}
    ]});"#;

    fn engine() -> Arc<GoogleCse> {
        GoogleCse::from_config(&EngineConfig::new(
            "google_cse",
            "google_cse",
            "g",
            &["general", "web"],
        ))
        .unwrap()
    }

    fn engine_with_cx(cx: &str) -> Arc<GoogleCse> {
        let mut config = EngineConfig::new("google_cse", "google_cse", "g", &["general", "web"]);
        config
            .extra
            .insert("cx".into(), toml::Value::String(cx.into()));
        GoogleCse::from_config(&config).unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &crate::engine::EngineRegistry::default(), &[])
    }

    fn token() -> CachedToken {
        CachedToken {
            token: "tok123".into(),
            cselib_version: "1.0".into(),
            exp: vec!["cc".into(), "apo".into()],
            expires_at: Instant::now() + TOKEN_TTL,
        }
    }

    #[test]
    fn parses_the_token_from_cse_js() {
        let token = parse_token_js(TOKEN_JS).expect("token");
        assert_eq!(token.token, "tok123");
        assert_eq!(token.cselib_version, "1.0");
        assert_eq!(token.exp, vec!["cc".to_string(), "apo".to_string()]);
        assert!(parse_token_js("window.other = 1;").is_none());
        assert!(parse_token_js("opts = ({not json});").is_none());
    }

    #[test]
    fn parses_jsonp_results_and_thumbnails() {
        let items = parse_results(JSONP).unwrap();
        assert_eq!(items.len(), 2);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://example.com/1");
                assert_eq!(result.title, "Result One");
                assert_eq!(result.content, "Snippet one");
                assert_eq!(
                    result.metadata.get("visibleUrl").map(String::as_str),
                    Some("example.com")
                );
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://img.example/1.jpg")
                );
            }
            _ => panic!("expected a result"),
        }
        match &items[1] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://example.com/2");
                assert_eq!(result.title, "Result Two");
                assert_eq!(result.content, "Snippet two");
                assert!(result.thumbnail.is_none());
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn maps_json_errors() {
        let limited = r#"/*O_o*/ _({"error":{"code":429,"message":"quota"}});"#;
        assert!(matches!(
            parse_results(limited),
            Err(EngineError::TooManyRequests)
        ));
        let other = r#"/*O_o*/ _({"error":{"code":400,"message":"bad request"}});"#;
        match parse_results(other) {
            Err(EngineError::Message(message)) => assert!(message.contains("bad request")),
            other => panic!("expected a message error, got {other:?}"),
        }
        assert!(matches!(
            parse_results("not jsonp"),
            Err(EngineError::Parse(_))
        ));
    }

    #[test]
    fn builds_the_search_url_with_paging() {
        let query = query("ラーメン");
        let token = token();
        let page1 = search_url("partner-pub-8993703457585266:4862972284", &query, 1, &token);
        assert_eq!(
            page1,
            "https://cse.google.com/cse/element/v1?rsz=filtered_cse&num=20&hl=ja&cselibv=1.0&cx=partner-pub-8993703457585266:4862972284&q=%E3%83%A9%E3%83%BC%E3%83%A1%E3%83%B3&safe=off&cse_tok=tok123&callback=_&rurl=&searchtype=&gl=JP&exp=cc,apo"
        );
        let page2 = search_url("custom-cx:123", &query, 2, &token);
        assert!(page2.contains("&cx=custom-cx:123&"));
        assert!(page2.ends_with("&start=20"));
        let page3 = search_url("custom-cx:123", &query, 3, &token);
        assert!(page3.ends_with("&start=40"));
    }

    #[test]
    fn reads_the_cx_list_from_config() {
        let default = engine();
        let expected: Vec<String> = DEFAULT_CXS.iter().map(|cx| cx.to_string()).collect();
        assert_eq!(default.cxs, expected);
        assert_eq!(default.cxs.len(), 5);

        let single = engine_with_cx("custom-cx:123");
        assert_eq!(single.cxs, vec!["custom-cx:123".to_string()]);

        let mut config = EngineConfig::new("google_cse", "google_cse", "g", &["general", "web"]);
        config.extra.insert(
            "cx".into(),
            toml::Value::Array(vec![
                toml::Value::String("cx-one".into()),
                toml::Value::String("cx-two".into()),
            ]),
        );
        let list = GoogleCse::from_config(&config).unwrap();
        assert_eq!(list.cxs, vec!["cx-one".to_string(), "cx-two".to_string()]);
    }

    #[test]
    fn round_robin_rotates_the_starting_cx() {
        let mut config = EngineConfig::new("google_cse", "google_cse", "g", &["general", "web"]);
        config.extra.insert(
            "cx".into(),
            toml::Value::Array(vec![
                toml::Value::String("a".into()),
                toml::Value::String("b".into()),
                toml::Value::String("c".into()),
            ]),
        );
        let engine = GoogleCse::from_config(&config).unwrap();
        let starts: Vec<usize> = (0..5).map(|_| engine.next_cx_index()).collect();
        assert_eq!(starts, vec![0, 1, 2, 0, 1]);
    }

    #[test]
    fn falls_back_through_the_remaining_cxs() {
        let cxs: Vec<String> = ["a", "b", "c"].iter().map(|cx| cx.to_string()).collect();
        let mut tried = Vec::new();
        let result: Result<(), EngineError> = try_cxs(&cxs, 1, |cx| {
            tried.push(cx.to_string());
            if cx == "c" {
                Ok(())
            } else {
                Err(EngineError::TooManyRequests)
            }
        });
        assert!(result.is_ok());
        assert_eq!(tried, vec!["b", "c"]);

        let mut tried = Vec::new();
        let all_limited: Result<(), EngineError> = try_cxs(&cxs, 0, |cx| {
            tried.push(cx.to_string());
            Err(EngineError::TooManyRequests)
        });
        assert_eq!(tried, vec!["a", "b", "c"]);
        assert!(matches!(all_limited, Err(EngineError::TooManyRequests)));

        let mixed: Result<(), EngineError> = try_cxs(&cxs, 0, |cx| {
            if cx == "b" {
                Err(EngineError::AccessDenied)
            } else {
                Err(EngineError::TooManyRequests)
            }
        });
        match mixed {
            Err(EngineError::AccessDenied) => {}
            other => panic!("expected access denied, got {other:?}"),
        }
    }

    #[test]
    fn expired_tokens_are_not_reused() {
        let engine = engine();
        let cx = engine.cxs[0].clone();
        assert!(engine.cached_token(&cx).is_none());
        engine.store_token(&cx, token());
        assert!(engine.cached_token(&cx).is_some());
        assert!(engine.cached_token("other-cx").is_none());
        {
            let mut guard = engine.tokens.lock().unwrap();
            guard.insert(
                cx.clone(),
                CachedToken {
                    token: "old".into(),
                    cselib_version: "1.0".into(),
                    exp: vec![],
                    expires_at: Instant::now() - Duration::from_secs(1),
                },
            );
        }
        assert!(engine.cached_token(&cx).is_none());
    }

    #[test]
    fn the_engine_runs_offline() {
        let engine = engine();
        assert!(engine.is_offline());
        assert!(engine.build_request(&query("ラーメン"), 1).is_err());
    }
}
