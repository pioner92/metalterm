use mt_core::width::{
    UNICODE_DATA_VERSION, UNICODE_GHOSTTY_COMMIT, UNICODE_GHOSTTY_UUCODE_VERSION,
    UNICODE_WIDTH_RUNTIME_VERSION,
};
use serde_json::Value;

const PROVENANCE: &str = include_str!("corpus/unicode/property-provenance.json");

#[test]
fn unicode_property_versions_and_skew_are_explicit() {
    let value: Value = serde_json::from_str(PROVENANCE).expect("valid Unicode provenance JSON");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["generated"]["unicode_version"], UNICODE_DATA_VERSION);
    assert_eq!(
        value["mt_core_runtime"]["unicode_version"],
        UNICODE_WIDTH_RUNTIME_VERSION
    );
    assert_eq!(value["ghostty"]["commit"], UNICODE_GHOSTTY_COMMIT);
    assert_eq!(
        value["ghostty"]["uucode_version"],
        UNICODE_GHOSTTY_UUCODE_VERSION
    );
    assert_eq!(
        value["version_skew"]["generated_vs_mt_core_runtime"],
        "none"
    );
    assert_eq!(value["version_skew"]["generated_vs_ghostty_uucode"], "none");
}
