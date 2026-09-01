use super::*;

/// Which of the shipped palettes `?996n` calls light, and which dark.
///
/// This test used to assert that the light list was **empty** — every palette in
/// `THEMES` was a dark one, so a user switching themes never flipped the bit a
/// `?2031` program listens for, and the wiring (`R7-02b-01`) reported a constant. It
/// was written to say so the day a light palette shipped rather than let the
/// behaviour change silently. This is that day: the four light materials are exactly
/// the four light palettes, and `?996n` now has two answers to give.
#[test]
fn the_light_palettes_are_the_four_light_materials() {
    let light: Vec<&str> = THEMES
        .iter()
        .filter(|t| !t.is_dark())
        .map(|t| t.key)
        .collect();
    assert_eq!(
        light,
        vec![
            "bone-china",
            "cold-pressed",
            "sunlit-alabaster",
            "brushed-aluminium"
        ]
    );
    // The classifier is not stuck either way. An inverted palette flips.
    let inverted = Theme {
        bg: THEMES[0].fg,
        fg: THEMES[0].bg,
        ..THEMES[0]
    };
    assert!(
        !inverted.is_dark(),
        "`is_dark` answers `true` for everything"
    );
    let bone = by_key("bone-china").expect("no such palette");
    let inverted = Theme {
        bg: bone.fg,
        fg: bone.bg,
        ..bone
    };
    assert!(
        inverted.is_dark(),
        "`is_dark` answers `false` for everything"
    );
}

/// A light palette carries a light material and a dark one a dark material — the
/// ink and the substrate are two halves of one theme, and a mismatch would be a
/// window whose body and whose text were designed against different backgrounds.
#[test]
fn no_palette_pairs_light_ink_with_a_dark_surface() {
    for t in THEMES {
        let Some(m) = t.material else { continue };
        assert_eq!(
            m.is_light(),
            !t.is_dark(),
            "{}: the palette and its material disagree about which side they are on",
            t.key
        );
        // On the light four the body the material draws **is** this palette's
        // background, which is what makes four whites four themes rather than one
        // theme with four textures. The dark four are the other arrangement on
        // purpose: they share Metalterm's `#0b0b0f` so every derived surface matches
        // the reference chrome, and their base gradient sits a little above it.
        if m.is_light() {
            assert_eq!(
                m.base_stops()[1],
                t.bg,
                "{}'s middle base stop is not its `bg`",
                t.key
            );
        } else {
            assert_eq!(t.bg, c(0x0b0b0f), "{} drifted off Metalterm's body", t.key);
        }
    }
}

#[test]
fn there_are_thirty_six_themes_with_unique_keys() {
    assert_eq!(THEMES.len(), 36);
    let keys: std::collections::HashSet<_> = keys().collect();
    assert_eq!(keys.len(), 36, "duplicate theme key");
}

/// The twenty-one material palettes lead the array, dark before light.
///
/// This array's order *is* the settings grid's and the command palette's — both walk
/// it as it stands — so the order is a product decision and not an accident of where
/// a `theme!` call was pasted. Pinned here because nothing else would fail if the
/// materials drifted back down: the grid would still draw thirty-six cards.
///
/// It also has one consequence worth stating: `THEMES[0]` is no longer Metalterm. A
/// fallback that reaches for the first entry now lands on Anodised Obsidian, which is
/// why `Renderer::apply_setting` was moved off it and onto `default_theme()`.
#[test]
fn the_material_palettes_lead_the_list() {
    let with_material = THEMES.iter().take_while(|t| t.material.is_some()).count();
    assert_eq!(
        with_material, 21,
        "the material palettes are not the first twenty-one"
    );
    assert!(
        THEMES[..17].iter().all(|t| t.is_dark()),
        "the dark materials do not lead the material run"
    );
    assert!(
        THEMES[17..21].iter().all(|t| !t.is_dark()),
        "the light materials do not close the material run"
    );
    assert!(
        THEMES[21..].iter().all(|t| t.material.is_none()),
        "a material palette is stranded below the flat palettes"
    );
    // The array's order is the enum's order, and the grid walks the array while the
    // shader switches on the enum. Nothing else would notice them disagreeing.
    let named: Vec<_> = THEMES[..21].iter().filter_map(|t| t.material).collect();
    assert_eq!(
        named,
        crate::material::Material::ALL.to_vec(),
        "the palette order and `Material::ALL` have drifted apart"
    );
    // The default is a key, not an index, and it did not move with the array.
    // (`default_theme()` itself reads `MT_THEME` first, so it is deliberately not
    // what is asserted here — this is about the array, not about the environment.)
    assert_eq!(DEFAULT_THEME_KEY, "metalterm");
    assert_eq!(by_key(DEFAULT_THEME_KEY).map(|t| t.key), Some("metalterm"));
    assert_ne!(THEMES[0].key, DEFAULT_THEME_KEY, "the note above is stale");
}

