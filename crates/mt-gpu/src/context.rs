//! What every terminal in the process shares.
//!
//! A tab or a split is its own [`Renderer`](crate::Renderer) — its own grid, session,
//! animation clock and per-slot buffers — but almost none of the *expensive* state is
//! per-terminal:
//!
//! | Resource | Cost each | Actually per |
//! |---|---|---|
//! | `MTLDevice`, `MTLCommandQueue` | — | process |
//! | `default.metallib`, read from disk | one file read | process |
//! | Render pipelines | a compile apiece | process |
//! | Glyph atlas texture, 4096² R8 | **16 MB** | family, size, effective row geometry and backing scale |
//! | `FontSet`: regular face; variants and system cascade lazy | one CoreText face on the cold path | family, size, effective row geometry and backing scale |
//!
//! Building all of that per tab is what made a second tab cost 16 MB and a visible
//! pause. Everything here is handed out as a shared handle instead.
//!
//! Main thread only, hence `Rc`/`RefCell` rather than `Arc`/`Mutex`: `TerminalView` is
//! `MainThreadOnly` and the display link calls back on the main thread, so there is no
//! second thread to synchronize with and no reason to pay for one.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLPixelFormat, MTLRenderPipelineState, MTLTexture};

use mt_atlas::{Atlas, FontSet};

use crate::gpu::{Gpu, GpuError};
use crate::renderer::RendererError;

type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;
type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

/// An atlas several terminals draw from. The CPU side of the same texture.
pub type SharedAtlas = Rc<RefCell<Atlas>>;

/// The compiled pipelines, built once.
///
/// Handed out as `Retained` clones, which are retain/release on the same underlying
/// `MTLRenderPipelineState` — sharing the object, not copying it.
pub struct Pipelines {
    /// Pass 0, the window material. No blending: the substrate writes every pixel of
    /// the drawable before anything reads it, so there is nothing underneath to blend
    /// with and the blend unit would be pure cost.
    pub substrate: Pipeline,
    pub bg: Pipeline,
    pub rule: Pipeline,
    pub gutter: Pipeline,
    pub glyph: Pipeline,
    pub cursor: Pipeline,
    /// The unfocused split's wash: the same quad shader as the caret, on the one blend
    /// that leaves the drawable's alpha alone (`Blend::KeepAlpha`).
    pub dim: Pipeline,
    /// The same wash with source RGB scaled by destination alpha. Used only when a
    /// translucent body and opaque status bar share one pane: each region then mixes
    /// toward the same straight background colour without a second quad or render pass.
    pub dim_scale_rgb: Pipeline,
    pub decay: Pipeline,
    /// Element labels, keycaps and captions. Same atlas, explicit pen.
    pub ui_text: Pipeline,
    /// Rounded rects and strokes: the output-element kit's geometry.
    pub shape: Pipeline,
    /// The same shape shader with destination alpha preserved. Classic header/status
    /// bands use it only while they participate in a translucent window.
    pub shape_keep_alpha: Pipeline,
}

impl Pipelines {
    pub fn new(gpu: &Gpu, format: MTLPixelFormat) -> Result<Self, GpuError> {
        // Backgrounds blend over the clear; glyphs blend over the backgrounds. Both
        // premultiplied.
        Ok(Self {
            substrate: gpu.pipeline(
                "substrate",
                "substrate_vertex",
                "substrate_fragment",
                format,
                false,
            )?,
            bg: gpu.pipeline(
                "cell.bg",
                "cell_bg_vertex",
                "cell_bg_fragment",
                format,
                true,
            )?,
            rule: gpu.pipeline(
                "cell.rule",
                "cell_rule_vertex",
                "cell_rule_fragment",
                format,
                true,
            )?,
            gutter: gpu.pipeline(
                "cell.gutter",
                "block_gutter_vertex",
                "block_gutter_fragment",
                format,
                true,
            )?,
            glyph: gpu.pipeline("cell.glyph", "cell_vertex", "cell_fragment", format, true)?,
            cursor: gpu.pipeline("quad", "quad_vertex", "quad_fragment", format, true)?,
            dim: gpu.pipeline_blend(
                "quad.dim",
                "quad_vertex",
                "quad_fragment",
                format,
                crate::gpu::Blend::KeepAlpha,
            )?,
            dim_scale_rgb: gpu.pipeline_blend(
                "quad.dim-scale-rgb",
                "quad_vertex",
                "quad_fragment",
                format,
                crate::gpu::Blend::KeepAlphaScaleRgb,
            )?,
            decay: gpu.pipeline("decay", "decay_vertex", "decay_fragment", format, true)?,
            ui_text: gpu.pipeline("uitext", "ui_text_vertex", "ui_text_fragment", format, true)?,
            shape: gpu.pipeline("shape", "shape_vertex", "shape_fragment", format, true)?,
            shape_keep_alpha: gpu.pipeline_blend(
                "shape.keep-alpha",
                "shape_vertex",
                "shape_fragment",
                format,
                crate::gpu::Blend::KeepAlphaScaleRgb,
            )?,
        })
    }
}

