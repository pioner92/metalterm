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
//! | Six render pipelines | a compile apiece | process |
//! | Glyph atlas texture, 4096² R8 | **16 MB** | font size and backing scale |
//! | `FontSet`: four faces plus the system cascade | ~23 ms | font size and backing scale |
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
    pub bg: Pipeline,
    pub rule: Pipeline,
    pub gutter: Pipeline,
    pub glyph: Pipeline,
    pub cursor: Pipeline,
    pub decay: Pipeline,
    /// Element labels, keycaps and captions. Same atlas, explicit pen.
    pub ui_text: Pipeline,
    /// Rounded rects, strokes and gradients: the output-element kit's geometry.
    pub shape: Pipeline,
}

impl Pipelines {
    pub fn new(gpu: &Gpu, format: MTLPixelFormat) -> Result<Self, GpuError> {
        // Backgrounds blend over the clear; glyphs blend over the backgrounds. Both
        // premultiplied (RENDERER §5.5).
        Ok(Self {
            bg: gpu.pipeline("cell.bg", "cell_bg_vertex", "cell_bg_fragment", format, true)?,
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
            decay: gpu.pipeline(
                "decay",
                "decay_vertex",
                "decay_fragment",
                format,
                true,
            )?,
            ui_text: gpu.pipeline(
                "uitext",
                "ui_text_vertex",
                "ui_text_fragment",
                format,
                true,
            )?,
            shape: gpu.pipeline("shape", "shape_vertex", "shape_fragment", format, true)?,
        })
    }
}

/// An atlas plus the texture holding its pixels, and whether that texture has been
/// zeroed yet.
pub struct AtlasHandle {
    pub atlas: SharedAtlas,
    pub texture: Texture,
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
}

impl Clone for AtlasHandle {
    fn clone(&self) -> Self {
        Self {
            atlas: Rc::clone(&self.atlas),
            texture: self.texture.clone(),
            needs_clear: Rc::clone(&self.needs_clear),
        }
    }
}

/// Font size and backing scale, as exact bits.
///
/// The family is not part of the key because `FontSet` resolves it from one fixed
/// fallback chain, so it is a function of nothing. Give the user a font preference and
/// it belongs here.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct AtlasKey {
    size: u64,
    scale: u64,
}

impl AtlasKey {
    fn new(size: f64, scale: f64) -> Self {
        Self {
            size: size.to_bits(),
            scale: scale.to_bits(),
        }
    }
}

pub struct GpuContext {
    pub gpu: Gpu,
    pub pipelines: Pipelines,
    pub format: MTLPixelFormat,
    atlases: RefCell<Vec<(AtlasKey, AtlasHandle)>>,
}

impl GpuContext {
    pub fn new(format: MTLPixelFormat) -> Result<Rc<Self>, GpuError> {
        let gpu = Gpu::new()?;
        let pipelines = Pipelines::new(&gpu, format)?;
        Ok(Rc::new(Self {
            gpu,
            pipelines,
            format,
            atlases: RefCell::new(Vec::new()),
        }))
    }

    /// The atlas for a font size and backing scale, opening one if this is the first
    /// terminal to ask for that combination.
    ///
    /// Two tabs at the same size on the same display share one 16 MB texture and one
    /// `FontSet`. A tab dragged to a display with a different backing scale gets its
    /// own, because the rasterization differs — that is the whole reason scale is in
    /// the key rather than assumed.
    pub fn atlas(&self, size: f64, scale: f64) -> Result<AtlasHandle, RendererError> {
        let key = AtlasKey::new(size, scale);
        if let Some((_, handle)) = self
            .atlases
            .borrow()
            .iter()
            .find(|(existing, _)| *existing == key)
        {
            return Ok(handle.clone());
        }

        let fonts = FontSet::new(size, scale)?;
        let atlas = Atlas::new(fonts);
        let texture = crate::text::make_atlas_texture(&self.gpu, atlas.size())?;
        let handle = AtlasHandle {
            atlas: Rc::new(RefCell::new(atlas)),
            texture,
            needs_clear: Rc::new(Cell::new(true)),
        };
        self.atlases.borrow_mut().push((key, handle.clone()));
        Ok(handle)
    }

    /// How many distinct atlases are open. One per font size and backing scale in use,
    /// never one per terminal.
    pub fn atlas_count(&self) -> usize {
        self.atlases.borrow().len()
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
        let first = ctx.atlas(15.0, 2.0).unwrap();
        let second = ctx.atlas(15.0, 2.0).unwrap();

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
        let two_x = ctx.atlas(15.0, 2.0).unwrap();
        let one_x = ctx.atlas(15.0, 1.0).unwrap();
        assert_eq!(ctx.atlas_count(), 2);
        assert!(!Rc::ptr_eq(&two_x.atlas, &one_x.atlas));
    }

    #[test]
    fn a_different_font_size_gets_its_own_atlas() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        ctx.atlas(15.0, 2.0).unwrap();
        ctx.atlas(13.0, 2.0).unwrap();
        assert_eq!(ctx.atlas_count(), 2);
    }

    /// With one texture behind several terminals, a second tab clearing "its" atlas on
    /// first paint would wipe the glyphs the first tab had already uploaded.
    #[test]
    fn only_one_terminal_clears_a_shared_texture() {
        let Some(ctx) = context() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let first = ctx.atlas(15.0, 2.0).unwrap();
        let second = ctx.atlas(15.0, 2.0).unwrap();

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
        let first = ctx.atlas(15.0, 2.0).unwrap();
        let second = ctx.atlas(15.0, 2.0).unwrap();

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
        let first = ctx.atlas(size, 2.0).unwrap();
        let reported = first.atlas.borrow().font().size();
        let again = ctx.atlas(reported, 2.0).unwrap();

        assert_eq!(ctx.atlas_count(), 1, "the size did not key back to itself");
        assert!(Rc::ptr_eq(&first.atlas, &again.atlas));
    }
}
