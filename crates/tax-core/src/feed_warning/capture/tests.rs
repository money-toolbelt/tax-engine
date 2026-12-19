use super::*;
use serde_json::json;

#[test]
fn a_capture_names_each_warned_feed() {
    let snap = json!({ "provider": "fid", "sources": {
        "position-list/v1": { "items": [], "warnings": [
            { "code": "stale-positions", "message": "as of 2026-09-18" }
        ]},
        "brokerage-account-list/v1": { "items": [] }
    }});
    let warned = of_capture(&snap);
    assert_eq!(warned.len(), 1);
    assert_eq!(warned[0].feed, "positions");
    let said = note(&warned, "so this may miss some").unwrap();
    assert!(
        said.contains("fid positions (stale-positions: as of 2026-09-18) — so this may"),
        "{said}"
    );
    assert!(note(&[], "x").is_none());
    let sources = snap["sources"].as_object().unwrap();
    assert_eq!(
        capture_clause(sources.iter().map(|(k, v)| (k.as_str(), v))),
        "; the CLI warned the feed may be incomplete (positions: stale-positions: as of \
             2026-09-18)"
    );
    assert_eq!(capture_clause(std::iter::empty()), "");
}
