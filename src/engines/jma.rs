// SPDX-License-Identifier: AGPL-3.0-or-later
//! JMA earthquake information engine (no upstream searx equivalent).
// engine-id: jma
//!
//! The Japan Meteorological Agency publishes its recent quake reports as one
//! JSON list at `/bosai/quake/data/list.json` (newest first, a few hundred
//! entries). Each entry carries the report type (`ttl`), the hypocenter name
//! (`anm`), the magnitude (`mag`, a string), the maximum intensity (`maxi`)
//! and the publication time (`rdt`, RFC 3339).
//!
//! Each entry also names its per-report JSON file (`json`). When that name is
//! a safe relative filename, the result links to the report document under
//! `/bosai/quake/data/`; entries without a usable name fall back to the quake
//! information entry page.
//!
//! The feed is unfiltered — it holds every report type — so a query that names
//! something specific (a place, a magnitude) narrows it here, while a bare
//! 「地震」 / `quake` leaves the newest reports untouched. The list is capped
//! at `per_page` (default 10).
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
    categories: &["general", "news"],
    shortcut: "jma",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 8.0,
};

const FEED_URL: &str = "https://www.jma.go.jp/bosai/quake/data/list.json";
const DETAIL_URL: &str = "https://www.jma.go.jp/bosai/quake/data/";
const ENTRY_URL: &str = "https://www.jma.go.jp/bosai/quake/";

/// Query words that describe the feed itself rather than one event. A query
/// made only of these keeps the feed unfiltered.
const GENERIC_TOKENS: &[&str] = &[
    "地震",
    "quake",
    "震源",
    "震度",
    "情報",
    "震源・震度情報",
    "気象庁",
    "jma",
];

/// Fold the differences that show up between a query and a feed entry: full
/// width ASCII, whitespace and case.
fn normalise(value: &str) -> String {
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

/// Specific query tokens worth filtering on, normalised like the entries.
fn specific_tokens(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(normalise)
        .filter(|token| !token.is_empty() && !GENERIC_TOKENS.contains(&token.as_str()))
        .collect()
}

/// `ift` and `rdt` keep reports on the same event distinct in the title.
fn report_detail(info_type: &str, rdt: &str) -> Option<String> {
    let mut parts = Vec::new();
    let info_type = info_type.trim();
    if !info_type.is_empty() {
        parts.push(info_type.to_string());
    }
    let rdt = rdt.trim();
    if !rdt.is_empty() {
        let stamp = if rdt.len() >= 16
            && rdt.is_char_boundary(10)
            && rdt.is_char_boundary(16)
            && rdt.as_bytes()[10] == b'T'
        {
            format!("{} {}", &rdt[..10], &rdt[11..16])
        } else {
            rdt.to_string()
        };
        parts.push(stamp);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

/// Whether `name` is a plain relative JSON filename safe to append to the
/// JMA data directory URL.
fn safe_report_filename(name: &str) -> bool {
    name.len() > ".json".len()
        && name.ends_with(".json")
        && !name.contains("..")
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.')
        })
}

/// Per-report URL when the feed supplies a safe `json` filename, otherwise
/// the shared quake information entry page.
fn report_url(report_json: &str) -> String {
    let name = report_json.trim();
    if safe_report_filename(name) {
        format!("{DETAIL_URL}{name}")
    } else {
        ENTRY_URL.to_string()
    }
}

/// 気象庁, the Japan Meteorological Agency, recent quake reports.
pub struct Jma {
    meta: EngineMeta,
    per_page: usize,
}

impl Jma {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            per_page: config.opt_i64("per_page").unwrap_or(10).max(1) as usize,
        }))
    }
}

