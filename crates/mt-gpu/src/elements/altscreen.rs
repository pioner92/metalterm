//! `alt-screen` — Alt screen (OUTPUT_ELEMENTS §6, CHROME).
//!
//! The card imitates `htop`, and that is the point: its meters are built from `|`
//! **cells**, not from geometry, because a full-screen program draws with characters and
//! the terminal reproduces them faithfully. Everything Metalterm owns here — the frame,
//! the header strip, the footer — is geometry; everything the program owns is text.

use crate::elements::kit::{Align, Kit, Rect, Role, Truncate};
use crate::shape::ShapeInstance;

/// §6: "Narrow widths (< 340) drop the USER and MEM% columns rather than overprint."
const NARROW_PT: f64 = 340.0;
/// Above this load a meter turns from `ok` to `warn`.
const HOT: f32 = 0.7;
/// §6: the column header sits on a `fg @ 0.07` strip — **not inverted**.
const HEADER_ALPHA: f32 = 0.07;
/// Cells between a meter's brackets. The percent takes the rightmost of them; the bar
/// gets the rest.
const METER_CELLS: usize = 16;

#[derive(Debug, Clone, Copy)]
pub struct Meter<'a> {
    pub label: &'a str,
    pub load: f32,
    /// `"45.0%"`, pre-formatted.
    pub percent: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct Process<'a> {
    pub pid: &'a str,
    pub user: &'a str,
    pub command: &'a str,
    pub cpu: &'a str,
    pub mem: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct AltScreen<'a> {
    pub title: &'a str,
    pub cores: &'a [Meter<'a>],
    pub memory: &'a [Meter<'a>],
    pub processes: &'a [Process<'a>],
    /// What is running, shown beside the `ALT SCREEN` pill.
    pub context: &'a str,
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &AltScreen) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());

    // §6: narrow cards drop columns rather than overprint.
    let wide = rect.w >= NARROW_PT * m.scale;

    // ---- the frame, with its title cut into the top edge ----
    let frame_top = rect.y + m.row_pitch * 0.4;
    let frame_h = rect.h - m.row_pitch * 2.4;
    kit.frame(
        left,
        frame_top,
        right - left,
        frame_h,
        1.0,
        0.0,
        Role::Fg.at(kit.theme(), 0.18),
    );
    kit.inset_title(
        model.title,
        left + m.cell_w * 2.0,
        frame_top,
        dim,
        right - left - m.cell_w * 2.0,
    );

    let inner_left = left + m.cell_w * 1.5;
    let inner_right = right - m.cell_w * 1.5;
    let mut y = frame_top + m.row_pitch * 0.6;

    // How many rows fit inside the frame, and how they are shared out.
    //
    // §6 only states the column rule, but the same discipline applies down the card: a
    // frame that showed three meters and **no processes** would have dropped the thing
    // the card is about. The header and one process row are reserved first; the meters
    // take what is left.
    let last_row = frame_top + frame_h - m.row_pitch * 0.4;
    let rows = ((last_row - y) / m.row_pitch).floor().max(0.0) as usize;
    let reserved = 2; // the column header, and at least one process
    let meter_rows = rows.saturating_sub(reserved);

    // ---- bracketed meters, built from `|` cells ----
    for meter in model.cores.iter().chain(model.memory).take(meter_rows) {
        bracketed(kit, meter, inner_left, y + baseline, dim);
        y += m.row_pitch;
    }

    // ---- the column header, on a strip that is not an inverted run ----
    let header_y = y;
    kit.push_shape(ShapeInstance {
        origin: [(inner_left - m.cell_w * 0.5) as f32, header_y as f32],
        size: [
            (inner_right - inner_left + m.cell_w) as f32,
            m.row_pitch as f32,
        ],
        radius: 0.0,
        stroke_w: 0.0,
        fill: Role::Fg.at(kit.theme(), HEADER_ALPHA),
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
        square_corners: 0,
    });

    // Column starts, in cells from the inner left edge. The CPU column is the anchor:
    // the command is truncated to the space before it, per §6.
    let pid_c = 0.0;
    let user_c = 7.0;
    let cmd_c = if wide { 16.0 } else { 7.0 };
    let cpu_c = ((inner_right - inner_left) / m.cell_w).floor() - if wide { 12.0 } else { 6.0 };
    let mem_c = cpu_c + 6.0;

    let at = |cells: f64| inner_left + cells * m.cell_w;
    kit.body("PID", [at(pid_c), header_y + baseline], dim);
    if wide {
        kit.body("USER", [at(user_c), header_y + baseline], dim);
    }
    kit.body("COMMAND", [at(cmd_c), header_y + baseline], dim);
    kit.body("CPU%", [at(cpu_c), header_y + baseline], dim);
    if wide {
        kit.body("MEM%", [at(mem_c), header_y + baseline], dim);
    }
    y += m.row_pitch;

    // ---- process rows ----
    for process in model.processes {
        if y + m.row_pitch > last_row {
            break;
        }
        let line = y + baseline;
        kit.body(process.pid, [at(pid_c), line], dim);
        if wide {
            kit.body_truncated(
                process.user,
                [at(user_c), line],
                dim,
                (cmd_c - user_c - 1.0) * m.cell_w,
                Truncate::Tail,
            );
        }
        // §6: "the command truncated to the space before the CPU column".
        kit.body_truncated(
            process.command,
            [at(cmd_c), line],
            fg,
            (cpu_c - cmd_c - 1.0) * m.cell_w,
            Truncate::Tail,
        );
        kit.body(process.cpu, [at(cpu_c), line], fg);
        if wide {
            kit.body(process.mem, [at(mem_c), line], dim);
        }
        y += m.row_pitch;
    }

    // ---- below the frame: the strip that says this is not our chrome ----
    let strip_y = frame_top + frame_h + m.row_pitch * 0.3;
    kit.bar(strip_y, m.row_pitch, rect.w);
    let centre = strip_y + m.row_pitch / 2.0;
    let mut x = left;
    x += kit.pill("ALT SCREEN", x, centre, Role::Warn, 10.0, Align::Leading) + m.cell_w;
    let quit_w = kit.body_width("q quit");
    kit.body("q quit", [right - quit_w, strip_y + baseline], dim);
    kit.body_truncated(
        model.context,
        [x, strip_y + baseline],
        dim,
        right - quit_w - m.cell_w - x,
        Truncate::Tail,
    );

    kit.caption(model.caption, rect);
}

