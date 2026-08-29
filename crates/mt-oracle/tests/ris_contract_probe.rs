#![cfg(feature = "ghostty")]

#[path = "engines/ghostty_snapshot.rs"]
mod ghostty_snapshot;

use std::collections::BTreeMap;

use ghostty_snapshot::GhosttySnapshotReader;
use mt_core::screen::{NO_UL_COLOUR, ext_flags, flags};
use mt_core::{GridSource, ScreenMode, Term};
use mt_oracle::{
    Action, ComparisonPhase, EngineSpec, Observation, Scenario, ScenarioEngine, ScenarioReport,
    ScenarioRunner, ScreenBufferSnapshot, ScreenKind, SemanticSnapshot,
};
use serde::Serialize;
use serde_json::{Value, json};

const COLS: u16 = 12;
const ROWS: u16 = 4;
const CHUNK_SEEDS: [u64; 2] = [0x5eed, 0x1bad_c0de];

const COLOR_QUERIES: &[u8] = b"\x1b]4;1;?\x1b\\\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b]12;?\x1b\\";

const PRIMARY_DIRTY: &[u8] = concat!(
    "H0\r\nH1\r\nH2\r\nH3\r\nH4\r\nH5\r\n",
    "\x1b[4h\x1b[20h\x1b[?1h\x1b[?6h\x1b[?7l\x1b[?25l",
    "\x1b[?1000h\x1b[?1004h\x1b[?2004h\x1b[?2026h\x1b[?2031h\x1b[?2048h\x1b=",
    "\x1b[2;3r\x1b[?69h\x1b[2;10s",
    "\x1b[3g\x1b[4G\x1bH\x1b(0\x1b)0\x0e",
    "\x1b]0;ris-dirty-title\x07",
    "\x1b]7;file://localhost/tmp/ris-dirty\x1b\\",
    "\x1b]133;A\x07$ \x1b]133;B\x07echo\r\n\x1b]133;C\x07out",
    "\x1b]4;1;#112233\x1b\\\x1b]10;#224466\x1b\\\x1b]11;#335577\x1b\\\x1b]12;#446688\x1b\\",
    "\x0f\x1b(B\x1b[3;5H\x1b[1;3;4:3;5;7;8;9;53;38;5;42;48;2;1;2;3;58;5;4m\x1b7",
    "\x1b[1\"q\x1b]8;id=ris-link;https://example.test/ris\x1b\\P\x1b]8;;\x1b\\",
    "\x1b[0;2mD",
    "\x07\x1b]52;c;SGVsbG8=\x07\x1b[6n",
)
.as_bytes();

const ALTERNATE_DIRTY: &[u8] = concat!(
    "\x1b[?1049h",
    "ALT-ONE\r\nALT-TWO",
    "\x1b[2;4H\x1b[1;31;44m\x1b]8;;https://example.test/alt\x1b\\A\x1b]8;;\x1b\\",
    "\x1b[?7l\x1b[?25l\x1b[2;3r\x1b[3g\x1b(0",
)
.as_bytes();

const POST_RIS_BEHAVIOR_PROBES: &[u8] = concat!(
    "\x1b8S",       // stale DECSC state would move and restyle this cell
    "\x1b[4;1HM",   // stale DECSTBM + DECOM would clamp this CUP
    "\x1b[1;1H\tT", // power-on tab stop must be column 8 (zero-indexed)
    "\x1b[2;1Hq",   // stale DEC graphics would render the line-drawing glyph
)
.as_bytes();

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct ProbeSnapshot {
    engine: &'static str,
    fields: Value,
}

struct MtProbeEngine {
    terminal: Term,
    name: &'static str,
}

impl MtProbeEngine {
    fn strict() -> Self {
        Self {
            terminal: Term::new(COLS, ROWS),
            name: "mt-core-strict",
        }
    }

    fn product() -> Self {
        let mut terminal = Term::new(COLS, ROWS);
        terminal.apply_metalterm_profile();
        Self {
            terminal,
            name: "mt-core-product",
        }
    }
}

impl ScenarioEngine for MtProbeEngine {
    type Snapshot = ProbeSnapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.terminal.advance(bytes, 0);
        Ok(())
    }

    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
        self.terminal.resize(cols, rows);
        Ok(())
    }

    fn reset(&mut self, _kind: mt_oracle::ResetKind) -> Result<(), String> {
        Err("S005 sends RIS as bytes so S002 can split ESC c".to_string())
    }

    fn host_event(&mut self, event: &mt_oracle::HostEvent) -> Result<(), String> {
        Err(format!("unsupported S005 host event {}", event.name()))
    }

    fn snapshot(&mut self) -> Result<Self::Snapshot, String> {
        Ok(mt_snapshot(&self.terminal, self.name))
    }
}

struct GhosttyProbeEngine {
    reader: GhosttySnapshotReader,
}