impl Engine for Jma {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, _query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        Ok(EngineRequest::get(FEED_URL).header("Accept", "application/json"))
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
        let json = response.json()?;
        let Some(items) = json.as_array() else {
            return Ok(Vec::new());
        };
        let tokens = specific_tokens(&query.query_text());
        let mut results = Vec::new();
        for item in items {
            let ttl = json_str(item, "ttl");
            let hypocenter = json_str(item, "anm");
            let magnitude = json_str(item, "mag");
            let max_intensity = json_str(item, "maxi");
            // `ift` is the report kind (発表 / 訂正), distinct from `ttl`.
            let info_type = json_str(item, "ift");
            let event_id = json_str(item, "eid");
            let published = json_str(item, "rdt");
            let report_json = json_str(item, "json");

            if !tokens.is_empty() {
                let haystack = [
                    ttl.as_str(),
                    hypocenter.as_str(),
                    magnitude.as_str(),
                    max_intensity.as_str(),
                    event_id.as_str(),
                ]
                .join(" ");
                let haystack = normalise(&haystack);
                if !tokens.iter().all(|token| haystack.contains(token)) {
                    continue;
                }
            }

            // Every feed entry's `ttl` is the same ("震源・震度情報"), so the
            // title has to name the event and the report itself to stay
            // distinct across results.
            let base_title = if ttl.trim().is_empty() {
                hypocenter.clone()
            } else if hypocenter.trim().is_empty() {
                ttl.clone()
            } else if magnitude.trim().is_empty() {
                format!("{}（{}）", ttl.trim(), hypocenter.trim())
            } else {
                format!(
                    "{}（{} M{}）",
                    ttl.trim(),
                    hypocenter.trim(),
                    magnitude.trim()
                )
            };
            let detail = report_detail(&info_type, &published);
            let title = if let Some(prefix) = base_title.strip_suffix('）') {
                match detail.as_deref() {
                    Some(detail) => format!("{prefix} / {detail}）"),
                    None => base_title.clone(),
                }
            } else {
                match detail.as_deref() {
                    Some(detail) if !base_title.trim().is_empty() => {
                        format!("{}（{}）", base_title.trim(), detail)
                    }
                    _ => base_title.clone(),
                }
            };
            if title.trim().is_empty() {
                continue;
            }

            let mut parts: Vec<String> = Vec::new();
            if !hypocenter.trim().is_empty() {
                parts.push(hypocenter.clone());
            }
            if !magnitude.trim().is_empty() {
                parts.push(format!("マグニチュード {magnitude}"));
            }
            if !max_intensity.trim().is_empty() {
                parts.push(format!("最大震度 {max_intensity}"));
            }
            let content = if parts.is_empty() {
                "地震情報".to_string()
            } else {
                format!("地震情報 / {}", parts.join(" / "))
            };
            results.push(
                ResultBuilder::new(report_url(&report_json), title)
                    .content(content)
                    .published_date(published)
                    .metadata("magnitude", magnitude)
                    .metadata("max_intensity", max_intensity)
                    .metadata("hypocenter", hypocenter)
                    .metadata("event_id", event_id)
                    .metadata("info_type", info_type)
                    .metadata("serial", json_str(item, "ser"))
                    .build(),
            );
            if results.len() >= self.per_page {
                break;
            }
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed from the live feed: the first entry from the spec, one Tokyo
    /// entry, and one entry without a report type.
    const FIXTURE: &str = r#"[
      {"ctt":"20261108020645","eid":"20261108020357","rdt":"2026-11-08T02:06:00+09:00","ttl":"震源・震度情報","ift":"発表","ser":"1","at":"2026-11-08T02:03:00+09:00","anm":"愛知県東部","acd":"450","cod":"+34.9+137.6-40000/","mag":"3.3","maxi":"2","json":"20261108020645_20261108020357_VXSE5k_1.json"},
      {"ctt":"20261107120000","eid":"20261107115800","rdt":"2026-11-07T12:00:00+09:00","ttl":"震源・震度情報","at":"2026-11-07T11:58:00+09:00","anm":"東京都23区","mag":"2.4","maxi":"1","json":"20261107120000_20261107115800_TEST01_1.json"},
      {"ctt":"20261106120000","eid":"20261106115800","rdt":"2026-11-06T12:00:00+09:00","ttl":"","at":"2026-11-06T11:58:00+09:00","anm":"沖縄県石垣島近傍","mag":"4.0","maxi":""}
    ]"#;

    fn engine_with(extra: &[(&str, toml::Value)]) -> Arc<Jma> {
        let mut config = EngineConfig::new("jma", "jma", "jma", &["general", "news"]);
        for (key, value) in extra {
            config.extra.insert((*key).to_string(), value.clone());
        }
        Jma::from_config(&config).unwrap()
    }

