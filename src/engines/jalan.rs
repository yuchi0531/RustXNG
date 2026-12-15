// SPDX-License-Identifier: AGPL-3.0-or-later
//! じゃらん (Jalan) accommodation search engine (no upstream searx equivalent).
// engine-id: jalan
//!
//! The search accepts a keyword in Windows-31J / cp932 percent-encoded bytes;
//! a UTF-8 keyword returns no results. Page 1 is served by
//! `uww2011init.do?keyword=...`, later pages by `uww2011search.do` with
//! `dispStartIndex=30*(page-1)`. Each page holds 30 `li.p-yadoCassette`
//! cards, and the HTML response itself is Windows-31J, so it is decoded with
//! `encoding_rs::SHIFT_JIS` before parsing.
//!
//! Facility links are JavaScript handlers (`openYadoSyosai('<id>')`) rather
//! than normal URLs; the numeric id is extracted and turned into
//! `https://www.jalan.net/yad<id>/`.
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
    shortcut: "jln",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 10.0,
};

const BASE_URL: &str = "https://www.jalan.net";
const INIT_PATH: &str = "/uw/uwp2011/uww2011init.do";
const SEARCH_PATH: &str = "/uw/uwp2011/uww2011search.do";
const RESULTS_SELECTOR: &str = "li.p-yadoCassette.p-searchResultItem";

/// じゃらん (Jalan), a Japanese travel and accommodation site.
pub struct Jalan {
    meta: EngineMeta,
}