impl GhosttyProbeEngine {
    fn new() -> Self {
        Self {
            reader: GhosttySnapshotReader::constructor_default(COLS, ROWS, 1 << 20)
                .expect("construct pinned Ghostty reader"),
        }
    }
}

impl ScenarioEngine for GhosttyProbeEngine {
    type Snapshot = ProbeSnapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.reader.write(bytes);
        Ok(())
    }

    fn resize(&mut self, _cols: u16, _rows: u16) -> Result<(), String> {
        Err("S005 scenarios do not resize".to_string())
    }

    fn reset(&mut self, _kind: mt_oracle::ResetKind) -> Result<(), String> {
        Err("S005 sends RIS as bytes so S002 can split ESC c".to_string())
    }

    fn host_event(&mut self, event: &mt_oracle::HostEvent) -> Result<(), String> {
        Err(format!("unsupported S005 host event {}", event.name()))
    }

    fn snapshot(&mut self) -> Result<Self::Snapshot, String> {
        Ok(ghostty_snapshot(self.reader.snapshot_now()))
    }
}

fn engines() -> Vec<EngineSpec<'static, ProbeSnapshot>> {
    vec![
        EngineSpec::new("mt-core-strict", MtProbeEngine::strict),
        EngineSpec::new("mt-core-product", MtProbeEngine::product),
        EngineSpec::new("libghostty-vt", GhosttyProbeEngine::new),
    ]
}

fn primary_scenario() -> Scenario {
    Scenario::constructor_default(
        "ris-primary-contract",
        vec![
            Action::bytes(PRIMARY_DIRTY),
            Action::bytes(COLOR_QUERIES),
            Action::checkpoint("dirty-primary"),
            Action::bytes(b"\x1bc"),
            Action::bytes(COLOR_QUERIES),
            Action::checkpoint("after-ris"),
            Action::bytes(b"\x1bc"),
            Action::bytes(COLOR_QUERIES),
            Action::checkpoint("after-second-ris"),
            Action::bytes(POST_RIS_BEHAVIOR_PROBES),
            Action::checkpoint("post-ris-behavior-probes"),
        ],
    )
    .expect("valid constructor-default primary RIS scenario")
}

fn alternate_scenario() -> Scenario {
    Scenario::constructor_default(
        "ris-alternate-contract",
        vec![
            Action::bytes(PRIMARY_DIRTY),
            Action::checkpoint("dirty-primary-before-alternate"),
            Action::bytes(ALTERNATE_DIRTY),
            Action::bytes(COLOR_QUERIES),
            Action::checkpoint("dirty-alternate"),
            Action::bytes(b"\x1bc"),
            Action::bytes(COLOR_QUERIES),
            Action::checkpoint("after-ris-from-alternate"),
            Action::bytes(b"\x1bc"),
            Action::bytes(COLOR_QUERIES),
            Action::checkpoint("after-second-ris"),
            Action::bytes(POST_RIS_BEHAVIOR_PROBES),
            Action::checkpoint("post-ris-behavior-probes"),
        ],
    )
    .expect("valid constructor-default alternate RIS scenario")
}

fn exact_with_cross_engine_divergence(
    phase: &ComparisonPhase,
    left: &ProbeSnapshot,
    right: &ProbeSnapshot,
) -> Result<(), String> {
    match phase {
        ComparisonPhase::LayoutInvariance { .. } => (left == right)
            .then_some(())
            .ok_or_else(|| format!("layout changed snapshot:\nleft={left:#?}\nright={right:#?}")),
        ComparisonPhase::CrossEngine { .. } => Ok(()),
    }
}

fn run(scenario: &Scenario) -> ScenarioReport<ProbeSnapshot> {
    ScenarioRunner::new(CHUNK_SEEDS)
        .run(scenario, &engines(), exact_with_cross_engine_divergence)
        .unwrap_or_else(|error| panic!("{error}"))
}

#[test]
fn ris_field_contract_is_captured_for_primary_and_alternate_screens() {
    let primary = run(&primary_scenario());
    let alternate = run(&alternate_scenario());

    assert_eq!(primary.runs().len(), 12);
    assert_eq!(alternate.runs().len(), 12);
    assert_primary_history_divergence(&primary);
    assert_alternate_reset(&alternate);
    assert_repeated_ris(&primary, "after-ris");
    assert_repeated_ris(&alternate, "after-ris-from-alternate");
    assert_post_ris_behavior(&primary);
    assert_post_ris_behavior(&alternate);
    assert_screen_cursor_attributes_modes_and_replies(&primary);
    assert_metadata_colors_links_and_ancillary(&primary);

    let evidence: Value = serde_json::from_str(include_str!("corpus/ris/observations.json"))
        .expect("parse checked-in S005 evidence");
    assert_eq!(evidence["schema"], "S005-RIS-contract-probe-v1");
}