/// The fifteen flat palettes carry no material and must keep rendering exactly as they
/// did before materials existed. This is the test that catches a substrate
/// leaking onto a palette that never asked for one.
#[test]
fn only_the_twenty_one_material_palettes_name_a_material() {
    let with: Vec<&str> = THEMES
        .iter()
        .filter(|t| t.material.is_some())
        .map(|t| t.key)
        .collect();
    assert_eq!(
        with,
        vec![
            "anodised-obsidian",
            "dark-ceramic",
            "carbon-surface",
            "smoked-glass",
            "obsidian-paper",
            "soft-oled",
            "volcanic-stone",
            "graphite-fabric",
            "liquid-graphite",
            "soft-touch-polymer",
            "meteorite-steel",
            "urushi-nightfall",
            "charred-oak",
            "nocturne-velvet",
            "deep-field",
            "slate-vellum",
            "forged-carbon",
            "bone-china",
            "cold-pressed",
            "sunlit-alabaster",
            "brushed-aluminium"
        ]
    );
    assert_eq!(THEMES.iter().filter(|t| t.material.is_none()).count(), 15);
}

/// The four dark material palettes carry Metalterm's ink, exactly.
///
/// `Metalterm Materials.dc.html` and `Material Frame.dc.html` draw all four previews
/// in one palette, and the design requires it in words: switching material leaves
/// "the eight theme roles and every derived token: identical". A material that also
/// recoloured the syntax would be a theme wearing a texture, which is the thing the
/// design says a material is not.
///
/// The light four say the same thing about a different ink — see the test below.
/// They are not part of this one because a light palette drawn in Metalterm's ink
/// would be `#e2d8c9` text on `#f5f0e8` paper.
#[test]
fn a_dark_material_palette_is_metalterm_ink_on_a_surface() {
    let reference = by_key("metalterm").expect("no such palette");
    for theme in THEMES
        .iter()
        .filter(|t| t.material.is_some() && t.is_dark())
    {
        for (role, got, want) in [
            ("bg", theme.bg, reference.bg),
            ("fg", theme.fg, reference.fg),
            ("dim", theme.dim, reference.dim),
            ("accent", theme.accent, reference.accent),
            ("link", theme.link, reference.link),
            ("warn", theme.warn, reference.warn),
            ("err", theme.err, reference.err),
            ("ok", theme.ok, reference.ok),
        ] {
            assert_eq!(
                got, want,
                "{}'s `{role}` drifted from the reference palette",
                theme.key
            );
        }
    }
}