impl Jalan {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

/// Percent-encode the keyword as Windows-31J / cp932 bytes.
fn encode_cp932(value: &str) -> String {
    let (encoded, _, _) = encoding_rs::SHIFT_JIS.encode(value);
    let mut output = String::with_capacity(encoded.len() * 3);
    for byte in encoded.iter() {
        output.push_str(&format!("%{byte:02X}"));
    }
    output
}

/// Extract the facility id from `openYadoSyosai('<id>')`.
fn yado_id(raw: &str) -> Option<String> {
    let decoded = decode_entities(raw);
    let start = decoded.find("openYadoSyosai(")? + "openYadoSyosai(".len();
    let rest = &decoded[start..];
    let digit_start = rest.find(|character: char| character.is_ascii_digit())?;
    let digits: String = rest[digit_start..]
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

impl Engine for Jalan {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let page = pageno.max(1);
        let keyword = encode_cp932(&query.query_text());
        let url = if page <= 1 {
            format!("{BASE_URL}{INIT_PATH}?keyword={keyword}")
        } else {
            let start = 30 * (page - 1);
            format!(
                "{BASE_URL}{SEARCH_PATH}?actionId=G&keyword={keyword}&dispStartIndex={start}&screenId=UWW2011"
            )
        };
        Ok(EngineRequest::get(url)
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
        let body = encoding_rs::SHIFT_JIS.decode(&response.body).0;
        let html = parse_html(&body);
        let mut results = Vec::new();
        for element in select_elements(&html, RESULTS_SELECTOR)? {
            let title = text_of(element, "h2.p-searchResultItem__facilityName").unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let link = attr_of(element, "a.jlnpc-yadoCassette__link", "href")
                .or_else(|| attr_of(element, "a.jlnpc-yadoCassette__link", "data-href"));
            let Some(id) = link.as_deref().and_then(yado_id) else {
                continue;
            };
            let url = format!("{BASE_URL}/yad{id}/");
            let catchphrase =
                text_of(element, "p.p-searchResultItem__catchPhrase").unwrap_or_default();
            let area = text_of(element, "dd.p-searchResultItem__areaValues").unwrap_or_default();
            let description =
                text_of(element, "p.p-searchResultItem__description").unwrap_or_default();
            let price_value =
                text_of(element, "span.p-searchResultItem__lowestPriceValue").unwrap_or_default();
            let price_unit =
                text_of(element, "span.p-searchResultItem__lowestUnitPrice").unwrap_or_default();
            let price = if price_value.is_empty() {
                String::new()
            } else {
                format!("{price_value}{price_unit}")
            };
            let rating =
                text_of(element, "span.p-searchResultItem__summaryaverage-num").unwrap_or_default();
            let reviews = text_of(
                element,
                "span.p-searchResultItem__summarykuchikomi__totalNumber",
            )
            .unwrap_or_default();
            let mut parts = Vec::new();
            if !area.is_empty() {
                parts.push(area.clone());
            }
            if !price.is_empty() {
                parts.push(price.clone());
            }
            if !rating.is_empty() {
                parts.push(format!("評価 {rating}"));
            }
            if !reviews.is_empty() {
                parts.push(format!("口コミ {reviews}"));
            }
            if !catchphrase.is_empty() {
                parts.push(catchphrase);
            }
            if !description.is_empty() {
                parts.push(description);
            }
            let mut builder = ResultBuilder::new(url, title)
                .content(parts.join(" | "))
                .metadata("price", price)
                .metadata("rating", rating)
                .metadata("reviews", reviews)
                .metadata("area", area);
            if let Some(raw) = attr_of(element, "li.p-searchResultItem__thumbnail img", "src") {
                let thumbnail = absolute_url(&raw, &format!("{BASE_URL}/")).unwrap_or_default();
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
    <li class="p-yadoCassette p-searchResultItem">
      <h2 class="p-searchResultItem__facilityName">箱根温泉 旅館さくら</h2>
      <p class="p-searchResultItem__catchPhrase">露天風呂付き客室</p>
      <dd class="p-searchResultItem__areaValues">神奈川県 &gt; 箱根</dd>
      <p class="p-searchResultItem__description">箱根の温泉旅館です。</p>
      <ul><li class="p-searchResultItem__thumbnail"><img src="https://img.jalan.net/1.jpg"></li></ul>
      <span class="p-searchResultItem__lowestPriceValue">12,345</span>
      <span class="p-searchResultItem__lowestUnitPrice">円～</span>
      <span class="p-searchResultItem__summaryaverage-num">4.25</span>
      <span class="p-searchResultItem__summarykuchikomi__totalNumber">128</span>
      <a class="jlnpc-yadoCassette__link" href="javascript:openYadoSyosai('123456')"></a>
    </li>
    <li class="p-yadoCassette p-searchResultItem">
      <h2 class="p-searchResultItem__facilityName">id なし旅館</h2>
      <a class="jlnpc-yadoCassette__link" href="javascript:void(0)"></a>
    </li>
    <li class="p-yadoCassette p-searchResultItem">
      <h2 class="p-searchResultItem__facilityName"></h2>
      <a class="jlnpc-yadoCassette__link" data-href="javascript:openYadoSyosai('999')"></a>
    </li>
    </ul></body></html>"#;

    fn engine() -> Arc<Jalan> {
        Jalan::from_config(&EngineConfig::new("jalan", "jalan", "jln", &["general"])).unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &crate::engine::EngineRegistry::default(), &[])
    }

    fn parse(fixture: &str) -> Vec<EngineItem> {
        let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(fixture);
        let response = EngineResponse::new(200, BASE_URL, bytes.into_owned());
        engine().parse(&response, &query("温泉")).unwrap()
    }

    #[test]
    fn encodes_the_keyword_as_cp932_bytes() {
        assert_eq!(encode_cp932("温泉"), "%89%B7%90%F2");
    }

    #[test]
    fn builds_the_search_request_with_paging() {
        let engine = engine();
        let request = engine.build_request(&query("温泉"), 1).unwrap();
        assert_eq!(
            request.url,
            "https://www.jalan.net/uw/uwp2011/uww2011init.do?keyword=%89%B7%90%F2"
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
        let request = engine.build_request(&query("温泉"), 2).unwrap();
        assert_eq!(
            request.url,
            "https://www.jalan.net/uw/uwp2011/uww2011search.do?actionId=G&keyword=%89%B7%90%F2&dispStartIndex=30&screenId=UWW2011"
        );
        let request = engine.build_request(&query("温泉"), 3).unwrap();
        assert!(request.url.contains("dispStartIndex=60"));
    }

    #[test]
    fn parses_shift_jis_html_and_builds_results() {
        let items = parse(FIXTURE);
        assert_eq!(items.len(), 1);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://www.jalan.net/yad123456/");
                assert_eq!(result.title, "箱根温泉 旅館さくら");
                assert_eq!(
                    result.content,
                    "神奈川県 > 箱根 | 12,345円～ | 評価 4.25 | 口コミ 128 | 露天風呂付き客室 | 箱根の温泉旅館です。"
                );
                assert_eq!(
                    result.metadata.get("price").map(String::as_str),
                    Some("12,345円～")
                );
                assert_eq!(
                    result.metadata.get("rating").map(String::as_str),
                    Some("4.25")
                );
                assert_eq!(
                    result.metadata.get("reviews").map(String::as_str),
                    Some("128")
                );
                assert_eq!(
                    result.metadata.get("area").map(String::as_str),
                    Some("神奈川県 > 箱根")
                );
                assert_eq!(
                    result.thumbnail.as_deref(),
                    Some("https://img.jalan.net/1.jpg")
                );
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn extracts_the_id_from_data_href() {
        let fixture = r#"
        <li class="p-yadoCassette p-searchResultItem">
          <h2 class="p-searchResultItem__facilityName">旅館</h2>
          <a class="jlnpc-yadoCassette__link" data-href="javascript:openYadoSyosai(&apos;777&apos;)"></a>
        </li>"#;
        let items = parse(fixture);
        match &items[0] {
            EngineItem::Result(result) => assert_eq!(result.url, "https://www.jalan.net/yad777/"),
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn rate_limiting_is_reported() {
        let response = EngineResponse::new(429, BASE_URL, b"<html>429</html>".to_vec());
        assert!(matches!(
            engine().parse(&response, &query("温泉")),
            Err(EngineError::TooManyRequests)
        ));
    }

    #[test]
    fn access_denied_is_reported() {
        let response = EngineResponse::new(403, BASE_URL, b"<html>403</html>".to_vec());
        assert!(matches!(
            engine().parse(&response, &query("温泉")),
            Err(EngineError::AccessDenied)
        ));
    }
}
