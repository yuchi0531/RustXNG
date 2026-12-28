// SPDX-License-Identifier: AGPL-3.0-or-later
//! Rakuten Ichiba engine (no upstream searx equivalent).
// engine-id: rakuten
//!
//! The desktop search page serves 45 item cards per page in
//! `div.searchresultitem`. Paging is 1-based: `?p=1` is the same page as the
//! bare URL. Each card carries its price in `data-track-price` as an integer,
//! the item URL in `h2 a[data-link="item"]` (the same shop item URL the frima
//! cross-marketplace feed returns), the title in `h2`, the merchant name in
//! `.merchant a._ellipsis`, and the image in `img`.
//!
//! The request does not override the User-Agent: the network layer's honest
//! RustXNG UA gets HTTP 200. An iPhone Safari UA is rejected with HTTP 403 by
//! the mobile page's Akamai front end. The desktop host can take ~5 seconds,
//! which stays within the 8 second timeout.
//!
//! The same page also embeds an `application/ld+json` `ItemList` with the
//! first 10 items (`offers.price` as integers, plus `aggregateRating`);
//! reserved as a future fallback — the CSS cards cover all 45, so it is unused.
//!
//! URLs go through the shared `normalise_url` (see `crate::engine::util`),
//! which frima uses too, so an item found here and in frima dedups to one
//! result at the aggregation layer.
//!
//! The entry ships disabled; see docs/PROVIDERS.md for the review state.

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["shopping"],
    shortcut: "rkt",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    // A search page is a large HTML document and the host answers slowly.
    timeout: 8.0,
};

const BASE_URL: &str = "https://search.rakuten.co.jp";

/// One item card on the desktop search page.
const RESULTS_SELECTOR: &str = "div.searchresultitem";

/// 楽天市場 (Rakuten Ichiba).
pub struct Rakuten {
    meta: EngineMeta,
}

