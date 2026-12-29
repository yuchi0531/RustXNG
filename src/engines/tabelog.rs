// SPDX-License-Identifier: AGPL-3.0-or-later
//! 食べログ (Tabelog) restaurant search engine (no upstream searx equivalent).
// engine-id: tabelog
//!
//! The legacy keyword URL (`/rstLst/?vs=1&sa=&sk=<query>`) ignores `sk` and
//! returns a fixed default listing. The site's header form instead posts to
//! `/rst/rstsearch/?LstKind=1&voluntary_search=1&lid=top_navi1&sa=&sk=<query>`,
//! which 302-redirects (sometimes through two hops) to a genre-classified
//! `/rstLst/...` listing with 20 restaurant cards per page.
//!
//! The redirect drops `page` parameters, so paging cannot go through
//! `/rst/rstsearch/`. The redirected final URL does honour `&page=N` (1-based);
//! `parse()` remembers it per query text and later pages append `page=N` to
//! it. If a later page is requested before any redirect was seen (a cold
//! page-2 request), the request falls back to the listing's free-word
//! parameter `sw` (`/rstLst/?sk=<query>&sw=<query>&page=N`), which also honours
//! the query and paging. A query with no matches renders `div.rstlist-notfound`
//! with no cards; that page yields zero results instead of the default
//! listing.
//!
//! The search result page is server-rendered HTML with 20 restaurant cards per
//! page in `div.list-rst`. Each card links to the restaurant page, carries a
//! rating, review count, save count, area/genre and lunch/dinner budget ranges,
//! and lazy-loads its thumbnail through `data-original` / `data-lazy`.
//!
//! Automated access and the terms of use have not been reviewed for this
//! adapter. The shipped settings entry is disabled (see docs/PROVIDERS.md).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general"],
    shortcut: "tbl",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 10.0,
};

const BASE_URL: &str = "https://tabelog.com";
const SEARCH_PATH: &str = "/rst/rstsearch/";
const RESULTS_SELECTOR: &str = "div.list-rst";
const NOT_FOUND_SELECTOR: &str = "div.rstlist-notfound";
const MAX_CACHED_QUERIES: usize = 256;

/// 食べログ (Tabelog), a Japanese restaurant search site.
pub struct Tabelog {
    meta: EngineMeta,
    /// Redirect target of `/rst/rstsearch/` per query text, so later pages can
    /// append `&page=N` to the genre-classified listing URL.
    final_urls: Mutex<HashMap<String, String>>,
}

impl Tabelog {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            final_urls: Mutex::new(HashMap::new()),
        }))
    }

    fn cached_final_url(&self, query: &str) -> Option<String> {
        self.final_urls.lock().ok()?.get(query).cloned()
    }

    fn remember_final_url(&self, query: &str, final_url: &str) {
        if !final_url.contains("/rstLst/") {
            return;
        }
        if let Ok(mut guard) = self.final_urls.lock() {
            if guard.len() >= MAX_CACHED_QUERIES && !guard.contains_key(query) {
                guard.clear();
            }
            guard.insert(query.to_string(), final_url.to_string());
        }
    }
}

/// Append or replace the 1-based `page` query parameter on a listing URL.
fn with_page(url: &str, page: u32) -> String {
    let mut base = url.to_string();
    if let Some((path, query)) = base.clone().split_once('?') {
        let kept: Vec<&str> = query
            .split('&')
            .filter(|pair| !pair.starts_with("page="))
            .collect();
        base = if kept.is_empty() {
            path.to_string()
        } else {
            format!("{path}?{}", kept.join("&"))
        };
    }
    if page > 1 {
        let separator = if base.contains('?') { '&' } else { '?' };
        base.push_str(&format!("{separator}page={page}"));
    }
    base
}

fn resolve_url(raw: &str) -> String {
    absolute_url(raw, &format!("{BASE_URL}/")).unwrap_or_default()
}

/// The lunch/dinner budget ranges shown in the card's info list.
fn budget_of(element: scraper::ElementRef<'_>) -> String {
    let mut parts = Vec::new();
    for item in children(element, "ul.list-rst__info li.c-rating-v3") {
        let Some(label) = attr_of(item, "i", "aria-label") else {
            continue;
        };
        let Some(value) = text_of(item, "span.c-rating-v3__val") else {
            continue;
        };
        match label.as_str() {
            "夜の予算" => parts.push(format!("夜 {value}")),
            "昼の予算" => parts.push(format!("昼 {value}")),
            _ => {}
        }
    }
    parts.join(" / ")
}

