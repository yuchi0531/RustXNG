// SPDX-License-Identifier: AGPL-3.0-or-later
//! Retty restaurant search engine (no upstream searx equivalent).
// engine-id: retty
//!
//! The search result page is a Nuxt SSR HTML document with 30 restaurant cards
//! per page in `li.restaurant-item` (nested `<li>` elements exist inside image
//! markup, so the class-qualified selector is required). The keyword goes in
//! `free_word_category=`; `keyword=` returns nothing without an area. Paging is
//! 1-based through `?page=N`.
//!
//! Retty's Nuxt pages are large (8–12.4 MiB for common Japanese keywords), so
//! the engine body limit in `network` is 16 MiB.
//!
//! Automated access and the terms of use have not been reviewed for this
//! adapter. The shipped settings entry is disabled (see docs/PROVIDERS.md).

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general"],
    shortcut: "rty",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 15.0,
};

const BASE_URL: &str = "https://retty.me";
const RESULTS_SELECTOR: &str = "li.restaurant-item";

/// Retty, a Japanese restaurant discovery site.
pub struct Retty {
    meta: EngineMeta,
}

impl Retty {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

fn resolve_url(raw: &str) -> String {
    absolute_url(raw, &format!("{BASE_URL}/")).unwrap_or_default()
}

/// The lunch/dinner budget ranges from the card's budget list.
fn budgets_of(element: scraper::ElementRef<'_>) -> String {
    let mut parts = Vec::new();
    for item in children(element, "dl.budget-list .budget-list__item") {
        let Some(label) = attr_of(item, "dt img", "alt") else {
            continue;
        };
        let Some(value) = text_of(item, "dd.useful-info-list__description") else {
            continue;
        };
        if label.is_empty() || value.is_empty() {
            continue;
        }
        parts.push(format!("{label} {value}"));
    }
    parts.join(" / ")
}

impl Engine for Retty {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let page = pageno.max(1);
        let pairs: Vec<(&str, String)> = vec![
            ("free_word_category", query.query_text()),
            ("page", page.to_string()),
        ];
        Ok(EngineRequest::get(format!(
            "{BASE_URL}/restaurant-search/search-result/?{}",
            query_string(&pairs)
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
                    "retty: non-HTML response ({content_type})"
                )));
            }
        }
        let body = response.text();
        let html = parse_html(&body);
        let mut results = Vec::new();
        for element in select_elements(&html, RESULTS_SELECTOR)? {
            let title = text_of(element, "h2.cassette-summary__title").unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let url = attr_of(element, "a.cassette", "href")
                .map(|raw| resolve_url(&raw))
                .unwrap_or_default();
            if url.is_empty() {
                continue;
            }
            let numerator = text_of(element, "span.match-score-numerator").unwrap_or_default();
            let denominator = text_of(element, "span.match-score-denominator").unwrap_or_default();
            let match_score = if numerator.is_empty() {
                String::new()
            } else if denominator.is_empty() {
                numerator.clone()
            } else if denominator.starts_with('/') {
                format!("{numerator}{denominator}")
            } else {
                format!("{numerator}/{denominator}")
            };
            let reviews =
                attr_of(element, "div.cassette-summary", "report-count-text").unwrap_or_default();
            let wannago =
                attr_of(element, "div.cassette-summary", "wannago-count-text").unwrap_or_default();
            let area_genre = text_of(element, "p.cassette-summary__list").unwrap_or_default();
            let budget = budgets_of(element);
            let snippet = text_of(element, ".report")
                .or_else(|| text_of(element, ".cassette-description__body"))
                .unwrap_or_default();
            let mut parts = Vec::new();
            if !area_genre.is_empty() {
                parts.push(area_genre.clone());
            }
            if !match_score.is_empty() {
                parts.push(format!("マッチスコア {match_score}"));
            }
            if !reviews.is_empty() {
                parts.push(format!("口コミ {reviews}"));
            }
            if !wannago.is_empty() {
                parts.push(format!("行きたい {wannago}"));
            }
            if !budget.is_empty() {
                parts.push(budget.clone());
            }
            if !snippet.is_empty() {
                parts.push(snippet);
            }
            let mut builder = ResultBuilder::new(url, title)
                .content(parts.join(" | "))
                .metadata("match_score", match_score)
                .metadata("reviews", reviews)
                .metadata("wannago", wannago)
                .metadata("area_genre", area_genre)
                .metadata("budget", budget);
            if let Some(raw) = attr_of(element, "img.image__image", "src") {
                let thumbnail = resolve_url(&raw);
                if !thumbnail.is_empty() {
                    builder = builder.thumbnail(thumbnail);
                }
            }
            results.push(builder.build());
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"
    <html><body><ul>
    <li class="restaurant-item">
      <div class="cassette">
        <a class="cassette" href="/area/PRE13/ARE13/SUB1303/100001310940/">
          <div class="image"><img class="image__image" src="https://img.retty.me/1.jpg"><ul><li>nested</li></ul></div>
        </a>
        <div class="cassette-summary" report-count-text="123件" wannago-count-text="45件">
          <h2 class="cassette-summary__title">麺処 ほん田</h2>
          <p class="cassette-summary__list">東京都 | ラーメン</p>
          <span class="match-score-numerator">85</span><span class="match-score-denominator">/100</span>
          <dl class="budget-list">
            <div class="budget-list__item"><dt><img alt="ディナー"></dt><dd class="useful-info-list__description">￥1,000～￥1,999</dd></div>
            <div class="budget-list__item"><dt><img alt="ランチ"></dt><dd class="useful-info-list__description">￥1,000～￥1,999</dd></div>
          </dl>
          <p class="cassette-description__body">行列のできる人気店</p>
        </div>
      </div>
    </li>
    <li class="restaurant-item">
      <div class="cassette-summary"><h2 class="cassette-summary__title"></h2></div>
      <a class="cassette" href="/area/PRE13/ARE13/SUB1303/2/"></a>
    </li>
    <li class="restaurant-item">
      <div class="cassette-summary"><h2 class="cassette-summary__title">URLなし</h2></div>
    </li>
    </ul></body></html>"#;

    fn engine() -> Arc<Retty> {
        Retty::from_config(&EngineConfig::new("retty", "retty", "rty", &["general"])).unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &crate::engine::EngineRegistry::default(), &[])
    }

    fn parse(fixture: &str) -> Vec<EngineItem> {
        let response = EngineResponse::new(200, BASE_URL, fixture.as_bytes().to_vec());
        engine().parse(&response, &query("ラーメン")).unwrap()
    }

    #[test]
    fn builds_the_search_request_with_paging() {
        let engine = engine();
        let request = engine.build_request(&query("渋谷 ラーメン"), 1).unwrap();
        assert_eq!(
            request.url,
            "https://retty.me/restaurant-search/search-result/?free_word_category=%E6%B8%8B%E8%B0%B7%20%E3%83%A9%E3%83%BC%E3%83%A1%E3%83%B3&page=1"
        );
        assert_eq!(
            request
                .headers
                .get("accept")
                .map(|value| value.to_str().unwrap()),
            Some("text/html,application/xhtml+xml")
        );
        let request = engine.build_request(&query("ラーメン"), 2).unwrap();
        assert!(request.url.ends_with("&page=2"));
    }

    #[test]
    fn parses_cards_match_score_budgets_and_thumbnail() {
        let items = parse(FIXTURE);
        assert_eq!(items.len(), 1);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(
                    result.url,
                    "https://retty.me/area/PRE13/ARE13/SUB1303/100001310940/"
                );
                assert_eq!(result.title, "麺処 ほん田");
                assert_eq!(
                    result.content,
                    "東京都 | ラーメン | マッチスコア 85/100 | 口コミ 123件 | 行きたい 45件 | ディナー ￥1,000～￥1,999 / ランチ ￥1,000～￥1,999 | 行列のできる人気店"
                );
                assert_eq!(
                    result.metadata.get("match_score").map(String::as_str),
                    Some("85/100")
                );
                assert_eq!(
                    result.metadata.get("reviews").map(String::as_str),
                    Some("123件")
                );
                assert_eq!(
                    result.metadata.get("wannago").map(String::as_str),
                    Some("45件")
                );
                assert_eq!(
                    result.metadata.get("area_genre").map(String::as_str),
                    Some("東京都 | ラーメン")
                );
                assert_eq!(
                    result.metadata.get("budget").map(String::as_str),
                    Some("ディナー ￥1,000～￥1,999 / ランチ ￥1,000～￥1,999")
                );
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://img.retty.me/1.jpg")
                );
            }
            _ => panic!("expected a result"),
        }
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