impl Rakuten {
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

impl Engine for Rakuten {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        // Paging is 1-based on this host: ?p=1 is page 1.
        let page = pageno.max(1);
        let pairs: Vec<(&str, String)> = vec![("p", page.to_string())];
        Ok(EngineRequest::get(format!(
            "{}/search/mall/{}/?{}",
            self.base_url(),
            encode(&query.query_text()),
            query_string(&pairs)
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
                    "rakuten: non-HTML response ({content_type})"
                )));
            }
        }
        let body = response.text();
        let html = parse_html(&body);
        let mut results = Vec::new();
        for element in select_elements(&html, RESULTS_SELECTOR)? {
            let Some(href) = attr_of(element, "a[data-link='item']", "href")
                .or_else(|| attr_of(element, "a[href*='item.rakuten.co.jp']", "href"))
            else {
                continue;
            };
            let url = normalise_url(&href);
            if url.is_empty() {
                continue;
            }
            let title = text_of(element, "h2").unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let Some(price) = attr(element, "data-track-price")
                .and_then(|value| value.trim().parse::<i64>().ok())
            else {
                continue;
            };
            let shop = text_of(element, ".merchant a._ellipsis")
                .or_else(|| text_of(element, ".merchant"))
                .unwrap_or_default();
            let mut content = vec![yen(price)];
            if !shop.is_empty() {
                content.push(shop.clone());
            }
            let mut builder = ResultBuilder::new(url, title)
                .content(content.join(" | "))
                .metadata("price", yen(price))
                .metadata("shop", shop)
                .metadata("platform", "rakuten");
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

    /// Trimmed from the live desktop page: two `div.searchresultitem` cards,
    /// one with a merchant and one without, plus a card with no price (must be
    /// skipped).
    const FIXTURE: &str = r#"
    <html><body>
    <div class="dui-card searchresultitem title-control-wrapper--1rzvX" data-track-price="1350">
      <div class="image-wrapper--3eWn3"><a href="https://item.rakuten.co.jp/logicool/m220gr/" class="image-link-wrapper--3XCNg"><img src="https://tshop.r10s.jp/logicool/cabinet/expl/mice/m220gr/m220gr_s_.jpg?fitin=275:275" alt=""></a></div>
      <div class="title--2KRhr"><h2><a data-link="item" href="https://item.rakuten.co.jp/logicool/m220gr/">ロジクール M220 静音ワイヤレスマウス</a></h2></div>
      <div class="content merchant _ellipsis"><i class="dui-icon"></i> <a class="_ellipsis" href="https://www.rakuten.co.jp/logicool/">ロジクール 公式ストア</a></div>
    </div>
    <div class="dui-card searchresultitem title-control-wrapper--1rzvX" data-track-price="2480">
      <div class="image-wrapper--3eWn3"><a href="https://item.rakuten.co.jp/example/mouse-1/?rafcid=wsc_i_is_784c4adf" class="image-link-wrapper--3XCNg"><img src="https://tshop.r10s.jp/example/cabinet/mouse-1.jpg" alt=""></a></div>
      <div class="title--2KRhr"><h2><a data-link="item" href="https://item.rakuten.co.jp/example/mouse-1/?rafcid=wsc_i_is_784c4adf">ワイヤレスマウス 静音 5ボタン</a></h2></div>
    </div>
    <div class="dui-card searchresultitem title-control-wrapper--1rzvX">
      <div class="title--2KRhr"><h2><a data-link="item" href="https://item.rakuten.co.jp/example/noprice/">価格なし商品</a></h2></div>
    </div>
    </body></html>"#;

    fn engine() -> Arc<Rakuten> {
        Rakuten::from_config(&EngineConfig::new(
            "rakuten",
            "rakuten",
            "rkt",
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
    fn builds_the_search_request_with_one_based_paging() {
        let engine = engine();
        let request = engine
            .build_request(&query("ワイヤレス マウス"), 1)
            .unwrap();
        assert_eq!(
            request.url,
            "https://search.rakuten.co.jp/search/mall/%E3%83%AF%E3%82%A4%E3%83%A4%E3%83%AC%E3%82%B9%20%E3%83%9E%E3%82%A6%E3%82%B9/?p=1"
        );
        assert_eq!(
            request
                .headers
                .get("accept")
                .map(|value| value.to_str().unwrap()),
            Some("text/html,application/xhtml+xml")
        );
        assert!(
            request.headers.get("user-agent").is_none(),
            "the network layer's honest UA must be used"
        );
        let request = engine.build_request(&query("マウス"), 2).unwrap();
        assert_eq!(
            request.url,
            "https://search.rakuten.co.jp/search/mall/%E3%83%9E%E3%82%A6%E3%82%B9/?p=2"
        );
    }

    #[test]
    fn parses_cards_price_shop_and_thumbnail() {
        let items = parse(FIXTURE);
        // The priceless card is dropped.
        assert_eq!(items.len(), 2);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://item.rakuten.co.jp/logicool/m220gr/");
                assert_eq!(result.title, "ロジクール M220 静音ワイヤレスマウス");
                assert_eq!(
                    result.metadata.get("price").map(String::as_str),
                    Some("￥1,350")
                );
                assert_eq!(
                    result.metadata.get("shop").map(String::as_str),
                    Some("ロジクール 公式ストア")
                );
                assert_eq!(
                    result.metadata.get("platform").map(String::as_str),
                    Some("rakuten")
                );
                assert_eq!(result.content, "￥1,350 | ロジクール 公式ストア");
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some(
                        "https://tshop.r10s.jp/logicool/cabinet/expl/mice/m220gr/m220gr_s_.jpg?fitin=275:275"
                    )
                );
            }
            _ => panic!("expected a result"),
        }
        match &items[1] {
            EngineItem::Result(result) => {
                // The frima-style affiliate parameter is gone.
                assert_eq!(result.url, "https://item.rakuten.co.jp/example/mouse-1/");
                // No merchant in the card: no empty shop metadata.
                assert!(!result.metadata.contains_key("shop"));
                assert_eq!(result.content, "￥2,480");
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn urls_dedup_with_the_frima_forms() {
        // frima returns the same shop item URL carrying its affiliate id, and
        // normalises it with the shared `normalise_url` before returning.
        // `dedup_key` itself does not strip `rafcid`, so the match depends on
        // both engines normalising first.
        let frima_url =
            normalise_url("https://item.rakuten.co.jp/logicool/m220gr/?rafcid=wsc_i_is_784c4adf");
        let items = parse(FIXTURE);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(dedup_key(&result.url), dedup_key(&frima_url));
                assert_eq!(
                    dedup_key(&result.url),
                    dedup_key("https://item.rakuten.co.jp/logicool/m220gr/")
                );
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn drops_non_http_and_empty_title_cards() {
        let fixture = r#"
        <html><body>
        <div class="searchresultitem" data-track-price="100">
          <h2><a data-link="item" href="/relative/path">相対URL商品</a></h2>
        </div>
        <div class="searchresultitem" data-track-price="100">
          <h2><a data-link="item" href="https://item.rakuten.co.jp/example/x/"></a></h2>
        </div>
        </body></html>"#;
        assert!(parse(fixture).is_empty());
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
}
