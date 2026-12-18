// SPDX-License-Identifier: AGPL-3.0-or-later
//! AliExpress product search engine (HTML + embedded JSON).
// engine-id: aliexpress
//!
//! The search page embeds `window._dida_config_._init_data_= { data: ... }`.
//! Starting at the `{"hierarchy"` substring and decoding one JSON value
//! ignores the trailing JavaScript. Items live at
//! `data.root.fields.mods.itemList.content` (up to 60 per page) and carry
//! `productId`, `title.displayTitle` / `title.seoTitle`, `prices.salePrice`,
//! `image.imgUrl` and optional `trade` sold counts.
//!
//! Rapid requests trigger an anti-bot punish page (`/_____tmd_____/punish` or
//! `x5secdata`); the engine reports that as a captcha failure.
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
    categories: &["shopping"],
    shortcut: "ali",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 10.0,
};

const BASE_URL: &str = "https://www.aliexpress.com";
const ITEM_URL: &str = "https://www.aliexpress.com/item/";
const INIT_DATA_MARKER: &str = "{\"hierarchy\"";

/// AliExpress product search.
pub struct Aliexpress {
    meta: EngineMeta,
}

impl Aliexpress {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

/// Decode the single embedded `_init_data_` JSON value starting at
/// `{"hierarchy"`, ignoring whatever follows in the HTML/JS.
fn extract_init_data(body: &str) -> Option<serde_json::Value> {
    let start = body.find(INIT_DATA_MARKER)?;
    let mut values =
        serde_json::Deserializer::from_str(&body[start..]).into_iter::<serde_json::Value>();
    values.next()?.ok()
}

fn image_url(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        raw.to_string()
    }
}

fn item_price(item: &serde_json::Value) -> String {
    let formatted = json_str(item, "prices.salePrice.formattedPrice");
    if !formatted.is_empty() {
        return formatted;
    }
    let local = json_str(item, "prices.salePrice.priceFormatMap.priceLocalFormat");
    if !local.is_empty() {
        return local;
    }
    let min_price = json_str(item, "prices.salePrice.minPrice");
    if !min_price.is_empty() {
        return min_price;
    }
    json_str(item, "prices.salePrice.cent")
}

fn item_sold(item: &serde_json::Value) -> String {
    let trade_desc = json_str(item, "trade.tradeDesc");
    if !trade_desc.is_empty() {
        return trade_desc;
    }
    json_str(item, "trade.realTradeCount")
}

fn parse_items(json: &serde_json::Value) -> Vec<EngineItem> {
    let Some(items) = json_path(json, "data.root.fields.mods.itemList.content")
        .and_then(|value| value.as_array())
    else {
        return Vec::new();
    };
    let mut results = Vec::new();
    for item in items {
        let product_id = json_str(item, "productId");
        if product_id.is_empty() {
            continue;
        }
        let mut title = json_str(item, "title.displayTitle");
        if title.is_empty() {
            title = json_str(item, "title.seoTitle");
        }
        if title.is_empty() {
            continue;
        }
        let url = format!("{ITEM_URL}{product_id}.html");
        let price = item_price(item);
        let sold = item_sold(item);
        let content = [price.clone(), sold.clone()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" | ");
        let mut builder = ResultBuilder::new(url, title)
            .content(content)
            .metadata("price", price)
            .metadata("product_id", product_id.clone())
            .metadata("sold", sold);
        let raw_image = json_str(item, "image.imgUrl");
        let thumbnail = image_url(&raw_image);
        if !thumbnail.is_empty() {
            builder = builder.thumbnail(thumbnail);
        }
        results.push(builder.build());
    }
    results
}

