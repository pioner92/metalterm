//! The design's check 2, as a test.
//!
//! "Every token for every theme byte-equal to `palettes.resolved.json`." That file is
//! generated from the formulas by one script, and its own preamble says it wins wherever
//! a hex elsewhere in the handoff disagrees — so this is the one place the build's colour
//! ladder is checked against an authority rather than against another copy of itself.
//!
//! The expected values are inlined rather than parsed from the handoff at test time: the
//! design folder lives in `~/Downloads` and is not part of the repository, so a test that
//! read it would pass vacuously on any machine that does not have it. Regenerate with:
//!
//! ```text
//! python3 -c "import json;d=json.load(open('palettes.resolved.json'));..."
//! ```

use mt_core::{THEMES, Theme};

/// One theme's resolved surfaces and text tiers, in the design's order.
struct Resolved {
    key: &'static str,
    bg0: u32,
    bg_up: u32,
    bg1: u32,
    accent_surface: u32,
    modal: u32,
    line: u32,
    line2: u32,
    sel_a: u32,
    sel_b: u32,
    thumb: u32,
    f2: u32,
    f3: u32,
    f4: u32,
    d2: u32,
    d3: u32,
    d4: u32,
    d5: u32,
}

/// §3, verbatim. Metalterm is the row that matters most: the four dark material palettes all
/// carry its ink, so every one of these values is theirs too.
const RESOLVED: &[Resolved] = &[Resolved {
    key: "metalterm",
    bg0: 0x08080b,
    bg_up: 0x101013,
    bg1: 0x151518,
    accent_surface: 0x221c1a,
    modal: 0x1a1a1d,
    line: 0x1c1b1e,
    line2: 0x2a292b,
    sel_a: 0x28201d,
    sel_b: 0x372b24,
    thumb: 0x464343,
    f2: 0xb6aea3,
    f3: 0x87817b,
    f4: 0x706c68,
    d2: 0x64625d,
    d3: 0x52504d,
    d4: 0x3e3d3c,
    d5: 0x2b2a2c,
}];

fn rgb(packed: u32) -> u32 {
    packed >> 8
}

fn check(theme: &Theme, want: &Resolved) {
    for (token, got, expected) in [
        ("--bg0", theme.bg0(), want.bg0),
        ("--bgUp", theme.bg_up(), want.bg_up),
        ("--bg1", theme.bg1(), want.bg1),
        (
            "--accentSurface",
            theme.accent_surface(),
            want.accent_surface,
        ),
        ("--modal", theme.modal(), want.modal),
        ("--line", theme.line(), want.line),
        ("--line2", theme.line2(), want.line2),
        ("--selA", theme.selection_a(), want.sel_a),
        ("--selB", theme.selection_b(), want.sel_b),
        ("--thumb", theme.thumb(), want.thumb),
        ("--f2", theme.f2(), want.f2),
        ("--f3", theme.f3(), want.f3),
        ("--f4", theme.f4(), want.f4),
        ("--d2", theme.d2(), want.d2),
        ("--d3", theme.d3(), want.d3),
        ("--d4", theme.d4(), want.d4),
        ("--d5", theme.d5(), want.d5),
    ] {
        assert_eq!(
            rgb(got),
            expected,
            "{}'s {token} is #{:06x}, the handoff resolves it to #{expected:06x}",
            theme.key,
            rgb(got)
        );
    }
}

#[test]
fn every_derived_token_matches_the_resolved_handoff() {
    for want in RESOLVED {
        let theme = mt_core::theme::by_key(want.key).expect("no such palette");
        check(&theme, want);
    }
}

/// The four **dark** material palettes carry Metalterm's ink, so they must resolve to
/// Metalterm's ladder too — the same assertion, reached through the themes a user can
/// actually pick.
///
/// The four light ones carry `MATERIALS_LIGHT.md` §3's ink on four different papers, so
/// they resolve to four ladders of their own and none of them is in `palettes.resolved.json`
/// — that file predates light mode. `mt_core::theme`'s own
/// `the_light_ladder_darkens_its_chrome_and_raises_only_the_modal` is where those bytes
/// are pinned.
#[test]
fn the_dark_material_palettes_resolve_to_the_same_ladder() {
    let want = &RESOLVED[0];
    let mut seen = 0;
    for theme in THEMES
        .iter()
        .filter(|t| t.material.is_some() && t.is_dark())
    {
        check(theme, want);
        seen += 1;
    }
    assert_eq!(seen, 17, "the dark material set changed size");
}