fn whole_checkpoint<'a>(
    report: &'a ScenarioReport<ProbeSnapshot>,
    engine: &str,
    label: &str,
) -> &'a ProbeSnapshot {
    report
        .runs()
        .iter()
        .find(|run| run.engine() == engine && run.layout() == &mt_oracle::InputLayout::Whole)
        .and_then(|run| run.checkpoints().iter().find(|cp| cp.label() == label))
        .map(|cp| cp.snapshot())
        .unwrap_or_else(|| panic!("missing {engine} whole checkpoint {label}"))
}

fn pointer<'a>(snapshot: &'a ProbeSnapshot, path: &str) -> &'a Value {
    snapshot
        .fields
        .pointer(path)
        .unwrap_or_else(|| panic!("{} missing {path}", snapshot.engine))
}

fn assert_primary_history_divergence(report: &ScenarioReport<ProbeSnapshot>) {
    for engine in ["mt-core-strict", "mt-core-product", "libghostty-vt"] {
        let dirty = whole_checkpoint(report, engine, "dirty-primary");
        assert!(
            pointer(dirty, "/screens/primary/scrollback_rows")
                .as_u64()
                .is_some_and(|rows| rows > 0),
            "{engine} dirty primary must contain measured history"
        );
    }
    assert_eq!(
        pointer(
            whole_checkpoint(report, "mt-core-strict", "after-ris"),
            "/screens/primary/scrollback_rows"
        ),
        0,
        "strict mt-core RIS must wipe history"
    );
    assert_eq!(
        pointer(
            whole_checkpoint(report, "libghostty-vt", "after-ris"),
            "/screens/primary/scrollback_rows"
        ),
        0,
        "strict standalone Ghostty RIS must wipe history"
    );
    assert!(
        pointer(
            whole_checkpoint(report, "mt-core-product", "after-ris"),
            "/screens/primary/scrollback_rows"
        )
        .as_u64()
        .is_some_and(|rows| rows > 0),
        "the shipped mt-core profile must preserve primary history"
    );
}

fn assert_alternate_reset(report: &ScenarioReport<ProbeSnapshot>) {
    for engine in ["mt-core-strict", "mt-core-product", "libghostty-vt"] {
        assert_eq!(
            pointer(
                whole_checkpoint(report, engine, "dirty-alternate"),
                "/screens/active"
            ),
            "alternate"
        );
        assert_eq!(
            pointer(
                whole_checkpoint(report, engine, "after-ris-from-alternate"),
                "/screens/active"
            ),
            "primary"
        );
    }
}

fn assert_repeated_ris(report: &ScenarioReport<ProbeSnapshot>, first_label: &str) {
    for engine in ["mt-core-strict", "mt-core-product", "libghostty-vt"] {
        let first = whole_checkpoint(report, engine, first_label);
        let second = whole_checkpoint(report, engine, "after-second-ris");
        for path in [
            "/screens",
            "/cursor",
            "/saved_state",
            "/modes",
            "/margins",
            "/tab_stops",
            "/charsets",
            "/metadata",
            "/links",
            "/semantic_ancillary",
            "/colors",
        ] {
            assert_eq!(
                pointer(first, path),
                pointer(second, path),
                "{engine} repeated RIS changed {path}"
            );
        }
    }
}

fn assert_post_ris_behavior(report: &ScenarioReport<ProbeSnapshot>) {
    for engine in ["mt-core-strict", "mt-core-product", "libghostty-vt"] {
        let after = whole_checkpoint(report, engine, "post-ris-behavior-probes");
        assert_eq!(pointer(after, "/behavior_probes/saved_restore_origin"), "S");
        assert_eq!(pointer(after, "/behavior_probes/margins_cup_row_3"), "M");
        assert_eq!(pointer(after, "/behavior_probes/default_tab_column_8"), "T");
        assert_eq!(pointer(after, "/behavior_probes/ascii_g0_q"), "q");
    }
}

