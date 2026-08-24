use mt_oracle::{
    Action, DivergenceRegistry, ObservedMismatch, RegistryAudit, RegistryError, Scenario,
    ScenarioFixture, is_local_minimum, minimize_scenario,
};
use serde_json::json;

const REGISTRY: &str = include_str!("corpus/divergences/registry.json");
const B2: &str = include_str!("corpus/divergences/d-combine-cap.json");
const B3: &str = include_str!("corpus/divergences/b3-deferred-wrap-el.json");
const ZWJ: &str = include_str!("corpus/divergences/d-grapheme-zwj.json");

#[test]
fn registry_and_fixtures_form_a_one_to_one_corpus() {
    let registry = DivergenceRegistry::from_json(REGISTRY).expect("valid narrow registry");
    let fixtures = [
        ("tests/corpus/divergences/d-combine-cap.json", B2),
        ("tests/corpus/divergences/b3-deferred-wrap-el.json", B3),
        ("tests/corpus/divergences/d-grapheme-zwj.json", ZWJ),
    ]
    .map(|(path, json)| {
        (
            path,
            ScenarioFixture::from_json(json).expect("valid scenario fixture"),
        )
    });

    let registry_paths = registry
        .accepted_mismatches
        .iter()
        .map(|entry| (&entry.stable_id, &entry.minimized_fixture))
        .chain(
            registry
                .regression_invariants
                .iter()
                .map(|entry| (&entry.stable_id, &entry.minimized_fixture)),
        )
        .collect::<Vec<_>>();
    assert_eq!(registry_paths.len(), fixtures.len());
    for (path, fixture) in fixtures {
        assert_eq!(fixture.session, "S003");
        let matching = registry_paths
            .iter()
            .filter(|(id, _)| *id == &fixture.divergence_id)
            .collect::<Vec<_>>();
        assert_eq!(
            matching.len(),
            1,
            "{} must map to exactly one registry entry",
            fixture.divergence_id
        );
        assert_eq!(matching[0].1.as_str(), path);
        fixture.scenario().expect("fixture builds an S002 scenario");
    }
}

#[test]
fn unknown_mismatches_and_stale_entries_fail_closed() {
    let registry = DivergenceRegistry::from_json(REGISTRY).unwrap();
    let mut audit = RegistryAudit::new(&registry);
    let unknown = ObservedMismatch {
        scenario: "new-case".to_string(),
        checkpoint: "end".to_string(),
        left_engine: "mt-core".to_string(),
        right_engine: "libghostty-vt".to_string(),
        snapshot_path: "$.viewport[0].cells[1].grapheme".to_string(),
        left: json!("x"),
        right: json!("y"),
    };
    assert!(matches!(
        audit.observe(&unknown),
        Err(RegistryError::UnknownMismatch(_))
    ));

    let audit = RegistryAudit::new(&registry);
    assert!(matches!(
        audit.finish(),
        Err(RegistryError::StaleEntries(ids)) if ids == ["D-COMBINE-CAP", "B3"]
    ));
}

#[test]
fn wildcard_category_and_unknown_field_entries_are_rejected() {
    let wildcard = REGISTRY.replace(
        "$.viewport[0].cells[0].grapheme",
        "$.viewport[*].cells[*].grapheme",
    );
    assert!(matches!(
        DivergenceRegistry::from_json(&wildcard),
        Err(RegistryError::Overbroad(_))
    ));

    let mut whole_category = DivergenceRegistry::from_json(REGISTRY).unwrap();
    whole_category.accepted_mismatches[0].snapshot_path = "$.screens.primary.viewport".to_string();
    whole_category.accepted_mismatches[0].expected_left = json!({ "rows": [] });
    whole_category.accepted_mismatches[0].expected_right = json!({ "rows": ["anything"] });
    assert!(matches!(
        whole_category.validate(),
        Err(RegistryError::Overbroad(_))
    ));

    let unknown_field = REGISTRY.replacen(
        "\"schema_version\": 1,",
        "\"schema_version\": 1, \"suppress_everything\": true,",
        1,
    );
    assert!(matches!(
        DivergenceRegistry::from_json(&unknown_field),
        Err(RegistryError::InvalidJson(_))
    ));
}

#[test]
fn minimizer_is_deterministic_checkpoint_preserving_and_locally_minimal() {
    let scenario = Scenario::explicit(
        "event-aware",
        vec![
            Action::bytes(b"noise-a"),
            Action::resize(80, 24),
            Action::checkpoint("before"),
            Action::bytes(b"trigger"),
            Action::checkpoint("after"),
            Action::bytes(b"noise-b"),
        ],
    );
    let reproduces = |candidate: &Scenario| {
        candidate
            .actions()
            .iter()
            .any(|action| matches!(action, Action::Bytes(bytes) if bytes == b"trigger"))
    };

    let first = minimize_scenario(&scenario, reproduces).unwrap();
    let second = minimize_scenario(&scenario, reproduces).unwrap();
    assert_eq!(first.actions(), second.actions());
    assert_eq!(
        first
            .actions()
            .iter()
            .filter(|action| matches!(action, Action::Checkpoint(_)))
            .count(),
        2,
        "checkpoints are protected observations, not removable bytes"
    );
    assert!(
        first
            .actions()
            .iter()
            .any(|action| matches!(action, Action::Bytes(bytes) if bytes == b"trigger"))
    );
    assert_eq!(first.actions().len(), 3);
    assert!(is_local_minimum(&first, reproduces));
}

#[test]
fn minimizer_refuses_to_invent_a_reproducer() {
    let scenario = Scenario::explicit(
        "green",
        vec![Action::bytes(b"ordinary"), Action::checkpoint("end")],
    );
    assert!(minimize_scenario(&scenario, |_| false).is_err());
}
