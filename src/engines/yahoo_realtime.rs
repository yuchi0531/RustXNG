// SPDX-License-Identifier: AGPL-3.0-or-later
//! Yahoo!リアルタイム検索 engine (no upstream searx equivalent).
// engine-id: yahoo_realtime
//!
//! Searches recent X/Twitter posts. The search page is server-rendered HTML
//! with the results embedded in `<script id="__NEXT_DATA__">` JSON at
//! `props.pageProps.pageData.timeline.entry` (up to 40 entries, newest first);
//! `head` carries the total result counts. There is no paging: the realtime
//! window is recent only (about six hours) and the `page`/`b` parameters do
//! not change the result set.
//!
//! Tweet text (`displayText`) wraps matched words in `\tSTART\t` / `\tEND\t`
//! markers; the markers are removed. Links are rebuilt as
//! `https://x.com/<screenName>/status/<id>` without the `utm_source` /
//! `utm_medium` tracking parameters the page appends.
//!
//! Yahoo/LY terms prohibit automated collection and reuse without permission.
//! The entry ships disabled, like `yahoo_japan`; see docs/PROVIDERS.md.

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general"],
    shortcut: "yrt",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 6.0,
};

const BASE_URL: &str = "https://search.yahoo.co.jp/realtime/search";
const NEXT_DATA_SELECTOR: &str = "script#__NEXT_DATA__";

/// Yahoo!リアルタイム検索 (recent X/Twitter posts).
pub struct YahooRealtime {
    meta: EngineMeta,
}

impl YahooRealtime {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }

    fn base_url(&self) -> String {
        self.meta
            .base_url
            .clone()
            .unwrap_or_else(|| BASE_URL.to_string())
            .trim_end_matches('/')
            .to_string()
    }
}

/// Remove the search-highlight markers and collapse whitespace.
fn clean_display_text(raw: &str) -> String {
    let without_markers = raw
        .replace("\tSTART\t", "")
        .replace("\tEND\t", "")
        .replace("\\tSTART\\t", "")
        .replace("\\tEND\\t", "");
    clean(&without_markers)
}

/// Rebuild the tweet URL without tracking parameters, or strip `utm_source` /
/// `utm_medium` when the screen name is not available.
fn entry_url(screen_name: &str, id: &str, raw_url: &str) -> String {
    if !screen_name.is_empty() && !id.is_empty() {
        return format!("https://x.com/{screen_name}/status/{id}");
    }
    let Ok(mut parsed) = url::Url::parse(raw_url.trim()) else {
        return String::new();
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return String::new();
    }
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(key, _)| key != "utm_source" && key != "utm_medium")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    parsed.set_query(None);
    if !kept.is_empty() {
        let mut pairs = parsed.query_pairs_mut();
        for (key, value) in kept {
            pairs.append_pair(&key, &value);
        }
    }
    parsed.to_string()
}

/// The creation time as an RFC 3339 string.
fn published_date(entry: &serde_json::Value) -> String {
    let Some(value) = json_path(entry, "createdAt") else {
        return String::new();
    };
    let seconds = value.as_i64().or_else(|| {
        value
            .as_str()
            .and_then(|text| text.trim().parse::<i64>().ok())
    });
    match seconds.and_then(|seconds| chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, 0)) {
        Some(date) => date.to_rfc3339(),
        None => String::new(),
    }
}