impl Engine for Tabelog {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let page = pageno.max(1);
        let text = query.query_text();
        let url = if page == 1 {
            let pairs: Vec<(&str, String)> = vec![
                ("LstKind", "1".to_string()),
                ("voluntary_search", "1".to_string()),
                ("lid", "top_navi1".to_string()),
                ("sa", String::new()),
                ("sk", text.to_string()),
            ];
            format!("{BASE_URL}{SEARCH_PATH}?{}", query_string(&pairs))
        } else if let Some(final_url) = self.cached_final_url(&text) {
            with_page(&final_url, page)
        } else {
            let pairs: Vec<(&str, String)> = vec![
                ("sk", text.clone()),
                ("sw", text),
                ("page", page.to_string()),
            ];
            format!("{BASE_URL}/rstLst/?{}", query_string(&pairs))
        };
        Ok(EngineRequest::get(url)
            .header("Accept", "text/html,application/xhtml+xml")
            .header("Accept-Language", "ja-JP,ja;q=0.9"))
    }

    fn parse(
        &self,
        response: &EngineResponse,
        query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        match response.status {
            429 => return Err(EngineError::TooManyRequests),
            403 => return Err(EngineError::AccessDenied),
            _ => {}
        }
        if let Some(content_type) = response.header("content-type") {
            if !content_type.to_lowercase().contains("text/html") {
                return Err(EngineError::Parse(format!(
                    "tabelog: non-HTML response ({content_type})"
                )));
            }
        }
        self.remember_final_url(&query.query_text(), &response.final_url);
        let body = response.text();
        let html = parse_html(&body);
        if !select_elements(&html, NOT_FOUND_SELECTOR)?.is_empty() {
            return Ok(Vec::new());
        }
        let mut results = Vec::new();
        for element in select_elements(&html, RESULTS_SELECTOR)? {
            let title = text_of(element, "h3.list-rst__rst-name a.list-rst__rst-name-target")
                .or_else(|| text_of(element, "h3.list-rst__rst-name"))
                .unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let url = attr_of(
                element,
                "h3.list-rst__rst-name a.list-rst__rst-name-target",
                "href",
            )
            .or_else(|| attr(element, "data-detail-url"))
            .map(|raw| resolve_url(&raw))
            .unwrap_or_default();
            if url.is_empty() {
                continue;
            }
            let rating = text_of(element, "p.list-rst__rating-total span.c-rating__val")
                .or_else(|| text_of(element, "span.list-rst__rating-val"))
                .unwrap_or_default();
            let reviews = text_of(element, "em.list-rst__rvw-count-num").unwrap_or_default();
            let save_count = text_of(element, "span.list-rst__save-count-num").unwrap_or_default();
            let area_genre = text_of(element, "div.list-rst__area-genre").unwrap_or_default();
            let budget = budget_of(element);
            let snippet = text_of(element, "p.list-rst__pr-title")
                .or_else(|| text_of(element, "span.list-rst__author-rvw-txt"))
                .unwrap_or_default();

            let mut parts = Vec::new();
            if !area_genre.is_empty() {
                parts.push(area_genre.clone());
            }
            if !rating.is_empty() {
                parts.push(format!("評価 {rating}"));
            }
            if !reviews.is_empty() {
                parts.push(format!("口コミ {reviews}"));
            }
            if !budget.is_empty() {
                parts.push(budget.clone());
            }
            if !snippet.is_empty() {
                parts.push(snippet);
            }
            let mut builder = ResultBuilder::new(url, title)
                .content(parts.join(" | "))
                .metadata("rating", rating)
                .metadata("reviews", reviews)
                .metadata("save_count", save_count)
                .metadata("area_genre", area_genre)
                .metadata("budget", budget);
            if let Some(raw) = attr_of(element, "div.list-rst__photo-item--cover", "data-original")
                .or_else(|| attr_of(element, "img.js-thumbnail-img", "data-lazy"))
            {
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
    <html><body>
    <div class="list-rst" data-rst-id="13012345" data-detail-url="https://tabelog.com/tokyo/A1301/A130101/13012345/">
      <div class="list-rst__photo-item--cover" data-original="https://tblg.k-img.com/restaurant/images/Rvw/1.jpg"></div>
      <h3 class="list-rst__rst-name"><a class="list-rst__rst-name-target" href="https://tabelog.com/tokyo/A1301/A130101/13012345/">ラーメン 二郎 新宿</a></h3>
      <p class="list-rst__rating-total"><span class="c-rating__val">3.52</span></p>
      <em class="list-rst__rvw-count-num">123</em>
      <span class="list-rst__save-count-num">456</span>
      <div class="list-rst__area-genre">新宿 | ラーメン</div>
      <ul class="list-rst__info">
        <li class="c-rating-v3"><i aria-label="夜の予算"></i><span class="c-rating-v3__val">￥1,000～￥1,999</span></li>
        <li class="c-rating-v3"><i aria-label="昼の予算"></i><span class="c-rating-v3__val">￥1,000～￥1,999</span></li>
      </ul>
      <p class="list-rst__pr-title">濃厚豚骨</p>
    </div>
    <div class="list-rst">
      <h3 class="list-rst__rst-name"><a class="list-rst__rst-name-target" href="">名前なし</a></h3>
    </div>
    <div class="list-rst">
      <h3 class="list-rst__rst-name"><a class="list-rst__rst-name-target">URLなし</a></h3>
    </div>
    </body></html>"#;

    fn engine() -> Arc<Tabelog> {
        Tabelog::from_config(&EngineConfig::new(
            "tabelog",
            "tabelog",
            "tbl",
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
    fn builds_the_search_request_with_paging() {
        let engine = engine();
        let request = engine.build_request(&query("ラーメン 新宿"), 1).unwrap();
        assert_eq!(
            request.url,
            "https://tabelog.com/rst/rstsearch/?LstKind=1&voluntary_search=1&lid=top_navi1&sa=&sk=%E3%83%A9%E3%83%BC%E3%83%A1%E3%83%B3%20%E6%96%B0%E5%AE%BF"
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
        let request = engine.build_request(&query("ラーメン"), 2).unwrap();
        assert_eq!(
            request.url,
            "https://tabelog.com/rstLst/?sk=%E3%83%A9%E3%83%BC%E3%83%A1%E3%83%B3&sw=%E3%83%A9%E3%83%BC%E3%83%A1%E3%83%B3&page=2"
        );
    }

    #[test]
    fn paging_appends_the_page_to_the_redirected_url() {
        let engine = engine();
        let final_url = "https://tabelog.com/rstLst/ramen/?vs=1&sk=ramen&lid=top_navi1&cat_sk=%E3%83%A9%E3%83%BC%E3%83%A1%E3%83%B3";
        let response = EngineResponse::new(200, final_url, FIXTURE.as_bytes().to_vec());
        engine.parse(&response, &query("ラーメン")).unwrap();
        let request = engine.build_request(&query("ラーメン"), 2).unwrap();
        assert_eq!(request.url, format!("{final_url}&page=2"));

        let page_two = EngineResponse::new(
            200,
            format!("{final_url}&page=2"),
            FIXTURE.as_bytes().to_vec(),
        );
        engine.parse(&page_two, &query("ラーメン")).unwrap();
        let request = engine.build_request(&query("ラーメン"), 3).unwrap();
        assert_eq!(request.url, format!("{final_url}&page=3"));
    }

    #[test]
    fn parses_cards_metadata_and_thumbnail() {
        let items = parse(FIXTURE);
        assert_eq!(items.len(), 1);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(
                    result.url,
                    "https://tabelog.com/tokyo/A1301/A130101/13012345/"
                );
                assert_eq!(result.title, "ラーメン 二郎 新宿");
                assert_eq!(
                    result.content,
                    "新宿 | ラーメン | 評価 3.52 | 口コミ 123 | 夜 ￥1,000～￥1,999 / 昼 ￥1,000～￥1,999 | 濃厚豚骨"
                );
                assert_eq!(
                    result.metadata.get("rating").map(String::as_str),
                    Some("3.52")
                );
                assert_eq!(
                    result.metadata.get("reviews").map(String::as_str),
                    Some("123")
                );
                assert_eq!(
                    result.metadata.get("save_count").map(String::as_str),
                    Some("456")
                );
                assert_eq!(
                    result.metadata.get("area_genre").map(String::as_str),
                    Some("新宿 | ラーメン")
                );
                assert_eq!(
                    result.metadata.get("budget").map(String::as_str),
                    Some("夜 ￥1,000～￥1,999 / 昼 ￥1,000～￥1,999")
                );
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://tblg.k-img.com/restaurant/images/Rvw/1.jpg")
                );
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn falls_back_to_lazy_image_and_detail_url() {
        let fixture = r#"
        <div class="list-rst" data-detail-url="/tokyo/A1301/A130101/1/">
          <img class="js-thumbnail-img" data-lazy="https://tblg.k-img.com/restaurant/images/Rvw/2.jpg">
          <h3 class="list-rst__rst-name">店名</h3>
        </div>"#;
        let items = parse(fixture);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://tabelog.com/tokyo/A1301/A130101/1/");
                assert_eq!(result.title, "店名");
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://tblg.k-img.com/restaurant/images/Rvw/2.jpg")
                );
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn no_results_page_returns_no_items() {
        let fixture = r#"
        <html><body>
        <div class="rstlist-notfound">
          <p class="rstlist-notfound__subject">ご指定の条件に該当するお店は見つかりませんでした。</p>
        </div>
        <div class="list-rst">
          <h3 class="list-rst__rst-name"><a class="list-rst__rst-name-target" href="https://tabelog.com/tokyo/A1301/A130101/1/">おすすめ</a></h3>
        </div>
        </body></html>"#;
        assert!(parse(fixture).is_empty());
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
