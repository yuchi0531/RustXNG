// SPDX-License-Identifier: AGPL-3.0-or-later
//! YouTube video search engine, modeled on `searx/engines/youtube.py`.
// engine-id: youtube
//!
//! The search page is server-rendered HTML with the results embedded in the
//! `ytInitialData` script variable at
//! `contents.twoColumnSearchResultsRenderer.primaryContents.sectionListRenderer.contents[]`
//! -> `itemSectionRenderer.contents[]`. It carries `videoRenderer` items and a
//! `gridShelfViewModel` shelf of `shortsLockupViewModel` shorts.
//!
//! Paging uses the youtubei continuation endpoint. Page 1 also yields the
//! `INNERTUBE_API_KEY`, `INNERTUBE_CLIENT_VERSION` and a continuation token;
//! later pages POST `{context, continuation}` to
//! `https://www.youtube.com/youtubei/v1/search?key={API_KEY}`. Because the
//! token has to be carried from the previous response, this runs as an offline
//! engine with its own HTTP client (like `pubmed` / `google_cse`).
//!
//! Automated access and the terms of use have not been reviewed for this
//! adapter. The shipped settings entry is disabled (see docs/PROVIDERS.md).

use std::sync::Arc;
use std::time::Duration;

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
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 10.0,
};

const BASE_URL: &str = "https://www.youtube.com/results";
const WATCH_URL: &str = "https://www.youtube.com/watch?v=";
const SHORTS_URL: &str = "https://www.youtube.com/shorts/";
const CONTINUATION_URL: &str = "https://www.youtube.com/youtubei/v1/search";
const BROWSER_UA: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0";
const MAX_PAGES: u32 = 10;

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

