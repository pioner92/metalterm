//! Pass 0 — the window substrate.
//!
//! One full-screen triangle written straight into the drawable before anything else.
//! Not a separate render target: the design is explicit that compositing an offscreen would
//! spend the whole background budget on bandwidth.
//!
//! **What this costs, per frame.** One draw call, three vertices, no vertex buffer.
//! Zero bytes uploaded — the uniform block travels through `setFragmentBytes`, an inline
//! argument, never a `MTLBuffer`. Zero allocations in [`Substrate::uniforms`]. Nine
//! texture bindings, all `Retained` clones of one shared set owned by
//! [`GpuContext`](crate::context), so a second tab costs no texture memory at all.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLDevice, MTLOrigin, MTLPixelFormat, MTLPrimitiveType, MTLRegion, MTLRenderCommandEncoder,
    MTLRenderPipelineState, MTLResource, MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor,
    MTLTextureUsage,
};

use mt_core::Theme;
use mt_core::material::{self, Material};

use crate::gpu::{Gpu, GpuError};
use crate::tiles;

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;
type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;

/// Byte-identical to `SubstrateUniforms` in `shaders/substrate.metal`. The layout test
/// in `tests/substrate.rs` is what keeps the two in step.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SubstrateUniforms {
    pub size_pt: [f32; 2],
    pub scale: f32,
    pub material: u32,

    pub gm: f32,
    pub sh: f32,
    pub material_scale: f32,
    pub dither_phase: f32,

    pub base0: [f32; 4],
    pub base1: [f32; 4],
    pub base2: [f32; 4],
    pub accent: [f32; 4],

    pub geometry: [f32; 4],
    pub ao: [f32; 4],
    pub ao_stop: [f32; 2],
    pub mid_stop: f32,
    pub glow_gain: f32,

    pub glow_centre_pt: [f32; 2],
    pub ceramic_azimuth: f32,
    pub ceramic_bounce: f32,

    pub carbon_tilt: f32,
    pub softbox_gain: f32,
    pub glass_parallax: [f32; 2],

    /// §4/§8.3's chrome bands, in points: titlebar height, dock hairline y, status bar
    /// top, hairline thickness.
    pub chrome_bands: [f32; 4],

    /// `window.opacity`, 0.60–1.00. Multiplied into the fragment's body return so the
    /// material palettes read the same setting the classic palettes do (`R9h-02`).
    ///
    /// **Premultiplied**, exactly as `Renderer::clear_color_rgba` premultiplies the flat
    /// path's clear: the substrate pipeline is built with blending off (`context.rs`), so
    /// what this fragment writes is what the compositor receives, and a `CAMetalLayer`
    /// composites premultiplied.
    pub window_alpha: f32,
    /// Alpha for the titlebar/header and status bands. This is either `window_alpha` or
    /// one, selected on the CPU by `window.transparent_bars`; the shader already has the
    /// band geometry needed to apply it without another pass.
    pub bars_alpha: f32,
    /// MSL rounds this struct up to the 16-byte alignment its `float4` members give it;
    /// Rust's alignment is 4. Keeping the explicit tail makes both sides 208 bytes.
    pub _pad: [f32; 2],
}

/// Where §4's chrome bands sit this frame, in **points**.
///
/// A band that is not drawn — the status bar on the alternate screen, the dock hairline
/// when the dock is not the input surface — is pushed off the bottom of the window
/// rather than flagged, so the shader stays branch-per-band with no extra uniform.
#[derive(Debug, Clone, Copy)]
pub struct ChromeBands {
    pub titlebar_height: f32,
    pub dock_rule_y: f32,
    pub status_top: f32,
    pub hairline: f32,
}

impl ChromeBands {
    /// Nothing drawn: every band off the bottom edge.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            titlebar_height: 0.0,
            dock_rule_y: f32::MAX,
            status_top: f32::MAX,
            hairline: 0.0,
        }
    }
}

/// The seventeen baked tiles as GPU textures. One set per process.
#[derive(Clone)]
pub struct MaterialTiles {
    textures: [Texture; 17],
}

