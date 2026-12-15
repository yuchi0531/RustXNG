// SPDX-License-Identifier: AGPL-3.0-or-later
//! Yahoo! Shopping engine (no upstream searx equivalent).
// engine-id: yahoo_shopping
//!
//! The search page is server-rendered HTML (not the `__NEXT_DATA__` JSON:
//! its `searchResults.items` slot structure does not expose exact-match
//! filtering or reliable paging). Paging is 0-based in the path — `/0/` is
//! page 1 and the next page appends `/{offset}/2/`. Result cards are
//! `div.SearchResult_SearchResultItem__<hash>`; only the card-level class is
//! accepted (nested elements such as
//! `SearchResult_SearchResultItem__contents__<hash>` also contain the prefix
//! but are not cards). Inside a card, the image link `a` points at the store
//! product page (`https://store.shopping.yahoo.co.jp/<shop>/<id>.html` — the
//! same shape the frima cross-marketplace feed returns), the title is
//! `span[class*="ItemTitle_SearchResultItemTitle"]` and the price is
//! `span[class*="ItemPrice_ItemPrice"]` (a number string, sometimes with
//! thousands separators and a `円` suffix).
//!
//! URLs go through the shared `normalise_url` (see `crate::engine::util`),
//! which frima uses too, so an item found here and in frima dedups to one
//! result at the aggregation layer. Extracted results are also deduplicated by
//! normalised URL within the page.
//!
//! The entry ships disabled; see docs/PROVIDERS.md for the review state.

use std::collections::HashSet;
use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["shopping"],
    shortcut: "yshp",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    // A search page is a large HTML document and the host answers slowly.
    timeout: 8.0,
};

const BASE_URL: &str = "https://shopping.yahoo.co.jp";

/// Prefix of a card-level CSS Modules class. Nested elements reuse the prefix
/// with another `__segment__hash` suffix (for example
/// `SearchResult_SearchResultItem__contents__WO5EH`), so the filter below
/// rejects any token with a second `__`.
const CARD_CLASS_PREFIX: &str = "SearchResult_SearchResultItem__";

/// One result card; the hashed CSS Modules suffix changes per deployment.
const RESULTS_SELECTOR: &str = "div[class*=\"SearchResultItem\"]";

/// Whether this element is a top-level result card rather than one of its
/// nested `SearchResultItem__segment__hash` descendants.
fn is_result_card(element: scraper::ElementRef<'_>) -> bool {
    element
        .value()
        .attr("class")
        .map(|classes| {
            classes.split_whitespace().any(|token| {
                token
                    .strip_prefix(CARD_CLASS_PREFIX)
                    .is_some_and(|suffix| !suffix.contains("__"))
            })
        })
        .unwrap_or(false)
}

/// Yahoo!ショッピング (Yahoo! Shopping).
pub struct YahooShopping {
    meta: EngineMeta,
}