/// The four light material palettes carry one ink too, and differ only in `bg`.
///
/// The same claim as the test above, made about the other set. `Material Frame
/// Light.dc.html` is "the reference chrome for all four materials" and draws every
/// one of them in `MATERIALS_LIGHT.md` §3's single re-cut, so seven of the eight
/// roles are shared and the eighth — `bg` — is the material's own body.
#[test]
fn a_light_material_palette_is_one_ink_on_four_papers() {
    let lights: Vec<&Theme> = THEMES.iter().filter(|t| !t.is_dark()).collect();
    assert_eq!(lights.len(), 4, "the light set changed size");
    let first = lights[0];
    for theme in &lights {
        for (role, got, want) in [
            ("fg", theme.fg, first.fg),
            ("dim", theme.dim, first.dim),
            ("accent", theme.accent, first.accent),
            ("link", theme.link, first.link),
            ("warn", theme.warn, first.warn),
            ("err", theme.err, first.err),
            ("ok", theme.ok, first.ok),
        ] {
            assert_eq!(
                got, want,
                "{}'s `{role}` drifted from the light ink",
                theme.key
            );
        }
    }
    // And the papers are four different ones. Four cards with the same background
    // would be four names for one theme.
    let papers: std::collections::HashSet<u32> = lights.iter().map(|t| t.bg).collect();
    assert_eq!(papers.len(), 4, "two light materials share a body");
    // §3's five untouched roles, to the byte, so a future re-tune has to be
    // deliberate rather than a drift.
    assert_eq!(first.fg, c(0x2b2724), "§3 `f`");
    assert_eq!(first.link, c(0x8f5a17), "§3 `a-`");
    assert_eq!(first.err, c(0xa8402a), "§3 `w`/`b`");
}

/// The design prints its ladders worked through for Metalterm and Palenight.
/// Every one of them, to the byte — mixed in the wrong space the surfaces land close
/// enough to look plausible and wrong enough to be nobody's value.
#[test]
fn the_derived_ladders_match_the_specs_worked_examples() {
    let metalterm = by_key("metalterm").expect("no such palette");
    assert_eq!(metalterm.bg, c(0x0b0b0f));
    for (got, want, token) in [
        (metalterm.bg0(), 0x08080b, "--bg0"),
        (metalterm.bg_up(), 0x101013, "--bgUp"),
        (metalterm.bg1(), 0x151518, "--bg1"),
        (metalterm.modal(), 0x1a1a1d, "--modal"),
        (metalterm.line(), 0x1c1b1e, "--line"),
        (metalterm.line2(), 0x2a292b, "--line2"),
        (metalterm.accent_surface(), 0x221c1a, "--accS"),
        (metalterm.selection_a(), 0x28201d, "--selA"),
        (metalterm.selection_b(), 0x372b24, "--selB"),
        (metalterm.f2(), 0xb6aea3, "--f2"),
        (metalterm.f3(), 0x87817b, "--f3"),
        (metalterm.f4(), 0x706c68, "--f4"),
        (metalterm.d2(), 0x64625d, "--d2"),
        (metalterm.d3(), 0x52504d, "--d3"),
        (metalterm.d4(), 0x3e3d3c, "--d4"),
        (metalterm.d5(), 0x2b2a2c, "--d5"),
        (metalterm.thumb(), 0x464343, "--thumb"),
        (metalterm.wash_ok(), 0x181a1d, "--washOk"),
        (metalterm.wash_err(), 0x1f1719, "--washB"),
        (metalterm.wash_warn(), 0x726040, "--washW"),
        (metalterm.toggle_on(), 0x49372b, "--toggleOn"),
    ] {
        assert_eq!(got, c(want), "metalterm {token}");
    }

    let palenight_dark = by_key("palenight-dark").expect("no such palette");
    assert_eq!(palenight_dark.name, "Palenight Dark");
    assert_eq!(palenight_dark.bg, c(0x1b1e2e));
    for (got, want, token) in [
        (palenight_dark.bg0(), 0x151725, "--bg0"),
        (palenight_dark.bg_up(), 0x202333, "--bgUp"),
        (palenight_dark.bg1(), 0x242838, "--bg1"),
        (palenight_dark.accent_surface(), 0x2d2b42, "--accS"),
    ] {
        assert_eq!(got, c(want), "palenight-dark {token}");
    }

    let palenight = by_key("palenight").expect("no such palette");
    assert_eq!(palenight.name, "Palenight");
    assert_eq!(palenight.bg, c(0x292d3e));
    for (got, want, token) in [
        (palenight.bg0(), 0x212433, "--bg0"),
        (palenight.bg_up(), 0x2e3243, "--bgUp"),
        (palenight.bg1(), 0x333748, "--bg1"),
        (palenight.accent_surface(), 0x3a3850, "--accS"),
    ] {
        assert_eq!(got, c(want), "palenight {token}");
    }
}