impl MaterialTiles {
    /// Creates and fills the textures. Runs once, at `GpuContext::new`.
    ///
    /// Shared storage and `replaceRegion` rather than private storage and a blit: 2.63 MiB
    /// that is written once and never again does not justify a staging buffer and a
    /// blit encoder, and on unified memory the copy would cost more than the residency.
    ///
    /// All tiles are allocated once per process, whatever the current material, so a
    /// theme switch never stalls on an upload. Forged Carbon v2 keeps only the three
    /// authored fields required by its performance profile; the superseded marble and
    /// optional fleck never enter this set.
    ///
    /// Per *window* this is unchanged: the set is a `Retained` clone of one owned by
    /// `GpuContext`, so a second tab and a second window cost no texture memory at all.
    pub fn new(gpu: &Gpu) -> Result<Self, GpuError> {
        let mut made: Vec<Texture> = Vec::with_capacity(tiles::LAYOUT.len());
        for (index, entry) in tiles::LAYOUT.iter().enumerate() {
            // Two channels because §3.2's alpha is its own noise field; four would
            // double the residency to carry two bytes of nothing.
            let format = if entry.channels == 2 {
                MTLPixelFormat::RG8Unorm
            } else {
                MTLPixelFormat::R8Unorm
            };
            let desc = unsafe {
                MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                    format,
                    entry.width as usize,
                    entry.height as usize,
                    false,
                )
            };
            desc.setStorageMode(MTLStorageMode::Shared);
            desc.setUsage(MTLTextureUsage::ShaderRead);
            let texture =
                gpu.device
                    .newTextureWithDescriptor(&desc)
                    .ok_or(GpuError::PipelineCreate(
                        "material tile",
                        "texture allocation failed".into(),
                    ))?;
            texture.setLabel(Some(&NSString::from_str(&format!("mt.tile.{index}"))));

            let bytes = tiles::slice(index);
            let region = MTLRegion {
                origin: MTLOrigin { x: 0, y: 0, z: 0 },
                size: MTLSize {
                    width: entry.width as usize,
                    height: entry.height as usize,
                    depth: 1,
                },
            };
            unsafe {
                texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                    region,
                    0,
                    std::ptr::NonNull::new(bytes.as_ptr().cast_mut().cast()).unwrap(),
                    entry.width as usize * entry.channels as usize,
                );
            }
            made.push(texture);
        }
        let textures: [Texture; 17] = made.try_into().map_err(|_| {
            GpuError::PipelineCreate("material tiles", "the layout is not 17 tiles".into())
        })?;
        Ok(Self { textures })
    }

    fn bind(&self, enc: &ProtocolObject<dyn MTLRenderCommandEncoder>) {
        for (index, texture) in self.textures.iter().enumerate() {
            unsafe { enc.setFragmentTexture_atIndex(Some(texture), index) };
        }
    }

    /// The dither tile alone, for callers outside the materials pass — the shape
    /// pipeline's `ANIM_SOFT_SHADOW` path is the one other consumer §2.6's trick has.
    /// The other sixteen tiles stay behind [`Self::bind`], private to this pass.
    pub fn blue_noise(&self) -> &Texture {
        &self.textures[tiles::BLUE_NOISE]
    }
}

/// Per-material static state.
///
/// Holds no material of its own: which surface is drawn is a property of the active
/// palette, and [`uniforms`](Self::uniforms) takes it as an argument. That is what makes
/// switching to a flat theme genuinely free rather than "a material that happens to be
/// off".
///
/// **There is no reactivity here, by decision.** The design specifies five
/// reactive channels — the glow following the prompt row, the softbox azimuth and Carbon's
/// tilt under the pointer, Ceramic's bounce under the agent, Smoked Glass's parallax under
/// the window, and the focus dim. Every one of them is authored to sit *below the threshold
/// of conscious motion* (§5.4's own words), and measured on screen they land at 1–2 of 255
/// on a surface whose entire range is 19 — §13 says the reference tiles are only legible
/// "brightness-lifted ≈ 5×". They were removed rather than kept: each one cost a per-frame
/// spring, an event subscription, and — through `animating()` — the right to wake the frame
/// loop, which is the expensive part. What is left is a still surface, which is what §8.4
/// already asks fibre and grain to be: they "never move, at all, for any reason".
///
/// The glow itself stays. It is slot 7 of §8.1's layer stack, part of what the material
/// *looks like*, and it now sits at the authored `(0.14 W, 0.96 H)` the reference renders
/// it at rather than tracking anything.
pub struct Substrate {
    gm: f32,
    sh: f32,
    /// 16-step golden-ratio sequence for §2.6's per-frame dither offset. The one thing on
    /// this type that still changes between frames, and it is not motion — it is what stops
    /// a still gradient banding on 8-bit.
    dither_step: u32,
}

impl Default for Substrate {
    fn default() -> Self {
        Self::new()
    }
}