impl Engine for Aliexpress {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let page = pageno.max(1);
        let encoded = encode(&query.query_text());
        Ok(EngineRequest::get(format!(
            "{BASE_URL}/w/wholesale-{encoded}.html?SearchText={encoded}&page={page}"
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
                    "aliexpress: non-HTML response ({content_type})"
                )));
            }
        }
        let body = response.text();
        if body.contains("/_____tmd_____/punish") || body.contains("x5secdata") {
            return Err(EngineError::Captcha);
        }
        let Some(json) = extract_init_data(&body) else {
            return Ok(Vec::new());
        };
        Ok(parse_items(&json))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EngineRegistry, Method};

    const FIXTURE: &str = r#"<html><body><script>
    window._dida_config_._init_data_= { data: {"hierarchy":{"root":"root"},"data":{"root":{"fields":{"mods":{"itemList":{"content":[
      {"productId":1001,"title":{"displayTitle":"北海道ラーメン 食べ比べセット","seoTitle":"SEO title"},"prices":{"salePrice":{"minPrice":2252,"formattedPrice":"￥ 2,252","priceFormatMap":{"priceLocalFormat":"2,252円"}}},"image":{"imgUrl":"//ae-pic-a1.aliexpress-media.com/kf/item1.png"},"trade":{"tradeDesc":"2 点販売","realTradeCount":"2"}},
      {"productId":"2002","title":{"seoTitle":"SEO Title Fallback"},"prices":{"salePrice":{"minPrice":1000,"priceFormatMap":{"priceLocalFormat":"1,000円"}}},"image":{"imgUrl":"https://example.com/item2.jpg"},"trade":{"realTradeCount":"5"}},
      {"title":{"displayTitle":"Missing Product Id"}},
      {"productId":"4004","title":{"displayTitle":"","seoTitle":""}}
    ]}}}}}},"global":{}};
    </script></body></html>"#;

    fn engine() -> Arc<Aliexpress> {
        Aliexpress::from_config(&EngineConfig::new(
            "aliexpress",
            "aliexpress",
            "ali",
            &["shopping"],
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
    fn parses_items_and_skips_incomplete_entries() {
        let items = parse_fixture(FIXTURE);
        assert_eq!(items.len(), 2);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://www.aliexpress.com/item/1001.html");
                assert_eq!(result.title, "北海道ラーメン 食べ比べセット");
                assert_eq!(result.content, "￥ 2,252 | 2 点販売");
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://ae-pic-a1.aliexpress-media.com/kf/item1.png")
                );
                assert_eq!(
                    result.metadata.get("price").map(String::as_str),
                    Some("￥ 2,252")
                );
                assert_eq!(
                    result.metadata.get("product_id").map(String::as_str),
                    Some("1001")
                );
                assert_eq!(
                    result.metadata.get("sold").map(String::as_str),
                    Some("2 点販売")
                );
            }
            _ => panic!("expected a product result"),
        }
        match &items[1] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://www.aliexpress.com/item/2002.html");
                assert_eq!(result.title, "SEO Title Fallback");
                assert_eq!(result.content, "1,000円 | 5");
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://example.com/item2.jpg")
                );
                assert_eq!(
                    result.metadata.get("price").map(String::as_str),
                    Some("1,000円")
                );
                assert_eq!(
                    result.metadata.get("product_id").map(String::as_str),
                    Some("2002")
                );
                assert_eq!(result.metadata.get("sold").map(String::as_str), Some("5"));
            }
            _ => panic!("expected a product result"),
        }
    }

    #[test]
    fn detects_punish_page_as_captcha() {
        let query = query("x");
        for body in [
            r#"<html><body><a href="/_____tmd_____/punish?x5secdata=abc">go</a></body></html>"#,
            r#"<html><body><script>var x5secdata = "abc";</script></body></html>"#,
        ] {
            let response = EngineResponse::new(200, BASE_URL, body.as_bytes().to_vec());
            assert!(matches!(
                engine().parse(&response, &query).unwrap_err(),
                EngineError::Captcha
            ));
        }
    }

    #[test]
    fn missing_or_malformed_json_is_empty() {
        assert!(parse_fixture("<html><body>no init data</body></html>").is_empty());
        let malformed = r#"<html><body><script>window._dida_config_ = { data: {"hierarchy": nope};</script></body></html>"#;
        assert!(parse_fixture(malformed).is_empty());
        let no_items =
            r#"<script>{"hierarchy":{},"data":{"root":{"fields":{"mods":{}}}}}</script>"#;
        assert!(parse_fixture(no_items).is_empty());
    }

    #[test]
    fn maps_status_and_content_type_errors() {
        let query = query("x");
        let response = EngineResponse::new(429, BASE_URL, Vec::new());
        assert!(matches!(
            engine().parse(&response, &query).unwrap_err(),
            EngineError::TooManyRequests
        ));
        let response = EngineResponse::new(403, BASE_URL, Vec::new());
        assert!(matches!(
            engine().parse(&response, &query).unwrap_err(),
            EngineError::AccessDenied
        ));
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
            "https://www.aliexpress.com/w/wholesale-%E3%83%A9%E3%83%BC%E3%83%A1%E3%83%B3%20%E4%BD%9C%E3%82%8A%E6%96%B9.html?SearchText=%E3%83%A9%E3%83%BC%E3%83%A1%E3%83%B3%20%E4%BD%9C%E3%82%8A%E6%96%B9&page=2"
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
        let request = engine().build_request(&query("ラーメン"), 0).unwrap();
        assert!(request.url.ends_with("&page=1"));
    }
}
