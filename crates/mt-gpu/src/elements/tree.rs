//! `tree` — Tree (OUTPUT_ELEMENTS §6, DATA).

use crate::elements::kit::{Kit, Rect, Role, Truncate};

/// §6: the branch strokes sit at `dim @ 0.45`.
const BRANCH_ALPHA: f32 = 0.45;
/// §3.7's `single` weight — a 1 pt stroke.
const BRANCH_STROKE_PT: f64 = 1.0;
/// Cells per nesting level. §6 gives no indent, so this is a **choice, not a spec
/// value**: three cells leave the arm two and a half cells long at the design size,
/// which reads as a branch without pushing a depth-3 name off a narrow card.
const INDENT_CELLS: f64 = 3.0;
/// The narrowest name worth drawing. Below it the size column goes instead.
const MIN_NAME_CELLS: f64 = 4.0;
/// The guide mask is a `u32`, so the walk carries 31 levels.
const MAX_DEPTH: usize = 31;

/// One row of the tree.
///
/// `depth` and `last` are all the branch needs: which columns still have a sibling
/// below them is state carried along the walk, not something a caller has to supply.
#[derive(Debug, Clone, Copy)]
pub struct Node<'a> {
    pub name: &'a str,
    /// Levels below the root, which is itself 0.
    pub depth: u8,
    /// Whether this is the last child of its parent — an elbow rather than a tee, and
    /// the end of its column's guide.
    pub last: bool,
    /// Right-aligned in dim. Empty for a node that has no size to show. Pre-formatted:
    /// a `format!` here would allocate on every frame the element is on screen.
    pub size: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct Tree<'a> {
    pub nodes: &'a [Node<'a>],
    pub caption: &'a str,
}