/// An atlas plus the texture holding its pixels, and whether that texture has been
/// zeroed yet.
pub struct AtlasHandle {
    pub atlas: SharedAtlas,
    pub texture: Texture,
    /// The colour page behind this atlas, opened by whichever terminal first draws an
    /// emoji (`R9k-01`).
    ///
    /// Shared for exactly the reason `texture` is: one `Atlas` means one set of packed
    /// coordinates, so two tabs at the same size must read the same page or the second
    /// one's emoji would sample slots the first one packed.
    colour: Rc<RefCell<Option<Texture>>>,
    /// Set until some renderer has cleared the texture once.
    ///
    /// Shared, not per-renderer: with one texture behind several terminals, a second
    /// tab clearing "its" atlas on first paint would wipe the first tab's glyphs.
    needs_clear: Rc<Cell<bool>>,
}

impl AtlasHandle {
    /// Claims the one-time clear. True for exactly one caller per texture.
    pub fn take_clear(&self) -> bool {
        self.needs_clear.replace(false)
    }

    /// Marks the texture stale again, after the atlas was repacked.
    pub fn mark_needs_clear(&self) {
        self.needs_clear.set(true);
    }

    /// The colour page, if one has been opened. `None` costs nothing and is the state
    /// every session that draws no emoji stays in.
    pub fn colour(&self) -> Option<Texture> {
        self.colour.borrow().clone()
    }

    /// Opens the colour page if it is not open yet, and hands it back.
    ///
    /// Called from the frame path only when the atlas actually has colour pixels to
    /// upload, which is what keeps the allocation lazy at the GPU layer too.
    pub fn colour_or_open(&self, gpu: &Gpu, size: u32) -> Option<Texture> {
        let mut slot = self.colour.borrow_mut();
        if slot.is_none() {
            *slot = crate::text::make_colour_texture(gpu, size).ok();
        }
        slot.clone()
    }
}

impl Clone for AtlasHandle {
    fn clone(&self) -> Self {
        Self {
            atlas: Rc::clone(&self.atlas),
            texture: self.texture.clone(),
            needs_clear: Rc::clone(&self.needs_clear),
            colour: Rc::clone(&self.colour),
        }
    }
}

/// Requested family, font size, line height and backing scale — numeric values as exact bits.
///
/// **The family joined the key when `font.family` shipped** (`R9b-05`), and the comment
/// that stood here predicted it: while `FontSet` resolved the family from one fixed chain
/// it was a function of nothing and keying on it would have been noise. It is now the
/// user's, so leaving it out would hand a terminal that just changed family the cached
/// atlas of the old one — a setting that silently does nothing, and no test of
/// `FontSet::preferred` could see it.
///
/// The **requested** name, not the resolved one: the resolved one is not known until a
/// `FontSet` has been built, and building one on the cache's hot path to decide whether to
/// use the cache is the wrong way round. The cost of that choice is two entries when two
/// spellings resolve to one face — 16 MB, only for a user who has typed both — and the
/// reclaim sweep below takes the one no terminal still holds.
#[derive(Clone, PartialEq, Eq, Hash)]
struct AtlasKey {
    family: String,
    size: u64,
    scale: u64,
    line_height: u64,
}