/// Extract a quoted string value for `"KEY": "..."` from the page HTML.
fn extract_html_string_field(html: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut offset = 0;
    while let Some(position) = html[offset..].find(&needle) {
        let after = &html[offset + position + needle.len()..];
        if let Some(colon) = after.find(':') {
            let value = after[colon + 1..].trim_start();
            if let Some(rest) = value.strip_prefix('"') {
                if let Some(end) = rest.find('"') {
                    let field = &rest[..end];
                    if !field.is_empty() {
                        return Some(field.to_string());
                    }
                }
            }
        }
        offset += position + needle.len();
    }
    None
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

fn last_thumbnail_url(value: &serde_json::Value, path: &str) -> Option<String> {
    json_path(value, path)
        .and_then(|value| value.as_array())
        .and_then(|thumbnails| thumbnails.last())
        .and_then(|thumbnail| thumbnail.get("url"))
        .and_then(|url| url.as_str())
        .filter(|url| !url.is_empty())
        .map(str::to_string)
}

fn fallback_thumbnail(video_id: &str) -> String {
    format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")
}

fn video_thumbnail(video: &serde_json::Value, video_id: &str) -> String {
    last_thumbnail_url(video, "thumbnail.thumbnails")
        .unwrap_or_else(|| fallback_thumbnail(video_id))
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

fn parse_video(video: &serde_json::Value) -> Option<EngineItem> {
    let video_id = json_str(video, "videoId");
    if video_id.is_empty() {
        return None;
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
    Some(builder.build())
}

fn shorts_video_id(shorts: &serde_json::Value) -> String {
    let url = json_str(
        shorts,
        "onTap.innertubeCommand.commandMetadata.webCommandMetadata.url",
    );
    if let Some(marker) = url.find("/shorts/") {
        let rest = &url[marker + "/shorts/".len()..];
        let video_id = rest
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default()
            .trim();
        if !video_id.is_empty() {
            return video_id.to_string();
        }
    }
    let entity = json_str(shorts, "entityId");
    entity
        .strip_prefix("shorts-shelf-item-")
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn shorts_thumbnail(shorts: &serde_json::Value, video_id: &str) -> String {
    for path in [
        "thumbnailViewModel.image.sources",
        "thumbnailViewModel.thumbnailViewModel.image.sources",
        "thumbnailViewModel.image.thumbnail.thumbnails",
        "thumbnailViewModel.thumbnailViewModel.image.thumbnail.thumbnails",
        "thumbnailViewModel.thumbnail.thumbnails",
        "thumbnailViewModel.thumbnail.sources",
        "onTap.innertubeCommand.reelWatchEndpoint.thumbnail.thumbnails",
    ] {
        if let Some(url) = last_thumbnail_url(shorts, path) {
            return url;
        }
    }
    fallback_thumbnail(video_id)
}

fn looks_like_published(text: &str) -> bool {
    text.contains('前') || text.to_lowercase().contains("ago")
}

fn split_shorts_metadata(combined: &str) -> (String, String) {
    let segments: Vec<&str> = combined
        .split(['·', '•'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    match segments.as_slice() {
        [] => (String::new(), String::new()),
        [only] => {
            if looks_like_published(only) {
                (String::new(), only.to_string())
            } else {
                (only.to_string(), String::new())
            }
        }
        [views, published, ..] => (views.to_string(), published.to_string()),
    }
}

fn shorts_metadata(shorts: &serde_json::Value) -> (String, String, String) {
    let mut parts = Vec::new();
    if let Some(metadata_parts) = json_path(shorts, "overlayMetadata.secondRow.metadataParts")
        .and_then(|value| value.as_array())
    {
        for part in metadata_parts {
            let text = part
                .get("text")
                .and_then(|text| text.get("content"))
                .and_then(|content| content.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| json_text(part.get("text")));
            if !text.is_empty() {
                parts.push(text);
            }
        }
    }
    let combined = parts.join(" · ");
    let (views, published) = split_shorts_metadata(&combined);
    (combined, views, published)
}

fn parse_shorts(shorts: &serde_json::Value) -> Option<EngineItem> {
    let video_id = shorts_video_id(shorts);
    if video_id.is_empty() {
        return None;
    }
    let title = json_str(shorts, "overlayMetadata.primaryText.content");
    let title = if title.is_empty() {
        json_text(
            shorts
                .get("overlayMetadata")
                .and_then(|meta| meta.get("primaryText")),
        )
    } else {
        title
    };
    let (combined, views, published) = shorts_metadata(shorts);
    let builder = ResultBuilder::new(format!("{SHORTS_URL}{video_id}"), title)
        .content(combined)
        .thumbnail(shorts_thumbnail(shorts, &video_id))
        .template(Template::Videos)
        .metadata("short", "true")
        .metadata("views", views)
        .metadata("published", published);
    Some(builder.build())
}

fn parse_grid_shelf(shelf: &serde_json::Value, results: &mut Vec<EngineItem>) {
    let Some(contents) = shelf.get("contents").and_then(|value| value.as_array()) else {
        return;
    };
    for entry in contents {
        parse_container(entry, results);
    }
}

fn parse_container(container: &serde_json::Value, results: &mut Vec<EngineItem>) {
    if let Some(video) = container.get("videoRenderer") {
        if let Some(item) = parse_video(video) {
            results.push(item);
        }
    }
    if let Some(shorts) = container.get("shortsLockupViewModel") {
        if let Some(item) = parse_shorts(shorts) {
            results.push(item);
        }
    }
    if let Some(shelf) = container.get("gridShelfViewModel") {
        parse_grid_shelf(shelf, results);
    }
    if let Some(content) = container
        .get("richItemRenderer")
        .and_then(|renderer| renderer.get("content"))
    {
        parse_container(content, results);
    }
}

fn continuation_item_token(item: &serde_json::Value) -> Option<String> {
    json_path(
        item,
        "continuationItemRenderer.continuationEndpoint.continuationCommand.token",
    )
    .and_then(|value| value.as_str())
    .filter(|token| !token.is_empty())
    .map(str::to_string)
}

fn parse_section(section: &serde_json::Value, results: &mut Vec<EngineItem>) -> Option<String> {
    let mut token = continuation_item_token(section);
    parse_container(section, results);
    if let Some(renderer) = section.get("itemSectionRenderer") {
        if let Some(contents) = renderer.get("contents").and_then(|value| value.as_array()) {
            for container in contents {
                if token.is_none() {
                    token = continuation_item_token(container);
                }
                parse_container(container, results);
            }
        }
    }
    token
}

fn parse_page1_json(json: &serde_json::Value) -> (Vec<EngineItem>, Option<String>) {
    let mut results = Vec::new();
    let mut token = None;
    let Some(sections) = json_path(
        json,
        "contents.twoColumnSearchResultsRenderer.primaryContents.sectionListRenderer.contents",
    )
    .and_then(|value| value.as_array()) else {
        return (results, token);
    };
    for section in sections {
        let section_token = parse_section(section, &mut results);
        if token.is_none() {
            token = section_token;
        }
    }
    (results, token)
}

struct Page1 {
    items: Vec<EngineItem>,
    token: Option<String>,
    api_key: Option<String>,
    client_version: Option<String>,
}

fn parse_page1_html(html: &str) -> Page1 {
    let api_key = extract_html_string_field(html, "INNERTUBE_API_KEY");
    let client_version = extract_html_string_field(html, "INNERTUBE_CLIENT_VERSION");
    let Some(raw) = extract_initial_data(html) else {
        return Page1 {
            items: Vec::new(),
            token: None,
            api_key,
            client_version,
        };
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Page1 {
            items: Vec::new(),
            token: None,
            api_key,
            client_version,
        };
    };
    let (items, token) = parse_page1_json(&json);
    Page1 {
        items,
        token,
        api_key,
        client_version,
    }
}

fn parse_continuation_json(json: &serde_json::Value) -> (Vec<EngineItem>, Option<String>) {
    let mut results = Vec::new();
    let mut token = None;
    let Some(items) = json_path(
        json,
        "onResponseReceivedCommands.0.appendContinuationItemsAction.continuationItems",
    )
    .and_then(|value| value.as_array()) else {
        return (results, token);
    };
    for entry in items {
        if token.is_none() {
            token = continuation_item_token(entry);
        }
        parse_container(entry, &mut results);
        if let Some(contents) = entry
            .get("itemSectionRenderer")
            .and_then(|renderer| renderer.get("contents"))
            .and_then(|value| value.as_array())
        {
            for container in contents {
                if token.is_none() {
                    token = continuation_item_token(container);
                }
                parse_container(container, &mut results);
            }
        }
    }
    (results, token)
}

fn parse_continuation_body(body: &str) -> (Vec<EngineItem>, Option<String>) {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(body) else {
        return (Vec::new(), None);
    };
    parse_continuation_json(&json)
}

fn status_error(stage: &str, status: u16) -> Option<EngineError> {
    match status {
        429 => Some(EngineError::TooManyRequests),
        403 => Some(EngineError::AccessDenied),
        code if !(200..300).contains(&code) => Some(EngineError::Message(format!(
            "youtube: {stage} http status {code}"
        ))),
        _ => None,
    }
}

fn check_html_content_type(content_type: Option<&str>) -> Result<(), EngineError> {
    if let Some(content_type) = content_type {
        if !content_type.to_lowercase().contains("text/html") {
            return Err(EngineError::Parse(format!(
                "youtube: non-HTML response ({content_type})"
            )));
        }
    }
    Ok(())
}

async fn fetch_page1_html(client: &reqwest::Client, query: &Query) -> Result<String, EngineError> {
    let url = format!(
        "{BASE_URL}?search_query={}&hl=ja",
        encode(&query.query_text())
    );
    let response = client
        .get(&url)
        .header("Accept", "text/html,application/xhtml+xml")
        .header("Accept-Language", "ja-JP,ja;q=0.9")
        .send()
        .await
        .map_err(|error| EngineError::Message(format!("youtube: request failed: {error}")))?;
    if let Some(error) = status_error("search", response.status().as_u16()) {
        return Err(error);
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok());
    check_html_content_type(content_type)?;
    response
        .text()
        .await
        .map_err(|error| EngineError::Message(format!("youtube: body: {error}")))
}

async fn fetch_continuation(
    client: &reqwest::Client,
    api_key: &str,
    client_version: &str,
    token: &str,
) -> Result<String, EngineError> {
    let url = format!("{CONTINUATION_URL}?key={}", encode(api_key));
    let body = serde_json::json!({
        "context": {
            "client": {
                "clientName": "WEB",
                "clientVersion": client_version,
            }
        },
        "continuation": token,
    });
    let response = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept-Language", "ja-JP,ja;q=0.9")
        .json(&body)
        .send()
        .await
        .map_err(|error| {
            EngineError::Message(format!("youtube: continuation request failed: {error}"))
        })?;
    if let Some(error) = status_error("continuation", response.status().as_u16()) {
        return Err(error);
    }
    response
        .text()
        .await
        .map_err(|error| EngineError::Message(format!("youtube: continuation body: {error}")))
}

impl Engine for Youtube {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, _query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        Err(EngineError::Message(
            "youtube runs as an offline engine".into(),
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
        let target = pageno.max(1);
        if target > MAX_PAGES {
            return Ok(Vec::new());
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| EngineError::Message(format!("youtube: runtime: {error}")))?;
        let timeout = self.meta.timeout.max(Duration::from_secs(2));
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent(BROWSER_UA)
            .build()
            .map_err(|error| EngineError::Message(format!("youtube: client: {error}")))?;
        let html = runtime.block_on(fetch_page1_html(&client, query))?;
        let page1 = parse_page1_html(&html);
        if target == 1 {
            return Ok(page1.items);
        }
        let (Some(api_key), Some(client_version)) = (page1.api_key, page1.client_version) else {
            return Ok(Vec::new());
        };
        let Some(mut token) = page1.token else {
            return Ok(Vec::new());
        };
        let mut current = 1;
        while current < target {
            let body = runtime.block_on(fetch_continuation(
                &client,
                &api_key,
                &client_version,
                &token,
            ))?;
            let (items, next_token) = parse_continuation_body(&body);
            current += 1;
            if current == target {
                return Ok(items);
            }
            let Some(next_token) = next_token else {
                return Ok(Vec::new());
            };
            token = next_token;
        }
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EngineRegistry, Method};

    const FIXTURE: &str = r#"<html><body><script>window.ytcfg.set({"INNERTUBE_API_KEY":"TEST_API_KEY_123","INNERTUBE_CLIENT_VERSION":"2.20261214.11.00"}); var ytInitialData = {"contents":{"twoColumnSearchResultsRenderer":{"primaryContents":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[{"videoRenderer":{"videoId":"abc123","title":{"runs":[{"text":"ラーメン"},{"text":"作り方"}]},"ownerText":{"runs":[{"text":"料理チャンネル"}]},"lengthText":{"simpleText":"12:34"},"viewCountText":{"simpleText":"1,234回視聴"},"publishedTimeText":{"simpleText":"3日前"},"descriptionSnippet":{"runs":[{"text":"醤油ラーメンの"},{"text":"作り方"}]},"thumbnail":{"thumbnails":[{"url":"https://i.ytimg.com/vi/abc123/default.jpg"},{"url":"https://i.ytimg.com/vi/abc123/hqdefault.jpg"}]}}},{"videoRenderer":{"title":{"simpleText":"missing id"},"ownerText":{"runs":[{"text":"Skip"}]}}},{"channelRenderer":{"channelId":"chan1","title":{"simpleText":"Channel"}}},{"videoRenderer":{"videoId":"def456","title":{"simpleText":"Simple Title"},"ownerText":{"runs":[{"text":"Another Channel"}]},"lengthText":{"simpleText":"5:00"},"viewCountText":{"simpleText":"10 views"},"publishedTimeText":{"simpleText":"2024/01/01"},"thumbnail":{"thumbnails":[]}}},{"gridShelfViewModel":{"contents":[{"shortsLockupViewModel":{"entityId":"shorts-shelf-item-FVPGa8NYruI","onTap":{"innertubeCommand":{"commandMetadata":{"webCommandMetadata":{"url":"/shorts/FVPGa8NYruI"}}}},"overlayMetadata":{"primaryText":{"content":"深夜2:30に家系ラーメン/大聖家（上野）"},"secondRow":{"metadataParts":[{"text":{"content":"12万回視聴 · 3 日前"}}]}},"thumbnailViewModel":{"thumbnailViewModel":{"image":{"sources":[{"url":"https://i.ytimg.com/vi/FVPGa8NYruI/frame0.webp"}]}}}}},{"shortsLockupViewModel":{"entityId":"shorts-shelf-item-short2","overlayMetadata":{"primaryText":{"content":"Short Two"},"secondRow":{"metadataParts":[{"text":{"content":"99回視聴 · 1 日前"}}]}}}}]}}]}},{"continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":"TOKEN_1"}}}}]}}}}};</script></body></html>"#;

    const CONTINUATION_FIXTURE: &str = r#"{"onResponseReceivedCommands":[{"appendContinuationItemsAction":{"continuationItems":[{"itemSectionRenderer":{"contents":[{"videoRenderer":{"videoId":"p2vid","title":{"simpleText":"Page Two"},"ownerText":{"runs":[{"text":"Second Channel"}]},"lengthText":{"simpleText":"1:00"},"viewCountText":{"simpleText":"5 views"},"publishedTimeText":{"simpleText":"2日前"},"thumbnail":{"thumbnails":[]}}},{"gridShelfViewModel":{"contents":[{"shortsLockupViewModel":{"entityId":"shorts-shelf-item-p2short","overlayMetadata":{"primaryText":{"content":"Page Two Short"},"secondRow":{"metadataParts":[{"text":{"content":"7万回視聴 · 4 日前"}}]}}}}]}}]}},{"continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":"TOKEN_2"}}}}]}}]}"#;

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

    #[test]
    fn parses_page1_videos_shorts_token_and_config() {
        let page = parse_page1_html(FIXTURE);
        assert_eq!(page.items.len(), 4);
        assert_eq!(page.token.as_deref(), Some("TOKEN_1"));
        assert_eq!(page.api_key.as_deref(), Some("TEST_API_KEY_123"));
        assert_eq!(page.client_version.as_deref(), Some("2.20261214.11.00"));
        match &page.items[0] {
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
        match &page.items[1] {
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
        match &page.items[2] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://www.youtube.com/shorts/FVPGa8NYruI");
                assert_eq!(result.title, "深夜2:30に家系ラーメン/大聖家（上野）");
                assert_eq!(result.content, "12万回視聴 · 3 日前");
                assert_eq!(
                    result.metadata.get("short").map(String::as_str),
                    Some("true")
                );
                assert_eq!(
                    result.metadata.get("views").map(String::as_str),
                    Some("12万回視聴")
                );
                assert_eq!(
                    result.metadata.get("published").map(String::as_str),
                    Some("3 日前")
                );
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://i.ytimg.com/vi/FVPGa8NYruI/frame0.webp")
                );
            }
            _ => panic!("expected a short result"),
        }
        match &page.items[3] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://www.youtube.com/shorts/short2");
                assert_eq!(result.title, "Short Two");
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://i.ytimg.com/vi/short2/hqdefault.jpg")
                );
                assert_eq!(
                    result.metadata.get("views").map(String::as_str),
                    Some("99回視聴")
                );
                assert_eq!(
                    result.metadata.get("published").map(String::as_str),
                    Some("1 日前")
                );
            }
            _ => panic!("expected a short result"),
        }
    }

    #[test]
    fn parses_continuation_items_and_next_token() {
        let (items, token) = parse_continuation_body(CONTINUATION_FIXTURE);
        assert_eq!(items.len(), 2);
        assert_eq!(token.as_deref(), Some("TOKEN_2"));
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://www.youtube.com/watch?v=p2vid");
                assert_eq!(result.title, "Page Two");
                assert_eq!(result.author.as_deref(), Some("Second Channel"));
                assert_eq!(
                    result.metadata.get("length").map(String::as_str),
                    Some("1:00")
                );
            }
            _ => panic!("expected a video result"),
        }
        match &items[1] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://www.youtube.com/shorts/p2short");
                assert_eq!(result.title, "Page Two Short");
                assert_eq!(
                    result.metadata.get("short").map(String::as_str),
                    Some("true")
                );
            }
            _ => panic!("expected a short result"),
        }
    }

    #[test]
    fn malformed_or_missing_json_is_empty() {
        assert!(
            parse_page1_html("<html><body>no data</body></html>")
                .items
                .is_empty()
        );
        let malformed = r#"<script>var ytInitialData = {not valid json};</script>"#;
        assert!(parse_page1_html(malformed).items.is_empty());
        let wrong_path = r#"<script>var ytInitialData = {"contents":{}};</script>"#;
        assert!(parse_page1_html(wrong_path).items.is_empty());
        let (items, token) = parse_continuation_body("{not valid json");
        assert!(items.is_empty());
        assert!(token.is_none());
    }

    #[test]
    fn maps_status_and_content_type_errors() {
        assert!(matches!(
            status_error("search", 429),
            Some(EngineError::TooManyRequests)
        ));
        assert!(matches!(
            status_error("continuation", 429),
            Some(EngineError::TooManyRequests)
        ));
        assert!(matches!(
            status_error("search", 403),
            Some(EngineError::AccessDenied)
        ));
        assert!(matches!(
            status_error("continuation", 403),
            Some(EngineError::AccessDenied)
        ));
        assert!(matches!(
            status_error("search", 500),
            Some(EngineError::Message(_))
        ));
        assert!(status_error("search", 200).is_none());
        assert!(check_html_content_type(Some("text/html; charset=utf-8")).is_ok());
        assert!(matches!(
            check_html_content_type(Some("application/json")),
            Err(EngineError::Parse(_))
        ));
    }

    #[test]
    fn offline_stubs_and_request_shape() {
        let engine = engine();
        assert!(engine.is_offline());
        assert!(matches!(
            engine.build_request(&query("x"), 1),
            Err(EngineError::Message(_))
        ));
        let response = EngineResponse::new(200, BASE_URL, FIXTURE.as_bytes().to_vec());
        assert!(engine.parse(&response, &query("x")).unwrap().is_empty());
        let request = EngineRequest::get("https://example.com").header("Accept", "text/html");
        assert_eq!(request.method, Method::Get);
    }
}
