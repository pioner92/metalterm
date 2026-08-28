//! The material's two knobs, and the design's frame-loop contract.

use mt_core::Material;
use mt_gpu::substrate::{ChromeBands, Substrate, SubstrateUniforms};

/// The uniform block goes through `setFragmentBytes` — an inline argument, never a
/// buffer — so its size is the whole of what the substrate costs per frame in bandwidth.
///
/// **The size alone is not the guard, and `R9h-02` is why.** MSL rounds this struct up to
/// the 16-byte alignment its `float4` members give it and Rust rounds it up to 4, so a
/// bare `f32` appended to the Rust side reads 196 there and 208 in the shader — every
/// field still lands where it did and nothing fails, the shader simply strides past the
/// end of the inline argument. The exact byte count and the two offsets below are what
/// catch that: `chrome_bands` pins the last field of the original block against a
/// mid-struct insertion, `window_alpha` pins the one appended after it.
#[test]
fn the_uniform_block_is_small_and_aligned() {
    assert_eq!(
        size_of::<SubstrateUniforms>() % 16,
        0,
        "float4 alignment: the MSL struct and this one must agree byte for byte"
    );
    assert_eq!(
        size_of::<SubstrateUniforms>(),
        208,
        "the MSL struct is 208 bytes; a Rust side that is not is reading different fields"
    );
    assert_eq!(
        std::mem::offset_of!(SubstrateUniforms, chrome_bands),
        176,
        "a field inserted before `chrome_bands` moves every band the shader draws"
    );
    assert_eq!(
        std::mem::offset_of!(SubstrateUniforms, window_alpha),
        192,
        "`windowAlpha` follows `chromeBands` in `substrate.metal`, at byte 192"
    );
    assert_eq!(
        std::mem::offset_of!(SubstrateUniforms, bars_alpha),
        196,
        "`barsAlpha` reuses the original tail padding at byte 196"
    );
    assert!(
        size_of::<SubstrateUniforms>() <= 256,
        "the substrate uniforms are {} bytes; §11 budgets one 256 B block",
        size_of::<SubstrateUniforms>()
    );
}

/// `R9h-02`: `window.opacity` reaches pass 0 on every material, and it is the only thing
/// in the block that the row moves.
///
/// The eight material palettes skip the clear entirely, so this field
/// is the *whole* of how the setting reaches the screen there — the flat palettes' route,
/// `Renderer::clear_color_rgba`, never runs. `1.00` has to survive unchanged or the
/// shipped default stops being byte-identical to the build before the row.
#[test]
fn the_opacity_row_reaches_pass_zero_on_every_material() {
    let theme = mt_core::default_theme();
    let s = Substrate::new();
    let size = [1240.0f32, 772.0];
    for material in Material::ALL {
        for alpha in [1.0f32, 0.7, 0.6] {
            let u = s.uniforms(
                material,
                size,
                2.0,
                &theme,
                ChromeBands::none(),
                (alpha, alpha),
            );
            assert_eq!(u.window_alpha, alpha, "{material:?} at {alpha}");
            assert_eq!(u.bars_alpha, alpha, "{material:?} at {alpha}");
        }
        // Nothing else in the block moves with it: the alpha is a return multiplier, not
        // a change of surface.
        let opaque = s.uniforms(material, size, 2.0, &theme, ChromeBands::none(), (1.0, 1.0));
        let sheer = s.uniforms(material, size, 2.0, &theme, ChromeBands::none(), (0.6, 0.6));
        assert_eq!(opaque.base0, sheer.base0, "{material:?}");
        assert_eq!(opaque.base1, sheer.base1, "{material:?}");
        assert_eq!(opaque.base2, sheer.base2, "{material:?}");
        assert_eq!(opaque.geometry, sheer.geometry, "{material:?}");
        assert_eq!(opaque.ao, sheer.ao, "{material:?}");
        assert_eq!(opaque.chrome_bands, sheer.chrome_bands, "{material:?}");
        assert_eq!(opaque.glow_gain, sheer.glow_gain, "{material:?}");
    }
}

/// Material chrome selects its own alpha in the existing pass-0 uniform block. The
/// surface inputs and band geometry remain byte-for-byte identical.
#[test]
fn material_bars_can_stay_opaque_over_a_translucent_body() {
    let theme = mt_core::default_theme();
    let material = Material::ALL[0];
    let substrate = Substrate::new();
    let bands = ChromeBands {
        titlebar_height: 34.0,
        dock_rule_y: 690.0,
        status_top: 710.0,
        hairline: 0.5,
    };
    let transparent = substrate.uniforms(material, [1240.0, 772.0], 2.0, &theme, bands, (0.6, 0.6));
    let opaque = substrate.uniforms(material, [1240.0, 772.0], 2.0, &theme, bands, (0.6, 1.0));
    assert_eq!(transparent.window_alpha, opaque.window_alpha);
    assert_eq!(transparent.chrome_bands, opaque.chrome_bands);
    assert_eq!(transparent.bars_alpha, 0.6);
    assert_eq!(opaque.bars_alpha, 1.0);
    assert_eq!(transparent.base0, opaque.base0);
    assert_eq!(transparent.base1, opaque.base1);
    assert_eq!(transparent.base2, opaque.base2);
}

/// §1: `gm` 0.3…1.8, `sh` 0…1.6. The clamp lives on the setter so a hand-edited config
/// cannot push a layer somewhere the design never looked at.
#[test]
fn the_gains_clamp_to_the_ranges_section_one_names() {
    let mut s = Substrate::new();
    s.set_gains(9.0, 9.0);
    assert_eq!(s.gains(), (1.8, 1.6), "over the top of both ranges");
    s.set_gains(-1.0, -1.0);
    assert_eq!(s.gains(), (0.3, 0.0), "under the bottom of both");
    // §1 is explicit that `sh = 0` is a legal, shippable window — the accessibility
    // escape hatch and the projector setting — so it must survive the clamp.
    s.set_gains(1.0, 0.0);
    assert_eq!(s.gains(), (1.0, 0.0));
}