impl AtlasKey {
    fn new(family: &str, size: f64, scale: f64, line_height: f64) -> Self {
        Self {
            family: family.trim().to_string(),
            size: size.to_bits(),
            scale: scale.to_bits(),
            line_height: line_height.to_bits(),
        }
    }

    fn same_face_request(&self, other: &Self) -> bool {
        self.family == other.family && self.size == other.size && self.scale == other.scale
    }
}

pub struct GpuContext {
    pub gpu: Gpu,
    pub pipelines: Pipelines,
    pub format: MTLPixelFormat,
    /// One set of material noise tiles for the whole process — the same sharing
    /// the glyph atlas gets, and for the same reason: a second tab must cost its buffers
    /// and nothing else. 620 KiB, once.
    pub tiles: crate::substrate::MaterialTiles,
    atlases: RefCell<Vec<(AtlasKey, AtlasHandle)>>,
}

impl GpuContext {
    pub fn new(format: MTLPixelFormat) -> Result<Rc<Self>, GpuError> {
        let gpu = Gpu::new()?;
        let pipelines = Pipelines::new(&gpu, format)?;
        let tiles = crate::substrate::MaterialTiles::new(&gpu)?;
        Ok(Rc::new(Self {
            gpu,
            pipelines,
            format,
            tiles,
            atlases: RefCell::new(Vec::new()),
        }))
    }

    /// The Ghostty-density atlas for a family, font size and backing scale. Runtime
    /// terminals use [`Self::atlas_with_line_height`]; this convenience keeps tests and
    /// callers that explicitly want `1.0` concise.
    ///
    /// Two tabs at the same size on the same display share one 16 MB texture and one
    /// `FontSet`. A tab dragged to a display with a different backing scale gets its
    /// own, because the rasterization differs — that is the whole reason scale is in
    /// the key rather than assumed.
    ///
    /// `family` is the user's `font.family` verbatim, `""` for "no preference". It is
    /// resolved through [`FontSet::preferred`], so a name this machine does not have opens
    /// the design chain instead of failing — the fallback is here rather than in the
    /// caller, and every caller therefore has it.
    ///
    /// Opening a *new* combination first reclaims the atlases no terminal holds any
    /// more, so walking the font size up and down, or dragging a window across displays,
    /// cannot leave a 16 MB texture behind for each combination it passed through.
    pub fn atlas(&self, family: &str, size: f64, scale: f64) -> Result<AtlasHandle, RendererError> {
        self.atlas_with_line_height(family, size, scale, 1.0)
    }

    pub fn atlas_with_line_height(
        &self,
        family: &str,
        size: f64,
        scale: f64,
        line_height: f64,
    ) -> Result<AtlasHandle, RendererError> {
        let line_height = mt_core::settings::normalize_line_height(line_height);
        let key = AtlasKey::new(family, size, scale, line_height);
        {
            let atlases = self.atlases.borrow();
            if let Some((_, handle)) = atlases.iter().find(|(existing, _)| *existing == key) {
                return Ok(handle.clone());
            }
            // Different 0.05 stops can round to the same physical row, especially at
            // 1x. The resulting baseline, decorations and raster bounds are identical,
            // so let new terminals share the existing 16 MB texture too. This scan runs
            // only after an exact-key miss and the cache normally contains one entry.
            if let Some((_, handle)) = atlases.iter().find(|(existing, handle)| {
                if !existing.same_face_request(&key) {
                    return false;
                }
                let atlas = handle.atlas.borrow();
                let font = atlas.font();
                (font.cell_height_for_line_height(line_height) - font.cell_height()).abs()
                    < f64::EPSILON
            }) {
                return Ok(handle.clone());
            }
        }

        // Cold path only, and never the entry just returned above: an atlas whose sole
        // remaining reference is this cache's own clone has no terminal left to draw it.
        self.atlases
            .borrow_mut()
            .retain(|(_, handle)| Rc::strong_count(&handle.atlas) > 1);

        let fonts = FontSet::preferred_with_line_height(Some(family), size, scale, line_height)?;
        let atlas = Atlas::new(fonts);
        let texture = crate::text::make_atlas_texture(&self.gpu, atlas.size())?;
        let handle = AtlasHandle {
            atlas: Rc::new(RefCell::new(atlas)),
            texture,
            needs_clear: Rc::new(Cell::new(true)),
            // No texture, and none until an emoji asks for one.
            colour: Rc::new(RefCell::new(None)),
        };
        self.atlases.borrow_mut().push((key, handle.clone()));
        Ok(handle)
    }