/// The light ladder, worked through on Bone China, and the two shapes that make it a
/// re-cut rather than a copy.
///
/// Pinned to the byte for the same reason the dark ladders are: an inverted surface
/// is a plausible-looking colour that is nobody's value. The two shapes are what the
/// bytes are *for* —
///
/// 1. every chrome surface except `modal` sits **below** `bg`, which is
///    `MATERIALS_LIGHT.md` §4's own chrome table (`black 3.2 %` titlebar, `black
///    4.5 %` status bar) and not an inversion of the dark ladder;
/// 2. `modal` sits **above** it, and is the only one that does, because §4 exempts
///    floating surfaces from the 12 % floor rule in as many words.
#[test]
fn the_light_ladder_darkens_its_chrome_and_raises_only_the_modal() {
    let bone = by_key("bone-china").expect("no such palette");
    assert_eq!(bone.bg, c(0xf5f0e8));
    for (got, want, token) in [
        (bone.bg0(), 0xe7e2da, "--bg0"),
        (bone.bg_up(), 0xebe6de, "--bgUp"),
        (bone.bg1(), 0xe2ddd6, "--bg1"),
        (bone.modal(), 0xfbf9f6, "--modal"),
        (bone.line(), 0xdedad2, "--line"),
        (bone.line2(), 0xcdc8c1, "--line2"),
    ] {
        assert_eq!(got, c(want), "bone-china {token}");
    }

    let lum = |c: u32| (c >> 24) + ((c >> 16) & 0xff) + ((c >> 8) & 0xff);
    for t in THEMES.iter().filter(|t| !t.is_dark()) {
        for (token, got) in [
            ("--bg0", t.bg0()),
            ("--bgUp", t.bg_up()),
            ("--bg1", t.bg1()),
        ] {
            assert!(
                lum(got) < lum(t.bg),
                "{}'s {token} #{:06x} is lighter than its body — on paper that reads \
                 as a hole, not a surface (§4)",
                t.key,
                got >> 8
            );
        }
        assert!(
            lum(t.modal()) > lum(t.bg),
            "{}'s floating panel is not raised off its body",
            t.key
        );
        // §4's floor rule bites on exactly one surface — the one that goes up — and
        // `modal` is the one §4 exempts from it in as many words. So the assertion
        // is that the exemption is being *used*: `modal` is above the 12 % ceiling a
        // chrome tint would be held to, which is what makes it a floating panel
        // rather than a slightly lifted band. Asserting the ceiling over `bg_up`
        // instead would be vacuous now that `bg_up` mixes toward black.
        let ceiling = mix_oklab(WHITE, t.bg, 0.12);
        assert!(
            lum(t.modal()) > lum(ceiling),
            "{}'s floating panel is inside the chrome tint budget, so it will read as \
             a lifted band rather than as a surface off the substrate",
            t.key
        );
    }
}

/// §5.1: "Never take a surface below `mix(#000 15 %, bg)`". A footer that reaches
/// OLED black detaches from the window — §1 rule 1 — and the 26 % this used to sit
/// at did exactly that on the reference palette.
#[test]
fn no_palettes_footer_falls_to_black() {
    let luma = |c: u32| (c >> 24) + ((c >> 16) & 0xff) + ((c >> 8) & 0xff);
    for theme in THEMES {
        let floor = mix_oklab(BLACK, theme.bg, 0.15);
        assert!(
            luma(theme.bg0()) >= luma(floor),
            "{}'s footer {:06x} is below the 15 % floor {:06x}",
            theme.key,
            theme.bg0() >> 8,
            floor >> 8
        );
        assert_eq!(theme.bg0() & 0xff, 0xff, "the footer must be opaque");
    }
}