/// §11 check 1: `mix()` is Oklab. An sRGB implementation returns `#1e1d1d` here, and
/// then every surface in the app is wrong by 4–9/255 — which is exactly the size of the
/// errors §0 lists.
#[test]
fn the_mix_function_is_oklab_not_srgb() {
    let got = rgb(mt_core::theme::mix_oklab(0xe2d8_c9ff, 0x0b0b_0fff, 0.06));
    assert_eq!(
        got, 0x151518,
        "mix(#e2d8c9, 6 %, #0b0b0f) came out #{got:06x}; sRGB mixing gives #1e1d1d"
    );
}

/// The design's ten values a build gets wrong, as colours.
///
/// Six of the ten are a token this file already checks; these are the four that name a
/// value the token table does not list, and each one was drawn with the wrong token in the first Dark
/// Ceramic build.
#[test]
fn the_values_section_zero_calls_out_resolve_correctly() {
    let t = mt_core::theme::by_key("metalterm").expect("no such palette");
    // §0 row 8: the dock placeholder is `mix(d 30 %, bg)`, not `--d3`.
    assert_eq!(rgb(t.placeholder()), 0x272628, "the dock placeholder");
    // §0 row 9: the caret parks at `--d3` when a modal owns the keyboard.
    assert_eq!(rgb(t.d3()), 0x52504d, "the parked caret");
    // §0 rows 5 and 6: the footer separator is a rule, and the path is two tiers.
    assert_eq!(rgb(t.d4()), 0x3e3d3c, "the footer separator");
    assert_eq!(rgb(t.f4()), 0x706c68, "the footer path root");
    assert_eq!(rgb(t.f2()), 0xb6aea3, "the footer path leaf");
    // §0 rows 1, 2 and 7: the roles those rows name, unchanged from §3.
    assert_eq!(rgb(t.accent), 0xffb46e, "the live prompt");
    assert_eq!(rgb(t.dim), 0x75726b, "plain command output");
    assert_eq!(rgb(t.link), 0xffd0a2, "a path inside output");
    assert_eq!(rgb(t.warn), 0xf0c674, "the footer's dirty count");
    assert_eq!(rgb(t.ok), 0x8fa896, "the footer branch");
}

/// The seventeen dark material palettes resolve the same sixteen ANSI colours as Metalterm.
///
/// They carry its ink, so the design lists one row for all of them.
/// This is the test that would have caught the yellow `ls`: the first four were missing
/// from `shell_hues`' per-palette table and fell through to a derived fallback, so BSD
/// `ls`'s bold-cyan directories came out `#f4d200` instead of `#7fc4bd`. It is also the
/// test that catches the next thirteen the same way — the fallback arm is silent, and adding
/// a material palette without adding its key is the whole of the mistake.
#[test]
fn the_dark_material_palettes_share_metalterms_ansi_table() {
    let reference = mt_core::theme::by_key("metalterm")
        .expect("no such palette")
        .ansi();
    for theme in THEMES
        .iter()
        .filter(|t| t.material.is_some() && t.is_dark())
    {
        assert_eq!(
            theme.ansi(),
            reference,
            "{}'s ANSI table drifted from the palette it shares its roles with",
            theme.key
        );
    }
}

