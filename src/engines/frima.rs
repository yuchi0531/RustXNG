//! Frima-prize engine (no upstream searx equivalent).
// engine-id: frima
//!
//! フリプラ (frima-prize.com) searches nine Japanese marketplaces: Amazon,
//! 楽天, Yahoo!ショッピング, 価格.com, メルカリ, ヤフオク, ラクマ, ジモティー
//! and Yahoo!フリマ.
//!
//! The endpoint is the one the site's own front end calls
//! (`/price-compare/search-shop`), not a documented API, and it is not
//! paginated. The engine sends one request per shop (`shop=<key>`,
//! `search_index=All`, `keyword=<query>`) — the framework fetches the nine
//! requests concurrently and hands the responses to `parse_responses`. Each
//! response is a JSON object `{"shop": ..., "items": [...], "error": ...}`; a
//! shop that failed reports a non-null `error` (and usually no items) and is
//! skipped while the other shops stay usable. The server returns roughly 10 to
//! 50 items per shop; the per-shop cap (`per_shop`, default 10) is applied
//! here, not by the server.
//!
//! Outbound links carry the operator's affiliate parameters (`tag=fima2021-22`
//! plus the associate `linkCode` on Amazon, `rafcid=…` on 楽天) and 価格.com
//! sometimes answers with a paid-click relay instead of the real product page
//! (`/ksearch/jump/paid/?u=<encoded destination>&…`). Both are unwound here: a
//! self-hosted instance should not silently credit a third party's affiliate
//! account for its users' clicks. Only the affiliate parameters are dropped;
//! the rest of the query is kept as the shops returned it.
//!
//! The feed is loosely matched — a nonsense query still returns items from
//! some shops. A title filter against the query tokens exists but is off by
//! default: in a live `keyword=マウス` answer, 15 of the 20 価格.com titles
//! are bare model numbers (M-XGM30BBSK, MX Master 4, …), so the filter cut
//! that shop from 20 to 4 items — and the noise it removes still carries the
//! token (ミッキーマウス ぬいぐるみ contains マウス), so the cost outweighs
//! the gain. Items below a floor price are always dropped; `require_keyword
//! = true` opts the title filter back in.
//!
//! The host insists on an identified client: a browser-rotated User-Agent gets
//! `403 アクセス拒否`, while the instance's own UA is answered normally. The
//! host is therefore listed in `network::IDENTIFIED_UA_ONLY_SUFFIXES`, so the
//! engine keeps working when `[outgoing] identified_ua` is off and the rest of
//! the instance rotates browser UA. A live answer took about seven seconds,
//! hence the twelve-second timeout.
//!
//! The entry ships disabled; see docs/PROVIDERS.md for the review state.

use std::collections::HashMap;
use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["shopping"],
    shortcut: "frp",
    // One request per shop, fetched concurrently by the framework, and no
    // page parameter upstream.
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    // Nine shops are queried upstream on every call; four seconds is tight.
    timeout: 12.0,
};

const BASE_URL: &str = "https://frima-prize.com/price-compare/search-shop";

/// The marketplace keys of the answer, in the order the site lists them.
const SHOPS: &[&str] = &[
    "amazon",
    "rakuten",
    "yahoo_shop",
    "kakaku",
    "yahoo",
    "jmty",
    "mercari",
    "rakuma",
    "paypayfrima",
];

/// Web page URL normalisation (affiliate-parameter stripping, paid-click relay
/// unwrapping) lives in `crate::engine::util::normalise_url`, shared with the
/// single-shop engines so all three produce the same dedup keys.
///
/// A candidate before the per-shop cut.
struct Candidate {
    price: i64,
    url: String,
    title: String,
    store: String,
    platform: String,
    condition: String,
    jan: String,
    asin: String,
    image: String,
}

/// フリプラ, a cross-marketplace price search.
pub struct Frima {
    meta: EngineMeta,
    /// Items below this price are dropped; the feed carries placeholders.
    min_price: i64,
    /// At most this many items survive per marketplace.
    per_shop: usize,
    /// Require a query token in the title. Off by default: the live feed
    /// titles many 価格.com items with bare model numbers, so the filter
    /// costs more real results than the noise it removes.
    require_keyword: bool,
}

impl Frima {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            min_price: config.opt_i64("min_price").unwrap_or(100).max(0),
            per_shop: config.opt_i64("per_shop").unwrap_or(10).max(1) as usize,
            require_keyword: config.opt_bool("require_keyword").unwrap_or(false),
        }))
    }
}