impl YahooShopping {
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

/// The price of a card: the whole span is one number such as `1,230` or
/// `1,230円` (通貨記号 `￥` and whitespace around it are tolerated). Anything
/// else — a review score, a point count — is not a price and yields nothing,
/// rather than the digits found inside it.
fn extract_price(text: &str) -> Option<i64> {
    let trimmed = text.trim_matches(|character: char| {
        character == '￥' || character == '¥' || character.is_whitespace()
    });
    let text = trimmed
        .strip_suffix('円')
        .unwrap_or(trimmed)
        .trim_matches(char::is_whitespace);
    let digits = text;
    let mut groups = digits.split(',');
    let first = groups.next()?;
    if first.is_empty() || !first.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    for group in groups {
        if group.len() != 3 || !group.chars().all(|character| character.is_ascii_digit()) {
            return None;
        }
    }
    digits.replace(',', "").parse::<i64>().ok()
}

impl Engine for YahooShopping {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        // Paging is 0-based in the path: /0/ is page 1.
        let page = pageno.saturating_sub(1);
        Ok(EngineRequest::get(format!(
            "{}/search/{}/{page}/",
            self.base_url(),
            encode(&query.query_text())
        ))
        .header("Accept", "text/html,application/xhtml+xml"))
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
                    "yahoo_shopping: non-HTML response ({content_type})"
                )));
            }
        }
        let body = response.text();
        let html = parse_html(&body);
        let mut results = Vec::new();
        let mut seen = HashSet::new();
        for element in select_elements(&html, RESULTS_SELECTOR)? {
            if !is_result_card(element) {
                continue;
            }
            let Some(href) = attr_of(element, "a[href*=\"store.shopping.yahoo.co.jp\"]", "href")
            else {
                continue;
            };
            let url = normalise_url(&href);
            if url.is_empty() {
                continue;
            }
            if !seen.insert(url.clone()) {
                continue;
            }
            let title = text_of(element, "span[class*=\"ItemTitle_SearchResultItemTitle\"]")
                .unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let Some(price) = text_of(element, "span[class*=\"ItemPrice_ItemPrice\"]")
                .and_then(|value| extract_price(&value))
            else {
                continue;
            };
            let mut builder = ResultBuilder::new(url, title)
                .content(yen(price))
                .metadata("price", yen(price))
                .metadata("platform", "yahoo_shop");
            if let Some(thumbnail) = attr_of(element, "img", "src") {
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
    use crate::results::dedup_key;

    /// Trimmed from the live page: two cards with hashed CSS Modules classes,
    /// one with a `円` suffix on the price, plus a card with no price (must
    /// be skipped).
    const FIXTURE: &str = r#"
    <html><body><div class="SearchResult_SearchResultItem__abc123">
      <a href="https://store.shopping.yahoo.co.jp/logicool/m185cga.html">
        <img src="https://shopping.yahoo.co.jp/img/logicool/m185cga.jpg" alt="">
      </a>
      <div class="SearchResult_SearchResultItem__contents__WO5EH">
        <a href="https://store.shopping.yahoo.co.jp/logicool/m185cga.html?sc_i=1-2-img">
          <img src="https://shopping.yahoo.co.jp/img/logicool/m185cga.jpg" alt="">
        </a>
        <span class="ItemTitle_SearchResultItemTitle__def456">ロジクール ワイヤレスマウス M185CG</span>
        <span class="ItemPrice_ItemPrice__ghi789">1,230</span>
      </div>
    </div>
    <div class="SearchResult_SearchResultItem__xyz000">
      <a href="https://store.shopping.yahoo.co.jp/example/mouse-2.html">
        <img src="https://shopping.yahoo.co.jp/img/example/mouse-2.jpg" alt="">
      </a>
      <span class="ItemTitle_SearchResultItemTitle__xyz111">ワイヤレスマウス 静音 5ボタン</span>
      <span class="ItemPrice_ItemPrice__xyz222">2,480円</span>
    </div>
    <div class="SearchResult_SearchResultItem__noprice">
      <a href="https://store.shopping.yahoo.co.jp/example/noprice.html">
        <img src="https://shopping.yahoo.co.jp/img/example/noprice.jpg" alt="">
      </a>
      <span class="ItemTitle_SearchResultItemTitle__noprice">価格なし商品</span>
    </div>
    </body></html>"#;

    fn engine() -> Arc<YahooShopping> {
        YahooShopping::from_config(&EngineConfig::new(
            "yahoo_shopping",
            "yahoo_shopping",
            "yshp",
            &["shopping"],
        ))
        .unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &crate::engine::EngineRegistry::default(), &[])
    }

    fn parse(fixture: &str) -> Vec<EngineItem> {
        let response = EngineResponse::new(200, BASE_URL, fixture.as_bytes().to_vec());
        engine().parse(&response, &query("マウス")).unwrap()
    }

    #[test]
    fn builds_the_search_request_with_zero_based_paging() {
        let engine = engine();
        let request = engine
            .build_request(&query("ワイヤレス マウス"), 1)
            .unwrap();
        assert_eq!(
            request.url,
            "https://shopping.yahoo.co.jp/search/%E3%83%AF%E3%82%A4%E3%83%A4%E3%83%AC%E3%82%B9%20%E3%83%9E%E3%82%A6%E3%82%B9/0/"
        );
        assert_eq!(
            request
                .headers
                .get("accept")
                .map(|value| value.to_str().unwrap()),
            Some("text/html,application/xhtml+xml")
        );
        let request = engine.build_request(&query("マウス"), 2).unwrap();
        assert_eq!(
            request.url,
            "https://shopping.yahoo.co.jp/search/%E3%83%9E%E3%82%A6%E3%82%B9/1/"
        );
    }

    #[test]
    fn parses_cards_price_and_thumbnail() {
        let items = parse(FIXTURE);
        // The nested contents div is not a card, so the first product is
        // extracted once; the priceless card is dropped.
        assert_eq!(items.len(), 2);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(
                    result.url,
                    "https://store.shopping.yahoo.co.jp/logicool/m185cga.html"
                );
                assert_eq!(result.title, "ロジクール ワイヤレスマウス M185CG");
                assert_eq!(
                    result.metadata.get("price").map(String::as_str),
                    Some("￥1,230")
                );
                assert_eq!(
                    result.metadata.get("platform").map(String::as_str),
                    Some("yahoo_shop")
                );
                assert_eq!(result.content, "￥1,230");
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://shopping.yahoo.co.jp/img/logicool/m185cga.jpg")
                );
                // No shop is presented by the card: no shop metadata.
                assert!(!result.metadata.contains_key("shop"));
            }
            _ => panic!("expected a result"),
        }
        match &items[1] {
            EngineItem::Result(result) => {
                // The 円 suffix does not corrupt the integer.
                assert_eq!(
                    result.metadata.get("price").map(String::as_str),
                    Some("￥2,480")
                );
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn only_a_whole_number_is_a_price() {
        assert_eq!(extract_price("1,230"), Some(1230));
        assert_eq!(extract_price("1,230円"), Some(1230));
        assert_eq!(extract_price("￥1,230"), Some(1230));
        assert_eq!(extract_price(" 1,230 円 "), Some(1230));
        assert_eq!(extract_price("980"), Some(980));
        // Review scores and point counts are not prices.
        assert_eq!(extract_price("4.5 (120件)"), None);
        assert_eq!(extract_price("1,230円 120ポイント"), None);
        assert_eq!(extract_price("120ポイント"), None);
        // Malformed grouping is rejected.
        assert_eq!(extract_price("1,23"), None);
        assert_eq!(extract_price(",230"), None);
        assert_eq!(extract_price("1,230,"), None);
        assert_eq!(extract_price(""), None);
        assert_eq!(extract_price("無料"), None);
    }

    #[test]
    fn a_non_price_span_does_not_become_a_bogus_price() {
        let fixture = r#"
        <html><body><div class="SearchResult_SearchResultItem__abc123">
          <a href="https://store.shopping.yahoo.co.jp/logicool/m185cga.html">
            <img src="https://shopping.yahoo.co.jp/img/logicool/m185cga.jpg" alt="">
          </a>
          <span class="ItemTitle_SearchResultItemTitle__def456">ワイヤレスマウス</span>
          <span class="ItemPrice_ItemPrice__ghi789">4.5 (120件) 120ポイント</span>
        </div></body></html>"#;
        assert!(parse(fixture).is_empty());
    }

    #[test]
    fn urls_dedup_with_the_frima_forms() {
        // frima returns the same store product URL, normalised with the
        // shared `normalise_url` before returning.
        let frima_url = normalise_url("https://store.shopping.yahoo.co.jp/logicool/m185cga.html");
        let items = parse(FIXTURE);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(dedup_key(&result.url), dedup_key(&frima_url));
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn drops_affiliate_parameters() {
        let fixture = r#"
        <html><body><div class="SearchResult_SearchResultItem__abc123">
          <a href="https://store.shopping.yahoo.co.jp/logicool/m185cga.html?tag=yahoo_ref=1">
            <img src="https://shopping.yahoo.co.jp/img/logicool/m185cga.jpg" alt="">
          </a>
          <span class="ItemTitle_SearchResultItemTitle__def456">ワイヤレスマウス</span>
          <span class="ItemPrice_ItemPrice__ghi789">1,230</span>
        </div></body></html>"#;
        let items = parse(fixture);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(
                    result.url,
                    "https://store.shopping.yahoo.co.jp/logicool/m185cga.html"
                );
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn drops_non_http_and_empty_title_cards() {
        let fixture = r#"
        <html><body>
        <div class="SearchResult_SearchResultItem__abc123">
          <a href="/relative/path"><img src="https://shopping.yahoo.co.jp/img/x.jpg" alt=""></a>
          <span class="ItemTitle_SearchResultItemTitle__def456">相対URL商品</span>
          <span class="ItemPrice_ItemPrice__ghi789">1,230</span>
        </div>
        <div class="SearchResult_SearchResultItem__def456">
          <a href="https://store.shopping.yahoo.co.jp/example/x.html"><img src="https://shopping.yahoo.co.jp/img/x.jpg" alt=""></a>
          <span class="ItemTitle_SearchResultItemTitle__ghi789"></span>
          <span class="ItemPrice_ItemPrice__abc123">1,230</span>
        </div>
        </body></html>"#;
        assert!(parse(fixture).is_empty());
    }

    #[test]
    fn deduplicates_cards_by_normalised_url() {
        let fixture = r#"
        <html><body>
        <div class="SearchResult_SearchResultItem__abc123">
          <a href="https://store.shopping.yahoo.co.jp/logicool/m185cga.html?sc_i=1-2-img">
            <img src="https://shopping.yahoo.co.jp/img/logicool/m185cga.jpg" alt="">
          </a>
          <span class="ItemTitle_SearchResultItemTitle__def456">ワイヤレスマウス</span>
          <span class="ItemPrice_ItemPrice__ghi789">1,230</span>
        </div>
        <div class="SearchResult_SearchResultItem__abc456">
          <a href="https://store.shopping.yahoo.co.jp/logicool/m185cga.html?sc_i=1-2-tit">
            <img src="https://shopping.yahoo.co.jp/img/logicool/m185cga.jpg" alt="">
          </a>
          <span class="ItemTitle_SearchResultItemTitle__def789">ワイヤレスマウス</span>
          <span class="ItemPrice_ItemPrice__ghi012">1,230</span>
        </div>
        </body></html>"#;
        assert_eq!(parse(fixture).len(), 1);
    }

    #[test]
    fn an_empty_page_is_not_an_error() {
        let fixture = r#"<html><body><p>見つかりませんでした</p></body></html>"#;
        assert!(parse(fixture).is_empty());
    }

    #[test]
    fn rate_limiting_is_reported() {
        let response = EngineResponse::new(429, BASE_URL, b"<html>429</html>".to_vec());
        assert!(matches!(
            engine().parse(&response, &query("マウス")),
            Err(EngineError::TooManyRequests)
        ));
    }

    #[test]
    fn access_denied_is_reported() {
        let response = EngineResponse::new(403, BASE_URL, b"<html>403</html>".to_vec());
        assert!(matches!(
            engine().parse(&response, &query("マウス")),
            Err(EngineError::AccessDenied)
        ));
    }

    #[test]
    fn a_non_html_answer_is_a_parse_error() {
        let mut response = EngineResponse::new(200, BASE_URL, b"{\"error\":1}".to_vec());
        response
            .headers
            .insert("content-type".to_string(), "application/json".to_string());
        assert!(matches!(
            engine().parse(&response, &query("マウス")),
            Err(EngineError::Parse(_))
        ));
    }

    #[test]
    fn price_extraction_tolerates_separators_and_units() {
        assert_eq!(extract_price("1,230"), Some(1230));
        assert_eq!(extract_price("2,480円"), Some(2480));
        // Only 円 and currency symbols are units; other trailing text is not
        // a price.
        assert_eq!(extract_price("12,345円（税込）"), None);
        assert_eq!(extract_price(""), None);
        assert_eq!(extract_price("円"), None);
    }
}