/// Both gains reach the shader, on every material.
#[test]
fn the_gains_reach_the_uniform_block() {
    let mut s = Substrate::new();
    s.set_gains(0.55, 1.35);
    let theme = mt_core::default_theme();
    for material in Material::ALL {
        let u = s.uniforms(
            material,
            [1240.0, 772.0],
            2.0,
            &theme,
            ChromeBands::none(),
            (1.0, 1.0),
        );
        assert_eq!(u.gm, 0.55, "{material:?}");
        assert_eq!(u.sh, 1.35, "{material:?}");
        assert_eq!(u.material, material as u32);
    }
}

/// §11: idle frames are skipped entirely. The substrate is now **structurally** incapable
/// of preventing that — it holds no channel to integrate and reports no "still animating",
/// so nothing here can reach `note_activity`.
///
/// The regression this replaces is worth naming, because the old shape hid it for a whole
/// build: `Follow::settled` compared against an absolute `1e-4` while the glow centre was
/// measured in window points, where one `f32` step is already 6.1e-5. The follow stopped at
/// `707.99945` against a target of `708.0`, never reported settled, and held the frame loop
/// open forever on every material palette. A still surface cannot have that bug.
#[test]
fn a_surface_that_only_dithers_holds_nothing_open() {
    let theme = mt_core::default_theme();
    let mut s = Substrate::new();
    let size = [1240.0f32, 772.0];

    let first = s.uniforms(
        Material::AnodisedObsidian,
        size,
        2.0,
        &theme,
        ChromeBands::none(),
        (1.0, 1.0),
    );
    let mut phases = vec![first.dither_phase];
    for _ in 0..64 {
        s.advance();
        let u = s.uniforms(
            Material::AnodisedObsidian,
            size,
            2.0,
            &theme,
            ChromeBands::none(),
            (1.0, 1.0),
        );
        phases.push(u.dither_phase);
        // §2.6 is the only thing allowed to differ between two frames of a still window.
        assert_eq!(u.glow_centre_pt, first.glow_centre_pt, "the glow moved");
        assert_eq!(u.glow_gain, first.glow_gain, "the glow's gain moved");
        assert_eq!(u.softbox_gain, first.softbox_gain, "the softbox moved");
        assert_eq!(
            u.glass_parallax, first.glass_parallax,
            "the cover plane moved"
        );
        assert_eq!(
            u.ceramic_azimuth, first.ceramic_azimuth,
            "the azimuth moved"
        );
        assert_eq!(u.ceramic_bounce, first.ceramic_bounce, "the bounce moved");
        assert_eq!(u.carbon_tilt, first.carbon_tilt, "the sheets tilted");
    }
    // And the dither really does walk, or §2.6's whole purpose is gone.
    phases.sort_by(f32::total_cmp);
    phases.dedup();
    assert!(
        phases.len() >= 16,
        "§2.6's 16-step sequence produced {} distinct offsets",
        phases.len()
    );
}

/// Every channel §5.4–§8.4 once animated now ships at its authored rest value, on every
/// material. These are the numbers the reference renders, so a build that drifted from
/// them would be diffing against `Metalterm Materials.dc.html` and losing.
#[test]
fn the_former_reactive_channels_sit_at_their_authored_constants() {
    let theme = mt_core::default_theme();
    let s = Substrate::new();
    let size = [1240.0f32, 772.0];
    for material in Material::ALL {
        let u = s.uniforms(material, size, 2.0, &theme, ChromeBands::none(), (1.0, 1.0));
        // §8.1's anchor: 14 % across, 96 % down — the same pair `material::preview` uses,
        // so the settings card and the window agree.
        assert_eq!(
            u.glow_centre_pt,
            [0.14 * size[0], 0.96 * size[1]],
            "{material:?}"
        );
        assert_eq!(u.softbox_gain, 1.0, "{material:?}");
        assert_eq!(
            u.ceramic_azimuth, 112.0,
            "§5.1's authored angle, {material:?}"
        );
        assert_eq!(u.ceramic_bounce, 1.0, "{material:?}");
        assert_eq!(u.carbon_tilt, 0.0, "{material:?}");
        assert_eq!(u.glass_parallax, [0.0, 0.0], "{material:?}");
    }
}

/// §9's one surviving conditional: on a high-chroma accent the 5.5 % glow peak reads as a
/// colour cast rather than a light, so it is clamped to 4.5 %.
#[test]
fn a_high_chroma_accent_clamps_the_glow() {
    let s = Substrate::new();
    let size = [1240.0f32, 772.0];
    let mut theme = mt_core::default_theme();

    theme.accent = 0x8a8a_8aff; // near-neutral: nothing to cast
    let plain = s.uniforms(
        Material::AnodisedObsidian,
        size,
        2.0,
        &theme,
        ChromeBands::none(),
        (1.0, 1.0),
    );
    assert_eq!(plain.glow_gain, 1.0);

    theme.accent = 0xff00_00ff; // as saturated as sRGB goes
    let loud = s.uniforms(
        Material::AnodisedObsidian,
        size,
        2.0,
        &theme,
        ChromeBands::none(),
        (1.0, 1.0),
    );
    assert!(
        (loud.glow_gain - 4.5 / 5.5).abs() < 1e-6,
        "a high-chroma accent should clamp the glow, got {}",
        loud.glow_gain
    );
}
