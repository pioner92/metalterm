use std::fmt;

use crate::{Action, Scenario, ScenarioProfile};

/// Deterministically removes whole scenario events while retaining every checkpoint.
/// Byte actions are atoms: callers split VT sequences, Unicode scalars, and host events at
/// semantic boundaries, so minimization never mutates one valid event into a different one.
pub fn minimize_scenario<F>(
    scenario: &Scenario,
    mut reproduces: F,
) -> Result<Scenario, MinimizeError>
where
    F: FnMut(&Scenario) -> bool,
{
    if !reproduces(scenario) {
        return Err(MinimizeError::DoesNotReproduce(scenario.name().to_string()));
    }

    let mut actions = scenario.actions().to_vec();
    let mut granularity = 2usize;
    while removable_count(&actions) > 1 {
        let removable = removable_indices(&actions);
        let chunk = removable.len().div_ceil(granularity);
        let mut removed = false;
        for group in removable.chunks(chunk) {
            let candidate = without_indices(&actions, group);
            let candidate_scenario = rebuild(scenario, candidate)?;
            if reproduces(&candidate_scenario) {
                actions = candidate_scenario.actions().to_vec();
                removed = true;
                break;
            }
        }
        if removed {
            granularity = 2;
        } else if granularity >= removable.len() {
            break;
        } else {
            granularity = (granularity * 2).min(removable.len());
        }
    }

    // The final left-to-right pass is the local-minimum guarantee, independent of how the
    // coarser delta-debugging partitions happened to fall.
    loop {
        let mut removed = false;
        for index in removable_indices(&actions) {
            let candidate = without_indices(&actions, &[index]);
            let candidate_scenario = rebuild(scenario, candidate)?;
            if reproduces(&candidate_scenario) {
                actions = candidate_scenario.actions().to_vec();
                removed = true;
                break;
            }
        }
        if !removed {
            break;
        }
    }

    rebuild(scenario, actions)
}

pub fn is_local_minimum<F>(scenario: &Scenario, mut reproduces: F) -> bool
where
    F: FnMut(&Scenario) -> bool,
{
    if !reproduces(scenario) {
        return false;
    }
    removable_indices(scenario.actions())
        .into_iter()
        .all(|index| {
            rebuild(scenario, without_indices(scenario.actions(), &[index]))
                .map(|candidate| !reproduces(&candidate))
                .unwrap_or(false)
        })
}

fn removable_count(actions: &[Action]) -> usize {
    actions
        .iter()
        .filter(|action| !matches!(action, Action::Checkpoint(_)))
        .count()
}

fn removable_indices(actions: &[Action]) -> Vec<usize> {
    actions
        .iter()
        .enumerate()
        .filter_map(|(index, action)| (!matches!(action, Action::Checkpoint(_))).then_some(index))
        .collect()
}

fn without_indices(actions: &[Action], indices: &[usize]) -> Vec<Action> {
    actions
        .iter()
        .enumerate()
        .filter(|(index, _)| !indices.contains(index))
        .map(|(_, action)| action.clone())
        .collect()
}

fn rebuild(template: &Scenario, actions: Vec<Action>) -> Result<Scenario, MinimizeError> {
    match template.profile() {
        ScenarioProfile::Explicit => Ok(Scenario::explicit(template.name(), actions)),
        ScenarioProfile::ConstructorDefault => {
            Scenario::constructor_default(template.name(), actions)
                .map_err(|error| MinimizeError::InvalidCandidate(error.to_string()))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MinimizeError {
    DoesNotReproduce(String),
    InvalidCandidate(String),
}

impl fmt::Display for MinimizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DoesNotReproduce(name) => write!(f, "scenario {name:?} does not reproduce"),
            Self::InvalidCandidate(reason) => {
                write!(f, "minimizer produced an invalid candidate: {reason}")
            }
        }
    }
}

impl std::error::Error for MinimizeError {}