fn assert_metadata_colors_links_and_ancillary(report: &ScenarioReport<ProbeSnapshot>) {
    let ghostty_dirty = whole_checkpoint(report, "libghostty-vt", "dirty-primary");
    let ghostty_after = whole_checkpoint(report, "libghostty-vt", "after-ris");

    for engine in ["mt-core-strict", "mt-core-product"] {
        let dirty = whole_checkpoint(report, engine, "dirty-primary");
        let after = whole_checkpoint(report, engine, "after-ris");
        assert_eq!(pointer(after, "/metadata/title"), "");
        assert_eq!(pointer(after, "/metadata/cwd"), &Value::Null);
        assert_eq!(pointer(dirty, "/colors"), pointer(after, "/colors"));
        assert!(
            pointer(dirty, "/links/active_cell_links")
                .as_array()
                .is_some_and(|links| !links.is_empty())
        );
        assert_eq!(
            pointer(after, "/links/active_cell_links")
                .as_array()
                .map(Vec::len),
            Some(0)
        );
        assert_eq!(pointer(after, "/links/interned_uri_count"), 1);
        assert_eq!(pointer(after, "/semantic_ancillary/bell"), false);
        assert_eq!(
            pointer(after, "/semantic_ancillary/clipboard_request"),
            &Value::Null
        );
        assert_eq!(pointer(after, "/semantic_ancillary/command_blocks"), "[]");
    }
    assert_eq!(pointer(ghostty_after, "/metadata/title/data"), &Value::Null);
    assert_eq!(pointer(ghostty_after, "/metadata/cwd/data"), &Value::Null);

    assert_eq!(
        pointer(ghostty_dirty, "/colors/reports"),
        pointer(ghostty_after, "/colors/reports"),
        "Ghostty RIS preserves OSC palette/dynamic-color overrides"
    );

    assert_eq!(
        pointer(ghostty_after, "/links/active_cell_links")
            .as_array()
            .map(Vec::len),
        Some(0)
    );

    assert!(
        pointer(ghostty_after, "/semantic_ancillary/effects/data")
            .as_array()
            .is_some_and(|effects| !effects.is_empty()),
        "S001 cumulative callback log must remain explicit after RIS"
    );

    for snapshot in [
        whole_checkpoint(report, "mt-core-strict", "after-ris"),
        whole_checkpoint(report, "mt-core-product", "after-ris"),
        ghostty_after,
    ] {
        for field in ["saved_state", "margins", "tab_stops", "charsets"] {
            let value = pointer(snapshot, &format!("/{field}"));
            let serialized = serde_json::to_string(value).expect("serialize unsupported field");
            assert!(
                serialized.contains("unsupported"),
                "{} must explicitly mark {field} unsupported",
                snapshot.engine
            );
        }
    }
}

fn assert_screen_cursor_attributes_modes_and_replies(report: &ScenarioReport<ProbeSnapshot>) {
    for engine in ["mt-core-strict", "mt-core-product", "libghostty-vt"] {
        let dirty = whole_checkpoint(report, engine, "dirty-primary");
        let after = whole_checkpoint(report, engine, "after-ris");
        assert!(
            pointer(after, "/screens/primary/viewport/text")
                .as_array()
                .is_some_and(|rows| rows.iter().all(|row| row == "")),
            "{engine} RIS did not blank the primary viewport"
        );
        assert_ne!(pointer(dirty, "/modes"), pointer(after, "/modes"));

        let dirty_cells =
            serde_json::to_string(pointer(dirty, "/screens/primary/viewport/selected_cells"))
                .expect("serialize dirty selected cells");
        assert!(dirty_cells.contains("ris-link") || dirty_cells.contains("\"P\""));
    }

    let mt_after = whole_checkpoint(report, "mt-core-strict", "after-ris");
    assert_eq!(pointer(mt_after, "/cursor/position/row"), 0);
    assert_eq!(pointer(mt_after, "/cursor/position/column"), 0);
    assert_eq!(pointer(mt_after, "/cursor/visible"), true);
    assert_eq!(pointer(mt_after, "/modes/application_keypad"), false);
    assert_eq!(pointer(mt_after, "/modes/newline"), false);
    assert_eq!(pointer(mt_after, "/modes/synchronized_output"), false);
    assert!(
        pointer(mt_after, "/replies/pending_bytes")
            .as_u64()
            .is_some_and(|bytes| bytes > 121)
    );

    let ghostty_after = whole_checkpoint(report, "libghostty-vt", "after-ris");
    assert_eq!(pointer(ghostty_after, "/cursor/position/data/row"), 0);
    assert_eq!(pointer(ghostty_after, "/cursor/position/data/column"), 0);
    assert_eq!(pointer(ghostty_after, "/cursor/visible/data"), true);
    assert_eq!(pointer(ghostty_after, "/cursor/pending_wrap/data"), false);
    assert_eq!(pointer(ghostty_after, "/modes/states/ansi:4/data"), false);
    assert_eq!(pointer(ghostty_after, "/modes/states/ansi:20/data"), false);
    assert_eq!(pointer(ghostty_after, "/modes/states/dec:7/data"), true);
    assert_eq!(pointer(ghostty_after, "/modes/states/dec:25/data"), true);
    assert_eq!(
        pointer(ghostty_after, "/semantic_ancillary/semantic/data")
            .as_array()
            .map(Vec::len),
        Some(0)
    );
    assert_eq!(
        pointer(
            ghostty_after,
            "/semantic_ancillary/shell_integration/non_default"
        )
        .as_array()
        .map(Vec::len),
        Some(0)
    );
    assert!(
        pointer(ghostty_after, "/replies/captured_count")
            .as_u64()
            .is_some_and(|count| count > 5)
    );
}

