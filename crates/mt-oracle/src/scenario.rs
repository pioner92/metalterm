use std::fmt;

pub const CONSTRUCTOR_DEFAULT_CHECKPOINT: &str = "constructor-default";
const MAX_CHUNK_SIZE: usize = 8;
const DEFAULT_CHUNK_SEED: u64 = 0x6d74_2d6f_7261_636c;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetKind {
    Soft,
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostEvent {
    name: String,
    payload: Vec<u8>,
}

impl HostEvent {
    pub fn new(name: impl Into<String>, payload: impl AsRef<[u8]>) -> Self {
        Self {
            name: name.into(),
            payload: payload.as_ref().to_vec(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Bytes(Vec<u8>),
    Checkpoint(String),
    Resize { cols: u16, rows: u16 },
    Reset(ResetKind),
    HostEvent(HostEvent),
}

impl Action {
    pub fn bytes(bytes: impl AsRef<[u8]>) -> Self {
        Self::Bytes(bytes.as_ref().to_vec())
    }

    pub fn checkpoint(label: impl Into<String>) -> Self {
        Self::Checkpoint(label.into())
    }

    pub fn resize(cols: u16, rows: u16) -> Self {
        Self::Resize { cols, rows }
    }

    pub fn reset(kind: ResetKind) -> Self {
        Self::Reset(kind)
    }

    pub fn host_event(event: HostEvent) -> Self {
        Self::HostEvent(event)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScenarioProfile {
    Explicit,
    ConstructorDefault,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scenario {
    name: String,
    profile: ScenarioProfile,
    actions: Vec<Action>,
}

impl Scenario {
    pub fn explicit(name: impl Into<String>, actions: Vec<Action>) -> Self {
        Self {
            name: name.into(),
            profile: ScenarioProfile::Explicit,
            actions,
        }
    }

    pub fn constructor_default(
        name: impl Into<String>,
        actions: Vec<Action>,
    ) -> Result<Self, ScenarioError> {
        let scenario = Self {
            name: name.into(),
            profile: ScenarioProfile::ConstructorDefault,
            actions,
        };
        scenario.validate_constructor_default()?;
        Ok(scenario)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn profile(&self) -> ScenarioProfile {
        self.profile
    }

    pub fn actions(&self) -> &[Action] {
        &self.actions
    }

    fn validate_constructor_default(&self) -> Result<(), ScenarioError> {
        let bytes: Vec<u8> = self
            .actions
            .iter()
            .filter_map(|action| match action {
                Action::Bytes(bytes) => Some(bytes.as_slice()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect();
        if sets_private_mode_2027(&bytes) {
            return Err(ScenarioError::InvalidScenario {
                scenario: self.name.clone(),
                reason: "constructor-default scenarios must not set or reset private mode 2027"
                    .to_string(),
            });
        }
        Ok(())
    }
}

pub trait ScenarioEngine {
    type Snapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String>;
    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String>;
    fn reset(&mut self, kind: ResetKind) -> Result<(), String>;
    fn host_event(&mut self, event: &HostEvent) -> Result<(), String>;
    fn snapshot(&mut self) -> Result<Self::Snapshot, String>;
}

pub struct EngineSpec<'a, S> {
    name: String,
    factory: Box<dyn Fn() -> Box<dyn ScenarioEngine<Snapshot = S> + 'a> + 'a>,
}

impl<'a, S: 'a> EngineSpec<'a, S> {
    pub fn new<E, F>(name: impl Into<String>, factory: F) -> Self
    where
        E: ScenarioEngine<Snapshot = S> + 'a,
        F: Fn() -> E + 'a,
    {
        Self {
            name: name.into(),
            factory: Box::new(move || Box::new(factory())),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputLayout {
    Whole,
    Byte,
    Chunked { seed: u64 },
}

impl fmt::Display for InputLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Whole => f.write_str("whole"),
            Self::Byte => f.write_str("byte"),
            Self::Chunked { seed } => write!(f, "chunked(seed={seed})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComparisonPhase {
    LayoutInvariance {
        engine: String,
        baseline: InputLayout,
        candidate: InputLayout,
    },
    CrossEngine {
        baseline_engine: String,
        candidate_engine: String,
        layout: InputLayout,
    },
}

impl fmt::Display for ComparisonPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LayoutInvariance {
                engine,
                baseline,
                candidate,
            } => write!(
                f,
                "layout invariance for engine {engine}: {baseline} vs {candidate}"
            ),
            Self::CrossEngine {
                baseline_engine,
                candidate_engine,
                layout,
            } => write!(
                f,
                "cross-engine comparison at {layout}: {baseline_engine} vs {candidate_engine}"
            ),
        }
    }
}

#[derive(Debug)]
pub struct CapturedCheckpoint<S> {
    label: String,
    action_index: usize,
    snapshot: S,
}

impl<S> CapturedCheckpoint<S> {
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn action_index(&self) -> usize {
        self.action_index
    }

    pub fn snapshot(&self) -> &S {
        &self.snapshot
    }
}

#[derive(Debug)]
pub struct EngineRun<S> {
    engine: String,
    layout: InputLayout,
    checkpoints: Vec<CapturedCheckpoint<S>>,
}

impl<S> EngineRun<S> {
    pub fn engine(&self) -> &str {
        &self.engine
    }

    pub fn layout(&self) -> &InputLayout {
        &self.layout
    }

    pub fn checkpoints(&self) -> &[CapturedCheckpoint<S>] {
        &self.checkpoints
    }
}

#[derive(Debug)]
pub struct ScenarioReport<S> {
    scenario: String,
    runs: Vec<EngineRun<S>>,
}

impl<S> ScenarioReport<S> {
    pub fn scenario(&self) -> &str {
        &self.scenario
    }

    pub fn runs(&self) -> &[EngineRun<S>] {
        &self.runs
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScenarioError {
    InvalidScenario {
        scenario: String,
        reason: String,
    },
    Execution {
        scenario: String,
        engine: String,
        layout: InputLayout,
        action_index: usize,
        action: String,
        reason: String,
    },
    Comparison {
        scenario: String,
        phase: Box<ComparisonPhase>,
        checkpoint: String,
        reason: String,
    },
}

impl fmt::Display for ScenarioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScenario { scenario, reason } => {
                write!(f, "scenario {scenario:?} is invalid: {reason}")
            }
            Self::Execution {
                scenario,
                engine,
                layout,
                action_index,
                action,
                reason,
            } => write!(
                f,
                "scenario {scenario:?}, engine {engine}, layout {layout}, action \
                 {action_index} ({action}): {reason}"
            ),
            Self::Comparison {
                scenario,
                phase,
                checkpoint,
                reason,
            } => write!(
                f,
                "scenario {scenario:?}, {phase}, checkpoint {checkpoint:?}: {reason}"
            ),
        }
    }
}

impl std::error::Error for ScenarioError {}

#[derive(Clone, Debug)]
pub struct ScenarioRunner {
    chunk_seeds: Vec<u64>,
}

impl ScenarioRunner {
    pub fn new(seeds: impl IntoIterator<Item = u64>) -> Self {
        let mut chunk_seeds = Vec::new();
        for seed in seeds {
            if !chunk_seeds.contains(&seed) {
                chunk_seeds.push(seed);
            }
        }
        if chunk_seeds.is_empty() {
            chunk_seeds.push(DEFAULT_CHUNK_SEED);
        }
        Self { chunk_seeds }
    }

    pub fn layouts(&self) -> Vec<InputLayout> {
        let mut layouts = vec![InputLayout::Whole, InputLayout::Byte];
        layouts.extend(
            self.chunk_seeds
                .iter()
                .copied()
                .map(|seed| InputLayout::Chunked { seed }),
        );
        layouts
    }

    pub fn run<S, C>(
        &self,
        scenario: &Scenario,
        engines: &[EngineSpec<'_, S>],
        compare: C,
    ) -> Result<ScenarioReport<S>, ScenarioError>
    where
        C: Fn(&ComparisonPhase, &S, &S) -> Result<(), String>,
    {
        if scenario.profile == ScenarioProfile::ConstructorDefault {
            scenario.validate_constructor_default()?;
        }
        if engines.is_empty() {
            return Err(ScenarioError::InvalidScenario {
                scenario: scenario.name.clone(),
                reason: "at least one engine is required".to_string(),
            });
        }
        if scenario.profile == ScenarioProfile::Explicit
            && !scenario
                .actions
                .iter()
                .any(|action| matches!(action, Action::Checkpoint(_)))
        {
            return Err(ScenarioError::InvalidScenario {
                scenario: scenario.name.clone(),
                reason: "explicit scenarios require at least one checkpoint".to_string(),
            });
        }

        let layouts = self.layouts();
        let mut runs = Vec::with_capacity(engines.len() * layouts.len());
        for engine in engines {
            for layout in &layouts {
                runs.push(self.execute(scenario, engine, layout.clone())?);
            }
        }

        // Layout invariance is intentionally a complete first pass. A witness disagreement is
        // meaningless until each witness has proved that transport boundaries do not alter it.
        for (engine_index, engine) in engines.iter().enumerate() {
            let start = engine_index * layouts.len();
            let baseline = &runs[start];
            for candidate in &runs[start + 1..start + layouts.len()] {
                let phase = ComparisonPhase::LayoutInvariance {
                    engine: engine.name.clone(),
                    baseline: baseline.layout.clone(),
                    candidate: candidate.layout.clone(),
                };
                compare_runs(scenario, &phase, baseline, candidate, &compare)?;
            }
        }

        let baseline = &runs[0];
        for engine_index in 1..engines.len() {
            let candidate = &runs[engine_index * layouts.len()];
            let phase = ComparisonPhase::CrossEngine {
                baseline_engine: baseline.engine.clone(),
                candidate_engine: candidate.engine.clone(),
                layout: InputLayout::Whole,
            };
            compare_runs(scenario, &phase, baseline, candidate, &compare)?;
        }

        Ok(ScenarioReport {
            scenario: scenario.name.clone(),
            runs,
        })
    }

    fn execute<S>(
        &self,
        scenario: &Scenario,
        spec: &EngineSpec<'_, S>,
        layout: InputLayout,
    ) -> Result<EngineRun<S>, ScenarioError> {
        let mut engine = (spec.factory)();
        let mut checkpoints = Vec::new();
        if scenario.profile == ScenarioProfile::ConstructorDefault {
            let snapshot = engine
                .snapshot()
                .map_err(|reason| ScenarioError::Execution {
                    scenario: scenario.name.clone(),
                    engine: spec.name.clone(),
                    layout: layout.clone(),
                    action_index: 0,
                    action: "constructor snapshot".to_string(),
                    reason,
                })?;
            checkpoints.push(CapturedCheckpoint {
                label: CONSTRUCTOR_DEFAULT_CHECKPOINT.to_string(),
                action_index: 0,
                snapshot,
            });
        }

        for (index, action) in scenario.actions.iter().enumerate() {
            let action_index = index + 1;
            let result = match action {
                Action::Bytes(bytes) => feed(&mut *engine, bytes, &layout),
                Action::Checkpoint(label) => {
                    let snapshot = engine.snapshot();
                    match snapshot {
                        Ok(snapshot) => {
                            checkpoints.push(CapturedCheckpoint {
                                label: label.clone(),
                                action_index,
                                snapshot,
                            });
                            Ok(())
                        }
                        Err(reason) => Err(reason),
                    }
                }
                Action::Resize { cols, rows } => engine.resize(*cols, *rows),
                Action::Reset(kind) => engine.reset(*kind),
                Action::HostEvent(event) => engine.host_event(event),
            };
            if let Err(reason) = result {
                return Err(ScenarioError::Execution {
                    scenario: scenario.name.clone(),
                    engine: spec.name.clone(),
                    layout,
                    action_index,
                    action: format!("{action:?}"),
                    reason,
                });
            }
        }

        Ok(EngineRun {
            engine: spec.name.clone(),
            layout,
            checkpoints,
        })
    }
}

impl Default for ScenarioRunner {
    fn default() -> Self {
        Self::new([DEFAULT_CHUNK_SEED])
    }
}

fn feed<S>(
    engine: &mut dyn ScenarioEngine<Snapshot = S>,
    bytes: &[u8],
    layout: &InputLayout,
) -> Result<(), String> {
    match layout {
        InputLayout::Whole => {
            if !bytes.is_empty() {
                engine.write(bytes)?;
            }
        }
        InputLayout::Byte => {
            for byte in bytes {
                engine.write(std::slice::from_ref(byte))?;
            }
        }
        InputLayout::Chunked { seed } => {
            let mut offset = 0;
            for size in chunk_sizes(bytes.len(), *seed) {
                engine.write(&bytes[offset..offset + size])?;
                offset += size;
            }
        }
    }
    Ok(())
}

fn compare_runs<S, C>(
    scenario: &Scenario,
    phase: &ComparisonPhase,
    left: &EngineRun<S>,
    right: &EngineRun<S>,
    compare: &C,
) -> Result<(), ScenarioError>
where
    C: Fn(&ComparisonPhase, &S, &S) -> Result<(), String>,
{
    if left.checkpoints.len() != right.checkpoints.len() {
        return Err(ScenarioError::Comparison {
            scenario: scenario.name.clone(),
            phase: Box::new(phase.clone()),
            checkpoint: "<structure>".to_string(),
            reason: format!(
                "checkpoint count differs: {} vs {}",
                left.checkpoints.len(),
                right.checkpoints.len()
            ),
        });
    }
    for (left, right) in left.checkpoints.iter().zip(&right.checkpoints) {
        if left.label != right.label || left.action_index != right.action_index {
            return Err(ScenarioError::Comparison {
                scenario: scenario.name.clone(),
                phase: Box::new(phase.clone()),
                checkpoint: "<structure>".to_string(),
                reason: format!(
                    "checkpoint identity differs: {:?}@{} vs {:?}@{}",
                    left.label, left.action_index, right.label, right.action_index
                ),
            });
        }
        compare(phase, &left.snapshot, &right.snapshot).map_err(|reason| {
            ScenarioError::Comparison {
                scenario: scenario.name.clone(),
                phase: Box::new(phase.clone()),
                checkpoint: left.label.clone(),
                reason,
            }
        })?;
    }
    Ok(())
}

pub fn chunk_sizes(len: usize, seed: u64) -> Vec<usize> {
    let mut remaining = len;
    let mut state = seed ^ (len as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    if state == 0 {
        state = 0xa076_1d64_78bd_642f;
    }
    let mut sizes = Vec::new();
    while remaining > 0 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let cap = remaining.min(MAX_CHUNK_SIZE);
        let size = 1 + state as usize % cap;
        sizes.push(size);
        remaining -= size;
    }
    sizes
}

fn sets_private_mode_2027(bytes: &[u8]) -> bool {
    let mut index = 0;
    while index < bytes.len() {
        let parameter_start = if bytes[index..].starts_with(b"\x1b[?") {
            Some(index + 3)
        } else if bytes[index..].starts_with(b"\x9b?") {
            Some(index + 2)
        } else {
            None
        };
        let Some(start) = parameter_start else {
            index += 1;
            continue;
        };
        let mut final_index = start;
        while final_index < bytes.len() && !(0x40..=0x7e).contains(&bytes[final_index]) {
            final_index += 1;
        }
        if final_index == bytes.len() {
            return false;
        }
        if matches!(bytes[final_index], b'h' | b'l')
            && bytes[start..final_index]
                .split(|byte| matches!(byte, b';' | b':'))
                .any(|parameter| parse_decimal(parameter) == Some(2027))
        {
            return true;
        }
        // Continue one byte later rather than after this CSI. A malformed outer sequence can
        // contain a fresh ESC or C1 CSI; skipping the whole candidate would let that nested
        // sequence force 2027 without the constructor-default guard seeing it.
        index += 1;
    }
    false
}

fn parse_decimal(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    bytes.iter().try_fold(0u32, |value, byte| {
        value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))
    })
}