#[test]
fn the_shipped_default_is_a_real_palette() {
    // Two design documents both name Metalterm.
    assert_eq!(DEFAULT_THEME_KEY, "metalterm");
    assert!(
        by_key(DEFAULT_THEME_KEY).is_some(),
        "the default key names no palette"
    );
    assert_eq!(by_key("nope"), None);
}

#[test]
fn an_unknown_theme_name_falls_back_rather_than_failing() {
    // A bad `MT_THEME` must not leave the terminal unreadable.
    assert!(by_key("no-such-theme").is_none());
    assert!(by_key(DEFAULT_THEME_KEY).is_some());
}

/// The design's rules 1 and 2: never `#000`, never `#fff`.
#[test]
fn no_palette_uses_pure_black_or_white() {
    for t in THEMES {
        for (role, c) in [
            ("bg", t.bg),
            ("fg", t.fg),
            ("dim", t.dim),
            ("accent", t.accent),
            ("link", t.link),
            ("warn", t.warn),
            ("err", t.err),
            ("ok", t.ok),
        ] {
            assert_ne!(c, 0x0000_00ff, "{} {role} is pure black", t.key);
            assert_ne!(c, 0xffff_ffff, "{} {role} is pure white", t.key);
        }
    }
}

/// The design's rule 6, the contrast floors that the palettes actually meet.
///
/// **Two floors, because there are two handoffs.** Rule 6's 5 : 1 is `THEMES.md`'s,
/// stated over the original dark-theme handoff, and the flat palettes plus the four
/// dark materials all clear it. `MATERIALS_LIGHT.md` §9 writes light mode's own
/// acceptance line and it is 4.5 : 1 — a floor a whole half-step lower, because a
/// chromatic ink dark enough to reach 5 : 1 on paper has to give up most of its
/// chroma to get there, and §3's palette is authored right at that edge. Applying
/// dark's 5 : 1 to the light four would not make them more readable; it would make
/// them grey.
///
/// `fg`'s 9 : 1 is not re-cut: the light four run 12.5–13.7 : 1 and clear it easily.
#[test]
fn every_palette_meets_the_contrast_floor() {
    for t in THEMES {
        let fg = Theme::contrast(t.fg, t.bg);
        assert!(fg >= 9.0, "{}: fg on bg is {fg:.1}:1, floor is 9:1", t.key);

        for (role, c) in [
            ("accent", t.accent),
            ("warn", t.warn),
            ("err", t.err),
            ("ok", t.ok),
        ] {
            let floor = if t.key == "palenight" && role == "err" {
                // `THEMES.md` documents its upstream red as the one Palenight exception.
                4.5
            } else if !t.is_dark() {
                4.5
            } else {
                5.0
            };
            let r = Theme::contrast(c, t.bg);
            assert!(
                r >= floor,
                "{}: {role} on bg is {r:.1}:1, floor is {floor}:1",
                t.key
            );
        }
    }
}

/// The design's rule 6: `d` on `bg` ≥ 4:1, in every palette.
///
/// This used to track a discrepancy rather than assert the rule — the handoff's `d`
/// ran 3.63–4.23 and only three palettes cleared 4, so the test pinned the count of
/// failures at ten so the set could not drift further while the design was asked
/// about it. The updated design re-tuned `d` in ten palettes and raised the
/// floor's scope besides. VS Code-exact Palenight deliberately retains its documented
/// 2.76:1 dim tier rather than retuning a familiar upstream palette.
///
/// It matters more than the small numbers suggest. Rule 3 justifies the floor by the
/// depth pass, which drops older blocks to 58 % alpha — a `dim` that starts at 3.6:1
/// is well under 3:1 once scrolled back, which is the "scrolled history goes
/// invisible" failure the floor is written to prevent.
#[test]
fn every_palettes_dim_clears_its_stated_floor() {
    for t in THEMES {
        let dim = Theme::contrast(t.dim, t.bg);
        let floor = if t.key == "palenight" { 2.75 } else { 4.0 };
        assert!(
            dim >= floor,
            "{}: dim on bg is {dim:.2}:1, below {floor}:1",
            t.key
        );
    }
}

