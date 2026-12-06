//! Contract fixture tests: frozen JSON fixtures must keep deserializing and must
//! round-trip losslessly. A failure here means a breaking contract change that
//! needs contract-owner approval and a `CONTRACT_VERSION` bump.

use serde::Serialize;
use serde::de::DeserializeOwned;
use std::path::PathBuf;
use trantor_domain::{
    ChangeKind, DomainEvent, EventEnvelope, EventSource, ExtractorStatus, FileRecord, FileState,
    HashState, IndexStage, MatchKind, SearchHit, SearchMode, SearchRequest,
};

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/contracts")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(name: &str) -> T {
    let original: T = serde_json::from_str(&fixture(name)).expect("fixture deserializes");
    let json = serde_json::to_string(&original).expect("serialize");
    let again: T = serde_json::from_str(&json).expect("re-deserialize");
    assert_eq!(original, again, "{name} does not round-trip");
    // Semantic equality with the frozen fixture (ignores formatting).
    let a: serde_json::Value = serde_json::from_str(&fixture(name)).expect("json");
    let b: serde_json::Value = serde_json::from_str(&json).expect("json");
    assert_eq!(a, b, "{name} serialized form drifted from fixture");
    original
}

#[test]
fn search_request_fixture() {
    let r: SearchRequest = round_trip("search_request.json");
    assert_eq!(r.mode, SearchMode::Filename);
    assert_eq!(r.filters.extensions, vec!["xlsx".to_owned()]);
    assert!(r.validate().is_ok());
}

#[test]
fn file_record_fixture() {
    let f: FileRecord = round_trip("file_record.json");
    assert_eq!(f.state, FileState::Present);
    assert_eq!(f.stage, IndexStage::Metadata);
    assert_eq!(f.extractor, ExtractorStatus::Pending);
    assert_eq!(f.content_hash, HashState::NotHashed);
    assert_eq!(f.file_name(), "budget_final2.xlsx");
}

#[test]
fn search_hit_fixture() {
    let h: SearchHit = round_trip("search_hit.json");
    assert_eq!(h.match_kind, MatchKind::ExactFilename);
}

#[test]
fn event_envelope_fixture() {
    let e: EventEnvelope = round_trip("event_envelope.json");
    assert_eq!(e.source, EventSource::Watcher);
    assert_eq!(e.schema_version, trantor_domain::CONTRACT_VERSION);
    match e.event {
        DomainEvent::FileChanged { change, .. } => assert_eq!(change, ChangeKind::Renamed),
        other => panic!("unexpected event {other:?}"),
    }
}

#[test]
fn unknown_enum_values_are_rejected() {
    let bad = fixture("search_request.json").replace("\"filename\"", "\"telepathy\"");
    assert!(serde_json::from_str::<SearchRequest>(&bad).is_err());
}