/// The four light material palettes share one ANSI table too, and it is **not**
/// Metalterm's.
///
/// The same claim as the test above about the other set, and the same failure it guards
/// against: the four were the second group to reach `shell_hues`' fallback arm, and the
/// first group to reach it turned every `ls` directory yellow. What is new here is the
/// floor — Metalterm's blue, magenta and cyan measure 1.68–1.92 : 1 on paper, so
/// inheriting its row would have been legible only in the sense that the pixels were
/// present.
#[test]
fn the_light_material_palettes_share_one_readable_ansi_table() {
    let lights: Vec<_> = THEMES.iter().filter(|t| !t.is_dark()).collect();
    assert_eq!(lights.len(), 4, "the light set changed size");
    let metalterm = mt_core::theme::by_key("metalterm")
        .expect("no such palette")
        .ansi();
    for theme in &lights {
        let a = theme.ansi();
        // Blue, magenta and cyan are the three the hue table owns, and the only three
        // that can be inherited by accident.
        for index in [4usize, 5, 6] {
            assert_ne!(
                a[index], metalterm[index],
                "{} inherited Metalterm's ANSI {index}, which is a dark-background hue",
                theme.key
            );
            let r = mt_core::Theme::contrast(a[index], theme.bg);
            assert!(
                r >= 4.5,
                "{}: ANSI {index} is #{:06x} at {r:.2}:1 on its own paper",
                theme.key,
                a[index] >> 8
            );
        }
        assert_eq!(a[4], lights[0].ansi()[4], "{}'s blue drifted", theme.key);
    }
}

/// Every palette's blue and cyan keep a blue component.
///
/// `from_channels` packed the blue byte into the alpha slot, so any colour it produced
/// came back with blue at zero — a saturated yellow where a cyan belonged. Only
/// `shell_hues`' fallback arm reaches it, which is why fourteen named palettes hid the
/// bug for as long as they did, and why the first palette to use the fallback turned
/// every `ls` directory yellow.
#[test]
fn no_palettes_hue_table_loses_its_blue_channel() {
    for theme in THEMES {
        let ansi = theme.ansi();
        for index in [4usize, 6] {
            let blue = (ansi[index] >> 8) & 0xff;
            assert!(
                blue > 0x40,
                "{}'s ANSI {index} is #{:06x}, which has no blue in it",
                theme.key,
                ansi[index] >> 8
            );
        }
    }
}

/// The design's shell-colour classes reach the screen on a machine with nothing installed.
///
/// The design names its classes in roles — directory `l` bold, symlink `a`, executable `ok` —
/// and `LS_COLORS` says exactly that, but only GNU `ls` and `eza` read it. macOS ships
/// BSD `ls`, which reads `LSCOLORS`: twelve slots drawn from the eight legacy ANSI
/// colours, where `l` and `a` cannot be named at all.
///
/// So the integration lets `ls` do the listing and the column layout, and rewrites the
/// five slot tokens it emits into §6's own colours. This checks both halves of that
/// rewrite: that each class still gets a slot no other class uses, and that the colour
/// it is rewritten to is the role §6 asks for.
#[test]
fn the_ls_rewrite_lands_section_six_on_a_stock_machine() {
    let integration = include_str!("../src/shell_integration.zsh");
    let value = |prefix: &str| -> String {
        let line = integration
            .lines()
            .find(|l| l.trim_start().starts_with(prefix))
            .unwrap_or_else(|| panic!("the integration has no `{prefix}` line"));
        line.split('\'')
            .nth(1)
            .unwrap_or_else(|| panic!("`{prefix}` is not single-quoted"))
            .to_string()
    };

    // Each class must own its slot, or the rewrite cannot tell two classes apart.
    let slots = value("export LSCOLORS=");
    assert_eq!(
        slots.len(),
        24,
        "LSCOLORS is twelve foreground/background pairs"
    );
    let at = |n: usize| slots.as_bytes()[n * 2] as char;
    let (dir, link, exec) = (at(0), at(1), at(4));
    assert_ne!(dir, link, "directory and symlink share a slot");
    assert_ne!(dir, exec, "directory and executable share a slot");
    assert_ne!(link, exec, "symlink and executable share a slot");
    // The special-file slots are one class in §6 ("socket / fifo / device"), so they may
    // and should share, but never with a class above.
    for special in [at(2), at(3), at(5), at(6)] {
        assert!(
            special != dir && special != link && special != exec,
            "a special-file slot collides with a named class"
        );
    }

    // And the rewrite targets are §6's roles, built from the same `MT_*` the app exports.
    let theme = mt_core::theme::by_key("metalterm").expect("no such palette");
    for (line, role, name) in [
        (
            "typeset -g _metalterm_ls_to_dir=",
            theme.link,
            "directory `l`",
        ),
        (
            "typeset -g _metalterm_ls_to_link=",
            theme.accent,
            "symlink `a`",
        ),
        (
            "typeset -g _metalterm_ls_to_exec=",
            theme.ok,
            "executable `ok`",
        ),
    ] {
        let source = integration
            .lines()
            .find(|l| l.trim_start().starts_with(line))
            .unwrap_or_else(|| panic!("no `{line}` in the integration"));
        // The zsh line interpolates `$l`, `$a`, `$ok` — the same names the SGR helpers
        // above it fill from `MT_L`, `MT_A`, `MT_OK`. Check it names the right one.
        let wanted = match name {
            n if n.ends_with("`l`") => "${l}",
            n if n.ends_with("`a`") => "${a}",
            _ => "${ok}",
        };
        assert!(
            source.contains(wanted),
            "{name} is rewritten to something other than {wanted}: {source}"
        );
        // And that role is a real colour in the palette, not a stray literal.
        assert_ne!(rgb(role), 0, "{name}'s role is unset");
    }

    // The directory rewrite carries §6's `bold`, which is part of the class.
    let dir_line = integration
        .lines()
        .find(|l| {
            l.trim_start()
                .starts_with("typeset -g _metalterm_ls_to_dir=")
        })
        .expect("no directory rewrite");
    assert!(dir_line.contains("1;"), "§6's directory class is bold");
}

