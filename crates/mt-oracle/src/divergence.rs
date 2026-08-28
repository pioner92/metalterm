use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Action, HostEvent, ResetKind, Scenario};

pub const DIVERGENCE_REGISTRY_VERSION: u16 = 1;
pub const DIVERGENCE_FIXTURE_VERSION: u16 = 1;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DivergenceRegistry {
    pub schema_version: u16,
    pub accepted_mismatches: Vec<AcceptedMismatch>,
    pub regression_invariants: Vec<RegressionInvariant>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptedMismatch {
    pub stable_id: String,
    pub predecessor_evidence_id: String,
    pub prior_verdict: String,
    pub scenario: String,
    pub checkpoint: String,
    pub left_engine: String,
    pub right_engine: String,
    pub snapshot_path: String,
    pub expected_left: Value,
    pub expected_right: Value,
    pub reason: String,
    pub owner: String,
    pub session: String,
    pub decision_link: String,
    pub review_trigger: String,
    pub minimized_fixture: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RegressionInvariant {
    pub stable_id: String,
    pub predecessor_evidence_id: String,
    pub prior_verdict: String,
    pub scenario: String,
    pub checkpoint: String,
    pub snapshot_path: String,
    pub expected_value: Value,
    pub reason: String,
    pub owner: String,
    pub session: String,
    pub decision_link: String,
    pub review_trigger: String,
    pub minimized_fixture: String,
}

impl DivergenceRegistry {
    pub fn from_json(input: &str) -> Result<Self, RegistryError> {
        let registry: Self = serde_json::from_str(input)
            .map_err(|error| RegistryError::InvalidJson(error.to_string()))?;
        registry.validate()?;
        Ok(registry)
    }

    pub fn validate(&self) -> Result<(), RegistryError> {
        if self.schema_version != DIVERGENCE_REGISTRY_VERSION {
            return Err(RegistryError::InvalidRegistry(format!(
                "unsupported registry schema {}, expected {}",
                self.schema_version, DIVERGENCE_REGISTRY_VERSION
            )));
        }
        if self.accepted_mismatches.is_empty() {
            return Err(RegistryError::InvalidRegistry(
                "registry must contain at least one accepted mismatch".to_string(),
            ));
        }

        let mut ids = BTreeSet::new();
        let mut fixtures = BTreeSet::new();
        for entry in &self.accepted_mismatches {
            validate_common(CommonFields {
                stable_id: &entry.stable_id,
                predecessor: &entry.predecessor_evidence_id,
                verdict: &entry.prior_verdict,
                scenario: &entry.scenario,
                checkpoint: &entry.checkpoint,
                path: &entry.snapshot_path,
                reason: &entry.reason,
                owner: &entry.owner,
                session: &entry.session,
                decision_link: &entry.decision_link,
                review_trigger: &entry.review_trigger,
                fixture: &entry.minimized_fixture,
            })?;
            if entry.left_engine.trim().is_empty()
                || entry.right_engine.trim().is_empty()
                || entry.left_engine == entry.right_engine
            {
                return Err(RegistryError::InvalidRegistry(format!(
                    "{} must name two distinct exact engines",
                    entry.stable_id
                )));
            }
            if entry.expected_left == entry.expected_right {
                return Err(RegistryError::Overbroad(format!(
                    "{} suppresses no exact value mismatch",
                    entry.stable_id
                )));
            }
            if !is_scalar(&entry.expected_left) || !is_scalar(&entry.expected_right) {
                return Err(RegistryError::Overbroad(format!(
                    "{} matches a whole object or category instead of one scalar leaf",
                    entry.stable_id
                )));
            }
            register_unique(&mut ids, "stable id", &entry.stable_id)?;
            register_unique(&mut fixtures, "fixture", &entry.minimized_fixture)?;
        }
        for entry in &self.regression_invariants {
            validate_common(CommonFields {
                stable_id: &entry.stable_id,
                predecessor: &entry.predecessor_evidence_id,
                verdict: &entry.prior_verdict,
                scenario: &entry.scenario,
                checkpoint: &entry.checkpoint,
                path: &entry.snapshot_path,
                reason: &entry.reason,
                owner: &entry.owner,
                session: &entry.session,
                decision_link: &entry.decision_link,
                review_trigger: &entry.review_trigger,
                fixture: &entry.minimized_fixture,
            })?;
            if !is_scalar(&entry.expected_value) {
                return Err(RegistryError::Overbroad(format!(
                    "{} protects a whole object or category instead of one scalar leaf",
                    entry.stable_id
                )));
            }
            register_unique(&mut ids, "stable id", &entry.stable_id)?;
            register_unique(&mut fixtures, "fixture", &entry.minimized_fixture)?;
        }
        Ok(())
    }

    pub fn accepted(&self, id: &str) -> Option<&AcceptedMismatch> {
        self.accepted_mismatches
            .iter()
            .find(|entry| entry.stable_id == id)
    }

    pub fn invariant(&self, id: &str) -> Option<&RegressionInvariant> {
        self.regression_invariants
            .iter()
            .find(|entry| entry.stable_id == id)
    }
}

struct CommonFields<'a> {
    stable_id: &'a str,
    predecessor: &'a str,
    verdict: &'a str,
    scenario: &'a str,
    checkpoint: &'a str,
    path: &'a str,
    reason: &'a str,
    owner: &'a str,
    session: &'a str,
    decision_link: &'a str,
    review_trigger: &'a str,
    fixture: &'a str,
}

fn validate_common(fields: CommonFields<'_>) -> Result<(), RegistryError> {
    let CommonFields {
        stable_id,
        predecessor,
        verdict,
        scenario,
        checkpoint,
        path,
        reason,
        owner,
        session,
        decision_link,
        review_trigger,
        fixture,
    } = fields;
    for (field, value) in [
        ("stable_id", stable_id),
        ("predecessor_evidence_id", predecessor),
        ("prior_verdict", verdict),
        ("scenario", scenario),
        ("checkpoint", checkpoint),
        ("reason", reason),
        ("owner", owner),
        ("session", session),
        ("decision_link", decision_link),
        ("review_trigger", review_trigger),
        ("minimized_fixture", fixture),
    ] {
        if value.trim().is_empty() {
            return Err(RegistryError::InvalidRegistry(format!(
                "{stable_id:?} has an empty {field}"
            )));
        }
    }
    if stable_id != "B3" && !stable_id.starts_with("D-") {
        return Err(RegistryError::InvalidRegistry(format!(
            "{stable_id} is neither a current D-* id nor the preserved legacy B3 id"
        )));
    }
    if !is_exact_leaf_path(path) {
        return Err(RegistryError::Overbroad(format!(
            "{stable_id} has non-leaf or wildcard snapshot path {path:?}"
        )));
    }
    if !fixture.starts_with("tests/corpus/divergences/") || !fixture.ends_with(".json") {
        return Err(RegistryError::InvalidRegistry(format!(
            "{stable_id} fixture must be one exact JSON file under tests/corpus/divergences"
        )));
    }
    Ok(())
}

fn is_exact_leaf_path(path: &str) -> bool {
    path.starts_with("$.")
        && path.matches('.').count() >= 3
        && !path.contains('*')
        && !path.contains("..")
        && !path.contains("[?")
        && !path.ends_with(']')
}

fn is_scalar(value: &Value) -> bool {
    value.is_null() || value.is_boolean() || value.is_number() || value.is_string()
}

fn register_unique(
    seen: &mut BTreeSet<String>,
    label: &str,
    value: &str,
) -> Result<(), RegistryError> {
    if !seen.insert(value.to_string()) {
        return Err(RegistryError::InvalidRegistry(format!(
            "duplicate {label} {value:?}"
        )));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedMismatch {
    pub scenario: String,
    pub checkpoint: String,
    pub left_engine: String,
    pub right_engine: String,
    pub snapshot_path: String,
    pub left: Value,
    pub right: Value,
}

pub struct RegistryAudit<'a> {
    registry: &'a DivergenceRegistry,
    matched: BTreeMap<String, usize>,
    scenario: Option<String>,
}

impl<'a> RegistryAudit<'a> {
    pub fn new(registry: &'a DivergenceRegistry) -> Self {
        Self {
            registry,
            matched: BTreeMap::new(),
            scenario: None,
        }
    }

    pub fn for_scenario(registry: &'a DivergenceRegistry, scenario: impl Into<String>) -> Self {
        Self {
            registry,
            matched: BTreeMap::new(),
            scenario: Some(scenario.into()),
        }
    }

    pub fn observe(
        &mut self,
        mismatch: &ObservedMismatch,
    ) -> Result<&AcceptedMismatch, RegistryError> {
        let matches = self
            .registry
            .accepted_mismatches
            .iter()
            .filter(|entry| exact_match(entry, mismatch))
            .collect::<Vec<_>>();
        let entry = match matches.as_slice() {
            [] => {
                return Err(RegistryError::UnknownMismatch(Box::new(mismatch.clone())));
            }
            [entry] => *entry,
            _ => {
                return Err(RegistryError::Overbroad(format!(
                    "mismatch {} at {} matched {} entries",
                    mismatch.scenario,
                    mismatch.snapshot_path,
                    matches.len()
                )));
            }
        };
        let count = self.matched.entry(entry.stable_id.clone()).or_default();
        *count += 1;
        if *count > 1 {
            return Err(RegistryError::Overbroad(format!(
                "{} matched more than one observed mismatch",
                entry.stable_id
            )));
        }
        Ok(entry)
    }

    pub fn finish(self) -> Result<(), RegistryError> {
        let stale = self
            .registry
            .accepted_mismatches
            .iter()
            .filter(|entry| {
                self.scenario
                    .as_ref()
                    .is_none_or(|scenario| &entry.scenario == scenario)
            })
            .filter(|entry| !self.matched.contains_key(&entry.stable_id))
            .map(|entry| entry.stable_id.clone())
            .collect::<Vec<_>>();
        if stale.is_empty() {
            Ok(())
        } else {
            Err(RegistryError::StaleEntries(stale))
        }
    }
}

fn exact_match(entry: &AcceptedMismatch, mismatch: &ObservedMismatch) -> bool {
    entry.scenario == mismatch.scenario
        && entry.checkpoint == mismatch.checkpoint
        && entry.left_engine == mismatch.left_engine
        && entry.right_engine == mismatch.right_engine
        && entry.snapshot_path == mismatch.snapshot_path
        && entry.expected_left == mismatch.left
        && entry.expected_right == mismatch.right
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioFixture {
    pub schema_version: u16,
    pub divergence_id: String,
    pub session: String,
    pub name: String,
    pub profile: FixtureProfile,
    pub columns: u16,
    pub rows: u16,
    pub actions: Vec<FixtureAction>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FixtureProfile {
    Explicit,
    ConstructorDefault,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum FixtureAction {
    Bytes { hex: String },
    Checkpoint { label: String },
    Resize { columns: u16, rows: u16 },
    Reset { kind: FixtureResetKind },
    HostEvent { name: String, hex: String },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FixtureResetKind {
    Soft,
    Full,
}

impl ScenarioFixture {
    pub fn from_json(input: &str) -> Result<Self, RegistryError> {
        let fixture: Self = serde_json::from_str(input)
            .map_err(|error| RegistryError::InvalidJson(error.to_string()))?;
        fixture.validate()?;
        Ok(fixture)
    }

    pub fn validate(&self) -> Result<(), RegistryError> {
        if self.schema_version != DIVERGENCE_FIXTURE_VERSION {
            return Err(RegistryError::InvalidFixture(format!(
                "unsupported fixture schema {}",
                self.schema_version
            )));
        }
        if self.divergence_id.trim().is_empty()
            || self.session.trim().is_empty()
            || self.name.trim().is_empty()
            || self.columns == 0
            || self.rows == 0
        {
            return Err(RegistryError::InvalidFixture(
                "fixture identity and geometry must be explicit".to_string(),
            ));
        }
        let checkpoints = self
            .actions
            .iter()
            .filter(|action| matches!(action, FixtureAction::Checkpoint { .. }))
            .count();
        if checkpoints != 1 {
            return Err(RegistryError::InvalidFixture(format!(
                "{} must contain exactly one checkpoint, found {checkpoints}",
                self.divergence_id
            )));
        }
        for action in &self.actions {
            match action {
                FixtureAction::Bytes { hex } | FixtureAction::HostEvent { hex, .. } => {
                    decode_hex(hex)?;
                }
                FixtureAction::Checkpoint { label } if label.trim().is_empty() => {
                    return Err(RegistryError::InvalidFixture(
                        "checkpoint label must not be empty".to_string(),
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn scenario(&self) -> Result<Scenario, RegistryError> {
        let actions =
            self.actions
                .iter()
                .map(|action| match action {
                    FixtureAction::Bytes { hex } => decode_hex(hex).map(Action::Bytes),
                    FixtureAction::Checkpoint { label } => Ok(Action::checkpoint(label)),
                    FixtureAction::Resize { columns, rows } => Ok(Action::resize(*columns, *rows)),
                    FixtureAction::Reset { kind } => Ok(Action::reset(match kind {
                        FixtureResetKind::Soft => ResetKind::Soft,
                        FixtureResetKind::Full => ResetKind::Full,
                    })),
                    FixtureAction::HostEvent { name, hex } => decode_hex(hex)
                        .map(|payload| Action::host_event(HostEvent::new(name, payload))),
                })
                .collect::<Result<Vec<_>, _>>()?;
        match self.profile {
            FixtureProfile::Explicit => Ok(Scenario::explicit(&self.name, actions)),
            FixtureProfile::ConstructorDefault => {
                Scenario::constructor_default(&self.name, actions)
                    .map_err(|error| RegistryError::InvalidFixture(error.to_string()))
            }
        }
    }
}

fn decode_hex(input: &str) -> Result<Vec<u8>, RegistryError> {
    if !input.len().is_multiple_of(2) || !input.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(RegistryError::InvalidFixture(format!(
            "invalid compact hex bytes {input:?}"
        )));
    }
    (0..input.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&input[index..index + 2], 16)
                .map_err(|error| RegistryError::InvalidFixture(error.to_string()))
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryError {
    InvalidJson(String),
    InvalidRegistry(String),
    InvalidFixture(String),
    UnknownMismatch(Box<ObservedMismatch>),
    StaleEntries(Vec<String>),
    Overbroad(String),
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson(reason) => write!(f, "invalid registry JSON: {reason}"),
            Self::InvalidRegistry(reason) => write!(f, "invalid divergence registry: {reason}"),
            Self::InvalidFixture(reason) => write!(f, "invalid divergence fixture: {reason}"),
            Self::UnknownMismatch(mismatch) => write!(
                f,
                "unknown mismatch in {} at {}: {} != {}",
                mismatch.scenario, mismatch.snapshot_path, mismatch.left, mismatch.right
            ),
            Self::StaleEntries(ids) => write!(f, "stale registry entries: {}", ids.join(", ")),
            Self::Overbroad(reason) => write!(f, "overbroad divergence entry: {reason}"),
        }
    }
}

impl std::error::Error for RegistryError {}