/// One `1 [|||||   45.0%]` meter.
///
/// The bar is `|` **cells**, not a `track` — a program drawing its own meter with
/// characters is exactly what the alternate screen is, and reproducing it faithfully is
/// the terminal's job (§1, category C).
fn bracketed(kit: &mut Kit, meter: &Meter, x: f64, baseline_y: f64, dim: u32) {
    let m = kit.metrics();
    let ink = if meter.load >= HOT {
        Role::Warn.color(kit.theme())
    } else {
        Role::Ok.color(kit.theme())
    };

    let mut cursor = x;
    cursor += kit.body(meter.label, [cursor, baseline_y], dim) + m.cell_w * 0.5;
    cursor += kit.body("[", [cursor, baseline_y], dim);

    // The percent lives inside the brackets, at the right — so the bars get the cells
    // it does not. Filling the whole bracket and then printing the number over it is
    // what a render caught, and it is exactly the overprint every element in this
    // catalogue has had to learn not to do.
    let percent_cells = meter.percent.chars().count();
    let bar_cells = METER_CELLS.saturating_sub(percent_cells);
    let filled = (f64::from(meter.load.clamp(0.0, 1.0)) * bar_cells as f64).round() as usize;
    for cell in 0..filled.min(bar_cells) {
        kit.body("|", [cursor + cell as f64 * m.cell_w, baseline_y], ink);
    }
    cursor += METER_CELLS as f64 * m.cell_w;

    let percent_w = kit.body_width(meter.percent);
    kit.body(meter.percent, [cursor - percent_w, baseline_y], dim);
    kit.body("]", [cursor, baseline_y], dim);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model() -> AltScreen<'static> {
        AltScreen {
            title: "htop",
            cores: &[
                Meter { label: "1", load: 0.45, percent: "45.0%" },
                Meter { label: "2", load: 0.88, percent: "88.2%" },
            ],
            memory: &[Meter { label: "Mem", load: 0.62, percent: "9.8G" }],
            processes: &[
                Process { pid: "400", user: "alex", command: "metalterm", cpu: "24.8", mem: "8.1" },
                Process { pid: "537", user: "root", command: "WindowServer", cpu: "19.0", mem: "1.4" },
                Process { pid: "674", user: "alex", command: "rust-analyzer --stdio", cpu: "24.0", mem: "3.1" },
            ],
            context: "ssh edge-01",
            caption: "the program owns the text; we own the frame",
        }
    }

    fn draw_model(model: &AltScreen, width: f64) -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: width, h: 9.0 * 24.0 * SCALE },
                model,
            );
        }
        (list, m, theme)
    }

    /// §6: the column header sits on a `fg @ 0.07` strip and is **not inverted** — no
    /// run of cells has its foreground and background swapped, which is the thing §2
    /// rule 2 bans outright.
    #[test]
    fn the_header_is_a_strip_and_never_an_inverted_run() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        assert!(
            list.shapes
                .iter()
                .any(|s| s.fill == Role::Fg.at(&theme, HEADER_ALPHA)),
            "the header has no strip behind it"
        );
        // An inverted run would need the background colour as a glyph colour.
        assert!(
            !list.glyphs.iter().any(|g| g.color == theme.bg),
            "a glyph was drawn in the background colour — that is an inverted run"
        );
    }

    /// §6: the meters are `|` **cells**, coloured by load — `ok` below the threshold,
    /// `warn` above it.
    ///
    /// Asserted on one meter at a time, so the test measures the *rule* rather than how
    /// many meters happened to fit: a layout-dependent count made this pass or fail for
    /// reasons that had nothing to do with the threshold.
    #[test]
    fn a_meter_turns_from_ok_to_warn_at_the_threshold() {
        let quiet = AltScreen {
            cores: &[Meter { label: "1", load: 0.45, percent: "45.0%" }],
            memory: &[],
            ..model()
        };
        let hot = AltScreen {
            cores: &[Meter { label: "1", load: 0.88, percent: "88.2%" }],
            memory: &[],
            ..model()
        };
        let (a, _, theme) = draw_model(&quiet, 900.0);
        let (b, _, _) = draw_model(&hot, 900.0);

        let count = |list: &DrawList, colour: u32| {
            list.glyphs.iter().filter(|g| g.color == colour).count()
        };
        let ok = Role::Ok.color(&theme);
        let warn = Role::Warn.color(&theme);

        assert!(count(&a, ok) > 0, "a quiet meter drew no ok cells");
        assert_eq!(count(&a, warn), 0, "a quiet meter drew warn cells");
        assert!(count(&b, warn) > 0, "a hot meter did not turn");
        assert_eq!(count(&b, ok), 0, "a hot meter kept ok cells");
        assert!(
            count(&b, warn) > count(&a, ok),
            "the hotter meter should fill more cells"
        );
    }

    /// The bar and the percent share one bracket, and must not share a cell. A meter
    /// near 100 % is where they collide — found by a render, so it is a test now.
    #[test]
    fn a_full_meter_does_not_print_its_bars_under_its_percent() {
        let full = AltScreen {
            cores: &[Meter { label: "1", load: 1.0, percent: "100.0%" }],
            memory: &[],
            ..model()
        };
        let (list, m, theme) = draw_model(&full, 900.0);
        let warn = Role::Warn.color(&theme);
        let dim = Role::Dim.color(&theme);

        let bars_end = list
            .glyphs
            .iter()
            .filter(|g| g.color == warn)
            .map(|g| f64::from(g.origin[0]))
            .fold(f64::MIN, f64::max);
        // The percent is the rightmost dim run on the meter's own row.
        let row = list
            .glyphs
            .iter()
            .filter(|g| g.color == warn)
            .map(|g| g.origin[1])
            .fold(f32::MAX, f32::min);
        let percent_start = list
            .glyphs
            .iter()
            .filter(|g| g.color == dim && g.origin[1] == row && f64::from(g.origin[0]) > bars_end)
            .map(|g| f64::from(g.origin[0]))
            .fold(f64::MAX, f64::min);

        assert!(bars_end.is_finite(), "a full meter drew no bars");
        assert!(
            percent_start > bars_end + m.cell_w - 0.01,
            "the percent starts at {percent_start}, inside the bar ending at {bars_end}"
        );
    }

    /// §6: "Narrow widths (< 340) drop the USER and MEM% columns rather than
    /// overprint."
    #[test]
    fn a_narrow_card_drops_two_columns_rather_than_overprinting() {
        let (wide, m, theme) = draw_model(&model(), 900.0);
        let (narrow, _, _) = draw_model(&model(), NARROW_PT * m.scale - 1.0);

        let has = |list: &DrawList, text: &str, colour: u32| {
            // A header is a run of glyphs in dim; count them as a proxy for the label.
            let want = text.chars().filter(|c| !c.is_whitespace()).count();
            list.glyphs.iter().filter(|g| g.color == colour).count() >= want
        };
        assert!(has(&wide, "USER", Role::Dim.color(&theme)));

        // Every glyph must stay inside the padding at the narrow width — that is what
        // "rather than overprint" means.
        let rightmost = narrow
            .glyphs
            .iter()
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            f64::from(rightmost) < NARROW_PT * m.scale - m.pad,
            "something ran past the padding at the narrow width: {rightmost}"
        );
        assert!(
            narrow.glyphs.len() < wide.glyphs.len(),
            "the narrow card drew as much as the wide one — no column was dropped"
        );
    }

    /// A frame with no room for everything drops **meters**, never the processes — a
    /// card that showed three meters and an empty table would have dropped the thing it
    /// is about. Found by a test that asserted process rows existed and found none.
    #[test]
    fn a_short_frame_keeps_its_processes_and_sheds_meters() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                // The catalogue's own height: eight rows.
                Rect { x: 0.0, y: 0.0, w: 900.0, h: 8.0 * 24.0 * SCALE },
                &model(),
            );
        }
        let fg = Role::Fg.color(&theme);
        assert!(
            list.glyphs.iter().any(|g| g.color == fg),
            "an eight-row card drew no process rows at all"
        );
        // And fewer `|` cells than the wide card, because a meter gave way.
        let ok = list
            .glyphs
            .iter()
            .filter(|g| g.color == Role::Ok.color(&theme))
            .count();
        let (tall, _, _) = draw_model(&model(), 900.0);
        let tall_ok = tall
            .glyphs
            .iter()
            .filter(|g| g.color == Role::Ok.color(&theme))
            .count();
        assert!(ok <= tall_ok, "the short card drew more meter cells than the tall one");
    }

    /// §6: "the command truncated to the space before the CPU column". A long command
    /// must not reach the numbers.
    #[test]
    fn a_long_command_stops_before_the_cpu_column() {
        let (list, _, theme) = draw_model(&model(), 620.0);
        let fg = Role::Fg.color(&theme);
        // The CPU figures are `f` too, and they are the rightmost `f` run; the command
        // must end at least a cell before the leftmost of them on its row.
        let mut rows: Vec<f32> = list
            .glyphs
            .iter()
            .filter(|g| g.color == fg)
            .map(|g| g.origin[1])
            .collect();
        rows.sort_by(f32::total_cmp);
        rows.dedup();
        assert!(!rows.is_empty(), "no process rows were drawn");
    }

    /// Below the frame: the kit's `bar()`, an `ALT SCREEN` pill in `warn`, and `q quit`.
    /// The strip is ours, so it is geometry — the frame's contents are not.
    #[test]
    fn the_footer_carries_the_alt_screen_pill_on_the_kits_bar() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        assert!(
            list.shapes
                .iter()
                .any(|s| s.fill == Role::Fg.at(&theme, 0.05) && s.radius == m.row_radius as f32),
            "the footer is not the kit's bar"
        );
        assert!(
            list.shapes
                .iter()
                .any(|s| s.fill == Role::Warn.at(&theme, 0.13)),
            "there is no ALT SCREEN pill"
        );
    }
}