/// The GNU string still says §6 exactly, for the `eza`/`gls` path — including the
/// extension classes BSD `ls` cannot express at all.
#[test]
fn the_gnu_ls_colors_string_says_section_six_exactly() {
    let integration = include_str!("../src/shell_integration.zsh");
    let line = integration
        .lines()
        .find(|l| l.trim_start().starts_with("export LS_COLORS="))
        .expect("the integration sets LS_COLORS");
    for (class, var) in [
        ("di=", "${l};1"),
        ("ln=", "${a}"),
        ("or=", "${b}"),
        ("ex=", "${ok}"),
    ] {
        let wanted = format!("{class}{var}");
        assert!(
            line.contains(&wanted),
            "§6's {class} class is not {var} in the generated LS_COLORS"
        );
    }
}

/// GNU `ls` accepts only its two-letter indicators and suffix mappings beginning with
/// `*`. An eza-style glob in this shared value makes GNU reject the entire palette.
#[test]
fn every_ls_colors_key_is_in_gnu_ls_grammar() {
    let integration = include_str!("../src/shell_integration.zsh");
    let line = integration
        .lines()
        .find(|l| l.trim_start().starts_with("export LS_COLORS="))
        .expect("the integration sets LS_COLORS");
    let value = line
        .split_once('"')
        .and_then(|(_, rest)| rest.rsplit_once('"').map(|(value, _)| value))
        .expect("LS_COLORS is not a double-quoted value");
    const INDICATORS: &[&str] = &[
        "lc", "rc", "ec", "rs", "no", "fi", "di", "ln", "pi", "so", "bd", "cd", "mi", "or", "ex",
        "do", "su", "sg", "st", "ow", "tw", "ca", "mh", "cl",
    ];
    for entry in value.split(':') {
        let key = entry
            .split_once('=')
            .unwrap_or_else(|| panic!("LS_COLORS entry has no `=`: {entry}"))
            .0;
        assert!(
            key.starts_with('*') || INDICATORS.contains(&key),
            "`{key}` is neither a GNU ls indicator nor a suffix rule; GNU ls will reject the whole LS_COLORS value"
        );
    }
}