fn ghostty_snapshot(snapshot: SemanticSnapshot) -> ProbeSnapshot {
    let active = observed_screen(&snapshot.screens.active);
    let fields = json!({
        "screens": {
            "active": active,
            "primary": ghostty_buffer(&snapshot.screens.primary),
            "alternate": ghostty_buffer(&snapshot.screens.alternate),
        },
        "cursor": snapshot.cursor,
        "saved_state": unsupported("libghostty-vt 0.2.1 exposes no saved cursor/pen/charset state; see behavior_probes.saved_restore_origin"),
        "modes": ghostty_modes(&snapshot),
        "margins": snapshot.margins,
        "tab_stops": snapshot.tab_stops,
        "charsets": unsupported("libghostty-vt 0.2.1 exposes no charset designation, GL/GR, or single-shift reader; see behavior_probes.ascii_g0_q"),
        "metadata": metadata_summary(&snapshot),
        "links": ghostty_links(&snapshot),
        "semantic_ancillary": {
            "semantic": snapshot.metadata.semantic,
            "shell_integration": shell_metadata_summary(&snapshot),
            "effects": snapshot.effects,
        },
        "colors": color_reply_summary(&snapshot.replies),
        "replies": reply_summary(&snapshot.replies),
        "behavior_probes": ghostty_behavior_probes(&snapshot),
    });
    ProbeSnapshot {
        engine: "libghostty-vt",
        fields,
    }
}

fn observed_screen(screen: &Observation<ScreenKind>) -> Value {
    match screen {
        Observation::Observed(ScreenKind::Primary) => json!("primary"),
        Observation::Observed(ScreenKind::Alternate) => json!("alternate"),
        other => serde_json::to_value(other).expect("serialize active screen observation"),
    }
}

fn ghostty_buffer(buffer: &ScreenBufferSnapshot) -> Value {
    json!({
        "viewport": row_summary(&buffer.viewport),
        "scrollback_rows": observation_len(&buffer.scrollback),
        "scrollback_text": observation_text(&buffer.scrollback),
    })
}

fn row_summary(rows: &Observation<Vec<mt_oracle::RowSnapshot>>) -> Value {
    let Observation::Observed(rows) = rows else {
        return serde_json::to_value(rows).expect("serialize unsupported rows");
    };
    let text = rows.iter().map(ghostty_row_text).collect::<Vec<_>>();
    let mut cells = Vec::new();
    for (row_index, row) in rows.iter().enumerate() {
        let Observation::Observed(row_cells) = &row.cells else {
            continue;
        };
        for (column, cell) in row_cells.iter().enumerate() {
            let nonblank = matches!(&cell.grapheme, Observation::Observed(value) if !value.is_empty() && value != " ");
            if nonblank || (row_index == 0 && column == 0) {
                cells.push(json!({
                    "row": row_index,
                    "column": column,
                    "cell": cell,
                }));
            }
        }
    }
    json!({ "text": text, "selected_cells": cells })
}

fn observation_len(rows: &Observation<Vec<mt_oracle::RowSnapshot>>) -> Value {
    match rows {
        Observation::Observed(rows) => json!(rows.len()),
        other => serde_json::to_value(other).expect("serialize history observation"),
    }
}

fn observation_text(rows: &Observation<Vec<mt_oracle::RowSnapshot>>) -> Value {
    match rows {
        Observation::Observed(rows) => json!(rows.iter().map(ghostty_row_text).collect::<Vec<_>>()),
        other => serde_json::to_value(other).expect("serialize history observation"),
    }
}

fn ghostty_row_text(row: &mt_oracle::RowSnapshot) -> String {
    let Observation::Observed(cells) = &row.cells else {
        return "<unobservable>".to_string();
    };
    let mut text = String::new();
    for cell in cells {
        if let Observation::Observed(grapheme) = &cell.grapheme {
            text.push_str(grapheme);
        }
    }
    text.trim_end().to_string()
}

fn metadata_summary(snapshot: &SemanticSnapshot) -> Value {
    json!({
        "title": snapshot.metadata.title,
        "icon_title": snapshot.metadata.icon_title,
        "cwd": snapshot.metadata.cwd,
    })
}