/// Fold the differences that actually show up between a query and a Japanese
/// product title: full-width ASCII and whitespace. Half-width katakana is left
/// alone — titles use the full-width forms, and guessing would cost more
/// matches than it gains.
fn normalise_for_match(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            '\u{FF01}'..='\u{FF5E}' => {
                char::from_u32(character as u32 - 0xFEE0).unwrap_or(character)
            }
            '\u{3000}' => ' ',
            other => other,
        })
        .filter(|character| !character.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Query tokens worth matching on, normalised the same way as the titles.
fn query_tokens(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(normalise_for_match)
        .filter(|token| token.chars().count() >= 2)
        .collect()
}

impl Engine for Frima {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        self.build_requests(query, pageno)?
            .into_iter()
            .next()
            .ok_or_else(|| EngineError::Message("frima returned no requests".into()))
    }

    fn parse(
        &self,
        response: &EngineResponse,
        query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        self.parse_responses(std::slice::from_ref(response), query)
    }

    fn build_requests(
        &self,
        query: &Query,
        _pageno: u32,
    ) -> Result<Vec<EngineRequest>, EngineError> {
        Ok(SHOPS
            .iter()
            .map(|shop| {
                let pairs: Vec<(&str, String)> = vec![
                    ("keyword", query.query_text()),
                    ("search_index", "All".to_string()),
                    ("shop", (*shop).to_string()),
                ];
                EngineRequest::get(format!("{BASE_URL}?{}", query_string(&pairs)))
                    .header("Accept", "application/json")
            })
            .collect())
    }

    fn parse_responses(
        &self,
        responses: &[EngineResponse],
        query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        let tokens = query_tokens(&query.query_text());
        let mut order: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Vec<Candidate>> = HashMap::new();
        for response in responses {
            if response.status != 200 {
                tracing::debug!(
                    status = response.status,
                    "frima: skipping non-200 shop response"
                );
                continue;
            }
            let Ok(json) = response.json() else {
                tracing::debug!("frima: skipping malformed shop JSON response");
                continue;
            };
            let response_shop = json_str(&json, "shop");
            if let Some(error) = json_path(&json, "error").filter(|value| !value.is_null()) {
                // A shop that did not answer is reported here; the others are
                // still usable, so this is not an engine failure.
                tracing::debug!(shop = %response_shop, %error, "frima: a shop did not answer");
            }
            let Some(items) = json_path(&json, "items").and_then(|value| value.as_array()) else {
                continue;
            };
            for item in items {
                let Some(price) = json_path(item, "price").and_then(|value| value.as_i64()) else {
                    continue;
                };
                if price < self.min_price {
                    continue;
                }
                let title = json_str(item, "title");
                if title.is_empty() {
                    continue;
                }
                let url = normalise_url(&json_str(item, "url"));
                if url.is_empty() {
                    continue;
                }
                if self.require_keyword
                    && !tokens.is_empty()
                    && !tokens
                        .iter()
                        .any(|token| normalise_for_match(&title).contains(token))
                {
                    continue;
                }
                let platform = {
                    let item_platform = json_str(item, "platform");
                    if item_platform.is_empty() {
                        response_shop.clone()
                    } else {
                        item_platform
                    }
                };
                let group_key = if platform.is_empty() {
                    response_shop.clone()
                } else {
                    platform.clone()
                };
                let candidate = Candidate {
                    price,
                    url,
                    title,
                    store: json_str(item, "shop"),
                    platform,
                    condition: json_str(item, "condition"),
                    jan: json_str(item, "jan"),
                    asin: json_str(item, "asin"),
                    image: json_str(item, "image"),
                };
                if !groups.contains_key(&group_key) {
                    order.push(group_key.clone());
                }
                groups.entry(group_key).or_default().push(candidate);
            }
        }
        let mut results = Vec::new();
        for key in order {
            let Some(mut candidates) = groups.remove(&key) else {
                continue;
            };
            // Cheapest first, like the site's own result list.
            candidates.sort_by_key(|candidate| candidate.price);
            for candidate in candidates.into_iter().take(self.per_shop) {
                let mut content = vec![yen(candidate.price)];
                if !candidate.store.is_empty() {
                    content.push(candidate.store.clone());
                }
                if !candidate.condition.is_empty() {
                    content.push(candidate.condition.clone());
                }
                let mut builder = ResultBuilder::new(candidate.url, candidate.title)
                    .content(content.join(" | "))
                    .metadata("price", yen(candidate.price))
                    .metadata("shop", candidate.store)
                    .metadata("platform", candidate.platform)
                    .metadata("condition", candidate.condition)
                    .metadata("jan", candidate.jan)
                    .metadata("asin", candidate.asin);
                if !candidate.image.is_empty() {
                    builder = builder.thumbnail(candidate.image);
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

    /// Trimmed from live responses: one Amazon item carrying the affiliate
    /// parameter, one Amazon item below the price floor, one Rakuten item with
    /// `rafcid`, one 価格.com item, and one ジモティー item whose title does not
    /// match the query.
    const AMAZON_RESPONSE: &str = r#"{
      "shop": "amazon",
      "error": null,
      "items": [
        {"platform":"amazon","title":"ワイヤレスマウス M185CG グレー",
         "asin":"B0956X785M",
         "url":"https://www.amazon.co.jp/dp/B0956X785M?tag=fima2021-22&linkCode=osi&th=1&psc=1",
         "price":999,"image":"https://m.media-amazon.com/images/I/31EHbmqHdTS._SL160_.jpg",
         "shop":"Amazon.co.jp","condition":"新品","jan":"4943765056676"},
        {"platform":"amazon","title":"ワイヤレスマウス 予備",
         "url":"https://www.amazon.co.jp/dp/B000000001","price":50,"shop":"Amazon.co.jp"},
        {"platform":"amazon","title":"価格の無い商品",
         "url":"https://www.amazon.co.jp/dp/B000000002","price":null,"shop":"Amazon.co.jp"}
      ]
    }"#;

    const RAKUTEN_RESPONSE: &str = r#"{
      "shop": "rakuten",
      "error": null,
      "items": [
        {"platform":"rakuten","title":"ワイヤレスマウス 静音 5ボタン",
         "url":"https://item.rakuten.co.jp/example/mouse-1/?rafcid=wsc_i_is_784c4adf",
         "price":2780,"shop":"サンプル商店","condition":"新品"}
      ]
    }"#;

    const KAKAKU_RESPONSE: &str = r#"{
      "shop": "kakaku",
      "error": null,
      "items": [
        {"platform":"kakaku","title":"M-XGM30BBSK",
         "url":"https://kakaku.com/ksearch/jump/paid/?u=https%3a%2f%2fwww.esupply.co.jp%2fItemPage%2fEZ4-MA050BK&h=18db259cf358759ad3b6d02b295e658e&m=1028&pid=1028_s100051_EZ4-MA050BK&p=1&pft=1&pep=c3",
         "price":3370,"shop":"価格.com 最安値","condition":"新品","review_avg":4.5}
      ]
    }"#;

    const JMTY_RESPONSE: &str = r#"{
      "shop": "jmty",
      "error": null,
      "items": [
        {"platform":"jmty","title":"ミッキーマウスぬいぐるみ",
         "url":"https://jmty.jp/fukuoka/sale-toy/article-1kotzc",
         "price":110,"shop":"ジモティー (福岡)","condition":"中古"}
      ]
    }"#;

    const FIXTURE: &[&str] = &[
        AMAZON_RESPONSE,
        RAKUTEN_RESPONSE,
        KAKAKU_RESPONSE,
        JMTY_RESPONSE,
    ];

    fn engine_with(extra: &[(&str, toml::Value)]) -> Arc<Frima> {
        let mut config = EngineConfig::new("frima", "frima", "frp", &["shopping"]);
        for (key, value) in extra {
            config.extra.insert((*key).to_string(), value.clone());
        }
        Frima::from_config(&config).unwrap()
    }

    fn engine() -> Arc<Frima> {
        engine_with(&[])
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &crate::engine::EngineRegistry::default(), &[])
    }

    fn parse(fixtures: &[&str], text: &str, engine: Arc<Frima>) -> Vec<EngineItem> {
        let responses: Vec<EngineResponse> = fixtures
            .iter()
            .map(|fixture| EngineResponse::new(200, BASE_URL, fixture.as_bytes().to_vec()))
            .collect();
        engine.parse_responses(&responses, &query(text)).unwrap()
    }

    #[test]
    fn builds_one_request_per_shop() {
        let requests = engine()
            .build_requests(&query("ワイヤレス マウス"), 1)
            .unwrap();
        assert_eq!(requests.len(), SHOPS.len());
        for (request, shop) in requests.iter().zip(SHOPS) {
            assert_eq!(
                request.url,
                format!(
                    "https://frima-prize.com/price-compare/search-shop?keyword=%E3%83%AF%E3%82%A4%E3%83%A4%E3%83%AC%E3%82%B9%20%E3%83%9E%E3%82%A6%E3%82%B9&search_index=All&shop={shop}"
                )
            );
            assert_eq!(
                request
                    .headers
                    .get("accept")
                    .map(|value| value.to_str().unwrap()),
                Some("application/json")
            );
        }
    }

    #[test]
    fn parses_every_shop_and_keeps_the_metadata() {
        let items = parse(FIXTURE, "ワイヤレスマウス", engine());
        // Amazon keeps one item (the others are below the floor or priceless),
        // Rakuten one, 価格.com one and ジモティー one. With the keyword
        // filter off (the default) even a bare model-number title like
        // 価格.com's "M-XGM30BBSK" is kept.
        assert_eq!(items.len(), 4);
        match &items[0] {
            EngineItem::Result(result) => {
                // `tag` and `linkCode` are gone, `th` and `psc` stay.
                assert_eq!(
                    result.url,
                    "https://www.amazon.co.jp/dp/B0956X785M?th=1&psc=1"
                );
                assert_eq!(result.title, "ワイヤレスマウス M185CG グレー");
                assert_eq!(
                    result.metadata.get("price").map(String::as_str),
                    Some("￥999")
                );
                assert_eq!(
                    result.metadata.get("shop").map(String::as_str),
                    Some("Amazon.co.jp")
                );
                assert_eq!(
                    result.metadata.get("platform").map(String::as_str),
                    Some("amazon")
                );
                assert_eq!(
                    result.metadata.get("jan").map(String::as_str),
                    Some("4943765056676")
                );
                assert!(result.content.contains("新品"));
                // The price reads the way the yodobashi engine shows it.
                assert!(result.content.contains("￥999"));
                assert_eq!(result.content, "￥999 | Amazon.co.jp | 新品");
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://m.media-amazon.com/images/I/31EHbmqHdTS._SL160_.jpg")
                );
            }
            _ => panic!("expected a result"),
        }
        match &items[2] {
            EngineItem::Result(result) => {
                // The paid-click relay is unwound to the real product page.
                assert_eq!(result.url, "https://www.esupply.co.jp/ItemPage/EZ4-MA050BK");
                // Bare model-number titles from 価格.com are kept without the
                // keyword filter (the default).
                assert_eq!(result.title, "M-XGM30BBSK");
                assert_eq!(
                    result.metadata.get("platform").map(String::as_str),
                    Some("kakaku")
                );
                assert_eq!(
                    result.metadata.get("price").map(String::as_str),
                    Some("￥3,370")
                );
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn platform_falls_back_to_the_response_shop() {
        let fixture = r#"{"shop":"rakuten","error":null,"items":[
            {"title":"マウス","url":"https://item.rakuten.co.jp/example/1/","price":200}
        ]}"#;
        let items = parse(&[fixture], "マウス", engine());
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(
                    result.metadata.get("platform").map(String::as_str),
                    Some("rakuten")
                );
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn drops_the_operators_affiliate_parameters() {
        let items = parse(FIXTURE, "ワイヤレスマウス", engine());
        let urls: Vec<String> = items
            .iter()
            .filter_map(|item| match item {
                EngineItem::Result(result) => Some(result.url.clone()),
                _ => None,
            })
            .collect();
        assert!(
            urls.iter().all(|url| !url.contains("fima2021-22")),
            "affiliate tag survived: {urls:?}"
        );
        assert!(
            urls.iter().all(|url| !url.contains("rafcid")),
            "affiliate id survived: {urls:?}"
        );
        assert!(
            urls.iter()
                .any(|url| url == "https://item.rakuten.co.jp/example/mouse-1/")
        );
        // A meaningful parameter is kept.
        assert!(urls.iter().any(|url| url.contains("psc=1")));
    }

    #[test]
    fn a_relay_with_a_non_absolute_u_stays_unchanged() {
        // A relay that does not hide an absolute URL in `u=` cannot be unwound,
        // so it is passed through untouched.
        let fixture = r#"{"shop":"kakaku","error":null,"items":[
            {"title":"マウス A","url":"https://kakaku.com/ksearch/jump/paid/?u=abc&h=1","price":100}
        ]}"#;
        let items = parse(&[fixture], "マウス", engine());
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(
                    result.url,
                    "https://kakaku.com/ksearch/jump/paid/?u=abc&h=1"
                );
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn drops_items_below_the_price_floor_and_without_a_price() {
        let items = parse(FIXTURE, "ワイヤレスマウス", engine());
        let titles: Vec<String> = items
            .iter()
            .filter_map(|item| match item {
                EngineItem::Result(result) => Some(result.title.clone()),
                _ => None,
            })
            .collect();
        assert!(!titles.iter().any(|title| title == "ワイヤレスマウス 予備"));
        assert!(!titles.iter().any(|title| title == "価格の無い商品"));
    }

    #[test]
    fn a_higher_price_floor_is_honoured() {
        let items = parse(
            FIXTURE,
            "ワイヤレスマウス",
            engine_with(&[("min_price", toml::Value::Integer(2000))]),
        );
        // Only the Rakuten and 価格.com items clear 2000.
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn keeps_only_the_cheapest_items_per_shop() {
        let fixture = r#"{"shop":"amazon","error":null,"items":[
            {"title":"マウス B","url":"https://www.amazon.co.jp/dp/B","price":300},
            {"title":"マウス A","url":"https://www.amazon.co.jp/dp/A","price":200},
            {"title":"マウス C","url":"https://www.amazon.co.jp/dp/C","price":100}
        ]}"#;
        let items = parse(
            &[fixture],
            "マウス",
            engine_with(&[("per_shop", toml::Value::Integer(2))]),
        );
        let urls: Vec<String> = items
            .iter()
            .filter_map(|item| match item {
                EngineItem::Result(result) => Some(result.url.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            urls,
            vec![
                "https://www.amazon.co.jp/dp/C".to_string(),
                "https://www.amazon.co.jp/dp/A".to_string()
            ]
        );
    }

    #[test]
    fn the_title_match_removes_unrelated_items() {
        // The filter is opt-in (`require_keyword = true`). Even with the
        // filter on, token-bearing noise such as a "マウススプレー" would
        // still pass — the check is a substring match and cannot tell
        // accessory noise from the product — while real model-number titles
        // like 価格.com's "M-XGM30BBSK" drop with it. The default is off for
        // exactly that trade-off; the operator enables it explicitly.
        let filtered = parse(
            FIXTURE,
            "ワイヤレスマウス",
            engine_with(&[("require_keyword", toml::Value::Boolean(true))]),
        );
        let titles: Vec<String> = filtered
            .iter()
            .filter_map(|item| match item {
                EngineItem::Result(result) => Some(result.title.clone()),
                _ => None,
            })
            .collect();
        assert!(!titles.iter().any(|title| title.contains("ミッキーマウス")));
        assert!(
            !titles.iter().any(|title| title.contains("M-XGM30BBSK")),
            "the filter is on: bare model-number titles drop too"
        );

        // …and with the filter off (the default) both come back.
        let unfiltered = parse(FIXTURE, "ワイヤレスマウス", engine());
        assert!(unfiltered.len() > filtered.len());
    }

    #[test]
    fn an_empty_answer_is_not_an_error() {
        let fixture = r#"{"shop":"amazon","error":null,"items":[]}"#;
        assert!(parse(&[fixture], "zzz", engine()).is_empty());
    }

    #[test]
    fn a_shop_that_failed_does_not_fail_the_engine() {
        let failed = r#"{"shop":"mercari","items":[],"error":{"message":"timeout"}}"#;
        let items = parse(&[AMAZON_RESPONSE, failed], "ワイヤレスマウス", engine());
        assert_eq!(items.len(), 1);
        match &items[0] {
            EngineItem::Result(result) => assert_eq!(
                result.url,
                "https://www.amazon.co.jp/dp/B0956X785M?th=1&psc=1"
            ),
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn skips_non_200_and_malformed_responses() {
        let good = r#"{"shop":"amazon","error":null,"items":[
            {"title":"マウス A","url":"https://www.amazon.co.jp/dp/A","price":200}
        ]}"#;
        let responses = vec![
            EngineResponse::new(500, BASE_URL, b"oops".to_vec()),
            EngineResponse::new(200, BASE_URL, b"<html>nope</html>".to_vec()),
            EngineResponse::new(200, BASE_URL, good.as_bytes().to_vec()),
        ];
        let items = engine()
            .parse_responses(&responses, &query("マウス"))
            .unwrap();
        assert_eq!(items.len(), 1);
    }

    #[test]
    fn matching_folds_full_width_characters() {
        assert_eq!(normalise_for_match("ＡＢＣ　１２３"), "abc123");
        assert_eq!(query_tokens("a ワイヤレス"), vec!["ワイヤレス".to_string()]);
    }
}
