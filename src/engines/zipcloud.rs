// SPDX-License-Identifier: AGPL-3.0-or-later
//! zipcloud engine (no upstream searx equivalent).
// engine-id: zipcloud
//!
//! Looks up a Japanese postal code through the zipcloud search API
//! (`/api/search?zipcode=...`), which returns JSON without an API key.
//! 7桁の郵便番号クエリのときだけ応答する: the API takes a 7-digit postal
//! code only, so any other query is rejected before a request is built.
//! 1リクエストで結果が複数返る: one postal code can map to several
//! addresses, and all of them are returned (up to 10).
//! `results` が null の場合は空: a postal code with no entry answers with
//! `results: null` and an empty result list, not an error.

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general"],
    shortcut: "zip",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 6.0,
};

const API_URL: &str = "https://zipcloud.ibsnet.co.jp/api/search";
/// zipcloud is a data download service with no per-postal-code result page, so
/// the result links to 日本郵便's postal code search — the official per-code
/// page reached through its form (`search_type=zipcode` / `zip=<7 digits>`),
/// which a user can open straight away.
fn result_url(zipcode: &str) -> String {
    format!(
        "https://www.post.japanpost.jp/cgi-zip/zipcode.php?{}",
        query_string(&[
            ("search_type", "zipcode".to_string()),
            ("zip", zipcode.to_string())
        ])
    )
}
const MAX_RESULTS: usize = 10;

/// The 7-digit postal code in `text`, with an optional hyphen removed.
fn postal_code(text: &str) -> Option<String> {
    let text = text.trim();
    let digits = text.replace('-', "");
    // ハイフンは「160-0022」の形だけ許可する。別の位置のハイフンや
    // 桁数の違う入力は郵便番号として扱わない。
    let hyphen_ok = match text.split_once('-') {
        Some((head, tail)) => head.len() == 3 && tail.len() == 4 && !tail.contains('-'),
        None => true,
    };
    if hyphen_ok && digits.len() == 7 && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        Some(digits)
    } else {
        None
    }
}

/// `1600022` -> `160-0022` for display; other lengths pass through.
fn hyphenated(zipcode: &str) -> String {
    if zipcode.len() == 7 && zipcode.bytes().all(|byte| byte.is_ascii_digit()) {
        format!("{}-{}", &zipcode[..3], &zipcode[3..])
    } else {
        zipcode.to_string()
    }
}

/// zipcloud, the Japanese postal code to address lookup.
pub struct Zipcloud {
    meta: EngineMeta,
}

impl Zipcloud {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

impl Engine for Zipcloud {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn is_applicable(&self, query: &Query) -> bool {
        postal_code(&query.query_text()).is_some()
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        // zipcloud answers postal-code queries only. Rejecting anything else
        // here keeps every unrelated search from spending a wasted request
        // on an endpoint that could never answer it.
        let Some(zipcode) = postal_code(&query.query_text()) else {
            return Err(EngineError::Message(
                "zipcloud only accepts a 7-digit postal code".into(),
            ));
        };
        let pairs: Vec<(&str, String)> = vec![("zipcode", zipcode)];
        Ok(
            EngineRequest::get(format!("{API_URL}?{}", query_string(&pairs)))
                .header("Accept", "application/json"),
        )
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        if response.status == 429 {
            return Err(EngineError::TooManyRequests);
        }
        let json = response.json()?;
        let Some(results) = json.get("results").and_then(serde_json::Value::as_array) else {
            return Ok(Vec::new());
        };
        let mut items = Vec::new();
        for entry in results.iter().take(MAX_RESULTS) {
            let address1 = json_str(entry, "address1");
            let address2 = json_str(entry, "address2");
            let address3 = json_str(entry, "address3");
            let title = clean(&format!("{address1} {address2} {address3}"));
            if title.is_empty() {
                continue;
            }
            let zipcode = json_str(entry, "zipcode");
            let content = format!("郵便番号 {} | {title}", hyphenated(&zipcode));
            items.push(
                ResultBuilder::new(result_url(&zipcode), title)
                    .content(content)
                    .author(json_str(entry, "prefcode"))
                    .metadata("zipcode", zipcode)
                    .metadata("prefecture", &address1)
                    .metadata("address1", &address1)
                    .metadata("address2", &address2)
                    .metadata("address3", &address3)
                    .metadata("kana1", json_str(entry, "kana1"))
                    .metadata("kana2", json_str(entry, "kana2"))
                    .metadata("kana3", json_str(entry, "kana3"))
                    .build(),
            );
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{"message": null, "results": [{"address1":"東京都","address2":"新宿区","address3":"新宿","kana1":"ﾄｳｷｮｳﾄ","kana2":"ｼﾝｼﾞｭｸｸ","kana3":"ｼﾝｼﾞｭｸ","prefcode":"13","zipcode":"1600022"}], "status": 200}"#;

    fn engine() -> Arc<Zipcloud> {
        Zipcloud::from_config(&EngineConfig::new(
            "zipcloud",
            "zipcloud",
            "zip",
            &["general"],
        ))
        .unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &crate::engine::EngineRegistry::default(), &[])
    }