    /// How many distinct atlases are open. One per family, font size, physical row
    /// geometry and backing scale in use, never one per terminal.
    pub fn atlas_count(&self) -> usize {
        self.atlases.borrow().len()
    }

    /// Releases cache entries after a renderer has swapped away from its old atlas.
    /// Entries held by another renderer survive; an entry owned only by this cache is
    /// no longer useful and would otherwise retain its 16 MB Metal texture indefinitely.
    pub(crate) fn prune_unused_atlases(&self) {
        self.atlases
            .borrow_mut()
            .retain(|(_, handle)| Rc::strong_count(&handle.atlas) > 1);
    }

    /// Bytes of GPU texture the open atlases hold, coverage pages and colour pages
    /// together.
    ///
    /// Counts every cached entry, including one no terminal references any more: the
    /// texture is alive for as long as the cache holds the handle, so an entry waiting
    /// for the next cold-path sweep to reclaim it is resident memory and saying
    /// otherwise would under-report exactly the case worth seeing.
    #[must_use]
    pub fn atlas_bytes(&self) -> usize {
        self.atlases
            .borrow()
            .iter()
            .map(|(_, handle)| {
                let atlas = handle.atlas.borrow();
                // R8: one byte a texel, which is the whole reason the coverage atlas is
                // not RGBA.
                let coverage = (atlas.size() as usize).pow(2);
                let colour = if handle.colour().is_some() {
                    (atlas.colour_page_size() as usize).pow(2) * 4
                } else {
                    0
                };
                coverage + colour
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::DRAWABLE_FORMAT;

    fn context() -> Option<Rc<GpuContext>> {
        GpuContext::new(DRAWABLE_FORMAT).ok()
    }

    /// The point of the whole module: a second tab must not cost a second 16 MB
    /// texture, a second `FontSet`, or a second round of pipeline compiles.
    #[test]
    fn terminals_at_the_same_size_and_scale_share_one_atlas() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let first = ctx.atlas("", 15.0, 2.0).unwrap();
        let second = ctx.atlas("", 15.0, 2.0).unwrap();

        assert_eq!(ctx.atlas_count(), 1, "a second atlas was opened");
        assert!(
            Rc::ptr_eq(&first.atlas, &second.atlas),
            "the two terminals got different atlases"
        );
        assert!(
            std::ptr::eq(
                Retained::as_ptr(&first.texture).cast::<u8>(),
                Retained::as_ptr(&second.texture).cast::<u8>(),
            ),
            "the two terminals got different textures"
        );
    }

    #[test]
    fn a_different_backing_scale_gets_its_own_atlas() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let two_x = ctx.atlas("", 15.0, 2.0).unwrap();
        let one_x = ctx.atlas("", 15.0, 1.0).unwrap();
        assert_eq!(ctx.atlas_count(), 2);
        assert!(!Rc::ptr_eq(&two_x.atlas, &one_x.atlas));
    }

    #[test]
    fn a_different_font_size_gets_its_own_atlas() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        // Both handles stay bound: an unheld atlas is evicted by the next request, so
        // dropping the first one would be measuring eviction rather than keying.
        let _fifteen = ctx.atlas("", 15.0, 2.0).unwrap();
        let _thirteen = ctx.atlas("", 13.0, 2.0).unwrap();
        assert_eq!(ctx.atlas_count(), 2);
    }