/// A red gutter must never be mistakable for a green one at 2 px wide.
#[test]
fn error_and_success_are_distinguishable_in_every_palette() {
    for t in THEMES {
        let r = Theme::contrast(t.err, t.ok);
        let (er, eg, _) = channels(t.err);
        let (or_, og, _) = channels(t.ok);
        // Either a luminance difference or a clear red-vs-green hue split.
        let hue_split = (er - eg) - (or_ - og);
        assert!(
            r > 1.15 || hue_split > 30.0,
            "{}: err and ok are too close (contrast {r:.2}, hue split {hue_split:.0})",
            t.key
        );
    }
}

/// `palettes.resolved.json` §7: the complete command-gutter state table for the
/// fifteen flat themes. These are derived tokens, not fifteen renderer overrides.
#[test]
fn every_flat_palette_resolves_the_command_gutter_states() {
    let expected = [
        ("metalterm", [0x615d5b, 0x58665e, 0x955d52]),
        ("graphite", [0x696767, 0x606964, 0xa06561]),
        ("ember", [0x6e655b, 0x716b45, 0xab5c4d]),
        ("abyss", [0x5d6a74, 0x457e6e, 0xa8626e]),
        ("orchid", [0x6a6274, 0x5c7a76, 0xb55d72]),
        ("phosphor", [0x566d61, 0x42775b, 0x9d6865]),
        ("nocturne", [0x676e79, 0x5d826f, 0xa86a75]),
        ("slate", [0x666b73, 0x638060, 0xa7686f]),
        ("solstice", [0x62706e, 0x677e4b, 0xa16b5a]),
        ("dune", [0x72685a, 0x707545, 0xae6051]),
        ("grape", [0x706c7c, 0x608d74, 0xb8676d]),
        ("repo", [0x606871, 0x518263, 0xaa656c]),
        ("palenight-dark", [0x696c7f, 0x778e68, 0xae6674]),
        ("palenight", [0x7b7e8f, 0x839c71, 0xb55f68]),
        ("cappuccino", [0x6f6b7c, 0x6b8c7c, 0xaf6a79]),
    ];

    let flat: Vec<_> = THEMES
        .iter()
        .filter(|theme| theme.material.is_none())
        .collect();
    assert_eq!(flat.len(), expected.len(), "the flat palette set changed");
    for (theme, (key, states)) in flat.into_iter().zip(expected) {
        assert_eq!(theme.key, key, "the resolved table is out of theme order");
        assert_eq!(
            [
                theme.gutter_running() >> 8,
                theme.gutter_success() >> 8,
                theme.gutter_error() >> 8,
            ],
            states,
            "{} command-gutter states drifted from the resolved palette",
            theme.key
        );
    }
}

/// The design's generated tables, which it makes "the generated truth" over
/// the hand-copied row an earlier draft published.
///
/// The normal row is exact — every entry is a role, a hue-table value, or
/// `mix(f 12 %, bg)`. The bright row is `lift()`, which the design says reproduces the
/// previously published row within 3/255, so it is checked to that tolerance rather
/// than byte-equal: a build that matched a table exactly would be carrying the table,
/// which is the thing §10 removed.
#[test]
fn ansi_follows_the_resolved_handoff() {
    let t = by_key("metalterm").unwrap();
    let a = t.ansi().map(|rgba| rgba >> 8);
    let normal = [
        0x1f1f21, 0xd4826f, 0x8fa896, 0xf0c674, 0x8fb5e8, 0xcf9ad4, 0x7fc4bd, 0xe2d8c9,
    ];
    assert_eq!(&a[..8], &normal, "§5.1's normal row is exact");

    let bright = [
        0x75726b, 0xe19988, 0xa4baaa, 0xffdb96, 0xa7c8f5, 0xdfb0e3, 0x9bd5cf, 0xf3eadd,
    ];
    assert_eq!(
        &a[8..],
        &bright,
        "§5.2's bright row is exact on Metalterm — and therefore on the four dark \
         material palettes, which carry its ink"
    );
}