impl Substrate {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            gm: 1.0,
            sh: 1.0,
            dither_step: 0,
        }
    }

    /// Both gains together: clamping one against a stale copy of the other is how a
    /// slider drag silently resets its neighbour.
    pub const fn set_gains(&mut self, gm: f32, sh: f32) {
        self.gm = gm.clamp(0.3, 1.8);
        self.sh = sh.clamp(0.0, 1.6);
    }

    #[must_use]
    pub const fn gains(&self) -> (f32, f32) {
        (self.gm, self.sh)
    }

    /// Walks §2.6's dither phase. Never disabled, at any `gm`: it is why Ceramic's softbox
    /// does not band on an 8-bit panel.
    ///
    /// Takes no frame time and returns nothing, because there is nothing here to integrate
    /// any more — and it must never report "still animating", which is what used to let the
    /// substrate hold the frame loop open (§11: idle frames are skipped entirely).
    pub const fn advance(&mut self) {
        self.dither_step = (self.dither_step + 1) % 16;
    }

    /// Builds the frame's uniform block. Allocation-free by construction — every field
    /// is a copy out of `self` or a small arithmetic expression.
    #[must_use]
    pub fn uniforms(
        &self,
        material: Material,
        size_pt: [f32; 2],
        scale: f32,
        theme: &Theme,
        bands: ChromeBands,
        alpha: (f32, f32),
    ) -> SubstrateUniforms {
        // The stops as authored. `theme.bg` is the middle one by construction — the
        // palette and the material are two halves of the same theme — so there is
        // nothing to transplant; see `mt_core::material` on §9.
        let stops = material::stops_f32(material.base_stops());
        let geometry = material.base_geometry();
        let ao = material.ao();
        // §9: on a high-chroma palette the 5.5 % peak reads as a colour cast rather than
        // a light, so clamp the glow there.
        let cast_guard = if material::chroma_of(theme.accent) > 0.16 {
            4.5 / 5.5
        } else {
            1.0
        };
        // 16-step golden-ratio sequence (§2.6). Parenthesised because the fractional part
        // is taken first and then scaled to the tile; the other reading is a much larger
        // offset.
        let dither_phase = ((self.dither_step as f32 * 0.618_034) % 1.0) * 64.0;

        SubstrateUniforms {
            size_pt,
            scale,
            material: material as u32,
            gm: self.gm,
            sh: self.sh,
            // §2.4: an internal debug uniform only, never a user setting. 0.65 is the
            // value for diffing a build screenshot against the 800 pt reference tiles.
            material_scale: 1.0,
            dither_phase,
            base0: stops[0],
            base1: stops[1],
            base2: stops[2],
            accent: unpack(theme.accent),
            geometry: [geometry[0], geometry[1], geometry[2], geometry[3]],
            ao: [ao[0], ao[1], ao[2], ao[3]],
            ao_stop: [ao[4], ao[5]],
            mid_stop: geometry[4],
            // Every reactive channel at its authored rest value — see the note on this
            // struct for why none of them is a channel any more. The shader is untouched
            // and still reads all five; they simply never change.
            glow_gain: cast_guard,
            // §8.1's own anchor, and the position `Metalterm Materials.dc.html` renders
            // the reference at: 14 % across, 96 % down. `material::preview` uses the same
            // pair, so the settings card and the window agree.
            glow_centre_pt: [0.14 * size_pt[0], 0.96 * size_pt[1]],
            ceramic_azimuth: 112.0,
            ceramic_bounce: 1.0,
            carbon_tilt: 0.0,
            softbox_gain: 1.0,
            glass_parallax: [0.0, 0.0],
            chrome_bands: [
                bands.titlebar_height,
                bands.dock_rule_y,
                bands.status_top,
                bands.hairline,
            ],
            window_alpha: alpha.0,
            bars_alpha: alpha.1,
            _pad: [0.0; 2],
        }
    }

    /// One draw. `setFragmentBytes` rather than a buffer, so this uploads nothing.
    pub fn encode(
        enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        pipeline: &Pipeline,
        tiles: &MaterialTiles,
        uniforms: &SubstrateUniforms,
    ) -> u32 {
        enc.setRenderPipelineState(pipeline);
        unsafe {
            enc.setFragmentBytes_length_atIndex(
                std::ptr::NonNull::from(uniforms).cast(),
                size_of::<SubstrateUniforms>(),
                0,
            );
        }
        tiles.bind(enc);
        unsafe {
            enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
        }
        1
    }
}

fn unpack(rgba: u32) -> [f32; 4] {
    [
        ((rgba >> 24) & 0xff) as f32 / 255.0,
        ((rgba >> 16) & 0xff) as f32 / 255.0,
        ((rgba >> 8) & 0xff) as f32 / 255.0,
        1.0,
    ]
}

