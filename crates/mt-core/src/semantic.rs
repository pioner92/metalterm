//! Semantic shell-integration state derived from OSC 133 markers.
//!
//! The terminal grid is deliberately dumb: it knows cells, not prompts or commands.
//! OSC 133 gives us stable command boundaries without scraping prompt text, which is
//! the foundation for command blocks, navigation, status badges, and targeted effects.

use std::collections::VecDeque;

/// Keep semantic metadata bounded even during very long sessions.
const MAX_COMMAND_BLOCKS: usize = 4096;

/// A location in the terminal's logical output stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SemanticPoint {
    pub line: u64,
    pub col: u16,
}

/// The shell's current semantic phase.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SemanticPhase {
    #[default]
    Unknown,
    Prompt,
    Input,
    Output,
    Complete,
}

/// How a terminal may ask the shell editor to move its live input cursor.
///
/// `Line` is OSC 133's portable `cl=line` contract: synthesize the shell's ordinary
/// cursor keys. `Metalterm` is advertised only by our injected integrations and uses
/// private, side-effect-free bindings, so a Right step cannot accept an autosuggestion
/// or inherit a plugin's custom arrow binding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PromptClickTransport {
    #[default]
    Disabled,
    Line,
    Metalterm,
    ClickEventsAbsolute,
    ClickEventsRelative,
}

/// Private keys installed by Metalterm's shell integrations. Repetition is deliberate:
/// a complete click move is still submitted to the PTY in one write, while each editor
/// receives ordinary one-character widget invocations and remains the cursor authority.
pub const PROMPT_CLICK_LEFT: &[u8] = b"\x1b[27;9;68~";
pub const PROMPT_CLICK_RIGHT: &[u8] = b"\x1b[27;9;67~";
/// Begins one terminal-owned selection deletion. The fixed sequence is followed in the
/// same PTY write by `<first>;<end>~`, using half-open character offsets into ZLE's
/// current `BUFFER`. It is intentionally absent from physical keyboards and terminfo.
pub const PROMPT_SELECTION_DELETE: &[u8] = b"\x1b[27;9;88~";
/// Sets the dock selection's active caret in one ZLE widget. The same PTY write appends
/// `<buffer-length>;<target>~` in characters; ZLE rejects a changed buffer length or an
/// out-of-range boundary before changing its cursor.
pub const PROMPT_DOCK_CURSOR: &[u8] = b"\x1b[27;9;71~";

/// A validated move within the current live shell input.
///
/// For synthetic transports, offsets are logical displayed characters from OSC 133 `B`,
/// not bytes or terminal columns. Native click-event transports leave both offsets at zero:
/// the shell receives the coordinate and remains the sole authority for its editor layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptClickPlan {
    pub current: usize,
    pub target: usize,
    pub transport: PromptClickTransport,
    /// SGR mouse coordinates before the protocol's one-based encoding. Relative mode
    /// changes only the row, matching OSC 133 `click_events=2`.
    pub event_cell: (u16, u16),
}

/// One prompt / command / output lifecycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBlock {
    pub id: u32,
    pub prompt_start: SemanticPoint,
    pub input_start: Option<SemanticPoint>,
    pub output_start: Option<SemanticPoint>,
    pub finished_at: Option<SemanticPoint>,
    pub started_ms: Option<u32>,
    pub finished_ms: Option<u32>,
    pub exit_code: Option<i32>,
    pub prompt_click: PromptClickTransport,
}

/// One authoritative OSC 133 `D` edge. Keeping the command identity alongside its
/// optional result prevents consumers from borrowing an older block's known exit code
/// when the newest command deliberately omits one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandCompletion {
    pub id: u32,
    pub exit_code: Option<i32>,
}

impl SemanticPoint {
    /// The later of two points, ordered by line then column.
    ///
    /// Not `Ord`: `SemanticPoint` is a coordinate, and a general ordering on it would
    /// invite comparisons between points on different screens, where the answer is
    /// meaningless. This is only ever used to hold one block's markers in sequence.
    fn max_of(self, other: Self) -> Self {
        if (other.line, other.col) > (self.line, self.col) {
            other
        } else {
            self
        }
    }
}