    fn engine() -> Arc<Jma> {
        engine_with(&[])
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &crate::engine::EngineRegistry::default(), &[])
    }

    fn parse(fixture: &str, text: &str, engine: Arc<Jma>) -> Vec<EngineItem> {
        let response = EngineResponse::new(200, FEED_URL, fixture.as_bytes().to_vec());
        engine.parse(&response, &query(text)).unwrap()
    }

    #[test]
    fn builds_the_feed_request() {
        let request = engine().build_request(&query("地震"), 1).unwrap();
        assert_eq!(request.url, FEED_URL);
        assert_eq!(
            request
                .headers
                .get("accept")
                .map(|value| value.to_str().unwrap()),
            Some("application/json")
        );
    }

    #[test]
    fn parses_the_feed_items() {
        let items = parse(FIXTURE, "地震", engine());
        assert_eq!(items.len(), 3);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(
                    result.title,
                    "震源・震度情報（愛知県東部 M3.3 / 発表 2026-11-08 02:06）"
                );
                assert_eq!(
                    result.url,
                    format!("{DETAIL_URL}20261108020645_20261108020357_VXSE5k_1.json")
                );
                assert_eq!(
                    result.content,
                    "地震情報 / 愛知県東部 / マグニチュード 3.3 / 最大震度 2"
                );
                assert_eq!(
                    result.published_date.as_deref(),
                    Some("2026-11-08T02:06:00+09:00")
                );
                assert_eq!(
                    result.metadata.get("magnitude").map(String::as_str),
                    Some("3.3")
                );
                assert_eq!(
                    result.metadata.get("max_intensity").map(String::as_str),
                    Some("2")
                );
                assert_eq!(
                    result.metadata.get("hypocenter").map(String::as_str),
                    Some("愛知県東部")
                );
                assert_eq!(
                    result.metadata.get("event_id").map(String::as_str),
                    Some("20261108020357")
                );
                // `info_type` is the report kind, not the title again.
                assert_eq!(
                    result.metadata.get("info_type").map(String::as_str),
                    Some("発表")
                );
                assert_eq!(result.metadata.get("serial").map(String::as_str), Some("1"));
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn an_entry_without_a_type_falls_back_to_the_hypocenter() {
        let items = parse(FIXTURE, "地震", engine());
        match &items[2] {
            EngineItem::Result(result) => {
                assert_eq!(result.title, "沖縄県石垣島近傍（2026-11-06 12:00）");
                assert_eq!(
                    result.content,
                    "地震情報 / 沖縄県石垣島近傍 / マグニチュード 4.0"
                );
                assert!(!result.metadata.contains_key("max_intensity"));
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn report_urls_are_per_entry_and_unsafe_filenames_fall_back() {
        let fixture = r#"[
          {"json":"20261108020645_20261108020357_VXSE5k_1.json","rdt":"2026-11-08T02:06:00+09:00","ttl":"震源・震度情報","ift":"発表","anm":"新潟県下越地方","mag":"2.3","maxi":"1"},
          {"json":"20261108020645_20261108020357_VXSE5k_2.json","rdt":"2026-11-08T02:07:00+09:00","ttl":"震源・震度情報","ift":"訂正","anm":"熊本県天草・芦北地方","mag":"2.6","maxi":"1"},
          {"rdt":"2026-11-08T02:08:00+09:00","ttl":"震源・震度情報","anm":"東京都23区","mag":"2.4","maxi":"1"},
          {"json":"../x.json","rdt":"2026-11-08T02:09:00+09:00","ttl":"震源・震度情報","anm":"大阪府北部","mag":"2.5","maxi":"1"},
          {"json":"a/b.json","rdt":"2026-11-08T02:10:00+09:00","ttl":"震源・震度情報","anm":"京都府南部","mag":"2.2","maxi":"1"}
        ]"#;
        let items = parse(fixture, "地震", engine());
        let results: Vec<_> = items
            .iter()
            .map(|item| match item {
                EngineItem::Result(result) => result,
                _ => panic!("expected a result"),
            })
            .collect();
        assert_eq!(results.len(), 5);
        assert_eq!(
            results[0].url,
            format!("{DETAIL_URL}20261108020645_20261108020357_VXSE5k_1.json")
        );
        assert_eq!(
            results[1].url,
            format!("{DETAIL_URL}20261108020645_20261108020357_VXSE5k_2.json")
        );
        assert_ne!(results[0].url, results[1].url);
        for result in &results[2..] {
            assert_eq!(result.url, ENTRY_URL);
        }
        assert!(results[0].title.contains("新潟県下越地方"));
        assert!(results[0].content.contains("新潟県下越地方"));
        assert!(results[1].title.contains("熊本県天草・芦北地方"));
        assert!(results[1].content.contains("熊本県天草・芦北地方"));
    }

    #[test]
    fn titles_are_distinct_and_pass_the_quality_check() {
        use std::collections::HashSet;

        let items = parse(FIXTURE, "地震", engine());
        let titles: Vec<&str> = items
            .iter()
            .filter_map(|item| match item {
                EngineItem::Result(result) => Some(result.title.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(titles.len(), 3);
        let unique: HashSet<&str> = titles.iter().copied().collect();
        assert_eq!(unique.len(), titles.len());
        assert_eq!(
            crate::quality::inspect(&query("地震"), &items),
            None,
            "distinct titles must pass the repeated-results check"
        );

        // An entry without a hypocenter falls back to `ttl`.
        let items = parse(
            r#"[{"ttl":"震源・震度情報","anm":"","mag":"3.0"}]"#,
            "地震",
            engine(),
        );
        match &items[0] {
            EngineItem::Result(result) => assert_eq!(result.title, "震源・震度情報"),
            _ => panic!("expected a result"),
        }
        // Both empty: skipped.
        assert!(parse(r#"[{"ttl":"","anm":"","mag":"3.0"}]"#, "地震", engine()).is_empty());
    }

    #[test]
    fn repeated_events_with_distinct_report_details_pass_the_quality_check() {
        let fixture = r#"[
          {"rdt":"2026-11-08T02:06:00+09:00","ttl":"震源・震度情報","ift":"発表","anm":"神奈川県東部","mag":"4.3","maxi":"3"},
          {"rdt":"2026-11-08T02:10:00+09:00","ttl":"震源・震度情報","ift":"訂正","anm":"神奈川県東部","mag":"4.3","maxi":"3"},
          {"rdt":"2026-11-08T02:14:00+09:00","ttl":"震源・震度情報","ift":"発表","anm":"神奈川県東部","mag":"4.3","maxi":"3"},
          {"rdt":"2026-11-08T02:18:00+09:00","ttl":"震源・震度情報","ift":"訂正","anm":"神奈川県東部","mag":"4.3","maxi":"3"},
          {"rdt":"2026-11-08T02:22:00+09:00","ttl":"震源・震度情報","ift":"発表","anm":"神奈川県東部","mag":"4.3","maxi":"3"},
          {"rdt":"2026-11-08T02:26:00+09:00","ttl":"震源・震度情報","ift":"訂正","anm":"神奈川県東部","mag":"4.3","maxi":"3"}
        ]"#;
        let items = parse(fixture, "地震", engine());
        assert_eq!(items.len(), 6);
        assert_eq!(
            crate::quality::inspect(&query("地震"), &items),
            None,
            "same ttl/anm/mag entries with different ift/rdt must stay distinct and related"
        );
    }

    #[test]
    fn a_generic_query_keeps_the_whole_feed() {
        for text in ["地震", "quake", "地震 情報", ""] {
            assert_eq!(parse(FIXTURE, text, engine()).len(), 3, "query: {text}");
        }
    }

    #[test]
    fn a_specific_query_narrows_the_feed() {
        let items = parse(FIXTURE, "愛知県", engine());
        assert_eq!(items.len(), 1);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(
                    result.title,
                    "震源・震度情報（愛知県東部 M3.3 / 発表 2026-11-08 02:06）"
                );
                assert_eq!(
                    result.metadata.get("hypocenter").map(String::as_str),
                    Some("愛知県東部")
                );
            }
            _ => panic!("expected a result"),
        }
        assert!(parse(FIXTURE, "存在しない場所", engine()).is_empty());
    }

    #[test]
    fn per_page_caps_the_results() {
        let items = parse(
            FIXTURE,
            "地震",
            engine_with(&[("per_page", toml::Value::Integer(2))]),
        );
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn an_empty_feed_is_not_an_error() {
        assert!(parse("[]", "地震", engine()).is_empty());
    }

    #[test]
    fn rate_limiting_is_reported() {
        let response = EngineResponse::new(429, FEED_URL, b"{}".to_vec());
        assert!(matches!(
            engine().parse(&response, &query("地震")),
            Err(EngineError::TooManyRequests)
        ));
    }

    #[test]
    fn a_forbidden_feed_is_reported() {
        let response = EngineResponse::new(403, FEED_URL, b"{}".to_vec());
        assert!(matches!(
            engine().parse(&response, &query("地震")),
            Err(EngineError::AccessDenied)
        ));
    }

    #[test]
    fn a_non_json_answer_is_a_parse_error() {
        let response = EngineResponse::new(200, FEED_URL, b"<html>nope</html>".to_vec());
        assert!(matches!(
            engine().parse(&response, &query("地震")),
            Err(EngineError::Parse(_))
        ));
    }
}