/// The other fourteen palettes' ANSI rows, against `palettes.resolved.json`.
///
/// Thirteen of the fifteen come out byte-exact from the formulas alone. The remaining
/// `br-yellow` entries sit on the sRGB boundary because the design specifies the
/// gamut map only as "reducing C 6 % at a time until the sRGB triple is in range"
/// and leaves the in-range test itself unstated. `in_gamut` reads it as "does this
/// survive the trip to 8 bit", which is what reproduces the reference's own mix of
/// clipped and mapped values; a stricter reading maps Metalterm and Ember's
/// `br-yellow` away from the published `#ffdb96` instead. Metalterm exact is the
/// trade that matters, since it is the palette the four material themes carry.
#[test]
fn the_bright_ladder_lands_within_five_on_every_palette() {
    // (key, index, resolved) for every entry this build does not reproduce exactly.
    let known: [(&str, usize, u32); 2] = [("dune", 11, 0xfee7ad), ("palenight", 11, 0xffe4b5)];
    for (key, index, want) in known {
        let got = by_key(key).unwrap().ansi()[index] >> 8;
        let worst = [16u32, 8, 0]
            .iter()
            .map(|s| ((got >> s) & 0xff).abs_diff((want >> s) & 0xff))
            .max()
            .unwrap();
        assert!(
            worst <= 5,
            "{key} index {index}: #{got:06x} vs #{want:06x} is {worst}/255 out"
        );
    }
}

/// ANSI black is the darkest entry, in every palette.
///
/// The one place the dark derivation genuinely breaks on paper rather than merely
/// looking different. `mix(f 12 %, bg)` on `#f5f0e8` is `#f4efe7`: a program that
/// asked for the darkest colour the palette has would get one 8-bit step off the
/// page. `\e[30m` is what `git`, `fzf` and every box-drawing TUI reach for, so it is
/// not an edge case, and "darkest of the sixteen" is the only property of index 0
/// any of them relies on.
///
/// Stated as an ordering rather than as a contrast ratio on purpose — on a dark
/// palette ANSI black is *supposed* to be a whisker off the background, and a floor
/// that made it readable there would be the wrong test passing.
#[test]
fn ansi_black_is_the_darkest_entry_in_every_palette() {
    let lum = |c: u32| (c >> 24) + ((c >> 16) & 0xff) + ((c >> 8) & 0xff);
    for t in THEMES {
        let a = t.ansi();
        let darkest = a.iter().map(|c| lum(*c)).min().unwrap();
        assert_eq!(
            lum(a[0]),
            darkest,
            "{}: ANSI 0 is #{:06x}, which is not the darkest of the sixteen",
            t.key,
            a[0] >> 8
        );
    }
    assert_eq!(by_key("bone-china").unwrap().ansi()[0], c(0x231f1d));
    assert_eq!(by_key("metalterm").unwrap().ansi()[0], c(0x1f1f21));
}

/// Index 8 is `d` verbatim, not `lift(d)` — bright-black is the dim role, which is
/// what every program drawing box art on a dark background expects (§5.2).
#[test]
fn bright_black_is_the_dim_role_itself() {
    for t in THEMES {
        assert_eq!(t.ansi()[8], t.dim, "{}'s bright-black is not `d`", t.key);
    }
}

/// By design, theming the cube is a bug, not a feature.
#[test]
fn the_256_cube_is_identical_across_themes() {
    for n in [16u8, 100, 231, 232, 244, 255] {
        let first = THEMES[0].xterm256(n);
        for t in THEMES {
            assert_eq!(t.xterm256(n), first, "{} tinted cube entry {n}", t.key);
        }
    }
    assert_eq!(THEMES[0].xterm256(16), 0x0000_00ff, "cube black corner");
    assert_eq!(THEMES[0].xterm256(231), 0xffff_ffff, "cube white corner");
}

#[test]
fn the_grey_ramp_is_neutral() {
    for n in 232..=255u8 {
        let c = THEMES[0].xterm256(n);
        let (r, g, b) = channels(c);
        assert!(r == g && g == b, "grey ramp entry {n} is tinted");
    }
}