/// The design's chrome tints, as a test.
///
/// The tints themselves live in `substrate.metal`'s `chromeOver`, not here. The blend
/// unit composites in **linear** light and these alphas were authored in sRGB, so the
/// only place they mean what the handoff says is inside pass 0's own fragment, before
/// the linearise. What stays on this side is the arithmetic, so the published composites
/// can be checked without a GPU.
#[cfg(test)]
mod chrome_tests {
    use mt_core::Material;

    /// sRGB source-over, which is what `chromeOver` does.
    fn over(base: u32, tint: u32, alpha: f64) -> u32 {
        let mut out = 0u32;
        for shift in [16u32, 8, 0] {
            let b = f64::from((base >> shift) & 0xff);
            let s = f64::from((tint >> shift) & 0xff);
            out = (out << 8) | ((b + (s - b) * alpha).round() as u32).min(255);
        }
        out
    }

    /// §8.3's published composites, per material, over §8.2's substrate at the same row.
    ///
    /// This is the check that pins the divider bug: the same arithmetic run in linear
    /// light gives `#434347` for the Ceramic dock hairline instead of `#1d1d20`, which
    /// is the design's "mid-grey" divider exactly.
    #[test]
    fn the_chrome_alphas_composite_to_the_published_values() {
        // (material, titlebar substrate, dock substrate, status substrate)
        let substrate: [(Material, u32, u32, u32); 4] = [
            (Material::AnodisedObsidian, 0x121114, 0x09090b, 0x080709),
            (Material::DarkCeramic, 0x181921, 0x111114, 0x111113),
            (Material::CarbonSurface, 0x131418, 0x0b0b0f, 0x0a0a0d),
            (Material::SmokedGlass, 0x111319, 0x090b0e, 0x090a0d),
        ];
        // (titlebar fill, titlebar hairline, dock hairline, status fill)
        let want: [(u32, u32, u32, u32); 4] = [
            (0x18171a, 0x1e1d21, 0x161517, 0x070608),
            (0x1e1f26, 0x24252c, 0x1d1d20, 0x0e0e10),
            (0x191a1e, 0x202125, 0x17171b, 0x08080b),
            (0x17191e, 0x1e2025, 0x16171a, 0x08090b),
        ];
        for (index, (material, titlebar, dock, status)) in substrate.into_iter().enumerate() {
            let (w_fill, w_rule, w_dock, w_status) = want[index];
            for (label, got, expected) in [
                (
                    "titlebar fill 2.5 %",
                    over(titlebar, 0x00ff_ffff, 0.025),
                    w_fill,
                ),
                (
                    "titlebar hairline 5.5 %",
                    over(titlebar, 0x00ff_ffff, 0.055),
                    w_rule,
                ),
                ("dock hairline 5 %", over(dock, 0x00ff_ffff, 0.05), w_dock),
                ("status fill black 16 %", over(status, 0, 0.16), w_status),
            ] {
                for shift in [16u32, 8, 0] {
                    let (x, y) = ((got >> shift) & 0xff, (expected >> shift) & 0xff);
                    assert!(
                        x.abs_diff(y) <= 1,
                        "{material:?} {label}: #{got:06x} vs §8.3's #{expected:06x}"
                    );
                }
            }
        }
    }

    /// One `light ? x : y` alpha, **read out of `substrate.metal` itself**.
    ///
    /// The test below used to hold its own copy of these five numbers, which made it
    /// unable to fail: editing `aTitle` in the shader from `0.032` to `0.05` — a visible
    /// regression on all four light materials — left the assertions comparing the test's
    /// literals against the test's literals. The sibling test above escapes that by
    /// checking §8.3's *published* composite bytes, an oracle outside the code; §4
    /// publishes alphas rather than composites, so the oracle for this half has to be the
    /// shader, and reading it is what makes the shader the one place they are written.
    ///
    /// Whitespace-normalised because the declarations are column-aligned, and the
    /// alignment is not something a test should be able to break.
    fn shader_alphas(name: &str) -> (f64, f64) {
        const SOURCE: &str = include_str!("../../../shaders/substrate.metal");
        let want = format!("float {name} = light ? ");
        let line = SOURCE
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .find(|l| l.starts_with(&want))
            .unwrap_or_else(|| panic!("`{name}` is no longer a `light ? … : …` alpha"));
        let tail = &line[want.len()..];
        let (light, rest) = tail.split_once(':').expect("no `:` in the ternary");
        let dark = rest
            .split(';')
            .next()
            .expect("no `;` closing the declaration");
        (
            light
                .trim()
                .parse()
                .expect("the light alpha does not parse"),
            dark.trim().parse().expect("the dark alpha does not parse"),
        )
    }