impl Engine for YahooRealtime {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        let pairs: Vec<(&str, String)> = vec![("p", query.query_text())];
        Ok(
            EngineRequest::get(format!("{}?{}", self.base_url(), query_string(&pairs)))
                .header("Accept", "text/html,application/xhtml+xml"),
        )
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        match response.status {
            429 => return Err(EngineError::TooManyRequests),
            403 => return Err(EngineError::AccessDenied),
            _ => {}
        }
        if let Some(content_type) = response.header("content-type") {
            if !content_type.to_lowercase().contains("text/html") {
                return Err(EngineError::Parse(format!(
                    "yahoo_realtime: non-HTML response ({content_type})"
                )));
            }
        }
        let body = response.text();
        let html = parse_html(&body);
        let Some(script) = select_elements(&html, NEXT_DATA_SELECTOR)?
            .into_iter()
            .next()
        else {
            return Ok(Vec::new());
        };
        let json_text: String = script.text().collect();
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&json_text) else {
            return Ok(Vec::new());
        };
        let Some(entries) = json_path(&json, "props.pageProps.pageData.timeline.entry")
            .and_then(|value| value.as_array())
        else {
            return Ok(Vec::new());
        };
        let mut results = Vec::new();
        for entry in entries {
            let id = json_str(entry, "id");
            let raw_url = json_str(entry, "url");
            if id.is_empty() || raw_url.is_empty() {
                continue;
            }
            let screen_name = json_str(entry, "screenName");
            let display_text = clean_display_text(&json_str(entry, "displayText"));
            let title = if display_text.is_empty() {
                if screen_name.is_empty() {
                    continue;
                }
                format!("@{screen_name}")
            } else {
                display_text
            };
            let url = entry_url(&screen_name, &id, &raw_url);
            if url.is_empty() {
                continue;
            }
            let name = json_str(entry, "name");
            let author = match (screen_name.is_empty(), name.is_empty()) {
                (false, false) => format!("@{screen_name}（{name}）"),
                (false, true) => format!("@{screen_name}"),
                (true, false) => name,
                (true, true) => String::new(),
            };
            let likes = json_str(entry, "likesCount");
            let retweets = json_str(entry, "rtCount");
            let replies = json_str(entry, "replyCount");
            let mut content_parts = Vec::new();
            if !author.is_empty() {
                content_parts.push(author.clone());
            }
            if !likes.is_empty() {
                content_parts.push(format!("いいね {likes}"));
            }
            if !retweets.is_empty() {
                content_parts.push(format!("RT {retweets}"));
            }
            if !replies.is_empty() {
                content_parts.push(format!("返信 {replies}"));
            }
            let hashtags = entry
                .get("hashtags")
                .and_then(|value| value.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|value| value.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            let mut builder = ResultBuilder::new(url, title)
                .content(content_parts.join(" | "))
                .author(author)
                .published_date(published_date(entry))
                .metadata("tweet_id", id)
                .metadata("screen_name", screen_name)
                .metadata("likes", likes)
                .metadata("retweets", retweets)
                .metadata("replies", replies)
                .metadata("hashtags", hashtags);
            let profile_image = json_str(entry, "profileImage");
            if profile_image.starts_with("http://") || profile_image.starts_with("https://") {
                builder = builder.thumbnail(profile_image);
            }
            results.push(builder.build());
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed from a live `__NEXT_DATA__`: two entries with highlight markers
    /// and tracking URLs, plus two incomplete entries that must be skipped.
    const FIXTURE: &str = r#"<html><body><script id="__NEXT_DATA__" type="application/json">
{"props":{"pageProps":{"pageData":{"timeline":{"head":{"totalResultsAvailable":2,"totalResultsReturned":2},"entry":[
  {"id":"1111111111111111111","url":"https://x.com/ramen_lover/status/1111111111111111111?utm_source=yjrealtime&utm_medium=search","displayText":"\tSTART\tラーメン\tEND\t 食べたい \tSTART\t東京\tEND\t","createdAt":1765770000,"likesCount":42,"rtCount":7,"replyCount":3,"screenName":"ramen_lover","name":"ラーメン好き","userId":"u1","profileImage":"https://pbs.twimg.com/profile_images/1.jpg","hashtags":["ラーメン","東京"]},
  {"id":"2222222222222222222","url":"https://x.com/other/status/2222222222222222222?utm_source=yjrealtime&utm_medium=search","displayText":"\tSTART\tラーメン\tEND\t","createdAt":1765770100,"likesCount":0,"rtCount":0,"replyCount":0,"screenName":"other","name":"Other","userId":"u2","profileImage":"","hashtags":[]},
  {"id":"","url":"https://x.com/no/id","displayText":"skip me","screenName":"x"},
  {"id":"333","url":"","displayText":"skip me too","screenName":"y"}
]}}}}}</script></body></html>"#;

    fn engine() -> Arc<YahooRealtime> {
        YahooRealtime::from_config(&EngineConfig::new(
            "yahoo_realtime",
            "yahoo_realtime",
            "yrt",
            &["general"],
        ))
        .unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &crate::engine::EngineRegistry::default(), &[])
    }

    fn parse(fixture: &str) -> Vec<EngineItem> {
        let response = EngineResponse::new(200, BASE_URL, fixture.as_bytes().to_vec());
        engine().parse(&response, &query("ラーメン")).unwrap()
    }

    #[test]
    fn builds_the_search_request() {
        let request = engine().build_request(&query("ラーメン 東京"), 1).unwrap();
        assert_eq!(
            request.url,
            "https://search.yahoo.co.jp/realtime/search?p=%E3%83%A9%E3%83%BC%E3%83%A1%E3%83%B3%20%E6%9D%B1%E4%BA%AC"
        );
        assert_eq!(
            request
                .headers
                .get("accept")
                .map(|value| value.to_str().unwrap()),
            Some("text/html,application/xhtml+xml")
        );
    }

    #[test]
    fn parses_entries_and_strips_highlight_markers() {
        let items = parse(FIXTURE);
        assert_eq!(items.len(), 2);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(
                    result.url,
                    "https://x.com/ramen_lover/status/1111111111111111111"
                );
                assert_eq!(result.title, "ラーメン 食べたい 東京");
                assert_eq!(
                    result.content,
                    "@ramen_lover（ラーメン好き） | いいね 42 | RT 7 | 返信 3"
                );
                assert_eq!(
                    result.author.as_deref(),
                    Some("@ramen_lover（ラーメン好き）")
                );
                assert_eq!(
                    result.published_date.as_deref(),
                    Some("2025-12-15T03:40:00+00:00")
                );
                assert_eq!(
                    result.metadata.get("tweet_id").map(String::as_str),
                    Some("1111111111111111111")
                );
                assert_eq!(
                    result.metadata.get("screen_name").map(String::as_str),
                    Some("ramen_lover")
                );
                assert_eq!(result.metadata.get("likes").map(String::as_str), Some("42"));
                assert_eq!(
                    result.metadata.get("retweets").map(String::as_str),
                    Some("7")
                );
                assert_eq!(
                    result.metadata.get("replies").map(String::as_str),
                    Some("3")
                );
                assert_eq!(
                    result.metadata.get("hashtags").map(String::as_str),
                    Some("ラーメン 東京")
                );
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://pbs.twimg.com/profile_images/1.jpg")
                );
            }
            _ => panic!("expected a result"),
        }
        match &items[1] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://x.com/other/status/2222222222222222222");
                assert_eq!(result.title, "ラーメン");
                assert_eq!(result.content, "@other（Other） | いいね 0 | RT 0 | 返信 0");
                assert!(result.thumbnail.is_none());
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn falls_back_to_the_screen_name_for_empty_text() {
        let fixture = r#"<html><body><script id="__NEXT_DATA__" type="application/json">
        {"props":{"pageProps":{"pageData":{"timeline":{"entry":[
          {"id":"10","url":"https://x.com/example/status/10?utm_source=yjrealtime","displayText":"","screenName":"example"}
        ]}}}}}</script></body></html>"#;
        let items = parse(fixture);
        assert_eq!(items.len(), 1);
        match &items[0] {
            EngineItem::Result(result) => assert_eq!(result.title, "@example"),
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn strips_tracking_parameters_when_building_from_the_url() {
        let fixture = r#"<html><body><script id="__NEXT_DATA__" type="application/json">
        {"props":{"pageProps":{"pageData":{"timeline":{"entry":[
          {"id":"20","url":"https://x.com/example/status/20?utm_source=yjrealtime&utm_medium=search&ref=keep","displayText":"テスト","screenName":""}
        ]}}}}}</script></body></html>"#;
        let items = parse(fixture);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://x.com/example/status/20?ref=keep");
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn tolerates_missing_or_invalid_next_data() {
        assert!(parse("<html><body><p>no script</p></body></html>").is_empty());
        assert!(parse(
            r#"<html><body><script id="__NEXT_DATA__" type="application/json">not json</script></body></html>"#
        )
        .is_empty());
        assert!(parse(
            r#"<html><body><script id="__NEXT_DATA__" type="application/json">{}</script></body></html>"#
        )
        .is_empty());
    }

    #[test]
    fn rate_limiting_is_reported() {
        let response = EngineResponse::new(429, BASE_URL, b"<html>429</html>".to_vec());
        assert!(matches!(
            engine().parse(&response, &query("ラーメン")),
            Err(EngineError::TooManyRequests)
        ));
    }

    #[test]
    fn access_denied_is_reported() {
        let response = EngineResponse::new(403, BASE_URL, b"<html>403</html>".to_vec());
        assert!(matches!(
            engine().parse(&response, &query("ラーメン")),
            Err(EngineError::AccessDenied)
        ));
    }
}