    #[test]
    fn builds_a_request_for_a_plain_postal_code() {
        let request = engine().build_request(&query("1600022"), 1).unwrap();
        assert_eq!(request.url, format!("{API_URL}?zipcode=1600022"));
    }

    #[test]
    fn builds_a_request_for_a_hyphenated_postal_code() {
        let request = engine().build_request(&query("160-0022"), 1).unwrap();
        assert_eq!(request.url, format!("{API_URL}?zipcode=1600022"));
    }

    #[test]
    fn result_url_encodes_the_postal_code() {
        // The digits themselves need no escaping; the URL is built through the
        // query-string helper so nothing from the API answer is interpolated
        // raw.
        assert_eq!(
            result_url("1600022"),
            "https://www.post.japanpost.jp/cgi-zip/zipcode.php?search_type=zipcode&zip=1600022"
        );
        assert_eq!(
            result_url("160 0022"),
            "https://www.post.japanpost.jp/cgi-zip/zipcode.php?search_type=zipcode&zip=160%200022"
        );
        assert_eq!(
            result_url(""),
            "https://www.post.japanpost.jp/cgi-zip/zipcode.php?search_type=zipcode&zip="
        );
    }

    #[test]
    fn rejects_a_query_that_is_not_a_postal_code() {
        let error = engine().build_request(&query("猫"), 1).unwrap_err();
        assert!(
            matches!(error, EngineError::Message(message) if message == "zipcloud only accepts a 7-digit postal code")
        );
        assert!(!engine().is_applicable(&query("猫")));
        assert!(engine().is_applicable(&query("1600022")));
        assert!(engine().is_applicable(&query("160-0022")));
    }

    #[test]
    fn parses_a_result() {
        let response = EngineResponse::new(200, API_URL, FIXTURE.as_bytes().to_vec());
        let items = engine().parse(&response, &query("1600022")).unwrap();
        assert_eq!(items.len(), 1);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.title, "東京都 新宿区 新宿");
                assert_eq!(
                    result.url,
                    "https://www.post.japanpost.jp/cgi-zip/zipcode.php?search_type=zipcode&zip=1600022"
                );
                assert_eq!(result.content, "郵便番号 160-0022 | 東京都 新宿区 新宿");
                assert_eq!(result.author.as_deref(), Some("13"));
                assert_eq!(
                    result.metadata.get("zipcode").map(String::as_str),
                    Some("1600022")
                );
                assert_eq!(
                    result.metadata.get("prefecture").map(String::as_str),
                    Some("東京都")
                );
                assert_eq!(
                    result.metadata.get("address1").map(String::as_str),
                    Some("東京都")
                );
                assert_eq!(
                    result.metadata.get("address2").map(String::as_str),
                    Some("新宿区")
                );
                assert_eq!(
                    result.metadata.get("address3").map(String::as_str),
                    Some("新宿")
                );
                assert_eq!(
                    result.metadata.get("kana1").map(String::as_str),
                    Some("ﾄｳｷｮｳﾄ")
                );
                assert_eq!(
                    result.metadata.get("kana2").map(String::as_str),
                    Some("ｼﾝｼﾞｭｸｸ")
                );
                assert_eq!(
                    result.metadata.get("kana3").map(String::as_str),
                    Some("ｼﾝｼﾞｭｸ")
                );
                assert!(result.thumbnail.is_none());
            }
            other => panic!("expected a result, got {other:?}"),
        }
    }

    #[test]
    fn null_results_are_empty_not_an_error() {
        let body = r#"{"message":null,"results":null,"status":200}"#;
        let response = EngineResponse::new(200, API_URL, body.as_bytes().to_vec());
        let items = engine().parse(&response, &query("1010001")).unwrap();
        assert!(items.is_empty());
    }

    #[test]
    fn empty_results_are_empty_not_an_error() {
        let body = r#"{"message":null,"results":[],"status":200}"#;
        let response = EngineResponse::new(200, API_URL, body.as_bytes().to_vec());
        let items = engine().parse(&response, &query("1010001")).unwrap();
        assert!(items.is_empty());
    }

    #[test]
    fn non_json_is_a_parse_error() {
        let body = "<html><body>not json</body></html>";
        let response = EngineResponse::new(200, API_URL, body.as_bytes().to_vec());
        let error = engine().parse(&response, &query("1600022")).unwrap_err();
        assert!(matches!(error, EngineError::Parse(_)));
    }

    #[test]
    fn too_many_requests_is_reported() {
        let response = EngineResponse::new(429, API_URL, Vec::new());
        let error = engine().parse(&response, &query("1600022")).unwrap_err();
        assert!(matches!(error, EngineError::TooManyRequests));
    }
}