    /// `MATERIALS_LIGHT.md` §4's chrome, which is not §8.3's with the signs flipped.
    ///
    /// The alphas differ (`3.2 / 9 / 8 / 4.5 %` against `2.5 / 5.5 / 5 / 16 %`) and so
    /// does the *tint*: every light chrome surface is black, including the two that are
    /// white on dark. §4's reason is the floor rule — a chrome surface lifted past
    /// `mix(#fff 12 %, bg)` "stops reading as a surface and starts reading as a hole" —
    /// and paper leaves nowhere above it to go.
    ///
    /// Every number here comes back out of the shader through [`shader_alphas`], so this
    /// fails when the shader moves rather than when the test does.
    #[test]
    fn the_light_chrome_alphas_land_where_section_4_puts_them() {
        // §4's table, against what `chromeOver` will actually composite. The dark column
        // rides along because the same five declarations carry it, and §8.3's own row is
        // the sibling test above.
        for (name, light, dark) in [
            ("aTitle", 0.032, 0.025),
            ("aRule", 0.090, 0.055),
            ("aDock", 0.080, 0.050),
            ("aStat", 0.045, 0.160),
            ("aStatR", 0.090, 0.055),
        ] {
            assert_eq!(
                shader_alphas(name),
                (light, dark),
                "`{name}` in substrate.metal is not §4's alpha"
            );
        }
        // The sign. Two of these are white on dark and all five are black on light, and a
        // build that flipped it would light the chrome from inside the paper.
        const SOURCE: &str = include_str!("../../../shaders/substrate.metal");
        assert!(
            SOURCE.contains("light ? float3(0.0) : float3(1.0)"),
            "the light chrome tint is no longer black"
        );

        let (titlebar_a, _) = shader_alphas("aTitle");
        let (rule_a, _) = shader_alphas("aRule");
        let (dock_a, _) = shader_alphas("aDock");
        let (stat_a, _) = shader_alphas("aStat");
        for material in Material::ALL.into_iter().filter(|m| m.is_light()) {
            let body = material.base_stops()[1] >> 8;
            let titlebar = over(body, 0, titlebar_a);
            let status = over(body, 0, stat_a);
            let rule = over(body, 0, rule_a);
            let dock = over(body, 0, dock_a);

            let lum = |c: u32| (c >> 16) + ((c >> 8) & 0xff) + (c & 0xff);
            // Every band sits below the body, and in the order §4 stacks them: the
            // titlebar is the shallowest, the status bar next, and the hairlines that
            // close them are the darkest thing in the chrome.
            assert!(
                lum(titlebar) < lum(body),
                "{material:?} titlebar is not below its body"
            );
            assert!(
                lum(status) < lum(titlebar),
                "{material:?} status is not below its titlebar"
            );
            assert!(
                lum(dock) < lum(status),
                "{material:?} dock rule is not below the status fill"
            );
            assert!(
                lum(rule) < lum(dock),
                "{material:?} titlebar rule is not the darkest band"
            );

            // And none of them falls off the page: at 9 % the deepest hairline is still a
            // seam, not a border. 12 % of the body's own luminance is the budget.
            assert!(
                lum(rule) as f64 >= 0.86 * lum(body) as f64,
                "{material:?}'s hairline #{rule:06x} reads as a border on #{body:06x}"
            );
        }
        // Bone China, worked through, so a change to any alpha has to be deliberate.
        assert_eq!(over(0xf5f0e8, 0, titlebar_a), 0xede8e1);
        assert_eq!(over(0xf5f0e8, 0, stat_a), 0xeae5de);
        assert_eq!(over(0xf5f0e8, 0, rule_a), 0xdfdad3);
    }

    /// Why `chromeOver` exists at all, stated as a number.
    ///
    /// The same `white 5 %` blended by the hardware — linear light, because the drawable
    /// is `bgra8Unorm_sRGB` — lands four times brighter than the design's sRGB answer.
    /// If this assertion ever changes, the premise behind pass 0 owning the chrome has
    /// changed with it.
    #[test]
    fn a_linear_blend_of_the_same_alpha_is_four_times_too_bright() {
        let lin = |c: f64| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let v = lin(f64::from(0x11u32) / 255.0) * (1.0 - 0.05) + 0.05;
        let encoded = if v <= 0.003_130_8 {
            12.92 * v
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        assert_eq!((encoded * 255.0).round() as u32, 0x43);
        assert_eq!(over(0x111114, 0x00ff_ffff, 0.05) & 0xff, 0x20);
    }
}