impl CommandBlock {
    pub fn duration_ms(&self) -> Option<u32> {
        let started = self.started_ms?;
        let finished = self.finished_ms?;
        Some(observed_duration_ms(started, finished))
    }

    /// Time spent by a command that has started but has not completed yet.
    pub fn running_duration_ms(&self, now_ms: u32) -> Option<u32> {
        let started = self.started_ms?;
        self.finished_ms
            .is_none()
            .then(|| observed_duration_ms(started, now_ms))
    }

    pub fn is_complete(&self) -> bool {
        self.finished_at.is_some()
    }

    /// The furthest point this block has reached so far.
    ///
    /// A9: the OSC 133 markers are a sequence — prompt, input, output, finished — so within
    /// one block their points cannot run backwards. The shell reports each one wherever the
    /// cursor happens to be, and a program that repaints upwards before the shell says the
    /// command is done puts `D` above `C`. Nothing in the spec licenses that, and neither
    /// reference engine can be asked: `rio` has no such markers and `wezterm`'s default is
    /// indistinguishable from the marked state (A6). So the specification is the witness,
    /// and this is the floor every later marker is held to.
    fn furthest(&self) -> SemanticPoint {
        [self.input_start, self.output_start, self.finished_at]
            .into_iter()
            .flatten()
            .fold(self.prompt_start, |best, p| {
                if (p.line, p.col) > (best.line, best.col) {
                    p
                } else {
                    best
                }
            })
    }
}

fn observed_duration_ms(started: u32, observed: u32) -> u32 {
    // The renderer can be pumped once from a display-link presentation timestamp
    // and once from the app clock. Around session startup those two observations may
    // differ by a millisecond, so a completion can appear just before its start. A
    // raw wrapping subtraction turns that tiny lead into ~49.7 days. Preserve real
    // u32 clock wrap, but clamp a small backwards observation to an instantaneous
    // command; display thresholds will then hide it normally.
    const CLOCK_LEAD_TOLERANCE_MS: u32 = 1_000;
    let apparent_lead = started.wrapping_sub(observed);
    if (1..=CLOCK_LEAD_TOLERANCE_MS).contains(&apparent_lead) {
        0
    } else {
        observed.wrapping_sub(started)
    }
}

/// Incrementally consumes OSC 133 A/B/C/D markers.
#[derive(Debug, Default)]
pub struct SemanticTracker {
    blocks: VecDeque<CommandBlock>,
    /// Command blocks that crossed the authoritative `C` boundary since the consumer
    /// last drained them. Kept as events rather than inferred from [`Self::phase`]: a
    /// fast command can emit C, D, A and B in one parser batch and finish back in Input.
    committed_blocks: VecDeque<u32>,
    /// Last authoritative OSC 133 `D` for a block that crossed `C`, plus its scalar
    /// generation. The native status UI needs only the newest completion in a parser
    /// batch, so this preserves event identity without allocating a second queue beside
    /// `committed_blocks`. Startup, empty-enter and duplicate `D` noise never reaches it.
    completion: Option<CommandCompletion>,
    completion_revision: u64,
    phase: SemanticPhase,
    revision: u64,
    next_id: u32,
}