fn ghostty_modes(snapshot: &SemanticSnapshot) -> Value {
    let Observation::Observed(entries) = &snapshot.modes.entries else {
        return serde_json::to_value(&snapshot.modes).expect("serialize Ghostty modes");
    };
    let states = entries
        .iter()
        .map(|entry| {
            let key = match &entry.id {
                mt_oracle::ModeId::Ansi(id) => format!("ansi:{id}"),
                mt_oracle::ModeId::DecPrivate(id) => format!("dec:{id}"),
                mt_oracle::ModeId::Named(name) => format!("named:{name}"),
            };
            (
                key,
                serde_json::to_value(&entry.state).expect("serialize Ghostty mode state"),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    json!({
        "coverage": "all 40 mode constants published by libghostty-vt 0.2.1",
        "states": states,
    })
}

fn shell_metadata_summary(snapshot: &SemanticSnapshot) -> Value {
    match &snapshot.metadata.shell_integration {
        Observation::Observed(entries) => {
            let non_default = entries
                .iter()
                .filter(|entry| entry.value != "output")
                .collect::<Vec<_>>();
            json!({ "observed_entries": entries.len(), "non_default": non_default })
        }
        other => serde_json::to_value(other).expect("serialize shell metadata"),
    }
}

fn ghostty_links(snapshot: &SemanticSnapshot) -> Value {
    let active = match snapshot.screens.active {
        Observation::Observed(ScreenKind::Primary) => &snapshot.screens.primary.viewport,
        Observation::Observed(ScreenKind::Alternate) => &snapshot.screens.alternate.viewport,
        _ => return unsupported("active Ghostty screen unavailable for link scan"),
    };
    let Observation::Observed(rows) = active else {
        return serde_json::to_value(active).expect("serialize link scan observation");
    };
    let links = rows
        .iter()
        .enumerate()
        .flat_map(|(row, row_snapshot)| match &row_snapshot.cells {
            Observation::Observed(cells) => cells
                .iter()
                .enumerate()
                .filter_map(move |(column, cell)| match &cell.attributes.hyperlink.uri {
                    Observation::Observed(Some(uri)) => {
                        Some(json!({ "row": row, "column": column, "uri": uri }))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .collect::<Vec<_>>();
    json!({ "active_cell_links": links, "identity": unsupported("libghostty-vt 0.2.1 exposes URI but not hyperlink identity") })
}

fn reply_summary(replies: &Observation<Vec<mt_oracle::TerminalReply>>) -> Value {
    match replies {
        Observation::Observed(replies) => json!({
            "captured_count": replies.len(),
            "captured_bytes": replies.iter().map(|reply| reply.bytes.len()).sum::<usize>(),
            "non_color": replies
                .iter()
                .filter(|reply| !reply.bytes.starts_with(b"\x1b]"))
                .map(|reply| hex(&reply.bytes))
                .collect::<Vec<_>>(),
            "note": "S001 captures cumulative synchronous callback output, not Ghostty's internal pending queue",
        }),
        other => serde_json::to_value(other).expect("serialize replies"),
    }
}

fn color_reply_summary(replies: &Observation<Vec<mt_oracle::TerminalReply>>) -> Value {
    match replies {
        Observation::Observed(replies) => {
            let reports = replies
                .iter()
                .filter(|reply| {
                    reply.bytes.starts_with(b"\x1b]4;")
                        || reply.bytes.starts_with(b"\x1b]10;")
                        || reply.bytes.starts_with(b"\x1b]11;")
                        || reply.bytes.starts_with(b"\x1b]12;")
                })
                .map(|reply| hex(&reply.bytes))
                .collect::<Vec<_>>();
            let reports = reports
                .into_iter()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>();
            json!({ "source": "OSC query replies", "reports": reports })
        }
        other => serde_json::to_value(other).expect("serialize color replies"),
    }
}

fn ghostty_behavior_probes(snapshot: &SemanticSnapshot) -> Value {
    let buffer = match snapshot.screens.active {
        Observation::Observed(ScreenKind::Primary) => &snapshot.screens.primary,
        Observation::Observed(ScreenKind::Alternate) => &snapshot.screens.alternate,
        _ => {
            return unsupported("active Ghostty screen unavailable for behavioral probes");
        }
    };
    json!({
        "saved_restore_origin": ghostty_grapheme(buffer, 0, 0),
        "margins_cup_row_3": ghostty_grapheme(buffer, 0, 3),
        "default_tab_column_8": ghostty_grapheme(buffer, 8, 0),
        "ascii_g0_q": ghostty_grapheme(buffer, 0, 1),
    })
}

fn ghostty_grapheme(buffer: &ScreenBufferSnapshot, column: usize, row: usize) -> Value {
    let Observation::Observed(rows) = &buffer.viewport else {
        return unsupported("Ghostty viewport unavailable");
    };
    rows.get(row)
        .and_then(|row| match &row.cells {
            Observation::Observed(cells) => cells.get(column),
            _ => None,
        })
        .map_or_else(
            || unsupported("Ghostty probe cell unavailable"),
            |cell| serde_json::to_value(&cell.grapheme).expect("serialize grapheme"),
        )
        .pointer("/data")
        .cloned()
        .unwrap_or_else(|| unsupported("Ghostty probe grapheme unobservable"))
}

fn mt_snapshot(term: &Term, engine: &'static str) -> ProbeSnapshot {
    let active = match term.state.screen.mode() {
        ScreenMode::Primary => "primary",
        ScreenMode::Alternate => "alternate",
    };
    let buffer = mt_buffer(term);
    let (primary, alternate) = if active == "primary" {
        (
            buffer,
            unsupported("mt-core exposes only the active screen buffer"),
        )
    } else {
        (
            unsupported("mt-core exposes only the active screen buffer"),
            buffer,
        )
    };
    let (column, row) = term.cursor();
    let fields = json!({
        "screens": { "active": active, "primary": primary, "alternate": alternate },
        "cursor": {
            "position": { "row": row, "column": column },
            "visible": term.state.cursor_visible,
            "shape": format!("{:?}", term.state.cursor_shape),
            "blink": term.state.cursor_blink,
            "pending_wrap": unsupported("mt-core public integration API exposes no pending-wrap reader"),
        },
        "saved_state": unsupported("mt-core public integration API exposes no saved-cursor reader; see behavior_probes.saved_restore_origin"),
        "modes": mt_modes(term),
        "margins": unsupported("mt-core public integration API exposes no margin reader; see behavior_probes.margins_cup_row_3"),
        "tab_stops": unsupported("mt-core public integration API exposes no tab-stop enumeration; see behavior_probes.default_tab_column_8"),
        "charsets": unsupported("mt-core public integration API exposes no charset reader; see behavior_probes.ascii_g0_q"),
        "metadata": {
            "title": term.state.title,
            "icon_title": unsupported("mt-core stores a combined title only"),
            "cwd": term.state.cwd,
        },
        "links": {
            "interned_uri_count": term.state.links.len(),
            "active_cell_links": mt_links(term),
        },
        "semantic_ancillary": {
            "phase": format!("{:?}", term.semantic_phase()),
            "command_blocks": format!("{:?}", term.command_blocks()),
            "row_semantics": (0..ROWS).map(|row| format!("{:?}", term.row_semantic(row))).collect::<Vec<_>>(),
            "clipboard_request": term.state.clipboard_request,
            "notification": format!("{:?}", term.state.notification),
            "bell": term.state.bell,
        },
        "colors": {
            "effective_foreground": format!("#{:08x}", term.state.theme.fg),
            "effective_background": format!("#{:08x}", term.state.theme.bg),
            "effective_cursor": term.state.cursor_colour.map(|value| format!("#{value:08x}")),
            "source": "public mt-core fields plus OSC query replies",
            "reports": mt_color_replies(term),
        },
        "replies": {
            "pending_bytes": term.state.reply.len(),
            "osc_reply_count": split_osc_replies(&term.state.reply)
                .into_iter()
                .filter(|reply| reply.starts_with(b"\x1b]"))
                .count(),
            "contains_pre_ris_cursor_report": term.state.reply.windows(2).any(|window| window == b"\x1b["),
            "note": "mt-core exposes an undrained pending reply buffer",
        },
        "behavior_probes": {
            "saved_restore_origin": mt_grapheme(term, 0, 0),
            "margins_cup_row_3": mt_grapheme(term, 0, 3),
            "default_tab_column_8": mt_grapheme(term, 8, 0),
            "ascii_g0_q": mt_grapheme(term, 0, 1),
        },
    });
    ProbeSnapshot { engine, fields }
}

fn mt_buffer(term: &Term) -> Value {
    let range = term.line_range();
    let history_rows = term.state.screen.scrollback_len();
    let history_text = range
        .clone()
        .take(history_rows)
        .filter_map(|line| term.absolute_line(line))
        .map(|line| {
            let mut text = String::new();
            line.write_text(0, COLS, &mut text);
            text
        })
        .collect::<Vec<_>>();
    let viewport_text = (0..ROWS)
        .map(|row| {
            (0..COLS)
                .map(|column| mt_grapheme(term, column, row))
                .collect::<String>()
        })
        .map(|row| row.trim_end().to_string())
        .collect::<Vec<_>>();
    let selected_cells = (0..ROWS)
        .flat_map(|row| (0..COLS).map(move |column| (column, row)))
        .filter_map(|(column, row)| {
            let cell = term.cell(column, row)?;
            let grapheme = mt_grapheme(term, column, row);
            ((column == 0 && row == 0) || !grapheme.trim().is_empty()).then(|| {
                let link_id = term.state.screen.cluster_at(column, row);
                json!({
                    "row": row,
                    "column": column,
                    "grapheme": grapheme,
                    "fg": format!("#{:08x}", cell.fg),
                    "bg": format!("#{:08x}", cell.bg),
                    "flags": format!("0x{:04x}", cell.flags),
                    "ext": format!("0x{:02x}", cell.ext),
                    "underline_color": if cell.ul_colour == NO_UL_COLOUR { Value::Null } else { json!(format!("#{:08x}", cell.ul_colour)) },
                    "cluster_id": link_id,
                })
            })
        })
        .collect::<Vec<_>>();
    json!({
        "viewport": { "text": viewport_text, "selected_cells": selected_cells },
        "scrollback_rows": history_rows,
        "scrollback_text": history_text,
    })
}

fn mt_grapheme(term: &Term, column: u16, row: u16) -> String {
    let Some(cell) = term.cell(column, row) else {
        return String::new();
    };
    let cluster = GridSource::cluster(term, cell.cluster);
    if !cluster.is_empty() {
        cluster.iter().collect()
    } else if cell.ch == '\0' || cell.is_wide_trail() {
        String::new()
    } else {
        let mut text = String::from(cell.ch);
        text.extend(cell.marks.into_iter().filter(|mark| *mark != '\0'));
        text
    }
}

fn mt_modes(term: &Term) -> Value {
    let mouse = &term.state.mouse;
    let mut modes = BTreeMap::new();
    modes.insert("alternate_screen", json!(term.state.alternate_active()));
    modes.insert("newline", json!(term.state.newline_mode()));
    modes.insert("application_keypad", json!(term.state.application_keypad()));
    modes.insert("cursor_visible", json!(term.state.cursor_visible));
    modes.insert(
        "synchronized_output",
        json!(term.state.synchronized_output()),
    );
    modes.insert(
        "color_scheme_reporting",
        json!(term.state.color_scheme_report().is_some()),
    );
    modes.insert(
        "in_band_resize_reporting",
        json!(term.state.wants_in_band_size_reports()),
    );
    modes.insert(
        "kitty_keyboard",
        json!({
            "flags": term.state.keyboard_protocol().kitty_flags(),
            "modify_other_keys": term.state.keyboard_protocol().modify_other_keys(),
        }),
    );
    modes.insert(
        "mouse_tracking",
        json!({
            "buttons": mouse.mode(1000) == Some(true),
            "drag": mouse.mode(1002) == Some(true),
            "any_motion": mouse.mode(1003) == Some(true),
            "sgr": mouse.mode(1006) == Some(true),
            "x10": mouse.mode(9) == Some(true),
        }),
    );
    modes.insert(
        "remaining_modes",
        unsupported("mt-core public integration API does not enumerate every parser mode"),
    );
    json!(modes)
}

fn mt_links(term: &Term) -> Value {
    let links = (0..ROWS)
        .flat_map(|row| (0..COLS).map(move |column| (column, row)))
        .filter_map(|(column, row)| {
            let (_, _, id) = term.state.screen.view_link_span(column, row)?;
            Some(json!({
                "row": row,
                "column": column,
                "uri": term.state.links.uri(id),
            }))
        })
        .collect::<Vec<_>>();
    json!(links)
}

fn mt_color_replies(term: &Term) -> Vec<String> {
    let reports = split_osc_replies(&term.state.reply)
        .into_iter()
        .filter(|reply| {
            reply.starts_with(b"\x1b]4;")
                || reply.starts_with(b"\x1b]10;")
                || reply.starts_with(b"\x1b]11;")
                || reply.starts_with(b"\x1b]12;")
        })
        .map(hex)
        .collect::<Vec<_>>();
    reports
        .into_iter()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

fn split_osc_replies(bytes: &[u8]) -> Vec<&[u8]> {
    let mut replies = Vec::new();
    let mut index = 0;

    while index + 1 < bytes.len() {
        if bytes[index] != 0x1b || bytes[index + 1] != b']' {
            index += 1;
            continue;
        }

        let start = index;
        index += 2;
        while index < bytes.len() {
            if bytes[index] == b'\x07' {
                index += 1;
                replies.push(&bytes[start..index]);
                break;
            }
            if index + 1 < bytes.len() && bytes[index] == 0x1b && bytes[index + 1] == b'\\' {
                index += 2;
                replies.push(&bytes[start..index]);
                break;
            }
            index += 1;
        }
    }

    replies
}

fn unsupported(detail: &str) -> Value {
    json!({
        "observation": "unsupported",
        "data": { "code": "reader_api_missing", "detail": detail },
    })
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        encoded.push(char::from(DIGITS[usize::from(byte >> 4)]));
        encoded.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    encoded
}

#[test]
fn dirty_stream_exercises_the_attribute_bits_mt_core_can_expose() {
    let mut term = Term::new(COLS, ROWS);
    term.advance(PRIMARY_DIRTY, 0);
    let cells = (0..ROWS)
        .flat_map(|row| (0..COLS).map(move |column| (column, row)))
        .filter_map(|(column, row)| term.cell(column, row))
        .collect::<Vec<_>>();
    for flag in [
        flags::BOLD,
        flags::DIM,
        flags::ITALIC,
        flags::UNDERLINE,
        flags::STRIKE,
        flags::OVERLINE,
    ] {
        assert!(
            cells.iter().any(|cell| cell.flags & flag != 0),
            "dirty stream did not exercise attribute flag {flag:#x}"
        );
    }
    assert!(cells.iter().any(|cell| cell.ext & ext_flags::BLINK != 0));
    assert!(cells.iter().any(|cell| cell.ext & ext_flags::HIDDEN != 0));
}

#[test]
fn osc_reply_splitter_ignores_non_osc_prefixes_and_incomplete_trailing_input() {
    const EXPECTED: [&[u8]; 4] = [
        b"\x1b]4;1;rgb:1111/2222/3333\x1b\\",
        b"\x1b]10;rgb:2222/4444/6666\x07",
        b"\x1b]11;rgb:3333/5555/7777\x1b\\",
        b"\x1b]12;rgb:4444/6666/8888\x1b\\",
    ];
    let mut stream = b"\x1b[1;2Rnon-OSC prefix".to_vec();
    for reply in EXPECTED {
        stream.extend_from_slice(reply);
    }
    stream.extend_from_slice(b"\x1b]4;2;incomplete");

    assert_eq!(split_osc_replies(&stream), EXPECTED);
}
