// SPDX-License-Identifier: AGPL-3.0-or-later
//! YouTube video search engine, modeled on `searx/engines/youtube.py`.
// engine-id: youtube
//!
//! The search page is server-rendered HTML with the results embedded in the
//! `ytInitialData` script variable at
//! `contents.twoColumnSearchResultsRenderer.primaryContents.sectionListRenderer.contents[]`
//! -> `itemSectionRenderer.contents[]` -> `videoRenderer` (about 15 items).
//!
//! Paging is not implemented: the `page` parameter is ignored and the next page
//! needs a POST to the youtubei continuation endpoint. `paging` is false.
//!
//! Automated access and the terms of use have not been reviewed for this
//! adapter. The shipped settings entry is disabled (see docs/PROVIDERS.md).

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::results::Template;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["videos", "music"],
    shortcut: "yt",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 10.0,
};

const BASE_URL: &str = "https://www.youtube.com/results";
const WATCH_URL: &str = "https://www.youtube.com/watch?v=";

/// YouTube video search.
pub struct Youtube {
    meta: EngineMeta,
}

impl Youtube {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

/// Extract the JSON after `ytInitialData = ` up to `;</script>`.
fn extract_initial_data(body: &str) -> Option<&str> {
    let start = body.find("ytInitialData = ")? + "ytInitialData = ".len();
    let rest = &body[start..];
    let end = rest.find(";</script>")?;
    Some(&rest[..end])
}

/// Text from a `{runs: [{text}]}` or `{simpleText}` node.
fn json_text(node: Option<&serde_json::Value>) -> String {
    let Some(node) = node else {
        return String::new();
    };
    if let Some(runs) = node.get("runs").and_then(|value| value.as_array()) {
        return runs
            .iter()
            .filter_map(|run| run.get("text").and_then(|text| text.as_str()))
            .collect::<String>();
    }
    node.get("simpleText")
        .and_then(|text| text.as_str())
        .unwrap_or_default()
        .to_string()
}

fn video_thumbnail(video: &serde_json::Value, video_id: &str) -> String {
    json_path(video, "thumbnail.thumbnails")
        .and_then(|value| value.as_array())
        .and_then(|thumbnails| thumbnails.last())
        .and_then(|thumbnail| thumbnail.get("url"))
        .and_then(|url| url.as_str())
        .filter(|url| !url.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg"))
}

fn video_description(video: &serde_json::Value) -> String {
    let description = json_text(video.get("descriptionSnippet"));
    if !description.is_empty() {
        return description;
    }
    json_path(video, "detailedMetadataSnippets.0.snippetText")
        .map(|node| json_text(Some(node)))
        .unwrap_or_default()
}

impl Engine for Youtube {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        Ok(EngineRequest::get(format!(
            "{BASE_URL}?search_query={}&hl=ja",
            encode(&query.query_text())
        ))
        .header("Accept", "text/html,application/xhtml+xml")
        .header("Accept-Language", "ja-JP,ja;q=0.9"))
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
                    "youtube: non-HTML response ({content_type})"
                )));
            }
        }
        let body = response.text();
        let Some(raw) = extract_initial_data(&body) else {
            return Ok(Vec::new());
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(raw) else {
            return Ok(Vec::new());
        };
        let Some(sections) = json_path(
            &json,
            "contents.twoColumnSearchResultsRenderer.primaryContents.sectionListRenderer.contents",
        )
        .and_then(|value| value.as_array()) else {
            return Ok(Vec::new());
        };
        let mut results = Vec::new();
        for section in sections {
            let Some(containers) = section
                .get("itemSectionRenderer")
                .and_then(|item| item.get("contents"))
                .and_then(|value| value.as_array())
            else {
                continue;
            };
            for container in containers {
                let Some(video) = container.get("videoRenderer") else {
                    continue;
                };
                let video_id = json_str(video, "videoId");
                if video_id.is_empty() {
                    continue;
                }
                let title = json_text(video.get("title"));
                let author = json_text(video.get("ownerText"));
                let length = json_str(video, "lengthText.simpleText");
                let views = json_str(video, "viewCountText.simpleText");
                let published = json_str(video, "publishedTimeText.simpleText");
                let description = video_description(video);
                let content = if description.is_empty() {
                    [&author, &views, &published]
                        .into_iter()
                        .filter(|part| !part.is_empty())
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(" / ")
                } else {
                    description
                };
                let mut builder = ResultBuilder::new(format!("{WATCH_URL}{video_id}"), title)
                    .content(content)
                    .thumbnail(video_thumbnail(video, &video_id))
                    .template(Template::Videos)
                    .metadata("author", author.clone())
                    .metadata("length", length)
                    .metadata("views", views)
                    .metadata("published", published);
                if !author.is_empty() {
                    builder = builder.author(author);
                }
                results.push(builder.build());
            }
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EngineRegistry, Method};

    const FIXTURE: &str = r#"<html><body><script>var ytInitialData = {"contents":{"twoColumnSearchResultsRenderer":{"primaryContents":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[{"videoRenderer":{"videoId":"abc123","title":{"runs":[{"text":"ラーメン"},{"text":"作り方"}]},"ownerText":{"runs":[{"text":"料理チャンネル"}]},"lengthText":{"simpleText":"12:34"},"viewCountText":{"simpleText":"1,234回視聴"},"publishedTimeText":{"simpleText":"3日前"},"descriptionSnippet":{"runs":[{"text":"醤油ラーメンの"},{"text":"作り方"}]},"thumbnail":{"thumbnails":[{"url":"https://i.ytimg.com/vi/abc123/default.jpg"},{"url":"https://i.ytimg.com/vi/abc123/hqdefault.jpg"}]}}},{"videoRenderer":{"title":{"simpleText":"missing id"},"ownerText":{"runs":[{"text":"Skip"}]}}},{"channelRenderer":{"channelId":"chan1","title":{"simpleText":"Channel"}}},{"videoRenderer":{"videoId":"def456","title":{"simpleText":"Simple Title"},"ownerText":{"runs":[{"text":"Another Channel"}]},"lengthText":{"simpleText":"5:00"},"viewCountText":{"simpleText":"10 views"},"publishedTimeText":{"simpleText":"2024/01/01"},"thumbnail":{"thumbnails":[]}}}]}}]}}}}};</script></body></html>"#;

    fn engine() -> Arc<Youtube> {
        Youtube::from_config(&EngineConfig::new(
            "youtube",
            "youtube",
            "yt",
            &["videos", "music"],
        ))
        .unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &EngineRegistry::default(), &[])
    }

    fn parse_fixture(fixture: &str) -> Vec<EngineItem> {
        let response = EngineResponse::new(200, BASE_URL, fixture.as_bytes().to_vec());
        engine().parse(&response, &query("ラーメン")).unwrap()
    }

    #[test]
    fn parses_video_renderers() {
        let items = parse_fixture(FIXTURE);
        assert_eq!(items.len(), 2);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://www.youtube.com/watch?v=abc123");
                assert_eq!(result.title, "ラーメン作り方");
                assert_eq!(result.content, "醤油ラーメンの作り方");
                assert_eq!(result.author.as_deref(), Some("料理チャンネル"));
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://i.ytimg.com/vi/abc123/hqdefault.jpg")
                );
                assert_eq!(
                    result.metadata.get("author").map(String::as_str),
                    Some("料理チャンネル")
                );
                assert_eq!(
                    result.metadata.get("length").map(String::as_str),
                    Some("12:34")
                );
                assert_eq!(
                    result.metadata.get("views").map(String::as_str),
                    Some("1,234回視聴")
                );
                assert_eq!(
                    result.metadata.get("published").map(String::as_str),
                    Some("3日前")
                );
                assert_eq!(result.template, Template::Videos);
            }
            _ => panic!("expected a video result"),
        }
        match &items[1] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://www.youtube.com/watch?v=def456");
                assert_eq!(result.title, "Simple Title");
                assert_eq!(result.content, "Another Channel / 10 views / 2024/01/01");
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://i.ytimg.com/vi/def456/hqdefault.jpg")
                );
            }
            _ => panic!("expected a video result"),
        }
    }

    #[test]
    fn malformed_or_missing_json_is_empty() {
        assert!(parse_fixture("<html><body>no data</body></html>").is_empty());
        let malformed = r#"<script>var ytInitialData = {not valid json};</script>"#;
        assert!(parse_fixture(malformed).is_empty());
        let wrong_path = r#"<script>var ytInitialData = {"contents":{}};</script>"#;
        assert!(parse_fixture(wrong_path).is_empty());
    }

    #[test]
    fn maps_status_and_content_type_errors() {
        let query = query("x");
        for (status, expected) in [(429, 1), (403, 2)] {
            let response = EngineResponse::new(status, BASE_URL, Vec::new());
            let error = engine().parse(&response, &query).unwrap_err();
            match (expected, error) {
                (1, EngineError::TooManyRequests) | (2, EngineError::AccessDenied) => {}
                (_, other) => panic!("unexpected error: {other:?}"),
            }
        }
        let mut response = EngineResponse::new(200, BASE_URL, b"{}".to_vec());
        response
            .headers
            .insert("content-type".to_string(), "application/json".to_string());
        assert!(matches!(
            engine().parse(&response, &query).unwrap_err(),
            EngineError::Parse(_)
        ));
    }

    #[test]
    fn builds_the_search_request() {
        let request = engine()
            .build_request(&query("ラーメン 作り方"), 2)
            .unwrap();
        assert_eq!(request.method, Method::Get);
        assert_eq!(
            request.url,
            "https://www.youtube.com/results?search_query=%E3%83%A9%E3%83%BC%E3%83%A1%E3%83%B3%20%E4%BD%9C%E3%82%8A%E6%96%B9&hl=ja"
        );
        assert_eq!(
            request
                .headers
                .get("accept")
                .map(|value| value.to_str().unwrap()),
            Some("text/html,application/xhtml+xml")
        );
        assert_eq!(
            request
                .headers
                .get("accept-language")
                .map(|value| value.to_str().unwrap()),
            Some("ja-JP,ja;q=0.9")
        );
    }
}