impl SemanticTracker {
    pub fn phase(&self) -> SemanticPhase {
        self.phase
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn blocks(&self) -> &VecDeque<CommandBlock> {
        &self.blocks
    }

    /// Drains command-start events without losing their order when several commands
    /// complete inside one parser batch.
    pub fn take_committed_blocks(&mut self) -> Vec<u32> {
        self.committed_blocks.drain(..).collect()
    }

    pub fn completion_revision(&self) -> u64 {
        self.completion_revision
    }

    pub fn completion(&self) -> Option<CommandCompletion> {
        self.completion
    }

    /// Follows every marker through a rewrap.
    ///
    /// The column matters as much as the line: the renderer colours a prompt from
    /// `prompt_start.col` exactly, so a point that keeps its line but loses its column
    /// tints the command beside the prompt.
    pub fn remap(&mut self, map: &crate::ReflowMap) {
        fn move_point(map: &crate::ReflowMap, p: &mut SemanticPoint) {
            (p.line, p.col) = map.point(p.line, p.col);
        }
        for block in &mut self.blocks {
            move_point(map, &mut block.prompt_start);
            for point in [
                block.input_start.as_mut(),
                block.output_start.as_mut(),
                block.finished_at.as_mut(),
            ]
            .into_iter()
            .flatten()
            {
                move_point(map, point);
            }
        }
    }

    pub fn marker(&mut self, marker: u8, point: SemanticPoint, now_ms: u32, status: Option<i32>) {
        self.marker_with_prompt_click(
            marker,
            point,
            now_ms,
            status,
            PromptClickTransport::Disabled,
        );
    }

    pub fn marker_with_prompt_click(
        &mut self,
        marker: u8,
        point: SemanticPoint,
        now_ms: u32,
        status: Option<i32>,
        prompt_click: PromptClickTransport,
    ) {
        match marker {
            b'A' => self.prompt(point, prompt_click),
            b'B' => {
                let block = self.current_or_insert(point);
                let point = block.furthest().max_of(point);
                // First `B` of a block wins. A prompt gets redrawn — zsh's syntax
                // highlighting and autosuggestions repaint the line on every keystroke,
                // and a redraw re-expands `PROMPT` and re-emits whatever it carries. Let
                // a later `B` overwrite this and the input's start walks forward with the
                // caret, so the span from it to the end of the text shrinks to nothing
                // and the dock shows an empty command.
                block.input_start.get_or_insert(point);
                self.phase = SemanticPhase::Input;
            }
            b'C' => {
                let block = self.current_or_insert(point);
                let point = block.furthest().max_of(point);
                let first_output = block.output_start.is_none();
                block.output_start = Some(point);
                block.started_ms.get_or_insert(now_ms);
                let block_id = block.id;
                if first_output {
                    if self.committed_blocks.len() == MAX_COMMAND_BLOCKS {
                        self.committed_blocks.pop_front();
                    }
                    self.committed_blocks.push_back(block_id);
                }
                self.phase = SemanticPhase::Output;
            }
            b'D' => {
                // D is meaningful only for the command that crossed C. Bash emits D
                // unconditionally before every prompt (including startup and an empty
                // Enter), and integrations may repeat it. Neither case is a command
                // completion and neither may allocate a synthetic history block.
                let Some(block) = self.blocks.back_mut() else {
                    return;
                };
                if block.output_start.is_none() || block.finished_at.is_some() {
                    return;
                }
                let point = block.furthest().max_of(point);
                block.finished_at = Some(point);
                block.finished_ms = Some(now_ms);
                block.exit_code = status;
                let completion = CommandCompletion {
                    id: block.id,
                    exit_code: status,
                };
                self.completion = Some(completion);
                self.completion_revision = self.completion_revision.wrapping_add(1);
                self.phase = SemanticPhase::Complete;
            }
            _ => return,
        }
        self.revision = self.revision.wrapping_add(1);
    }

    fn prompt(&mut self, point: SemanticPoint, prompt_click: PromptClickTransport) {
        // Fish and injected integrations can both mark the same prompt. The event handler
        // writes its A before fish's built-in renderer writes another A at the exact same
        // point. Treating the second marker as a new prompt loses `cl=line` on fish 4.0;
        // treating it as a capability refinement preserves the portable fallback, while
        // fish 4.1+'s native click_events marker supersedes it. Reedline also emits A/B
        // on each keystroke. Before C/D, a repaint at the same origin is still the same
        // command: preserve its ID and the history capacity. A fresh repaint may change
        // prompt width or withdraw click support; its next B establishes the input start.
        if matches!(self.phase, SemanticPhase::Prompt | SemanticPhase::Input)
            && let Some(current) = self.blocks.back_mut()
            && current.prompt_start == point
            && current.output_start.is_none()
            && current.finished_at.is_none()
        {
            if self.phase == SemanticPhase::Input {
                current.input_start = None;
                current.prompt_click = prompt_click;
                self.phase = SemanticPhase::Prompt;
            } else {
                current.prompt_click = stronger_prompt_click(current.prompt_click, prompt_click);
            }
            return;
        }
        // A new prompt is also a reliable boundary when a shell integration omits D
        // (for example after `exec`, interrupt, or a partially installed hook).
        if let Some(previous) = self.blocks.back_mut()
            && !previous.is_complete()
        {
            previous.finished_at = Some(point);
        }
        self.push_block(point, prompt_click);
        self.phase = SemanticPhase::Prompt;
    }

    fn current_or_insert(&mut self, point: SemanticPoint) -> &mut CommandBlock {
        let needs_block = self.blocks.back().is_none_or(CommandBlock::is_complete);
        if needs_block {
            self.push_block(point, PromptClickTransport::Disabled);
        }
        self.blocks
            .back_mut()
            .expect("a command block was inserted")
    }

    fn push_block(&mut self, point: SemanticPoint, prompt_click: PromptClickTransport) {
        if self.blocks.len() == MAX_COMMAND_BLOCKS {
            self.blocks.pop_front();
        }
        let id = self.next_id.wrapping_add(1).max(1);
        self.next_id = id;
        self.blocks.push_back(CommandBlock {
            id,
            prompt_start: point,
            input_start: None,
            output_start: None,
            finished_at: None,
            started_ms: None,
            finished_ms: None,
            exit_code: None,
            prompt_click,
        });
    }
}

const fn stronger_prompt_click(
    current: PromptClickTransport,
    incoming: PromptClickTransport,
) -> PromptClickTransport {
    const fn rank(transport: PromptClickTransport) -> u8 {
        match transport {
            PromptClickTransport::Disabled => 0,
            PromptClickTransport::Line => 1,
            PromptClickTransport::Metalterm => 2,
            PromptClickTransport::ClickEventsAbsolute => 3,
            PromptClickTransport::ClickEventsRelative => 4,
        }
    }
    if rank(incoming) > rank(current) {
        incoming
    } else {
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(line: u64, col: u16) -> SemanticPoint {
        SemanticPoint { line, col }
    }

    #[test]
    fn duplicate_prompt_markers_merge_the_strongest_click_capability() {
        let mut tracker = SemanticTracker::default();
        let at = point(7, 3);
        tracker.marker_with_prompt_click(b'A', at, 10, None, PromptClickTransport::Line);
        tracker.marker(b'A', at, 11, None);
        assert_eq!(tracker.blocks().len(), 1);
        assert_eq!(
            tracker.blocks().back().unwrap().prompt_click,
            PromptClickTransport::Line,
            "fish 4.0's plain built-in A erased the injected fallback"
        );

        tracker.marker_with_prompt_click(
            b'A',
            at,
            12,
            None,
            PromptClickTransport::ClickEventsAbsolute,
        );
        assert_eq!(tracker.blocks().len(), 1);
        assert_eq!(
            tracker.blocks().back().unwrap().prompt_click,
            PromptClickTransport::ClickEventsAbsolute,
            "fish 4.1+'s native transport did not supersede the fallback"
        );

        tracker.marker(b'B', point(7, 5), 13, None);
        tracker.marker(b'A', at, 14, None);
        assert_eq!(tracker.blocks().len(), 1, "repaint created a fake command");
        assert_eq!(tracker.phase(), SemanticPhase::Prompt);
        assert_eq!(tracker.blocks().back().unwrap().input_start, None);
        assert_eq!(
            tracker.blocks().back().unwrap().prompt_click,
            PromptClickTransport::Disabled
        );
    }

    #[test]
    fn prompt_repaints_preserve_history_id_and_capacity_until_execution() {
        let mut tracker = SemanticTracker::default();
        let at = point(2, 0);
        tracker.marker(b'A', at, 1, None);
        let id = tracker.blocks().back().unwrap().id;
        let capacity = tracker.blocks.capacity();
        for _ in 0..MAX_COMMAND_BLOCKS + 1 {
            tracker.marker(b'B', point(2, 12), 2, None);
            tracker.marker(b'A', at, 3, None);
        }
        tracker.marker(b'B', point(2, 3), 4, None);
        assert_eq!(tracker.blocks().len(), 1);
        assert_eq!(tracker.blocks.capacity(), capacity);
        assert_eq!(tracker.blocks().back().unwrap().id, id);
        assert_eq!(
            tracker.blocks().back().unwrap().input_start,
            Some(point(2, 3)),
            "a narrower repainted prompt kept the old input boundary"
        );
        assert!(tracker.take_committed_blocks().is_empty());
        tracker.marker(b'C', point(2, 8), 5, None);
        assert_eq!(tracker.take_committed_blocks(), [id]);
        tracker.marker(b'D', point(3, 0), 6, Some(0));
        tracker.marker(b'A', at, 7, None);
        assert_eq!(tracker.blocks().len(), 2);
        assert_ne!(tracker.blocks().back().unwrap().id, id);
        assert_eq!(tracker.blocks().front().unwrap().exit_code, Some(0));
    }

    #[test]
    fn a_moved_prompt_or_output_without_d_still_starts_a_new_block() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'A', point(1, 0), 1, None);
        tracker.marker(b'B', point(1, 2), 2, None);
        tracker.marker(b'A', point(2, 0), 3, None);
        assert_eq!(tracker.blocks().len(), 2);
        tracker.marker(b'B', point(2, 2), 4, None);
        tracker.marker(b'C', point(2, 5), 5, None);
        tracker.marker(b'A', point(2, 0), 6, None);
        assert_eq!(
            tracker.blocks().len(),
            3,
            "missing D must not merge an executed command"
        );
        assert!(tracker.blocks().get(1).unwrap().is_complete());
    }