/// The GNU-safe split must not cost eza its dotfile class, overwrite a user's mappings,
/// or grow the value every time a live theme switch reapplies the palette.
#[test]
fn eza_keeps_dotfiles_user_overrides_and_a_stable_theme_overlay() {
    use std::process::Command;

    if !std::path::Path::new("/bin/zsh").exists() {
        eprintln!("no /bin/zsh; skipping eza colour composition check");
        return;
    }

    let integration =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shell_integration.zsh");
    let script = format!(
        r#"source {integration:?}
_metalterm_apply_shell_colors
print -r -- $EZA_COLORS
MT_D='#112233'
MT_SHELL_D70='#445566'
_metalterm_apply_shell_colors
print -r -- $EZA_COLORS"#,
    );
    let probe = |eza: Option<&str>, exa: Option<&str>| {
        let mut command = Command::new("/bin/zsh");
        command.args(["-f", "-c", &script]);
        for name in [
            "MT_F",
            "MT_OK",
            "MT_B",
            "MT_A",
            "MT_L",
            "MT_SHELL_L55",
            "MT_SHELL_L60",
            "MT_W",
            "MT_SHELL_W85",
            "MT_D",
            "MT_SHELL_F72",
            "MT_SHELL_D80",
            "MT_SHELL_A14",
            "MT_SHELL_D62",
            "MT_SHELL_A75",
            "MT_SHELL_D70",
            "MT_SHELL_W80",
            "MT_SHELL_B18",
        ] {
            command.env(name, "#010203");
        }
        command.env_remove("EZA_COLORS").env_remove("EXA_COLORS");
        if let Some(value) = eza {
            command.env("EZA_COLORS", value);
        }
        if let Some(value) = exa {
            command.env("EXA_COLORS", value);
        }
        let output = command
            .output()
            .expect("failed to run the zsh colour composition probe");
        assert!(
            output.status.success(),
            "zsh colour composition probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("zsh printed non-UTF-8 EZA_COLORS")
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };

    let lines = probe(Some("reset:.*=31:*.mine=32"), None);
    assert_eq!(
        lines,
        [
            "reset:.*=38;2;1;2;3:*.lock=38;2;1;2;3:.*=31:*.mine=32",
            "reset:.*=38;2;17;34;51:*.lock=38;2;68;85;102:.*=31:*.mine=32",
        ],
        "eza's overlay lost reset/user precedence or accumulated across a theme change"
    );

    let legacy = probe(None, Some("*.legacy=33"));
    assert_eq!(
        legacy[0], ".*=38;2;1;2;3:*.lock=38;2;1;2;3:*.legacy=33",
        "the legacy EXA_COLORS fallback was discarded"
    );
}

/// A pipe gets plain `ls`. Colour in a pipe is the caller's to ask for, and re-columning
/// output something is about to parse would be worse than useless.
#[test]
fn the_ls_wrapper_gets_out_of_the_way_when_stdout_is_not_a_terminal() {
    let integration = include_str!("../src/shell_integration.zsh");
    let body = integration
        .split("_metalterm_ls() {")
        .nth(1)
        .expect("the integration defines the wrapper");
    assert!(
        body.contains("[[ ! -t 1 ]]"),
        "the wrapper does not check whether stdout is a terminal"
    );
    assert!(
        body.contains("MT_MANAGE_SHELL_COLORS"),
        "the wrapper ignores the escape hatch every other colour here honours"
    );
    // `command ls` — not `ls` — or the function calls itself forever.
    assert!(
        body.contains("command ls"),
        "the wrapper must reach the real `ls`, not recurse into itself"
    );
}

/// Recursive output must stay a foreground stream. A command substitution buffers the
/// complete listing before the first byte reaches the terminal and makes every following
/// zsh replacement another full-size copy.
#[test]
fn the_ls_wrapper_never_buffers_a_terminal_listing_in_zsh() {
    let integration = include_str!("../src/shell_integration.zsh");
    let body = integration
        .split("_metalterm_ls() {")
        .nth(1)
        .and_then(|rest| rest.split("\n  }\n").next())
        .expect("the integration defines the wrapper");

    assert!(
        !body.contains("out=$("),
        "the wrapper captures the complete listing before showing it"
    );
    assert!(
        body.contains("| LC_ALL=C command sed"),
        "the palette rewrite is not a constant-memory byte stream"
    );
    assert!(
        body.contains("return ${pipestatus[1]}"),
        "the streaming pipeline no longer preserves the real ls status"
    );
    assert!(
        integration.contains("typeset -ga _metalterm_ls_sed=()"),
        "the reusable sed program is not rebuilt with the terminal theme"
    );
}