/// Draws the element.
///
/// Nothing here moves, so a tree on screen uploads nothing after the frame that built
/// it.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Tree) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());
    let accent = Role::Accent.color(kit.theme());
    let branch = Role::Dim.at(kit.theme(), BRANCH_ALPHA);

    let thick = (BRANCH_STROKE_PT * m.scale).round().max(1.0);
    let indent = INDENT_CELLS * m.cell_w;
    // The stem is centred in the first cell of its band, so the branch column lines up
    // with the lattice the names sit on.
    let stem = |band: usize| left + band as f64 * indent + (m.cell_w - thick) / 2.0;
    // One expression for a row's top edge, so the bottom of row `i` and the top of row
    // `i + 1` are the same `f64` and snap to the same pixel. That is the no-seam
    // guarantee, and it is why the bottom is not written as `top + pitch`.
    let row_top = |i: usize| rect.y + i as f64 * m.row_pitch;

    // The caption owns the bottom band, so the list stops a pitch short of it.
    let usable = rect.h - m.row_pitch;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.nodes.len());

    // Bit `d` is set while the node at depth `d` still has siblings below it — which is
    // what decides whether its column runs a guide through the rows of its children.
    // A walking mask, so no row costs a lookahead and nothing is collected.
    let mut mask: u32 = 0;
    let mut prev_depth = 0usize;

    for (index, node) in model.nodes.iter().take(visible).enumerate() {
        // A depth that jumped would read a bit no ancestor set, so it grows by one at
        // most; 31 is the mask's own width.
        let depth = usize::from(node.depth).min(prev_depth + 1).min(MAX_DEPTH);
        let top = row_top(index);
        let bottom = row_top(index + 1);
        let mid = (top + bottom) / 2.0;
        let y = top + baseline;

        for ancestor in 1..depth {
            if mask & (1u32 << ancestor) != 0 {
                let x = stem(ancestor - 1);
                kit.segment(x, top, x + thick, bottom, branch);
            }
        }
        if depth > 0 {
            let x = stem(depth - 1);
            // A last child's stem stops at its arm — the elbow — and the arm begins at
            // the stem's right edge rather than crossing it: `dim @ 0.45` is
            // translucent, so an overlap would blend to ~0.70 and notch every corner.
            let stem_bottom = if node.last { mid + thick / 2.0 } else { bottom };
            kit.segment(x, top, x + thick, stem_bottom, branch);
            kit.segment(
                x + thick,
                mid - thick / 2.0,
                left + depth as f64 * indent,
                mid + thick / 2.0,
                branch,
            );
        }
        mask = (mask & ((1u32 << depth) - 1)) | (u32::from(!node.last) << depth);
        prev_depth = depth;

        let name_x = left + depth as f64 * indent;
        // The size is measured first, so the name knows its budget (§6). But the name is
        // the row's point: when both will not fit, the secondary column is what goes,
        // rather than the name being clipped down to an ellipsis.
        let size_w = if node.size.is_empty() {
            0.0
        } else {
            kit.body_width(node.size) + m.cell_w
        };
        let show_size = size_w > 0.0 && right - size_w - name_x >= MIN_NAME_CELLS * m.cell_w;
        if show_size {
            kit.body(node.size, [right - size_w + m.cell_w, y], dim);
        }

        // §6: the root is the marker, so it carries the role colour; every other name is
        // plain `f`. A name reads from its start, so a long one loses its tail.
        kit.body_truncated(
            node.name,
            [name_x, y],
            if depth == 0 { accent } else { fg },
            right - name_x - if show_size { size_w } else { 0.0 },
            Truncate::Tail,
        );
    }

    kit.caption(model.caption, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shape::ShapeInstance;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::{Theme, default_theme};

    const SCALE: f64 = 2.0;
    const CELL_W: f64 = 9.0 * SCALE;
    const CELL_H: f64 = 24.0 * SCALE;

    fn metrics() -> Metrics {
        Metrics::new(SCALE, CELL_W, CELL_H)
    }

    /// The handoff's own example shape: a root, a directory with two children, and two
    /// more files under the root.
    fn model() -> Tree<'static> {
        Tree {
            nodes: &[
                Node { name: "metal-terminal", depth: 0, last: true, size: "" },
                Node { name: "crates", depth: 1, last: false, size: "" },
                Node { name: "mt-core", depth: 2, last: false, size: "128 KB" },
                Node { name: "mt-gpu", depth: 2, last: true, size: "412 KB" },
                Node { name: "Cargo.toml", depth: 1, last: false, size: "812 B" },
                Node { name: "README.md", depth: 1, last: true, size: "3.3 KB" },
            ],
            caption: "size is the node's own, not its subtree's",
        }
    }

    fn draw_model(model: &Tree, width: f64) -> (DrawList, Metrics, Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = metrics();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: width, h: 8.0 * CELL_H },
                model,
            );
        }
        (list, m, theme)
    }

    fn stroke(m: &Metrics) -> f64 {
        (BRANCH_STROKE_PT * m.scale).round().max(1.0)
    }

    /// The x a stem lands on for a given band, computed the way the element computes it.
    fn stem_x(m: &Metrics, band: usize) -> f32 {
        (m.pad + band as f64 * INDENT_CELLS * m.cell_w + (m.cell_w - stroke(m)) / 2.0).round()
            as f32
    }

    fn branches(list: &DrawList, theme: &Theme) -> Vec<ShapeInstance> {
        let ink = Role::Dim.at(theme, BRANCH_ALPHA);
        list.shapes
            .iter()
            .copied()
            .filter(|s| s.fill == ink)
            .collect()
    }

    /// Every vertical in one band, top to bottom.
    fn column(list: &DrawList, theme: &Theme, m: &Metrics, band: usize) -> Vec<ShapeInstance> {
        let (x, t) = (stem_x(m, band), stroke(m) as f32);
        let mut found: Vec<_> = branches(list, theme)
            .into_iter()
            .filter(|s| s.origin[0] == x && s.size[0] == t)
            .collect();
        found.sort_by(|a, b| a.origin[1].total_cmp(&b.origin[1]));
        found
    }

    /// §3.7, and the reason this element exists: branch glyphs taken from the font
    /// anti-alias independently and seam at every cell boundary, so the branch must be
    /// geometry. If a `│` ever reaches `push_run` this fails.
    #[test]
    fn the_branch_is_geometry_and_never_a_glyph() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        let ink = Role::Dim.at(&theme, BRANCH_ALPHA);

        assert!(
            !branches(&list, &theme).is_empty(),
            "no branch geometry at all — the tree drew its structure with something else"
        );
        assert!(
            !list.glyphs.iter().any(|g| g.color == ink),
            "a glyph was rasterised in the branch ink: §3.7 forbids taking box-drawing \
             outlines from the font"
        );
    }

    /// The failure this element exists to avoid, in geometry rather than in a
    /// screenshot: a column of stems must be one unbroken line.
    ///
    /// Exact equality is the point — an epsilon would let a sub-pixel gap through, and
    /// a sub-pixel gap *is* the seam. It is safe because both edges are snapped to whole
    /// device pixels, which are small integers and exact in `f32`.
    #[test]
    fn adjacent_branch_segments_share_an_edge_exactly() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let col = column(&list, &theme, &m, 0);
        assert!(
            col.len() >= 5,
            "band 0 should run from the first child to the last, got {} segments",
            col.len()
        );

        for pair in col.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            assert_eq!(
                a.origin[0], b.origin[0],
                "two stems in one column drifted sideways"
            );
            assert_eq!(a.size[0], b.size[0], "the stem changed width mid-column");
            assert_eq!(
                a.origin[1] + a.size[1],
                b.origin[1],
                "a seam: segment ending at {} is followed by one starting at {}",
                a.origin[1] + a.size[1],
                b.origin[1]
            );
        }
    }

    /// The arm starts at the stem's right edge, never across it. `dim @ 0.45` is
    /// translucent, so an overlapping corner would blend to roughly 0.70 and show a dark
    /// notch at every junction in the tree.
    #[test]
    fn a_stem_and_its_arm_touch_without_overlapping() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let t = stroke(&m) as f32;
        let arms: Vec<_> = branches(&list, &theme)
            .into_iter()
            .filter(|s| s.size[1] == t && s.size[0] > t)
            .collect();
        assert_eq!(arms.len(), 5, "one arm per non-root row");

        for arm in arms {
            let stem = branches(&list, &theme)
                .into_iter()
                .find(|s| {
                    s.size[0] == t
                        && s.origin[0] + s.size[0] == arm.origin[0]
                        && s.origin[1] <= arm.origin[1]
                        && s.origin[1] + s.size[1] >= arm.origin[1] + arm.size[1]
                })
                .expect("an arm with no stem to hang from");
            assert_eq!(
                stem.origin[0] + stem.size[0],
                arm.origin[0],
                "the arm overlaps its stem, which would double-blend the corner"
            );
        }
    }

    /// §6's elbow: a last child's stem stops at its arm rather than running the full
    /// row, and its column carries no guide afterwards.
    #[test]
    fn a_last_child_ends_its_column() {
        let deep = Tree {
            nodes: &[
                Node { name: "root", depth: 0, last: true, size: "" },
                Node { name: "only", depth: 1, last: true, size: "" },
                Node { name: "leaf", depth: 2, last: true, size: "1 KB" },
            ],
            ..model()
        };
        let (list, m, theme) = draw_model(&deep, 900.0);

        let col = column(&list, &theme, &m, 0);
        assert_eq!(col.len(), 1, "the only child's column must stop at its elbow");
        let elbow = col[0];
        assert_eq!(elbow.origin[1], m.row_pitch as f32, "the elbow starts at its row");
        assert!(
            f64::from(elbow.origin[1] + elbow.size[1]) < 2.0 * m.row_pitch,
            "the elbow ran through its whole row instead of stopping at the arm"
        );
        // And the grandchild is one band further in, not hanging off nothing.
        assert_eq!(
            column(&list, &theme, &m, 1).len(),
            1,
            "the grandchild's connector is not in band 1"
        );
    }

    /// A guide continues only while its own ancestor still has siblings below it.
    #[test]
    fn a_guide_runs_exactly_as_far_as_its_ancestors_siblings() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let col = column(&list, &theme, &m, 0);
        let last = col.last().expect("no band-0 segments");
        // Row 5 is the last child of the root: nothing in band 0 may start below it.
        assert_eq!(
            last.origin[1],
            (5.0 * m.row_pitch) as f32,
            "band 0 stops at the wrong row"
        );
    }

    /// §6: names in `f`, root in `accent`. Role colour on the row's own name is the one
    /// place §2 rule 1 allows it — the root *is* the marker here.
    #[test]
    fn the_root_is_accent_and_every_other_name_is_fg() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let accent = Role::Accent.color(&theme);
        let root: Vec<_> = list.glyphs.iter().filter(|g| g.color == accent).collect();

        assert_eq!(root.len(), "metal-terminal".chars().count(), "the root is not accent");
        for g in &root {
            assert_eq!(g.origin[1], root[0].origin[1], "only the root row is accent");
        }
        assert!(
            f64::from(root[0].origin[1]) < m.row_pitch,
            "the accent row is not the first one"
        );
        assert!(
            list.glyphs.iter().any(|g| g.color == Role::Fg.color(&theme)),
            "no name was drawn in `f`"
        );
    }

    /// §6: the size column is right-aligned in dim.
    #[test]
    fn the_size_column_is_right_aligned_in_dim() {
        let width = 900.0;
        let (list, m, theme) = draw_model(&model(), width);
        let dim = Role::Dim.color(&theme);
        let sizes: Vec<_> = list.glyphs.iter().filter(|g| g.color == dim).collect();
        assert!(!sizes.is_empty(), "no size column at all");

        // "128 KB", "412 KB", "812 B", "3.3 KB" all end flush with the right padding.
        for want in ["128 KB", "412 KB", "812 B", "3.3 KB"] {
            let right = width - m.pad - want.chars().count() as f64 * m.cell_w;
            assert!(
                sizes.iter().any(|g| (f64::from(g.origin[0]) - right).abs() < 0.01),
                "{want} does not start at {right}, so its column is not right-aligned"
            );
        }
    }

    /// The overprint guard every element in this catalogue has needed. The size is laid
    /// out first, so the name knows where to stop.
    #[test]
    fn a_long_name_never_runs_under_the_size() {
        let long = Tree {
            nodes: &[
                Node { name: "root", depth: 0, last: true, size: "" },
                Node {
                    name: "a-generated-binding-file-with-a-truly-preposterous-name.rs",
                    depth: 1,
                    last: true,
                    size: "128 KB",
                },
            ],
            ..model()
        };
        let (list, _, theme) = draw_model(&long, 620.0);
        let dim = Role::Dim.color(&theme);
        let size_left = list
            .glyphs
            .iter()
            .filter(|g| g.color == dim)
            .map(|g| g.origin[0])
            .fold(f32::MAX, f32::min);
        let name_right = list
            .glyphs
            .iter()
            .filter(|g| g.color == Role::Fg.color(&theme))
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        // Both runs must exist, or the folds' sentinels would pass this vacuously.
        assert!(size_left < f32::MAX && name_right > f32::MIN, "a column is missing");
        assert!(
            name_right < size_left,
            "the name ran into the size column: {name_right} vs {size_left}"
        );
    }

    /// When a deep row cannot hold both, the **size** goes. The name is the row's point,
    /// and a branch pointing at an ellipsis says nothing at all.
    #[test]
    fn a_narrow_row_drops_the_size_before_the_name() {
        let narrow = Tree {
            nodes: &[
                Node { name: "root", depth: 0, last: true, size: "" },
                Node { name: "a", depth: 1, last: true, size: "" },
                Node { name: "b", depth: 2, last: true, size: "" },
                Node { name: "handler.rs", depth: 3, last: true, size: "128 KB" },
            ],
            ..model()
        };
        // Four bands of indent plus padding leaves almost nothing for a name.
        let (list, _, theme) = draw_model(&narrow, 4.0 * INDENT_CELLS * CELL_W + 8.0 * CELL_W);

        assert!(
            !list.glyphs.iter().any(|g| g.color == Role::Dim.color(&theme)),
            "the size held its column and squeezed the name out"
        );
        assert!(
            list.glyphs.iter().any(|g| g.color == Role::Fg.color(&theme)),
            "the name was dropped instead of the size"
        );
    }

    /// The caption owns the bottom band, so the list stops one pitch short of it — the
    /// bug `fuzzy` shipped and only a render found.
    #[test]
    fn the_list_stops_one_pitch_short_of_the_caption() {
        let many = Tree {
            nodes: &[
                Node { name: "root", depth: 0, last: true, size: "" },
                Node { name: "a", depth: 1, last: false, size: "" },
                Node { name: "b", depth: 1, last: false, size: "" },
                Node { name: "c", depth: 1, last: false, size: "" },
                Node { name: "d", depth: 1, last: false, size: "" },
                Node { name: "e", depth: 1, last: false, size: "" },
                Node { name: "f", depth: 1, last: false, size: "" },
                Node { name: "g", depth: 1, last: true, size: "" },
            ],
            ..model()
        };
        let height = 8.0 * CELL_H;
        let (list, m, theme) = draw_model(&many, 900.0);

        let names = [Role::Fg.color(&theme), Role::Accent.color(&theme)];
        let mut rows: Vec<f32> = list
            .glyphs
            .iter()
            .filter(|g| names.contains(&g.color))
            .map(|g| g.origin[1])
            .collect();
        rows.sort_by(f32::total_cmp);
        rows.dedup();

        let lowest = *rows.last().expect("no names drawn");
        assert!(
            f64::from(lowest) < height - m.row_pitch,
            "a name at {lowest} reaches into the caption band below {}",
            height - m.row_pitch
        );
        assert_eq!(
            rows.len(),
            6,
            "eight nodes in a card that holds six: the list must drop the rest, not \
             draw them through the caption"
        );
    }
}