    /// A9, the OSC 133 half: the spec is the only witness available for `C`, `D` and block
    /// boundaries, because neither reference engine models them (A6 — `rio` has no such
    /// markers, and `wezterm`'s default is indistinguishable from the marked state).
    ///
    /// The invariant it gives is an ordering. `A` opens the prompt, `B` ends it and starts
    /// the input, `C` starts the output, `D` finishes the command — so within one block the
    /// four points cannot run backwards. A block whose output starts before its input, or
    /// which finishes at a point above where it began, has an inverted span, and every
    /// consumer that measures from one to the other reads it as garbage.
    ///
    /// Measured before it was asserted, and it does **not** hold today: nothing stops `D`
    /// from recording wherever the cursor happens to be.
    #[test]
    fn a_blocks_points_never_run_backwards() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'A', point(10, 0), 100, None);
        tracker.marker(b'B', point(10, 2), 110, None);
        tracker.marker(b'C', point(11, 0), 120, None);
        // A program that moves the cursor up before the shell reports the command done —
        // a TUI restoring the screen, `tput cuu`, anything that repaints upwards.
        tracker.marker(b'D', point(3, 0), 130, Some(0));

        let block = tracker.blocks().back().unwrap();
        let ordered = |a: Option<SemanticPoint>, b: Option<SemanticPoint>| match (a, b) {
            (Some(first), Some(second)) => (first.line, first.col) <= (second.line, second.col),
            _ => true,
        };
        assert!(
            ordered(Some(block.prompt_start), block.input_start)
                && ordered(block.input_start, block.output_start)
                && ordered(block.output_start, block.finished_at),
            "a block's points ran backwards: prompt {:?}, input {:?}, output {:?}, \
             finished {:?}",
            block.prompt_start,
            block.input_start,
            block.output_start,
            block.finished_at
        );
    }

    /// A redrawn prompt re-emits whatever `PROMPT` carries, so `B` arrives again — with
    /// the caret now past what has been typed. The first one is where input really began.
    #[test]
    fn a_repeated_b_marker_does_not_move_the_input_start() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'A', point(4, 0), 100, None);
        tracker.marker(b'B', point(4, 3), 110, None);
        tracker.marker(b'B', point(4, 9), 120, None);
        assert_eq!(
            tracker.blocks().back().unwrap().input_start,
            Some(point(4, 3))
        );

        // A new prompt is a new block, and it records its own start normally.
        tracker.marker(b'C', point(5, 0), 200, None);
        tracker.marker(b'D', point(6, 0), 275, Some(0));
        tracker.marker(b'A', point(7, 0), 300, None);
        tracker.marker(b'B', point(7, 2), 310, None);
        assert_eq!(
            tracker.blocks().back().unwrap().input_start,
            Some(point(7, 2))
        );
    }

    #[test]
    fn tracks_a_complete_command_lifecycle() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'A', point(4, 0), 100, None);
        tracker.marker(b'B', point(4, 3), 110, None);
        tracker.marker(b'C', point(5, 0), 200, None);
        assert_eq!(
            tracker.blocks().back().unwrap().running_duration_ms(250),
            Some(50)
        );
        tracker.marker(b'D', point(7, 0), 275, Some(17));

        let block = tracker.blocks().back().unwrap();
        assert_eq!(block.prompt_start, point(4, 0));
        assert_eq!(block.input_start, Some(point(4, 3)));
        assert_eq!(block.output_start, Some(point(5, 0)));
        assert_eq!(block.finished_at, Some(point(7, 0)));
        assert_eq!(block.exit_code, Some(17));
        assert_eq!(block.duration_ms(), Some(75));
        assert_eq!(block.running_duration_ms(300), None);
        assert_eq!(tracker.phase(), SemanticPhase::Complete);
        assert_eq!(tracker.revision(), 4);
    }

    #[test]
    fn a_small_clock_lead_does_not_turn_into_a_forty_nine_day_command() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'C', point(0, 0), 1, None);
        tracker.marker(b'D', point(0, 0), 0, Some(0));

        assert_eq!(tracker.blocks().back().unwrap().duration_ms(), Some(0));
    }

    #[test]
    fn duration_still_crosses_the_wrapping_clock_boundary() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'C', point(0, 0), u32::MAX - 500, None);
        tracker.marker(b'D', point(0, 0), 500, Some(0));

        assert_eq!(tracker.blocks().back().unwrap().duration_ms(), Some(1_001));
    }

    #[test]
    fn running_duration_uses_the_same_clock_lead_and_wrap_rules() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'C', point(0, 0), 1, None);
        assert_eq!(
            tracker.blocks().back().unwrap().running_duration_ms(0),
            Some(0)
        );

        let mut tracker = SemanticTracker::default();
        tracker.marker(b'C', point(0, 0), u32::MAX - 500, None);
        assert_eq!(
            tracker.blocks().back().unwrap().running_duration_ms(500),
            Some(1_001)
        );
    }

    #[test]
    fn a_commit_event_survives_later_markers_from_a_fast_command() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'A', point(4, 0), 100, None);
        tracker.marker(b'B', point(4, 3), 110, None);
        let committed = tracker.blocks().back().unwrap().id;

        // A short command can run and return to the next editor prompt before the
        // renderer gets another pump. The final phase is Input again, but C still
        // happened and must remain observable as its own event.
        tracker.marker(b'C', point(5, 0), 120, None);
        tracker.marker(b'D', point(5, 0), 125, Some(0));
        tracker.marker(b'A', point(6, 0), 130, None);
        tracker.marker(b'B', point(6, 3), 135, None);

        assert_eq!(tracker.phase(), SemanticPhase::Input);
        assert_eq!(tracker.take_committed_blocks(), vec![committed]);
        assert!(
            tracker.take_committed_blocks().is_empty(),
            "events must drain once"
        );
        assert_eq!(
            tracker.completion(),
            Some(CommandCompletion {
                id: committed,
                exit_code: Some(0),
            })
        );
        assert_eq!(tracker.completion_revision(), 1);
    }

    #[test]
    fn completion_events_preserve_unknown_results_and_do_not_repeat_for_duplicate_d() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'C', point(2, 0), 50, None);
        let id = tracker.blocks().back().unwrap().id;
        tracker.marker(b'D', point(3, 0), 80, None);
        let semantic_revision = tracker.revision();
        tracker.marker(b'D', point(3, 0), 81, Some(7));

        assert_eq!(
            tracker.completion(),
            Some(CommandCompletion {
                id,
                exit_code: None,
            }),
            "the first authoritative completion must not borrow or be replaced by history"
        );
        assert_eq!(tracker.completion_revision(), 1);
        assert_eq!(tracker.revision(), semantic_revision);
        assert_eq!(tracker.blocks().len(), 1, "duplicate D created a block");
    }

    #[test]
    fn d_without_a_started_command_is_not_a_completion_or_history_block() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'D', point(0, 0), 10, Some(0));
        assert!(tracker.blocks().is_empty());
        assert_eq!(tracker.phase(), SemanticPhase::Unknown);
        assert_eq!(tracker.completion(), None);
        assert_eq!(tracker.completion_revision(), 0);
        assert_eq!(tracker.revision(), 0);

        tracker.marker(b'A', point(1, 0), 20, None);
        let prompt_id = tracker.blocks().back().unwrap().id;
        let revision = tracker.revision();
        tracker.marker(b'D', point(1, 0), 21, Some(0));
        assert_eq!(tracker.blocks().len(), 1);
        assert_eq!(tracker.blocks().back().unwrap().id, prompt_id);
        assert_eq!(tracker.blocks().back().unwrap().finished_at, None);
        assert_eq!(tracker.phase(), SemanticPhase::Prompt);
        assert_eq!(tracker.completion(), None);
        assert_eq!(tracker.completion_revision(), 0);
        assert_eq!(tracker.revision(), revision);
    }

    #[test]
    fn a_repeated_c_marker_does_not_commit_the_same_block_twice() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'A', point(4, 0), 100, None);
        tracker.marker(b'B', point(4, 3), 110, None);
        let committed = tracker.blocks().back().unwrap().id;

        tracker.marker(b'C', point(5, 0), 120, None);
        tracker.marker(b'C', point(5, 0), 121, None);

        assert_eq!(tracker.take_committed_blocks(), vec![committed]);
    }

    #[test]
    fn missing_markers_still_produce_a_usable_block() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'C', point(2, 0), 50, None);
        tracker.marker(b'D', point(3, 0), 80, None);

        let block = tracker.blocks().back().unwrap();
        assert_eq!(block.prompt_start, point(2, 0));
        assert_eq!(block.output_start, Some(point(2, 0)));
        assert_eq!(block.exit_code, None);
        assert_eq!(block.duration_ms(), Some(30));
    }

    #[test]
    fn a_new_prompt_closes_an_incomplete_previous_block() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'A', point(1, 0), 10, None);
        tracker.marker(b'C', point(1, 8), 20, None);
        tracker.marker(b'A', point(3, 0), 30, None);

        assert_eq!(tracker.blocks().len(), 2);
        assert_eq!(tracker.blocks()[0].finished_at, Some(point(3, 0)));
        assert_eq!(tracker.blocks()[1].prompt_start, point(3, 0));
    }

    #[test]
    fn unknown_markers_do_not_change_state() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'Z', point(0, 0), 0, None);
        assert!(tracker.blocks().is_empty());
        assert_eq!(tracker.revision(), 0);
    }

    #[test]
    fn history_is_bounded() {
        let mut tracker = SemanticTracker::default();
        for line in 0..MAX_COMMAND_BLOCKS as u64 + 8 {
            tracker.marker(b'A', point(line, 0), line as u32, None);
            tracker.marker(b'D', point(line, 1), line as u32, Some(0));
        }
        assert_eq!(tracker.blocks().len(), MAX_COMMAND_BLOCKS);
        assert_eq!(tracker.blocks().front().unwrap().prompt_start.line, 8);
    }

    /// The `B` floor. Of the three `block.furthest().max_of(point)` sites only `D`'s was
    /// guarded: removing `B`'s or `C`'s left the whole suite green (R1-08, `LEDGER.md:190`).
    ///
    /// `B`'s is the harder of the two to witness, because `input_start.get_or_insert`
    /// shadows it — `a_repeated_b_marker_does_not_move_the_input_start` guards first-B-wins,
    /// which is a different rule and holds with the floor gone. What reaches the floor is
    /// the **first** `B` of a block arriving *above* its own prompt, which is what a shell
    /// that repaints its prompt upward produces.
    #[test]
    fn a_b_marker_above_its_own_prompt_is_held_at_the_prompt() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'A', point(10, 0), 100, None);
        tracker.marker(b'B', point(9, 5), 110, None);

        assert_eq!(
            tracker.blocks().back().unwrap().input_start,
            Some(point(10, 0)),
            "the input start ran backwards past the prompt that opened its block"
        );
    }

    /// The `C` floor, on its own. Unlike `B` there is no `get_or_insert` in the way —
    /// `output_start` is assigned every time — so what was missing was simply a fixture that
    /// feeds a `C` below the point the block has already reached.
    #[test]
    fn a_c_marker_above_the_input_is_held_at_the_input() {
        let mut tracker = SemanticTracker::default();
        tracker.marker(b'A', point(10, 0), 100, None);
        tracker.marker(b'B', point(10, 5), 110, None);
        tracker.marker(b'C', point(10, 2), 200, None);

        assert_eq!(
            tracker.blocks().back().unwrap().output_start,
            Some(point(10, 5)),
            "the output start ran backwards past the input it follows"
        );
    }
}