    #[test]
    fn a_different_line_height_gets_its_own_atlas() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let dense = ctx.atlas_with_line_height("", 14.0, 2.0, 1.0).unwrap();
        let roomy = ctx.atlas_with_line_height("", 14.0, 2.0, 1.2).unwrap();
        assert_eq!(ctx.atlas_count(), 2);
        assert!(!Rc::ptr_eq(&dense.atlas, &roomy.atlas));
        assert!(
            roomy.atlas.borrow().font().cell_height() > dense.atlas.borrow().font().cell_height()
        );
    }

    #[test]
    fn equivalent_line_height_floats_share_one_atlas() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let exact = ctx.atlas_with_line_height("", 14.0, 2.0, 1.2).unwrap();
        let noisy = ctx
            .atlas_with_line_height("", 14.0, 2.0, 1.200_000_000_000_000_2)
            .unwrap();
        assert!(Rc::ptr_eq(&exact.atlas, &noisy.atlas));
    }

    #[test]
    fn pixel_equivalent_line_height_stops_share_one_atlas() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let probe = ctx.atlas_with_line_height("", 10.0, 1.0, 1.0).unwrap();
        let stops: Vec<f64> = (0..=8).map(|index| 1.0 + f64::from(index) * 0.05).collect();
        let pair = {
            let atlas = probe.atlas.borrow();
            let font = atlas.font();
            stops.iter().enumerate().find_map(|(index, &left)| {
                stops[index + 1..].iter().copied().find_map(|right| {
                    (font.cell_height_for_line_height(left)
                        == font.cell_height_for_line_height(right))
                    .then_some((left, right))
                })
            })
        }
        .expect("nine 0.05 stops over this 10 pt row must contain a rounded duplicate");
        drop(probe);

        let first = ctx.atlas_with_line_height("", 10.0, 1.0, pair.0).unwrap();
        let independently_opened =
            FontSet::preferred_with_line_height(Some(""), 10.0, 1.0, pair.1).unwrap();
        {
            let first_atlas = first.atlas.borrow();
            let cached = first_atlas.font();
            let expected = independently_opened.primary();
            assert_eq!(cached.cell_height(), expected.cell_height());
            assert_eq!(cached.baseline(), expected.baseline());
            assert_eq!(cached.underline_offset(), expected.underline_offset());
            assert_eq!(cached.strike_offset(), expected.strike_offset());
        }
        let second = ctx.atlas_with_line_height("", 10.0, 1.0, pair.1).unwrap();
        assert!(Rc::ptr_eq(&first.atlas, &second.atlas));
        assert_eq!(ctx.atlas_count(), 1);
    }

    /// With one texture behind several terminals, a second tab clearing "its" atlas on
    /// first paint would wipe the glyphs the first tab had already uploaded.
    #[test]
    fn only_one_terminal_clears_a_shared_texture() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let first = ctx.atlas("", 15.0, 2.0).unwrap();
        let second = ctx.atlas("", 15.0, 2.0).unwrap();

        assert!(first.take_clear(), "the first terminal must clear it");
        assert!(!second.take_clear(), "the second must not clear it again");

        // A repack invalidates the texture for everyone.
        second.mark_needs_clear();
        assert!(first.take_clear());
    }

    /// A repack renumbers every entry. The terminal that triggered it knows to re-upload
    /// its glyph table; the *other* terminals holding the same atlas have to find out
    /// somehow, and the generation is how.
    #[test]
    fn a_repack_is_visible_to_every_terminal_sharing_the_atlas() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let first = ctx.atlas("", 15.0, 2.0).unwrap();
        let second = ctx.atlas("", 15.0, 2.0).unwrap();

        let before = second.atlas.borrow().generation();
        first.atlas.borrow_mut().reset();

        assert_eq!(
            second.atlas.borrow().generation(),
            before + 1,
            "the second terminal cannot tell its glyph indices were voided"
        );
    }

    /// `Renderer::resize` looks an atlas up again by the size it reads back out of the
    /// font. If that round trip is not bit-exact, every backing-scale change opens a new
    /// 16 MB atlas that is never reused — silently.
    #[test]
    fn a_font_size_survives_the_round_trip_through_the_font_it_opened() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let size = crate::renderer::configured_font_size();
        let first = ctx.atlas("", size, 2.0).unwrap();
        let reported = first.atlas.borrow().font().size();
        let again = ctx.atlas("", reported, 2.0).unwrap();

        assert_eq!(ctx.atlas_count(), 1, "the size did not key back to itself");
        assert!(Rc::ptr_eq(&first.atlas, &again.atlas));
    }

    /// Every size the user has ever tried, and every backing scale a window has ever been
    /// dragged across, used to hold its 16 MB texture for the life of the process. Once
    /// no terminal draws from an atlas any more, the next new combination reclaims it.
    #[test]
    fn an_atlas_with_no_live_renderer_is_evicted_on_the_next_request() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        {
            let _handle = ctx.atlas("", 14.0, 2.0).unwrap();
            assert_eq!(ctx.atlas_count(), 1);
        } // dropped: nothing anywhere still holds this size and scale

        let _other = ctx.atlas("", 16.0, 2.0).unwrap();
        assert_eq!(
            ctx.atlas_count(),
            1,
            "the (14.0, 2.0) atlas must have been evicted, only (16.0, 2.0) remains"
        );
    }

    #[test]
    fn a_renderer_swap_can_release_its_old_atlas_immediately() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let old = ctx.atlas("", 14.0, 2.0).unwrap();
        let new = ctx.atlas("", 16.0, 2.0).unwrap();
        assert_eq!(ctx.atlas_count(), 2);

        drop(old);
        ctx.prune_unused_atlases();
        assert_eq!(ctx.atlas_count(), 1);
        let again = ctx.atlas("", 16.0, 2.0).unwrap();
        assert!(Rc::ptr_eq(&new.atlas, &again.atlas));
    }

    /// The other half of eviction, and the more important one: an atlas a terminal is
    /// still drawing from must survive. Only an entry this cache alone holds may go.
    #[test]
    fn an_atlas_still_held_by_a_live_renderer_is_never_evicted() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let held = ctx.atlas("", 14.0, 2.0).unwrap();
        let _other = ctx.atlas("", 16.0, 2.0).unwrap();

        assert_eq!(
            ctx.atlas_count(),
            2,
            "the still-held (14.0, 2.0) atlas must survive a sweep"
        );
        drop(held);
    }

    /// Why the sweep counts `atlas` and not the private `needs_clear`: cloning a whole
    /// `AtlasHandle` bumps both in lockstep, but a bare `Rc::clone(&handle.atlas)` — the
    /// idiom `Renderer` uses to borrow the atlas without borrowing `self` twice — bumps
    /// only `atlas`. Its count is therefore always the superset, so retaining on it errs
    /// toward keeping an entry rather than freeing one still in use. No bare clone
    /// outlives its handle in the tree today; this keeps the safer field wired in.
    #[test]
    fn a_bare_shared_atlas_clone_outliving_its_handle_still_blocks_eviction() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let shared: SharedAtlas = {
            let handle = ctx.atlas("", 14.0, 2.0).unwrap();
            Rc::clone(&handle.atlas)
        }; // the handle is gone; only the inner Rc survives

        let _other = ctx.atlas("", 16.0, 2.0).unwrap();
        assert_eq!(
            ctx.atlas_count(),
            2,
            "an atlas still reachable through a SharedAtlas clone was evicted"
        );
        drop(shared);
    }

    /// Regression guard for the sharing invariant: two tabs at one size still get one
    /// atlas, including across a sweep that evicted an unrelated entry in between.
    #[test]
    fn two_tabs_at_the_same_size_and_scale_still_share_one_atlas_after_eviction_lands() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let a = ctx.atlas("", 14.0, 2.0).unwrap();
        drop(ctx.atlas("", 12.0, 1.0).unwrap()); // an entry the next sweep will take
        let _b = ctx.atlas("", 16.0, 2.0).unwrap(); // a new key, so the sweep runs here
        let c = ctx.atlas("", 14.0, 2.0).unwrap();

        assert!(
            Rc::ptr_eq(&a.atlas, &c.atlas),
            "the sweep broke same-key sharing"
        );
        assert_eq!(
            ctx.atlas_count(),
            2,
            "only the unheld (12.0, 1.0) atlas should have gone"
        );
    }
}
