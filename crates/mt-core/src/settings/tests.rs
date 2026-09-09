use super::*;

const HAND_WRITTEN: &str = "\
# my terminal
[appearance]
theme = \"ember\"   # warmer than graphite
block_depth = true

# everything below is mine
[mine]
favourite = \"a value this build has never heard of\"
";

/// §10's first acceptance criterion: a hand-written config survives a round trip
/// through the UI with its comments, key order and unknown keys intact.
#[test]
fn a_round_trip_preserves_comments_order_and_unknown_keys() {
    let mut doc = Document::parse(HAND_WRITTEN);
    doc.set("appearance", "theme", "\"abyss\"");
    let out = doc.to_string();

    assert!(out.contains("# my terminal"), "a comment was dropped");
    assert!(
        out.contains("theme = \"abyss\"   # warmer than graphite"),
        "the trailing comment did not survive the rewrite: {out}"
    );
    assert!(
        out.contains("favourite = \"a value this build has never heard of\""),
        "an unknown key was dropped"
    );
    assert!(
        out.find("theme").unwrap() < out.find("block_depth").unwrap(),
        "key order changed"
    );
    assert!(out.contains("# everything below is mine"));
}

#[test]
fn a_new_key_lands_under_its_own_table() {
    let mut doc = Document::parse(HAND_WRITTEN);
    doc.set("appearance", "command_gutter", "false");
    let out = doc.to_string();
    let gutter = out.find("command_gutter").expect("the key was not written");
    assert!(
        gutter > out.find("[appearance]").unwrap() && gutter < out.find("[mine]").unwrap(),
        "the key landed outside its table: {out}"
    );
}

/// A config that turned the old `Decay` toggle off still has decay off.
///
/// The `true` half is the control: without it, a migration that fired unconditionally
/// would pass the `false` half and look exactly like a working one. The third case is
/// the one that makes it a migration rather than a rename — the old toggle beat the
/// mode, so `decay = false` alongside a named `delete_mode` still reads as `off`.
#[test]
fn the_old_decay_toggle_becomes_the_erase_rows_off_chip() {
    let migrated = |text: &str| {
        let mut settings = Settings {
            document: Document::parse(text),
            path: None,
            stamp: None,
            invalid: Vec::new(),
        };
        settings.migrate();
        settings
    };

    let off = migrated("[motion]\ndecay = false\n");
    assert_eq!(
        off.get(Field::DecayMode),
        Value::Text(String::from("off")),
        "a config with the effect switched off got it switched back on"
    );

    let on = migrated("[motion]\ndecay = true\n");
    assert_eq!(
        on.get(Field::DecayMode),
        Field::DecayMode.default_value(),
        "a config that never switched it off had its mode overwritten"
    );

    let beats_the_mode = migrated("[motion]\ndecay = false\ndelete_mode = \"iris\"\n");
    assert_eq!(
        beats_the_mode.get(Field::DecayMode),
        Value::Text(String::from("off")),
        "the old toggle beat the mode, and the migration has to keep beating it"
    );

    // Idempotent: it runs on every load and on every reload, and a second pass over
    // its own output must not move anything.
    let mut twice = migrated("[motion]\ndecay = false\n");
    let once = twice.document.to_string();
    twice.migrate();
    assert_eq!(twice.document.to_string(), once);
    assert!(
        !once.contains("decay ="),
        "the dead key is still in the document: {once}"
    );
}

#[test]
fn the_removed_block_fold_key_leaves_with_the_feature() {
    let mut settings = Settings {
        document: Document::parse(
            "[motion]\nblock_fold = \"stagger\"\nfuture_motion = \"keep me\"\n",
        ),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };

    settings.migrate();
    let once = settings.document.to_string();
    settings.migrate();

    assert!(
        !once.contains("block_fold"),
        "the removed feature's key survived migration: {once}"
    );
    assert!(
        once.contains("future_motion = \"keep me\""),
        "an unrelated unknown setting was removed: {once}"
    );
    assert_eq!(
        settings.document.to_string(),
        once,
        "migration is not idempotent"
    );
}

#[test]
fn removed_commit_and_snap_keys_preserve_the_supported_spring_lift() {
    let mut settings = Settings {
        document: Document::parse("[motion]\nnew_line = \"snap\"\ncommit = \"ripple\"\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    settings.migrate();
    settings.revalidate();

    assert_eq!(
        settings.get(Field::FeedLift),
        Value::Text(String::from("spring"))
    );
    let migrated = settings.document.to_string();
    assert!(!migrated.contains("new_line"));
    assert!(!migrated.contains("commit ="));
}

#[test]
fn other_removed_new_line_modes_keep_the_smooth_lift_default() {
    for legacy in ["off", "slide", "stagger", "glow", "focus", "recede"] {
        let mut settings = Settings {
            document: Document::parse(&format!("[motion]\nnew_line = \"{legacy}\"\n")),
            path: None,
            stamp: None,
            invalid: Vec::new(),
        };
        settings.migrate();
        settings.revalidate();

        assert_eq!(
            settings.get(Field::FeedLift),
            Value::Text(String::from("smooth")),
            "legacy {legacy} changed the feed curve"
        );
        assert!(!settings.document.to_string().contains("new_line"));
    }
}

#[test]
fn an_explicit_buffer_lift_wins_over_the_removed_new_line_key() {
    let mut settings = Settings {
        document: Document::parse(
            "[motion]\nfeed_lift = \"off\"\nnew_line = \"snap\"\ncommit = \"carry\"\n",
        ),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    settings.migrate();
    settings.revalidate();

    assert_eq!(
        settings.get(Field::FeedLift),
        Value::Text(String::from("off"))
    );
    let migrated = settings.document.to_string();
    assert!(!migrated.contains("new_line"));
    assert!(!migrated.contains("commit ="));
}

#[test]
fn legacy_cursor_snap_becomes_the_off_chip() {
    let mut settings = Settings {
        document: Document::parse("[motion]\ncursor_motion = \"snap\"\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };

    settings.migrate();
    settings.revalidate();

    assert_eq!(
        settings.get(Field::CursorMotion),
        Value::Text(String::from("off"))
    );
    assert_eq!(
        choices(Field::CursorMotion)[0],
        ("off", Value::Text(String::from("off")))
    );
    assert!(
        settings
            .document
            .to_string()
            .contains("cursor_motion = \"off\"")
    );
}

#[test]
fn buffer_lift_is_one_live_off_smooth_spring_row() {
    assert_eq!(Field::FeedLift.path(), ("motion", "feed_lift"));
    assert_eq!(Field::FeedLift.section(), Section::Motion);
    assert_eq!(Field::FeedLift.apply(), Apply::Live);
    assert_eq!(Field::FeedLift.label(), "Buffer lift");
    assert_eq!(
        Field::FeedLift.default_value(),
        Value::Text(String::from("smooth"))
    );
    assert_eq!(control_of(Field::FeedLift), Control::Chips);
    assert_eq!(
        choices(Field::FeedLift),
        vec![
            ("off", Value::Text(String::from("off"))),
            ("smooth", Value::Text(String::from("smooth"))),
            ("spring", Value::Text(String::from("spring"))),
        ]
    );
}

#[test]
fn scroll_smoothing_is_a_default_on_live_opt_out() {
    let field = Field::SmoothScrolling;
    assert_eq!(field.path(), ("scroll", "smooth"));
    assert_eq!(field.section(), Section::Motion);
    assert_eq!(field.apply(), Apply::Live);
    assert_eq!(field.label(), "Smooth scrolling");
    assert_eq!(field.sublabel(), "disable for Mos or external scrollers");
    assert_eq!(field.default_value(), Value::Bool(true));
    assert_eq!(control_of(field), Control::Toggle);

    let mut settings = Settings::default();
    assert_eq!(settings.get(field), Value::Bool(true));
    assert!(settings.set(field, &Value::Bool(false)));
    assert_eq!(settings.get(field), Value::Bool(false));
    assert_eq!(settings.document.get("scroll", "smooth"), Some("false"));

    settings.reset_one(field);
    assert_eq!(settings.get(field), Value::Bool(true));
    assert_eq!(settings.document.get("scroll", "smooth"), None);

    let mut invalid = Settings {
        document: Document::parse("[scroll]\nsmooth = \"no\"\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    invalid.revalidate();
    assert!(invalid.is_invalid(field));
    assert_eq!(invalid.get(field), Value::Bool(true));
    assert!(invalid.document.to_string().contains("smooth = \"no\""));
}

/// The three legacy status rows collapse conservatively into one switch. A mixed config
/// means somebody explicitly disabled part of the motion, so the migration must not turn
/// that part back on. The removed `drop` spelling still counts as enabled, even though the
/// unified row resolves every enabled counter animation to Odometer in the renderer.
#[test]
fn the_old_status_rows_become_one_status_bar_animation_switch() {
    let migrated = |text: &str| {
        let mut settings = Settings {
            document: Document::parse(text),
            path: None,
            stamp: None,
            invalid: Vec::new(),
        };
        settings.migrate();
        settings.revalidate();
        settings
    };

    let all_on = migrated(
        "[motion]\nstatus_path = \"slide\"\nstatus_counters = \"drop\"\nstatus_reflow = \"on\"\n",
    );
    assert_eq!(
        all_on.get(Field::StatusBarAnimation),
        Value::Text(String::from("on"))
    );

    let mixed = migrated(
        "[motion]\nstatus_path = \"slide\"\nstatus_counters = \"off\"\nstatus_reflow = \"on\"\n",
    );
    assert_eq!(
        mixed.get(Field::StatusBarAnimation),
        Value::Text(String::from("off")),
        "a deliberately disabled legacy part was switched back on"
    );
    let migrated_text = mixed.document.to_string();
    assert!(migrated_text.contains("status_bar_animation = \"off\""));
    for key in ["status_path", "status_counters", "status_reflow"] {
        assert!(
            !migrated_text.contains(key),
            "legacy `{key}` survived the migration: {migrated_text}"
        );
    }

    let new_wins = migrated(
        "[motion]\nstatus_bar_animation = \"on\"\nstatus_path = \"off\"\nstatus_counters = \"off\"\nstatus_reflow = \"off\"\n",
    );
    assert_eq!(
        new_wins.get(Field::StatusBarAnimation),
        Value::Text(String::from("on")),
        "legacy keys overruled the unified setting"
    );

    let mut twice = mixed;
    let once = twice.document.to_string();
    twice.migrate();
    assert_eq!(
        twice.document.to_string(),
        once,
        "migration is not idempotent"
    );
}

#[test]
fn status_bar_animation_is_one_live_off_on_row() {
    assert_eq!(Field::StatusBarAnimation.section(), Section::Motion);
    assert_eq!(Field::StatusBarAnimation.apply(), Apply::Live);
    assert_eq!(Field::StatusBarAnimation.label(), "Status bar");
    assert_eq!(
        Field::StatusBarAnimation.sublabel(),
        "path, counters, and width changes"
    );
    assert_eq!(
        Field::StatusBarAnimation.default_value(),
        Value::Text(String::from("on"))
    );
    assert_eq!(control_of(Field::StatusBarAnimation), Control::Chips);
    assert_eq!(
        choices(Field::StatusBarAnimation),
        vec![
            ("off", Value::Text(String::from("off"))),
            ("on", Value::Text(String::from("on"))),
        ]
    );
}

#[test]
fn legacy_ui_zoom_is_read_and_migrated_to_appearance() {
    let mut settings = Settings {
        document: Document::parse("[typography]\nui_zoom = 1.15\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    assert_eq!(settings.get(Field::UiZoom), Value::Float(1.15));

    settings.set(Field::UiZoom, &Value::Float(1.3));
    let text = settings.document.to_string();
    assert!(text.contains("[appearance]"));
    assert!(text.contains("ui_scale = 1.3"));
    assert!(!text.contains("ui_zoom ="));
}

#[test]
fn a_missing_table_is_created_at_the_end() {
    let mut doc = Document::parse(HAND_WRITTEN);
    doc.set("renderer", "frame_cap", "\"display\"");
    let out = doc.to_string();
    assert!(out.contains("[renderer]"));
    assert!(out.trim_end().ends_with("frame_cap = \"display\""));
}

#[test]
fn energy_saving_is_a_live_renderer_toggle_that_defaults_off() {
    assert_eq!(Field::EnergySaving.default_value(), Value::Bool(false));
    assert_eq!(Field::EnergySaving.section(), Section::Renderer);
    assert_eq!(Field::EnergySaving.apply(), Apply::Live);
    assert_eq!(control_of(Field::EnergySaving), Control::Toggle);

    let mut settings = Settings {
        document: Document::parse(""),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    settings.set(Field::EnergySaving, &Value::Bool(false));
    assert_eq!(settings.get(Field::EnergySaving), Value::Bool(false));
    assert!(
        settings
            .document
            .to_string()
            .contains("[renderer]\nenergy_saving = false")
    );
}

#[test]
fn window_restoration_is_an_opt_in_startup_toggle() {
    assert_eq!(
        Field::WindowRestoreWindows.default_value(),
        Value::Bool(false)
    );
    assert_eq!(
        Field::WindowRestoreWindows.path(),
        ("window", "restore_windows")
    );
    assert_eq!(Field::WindowRestoreWindows.section(), Section::Appearance);
    assert_eq!(Field::WindowRestoreWindows.apply(), Apply::Startup);
    assert_eq!(
        Field::WindowRestoreWindows.apply_hint(),
        Some("applies on next launch")
    );
    assert_eq!(control_of(Field::WindowRestoreWindows), Control::Toggle);

    let mut settings = Settings {
        document: Document::parse(""),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    settings.set(Field::WindowRestoreWindows, &Value::Bool(true));
    assert_eq!(settings.get(Field::WindowRestoreWindows), Value::Bool(true));
    assert!(
        settings
            .document
            .to_string()
            .contains("[window]\nrestore_windows = true")
    );
}

#[test]
fn input_dock_is_a_new_session_toggle_that_defaults_on() {
    assert_eq!(Field::InputDock.default_value(), Value::Bool(true));
    assert_eq!(Field::InputDock.section(), Section::Shell);
    assert_eq!(Field::InputDock.apply(), Apply::Respawn);
    assert_eq!(Field::InputDock.apply_hint(), Some("restart required"));
    assert_eq!(control_of(Field::InputDock), Control::Toggle);

    let mut settings = Settings {
        document: Document::parse(""),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    settings.set(Field::InputDock, &Value::Bool(false));
    assert_eq!(settings.get(Field::InputDock), Value::Bool(false));
    assert!(
        settings
            .document
            .to_string()
            .contains("[shell]\ninput_dock = false")
    );
}

#[test]
fn option_modes_are_live_independent_and_layout_aware() {
    for field in [Field::LeftOption, Field::RightOption] {
        assert_eq!(field.default_value(), Value::Text(String::from("auto")));
        assert_eq!(field.section(), Section::Keys);
        assert_eq!(field.apply(), Apply::Live);
        assert_eq!(control_of(field), Control::Chips);
        assert_eq!(
            choices(field),
            vec![
                ("automatic", Value::Text(String::from("auto"))),
                ("macOS", Value::Text(String::from("native"))),
                ("Esc+", Value::Text(String::from("esc"))),
            ]
        );
    }

    assert!(MacosOptionMode::Auto.option_as_alt(true));
    assert!(!MacosOptionMode::Auto.option_as_alt(false));
    assert!(!MacosOptionMode::Native.option_as_alt(true));
    assert!(MacosOptionMode::Esc.option_as_alt(false));
    assert_eq!(
        MacosOptionMode::parse(&Value::Text(String::from("future-mode"))),
        MacosOptionMode::Auto,
        "unknown chips must fall back to the shipped mode"
    );

    let mut settings = Settings {
        document: Document::parse(""),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    settings.set(Field::LeftOption, &Value::Text(String::from("native")));
    settings.set(Field::RightOption, &Value::Text(String::from("esc")));
    assert_eq!(
        settings.get(Field::LeftOption),
        Value::Text(String::from("native"))
    );
    assert_eq!(
        settings.get(Field::RightOption),
        Value::Text(String::from("esc"))
    );
}

/// §7: reset removes the section's keys rather than writing the defaults in.
#[test]
fn removing_a_key_leaves_everything_else_alone() {
    let mut doc = Document::parse(HAND_WRITTEN);
    doc.remove("appearance", "theme");
    let out = doc.to_string();
    assert!(!out.contains("theme ="));
    assert!(out.contains("[appearance]"), "the table went with the key");
    assert!(out.contains("block_depth = true"));
    assert!(out.contains("# my terminal"));
}

/// A `#` inside a string is part of the value, not the start of a comment.
#[test]
fn a_hash_inside_a_string_is_not_a_comment() {
    let doc = Document::parse("[a]\nkey = \"tag#1\" # real comment\n");
    assert_eq!(doc.get("a", "key"), Some("\"tag#1\""));
    assert!(doc.to_string().contains("# real comment"));
}

#[test]
fn a_commented_out_pair_stays_a_comment() {
    let mut doc = Document::parse("[a]\n# key = 1\n");
    assert_eq!(doc.get("a", "key"), None);
    doc.set("a", "key", "2");
    let out = doc.to_string();
    assert!(
        out.contains("# key = 1"),
        "the comment was rewritten: {out}"
    );
    assert!(out.contains("key = 2"));
}

#[test]
fn values_round_trip_through_their_toml_forms() {
    for value in [
        Value::Bool(true),
        Value::Int(10_000),
        Value::Float(1.25),
        Value::Float(2.0),
        Value::Text(String::from("say \"hi\"")),
    ] {
        let toml = value.to_toml();
        assert_eq!(
            parse_value(&toml, &value),
            Some(value.clone()),
            "`{toml}` did not round-trip"
        );
    }
}

/// §7: an invalid value falls back to the default and is *reported*, never rewritten.
#[test]
fn an_invalid_value_falls_back_without_being_rewritten() {
    let mut settings = Settings {
        document: Document::parse("[typography]\nfont_size = \"enormous\"\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    settings.revalidate();
    assert!(settings.is_invalid(Field::FontSize));
    assert_eq!(
        settings.get(Field::FontSize),
        Field::FontSize.default_value()
    );
    assert!(
        settings.document.to_string().contains("\"enormous\""),
        "the user's value was overwritten"
    );
}

/// `Control::Text`'s model half, which is what the widget stands on.
///
/// Written as one test on purpose: the four things a text row has to do — hold a
/// value, report a bad one, reset alone and reset with its section — are the four the
/// `_` arms in this file quietly break. A text field that fell through
/// [`Field::default_value`]'s `_ => Value::Bool(false)` would report every string in
/// the file as `invalid in file`; one that fell through [`Field::section`]'s
/// `_ => Section::Renderer` would be missed by `reset_section(Section::Shell)`. Both
/// are silent, and both are here.
#[test]
fn a_text_field_holds_resets_and_reports_like_every_other_control() {
    let empty = || Settings {
        document: Document::parse(""),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };

    // It is text, and it ships empty — "whatever `$SHELL` says".
    assert_eq!(control_of(Field::ShellCommand), Control::Text);
    assert_eq!(
        Field::ShellCommand.default_value(),
        Value::Text(String::new())
    );
    assert_eq!(Field::ShellCommand.section(), Section::Shell);
    assert_eq!(Field::ShellCommand.apply(), Apply::Respawn);

    // Round trip, through the line model rather than around it.
    let mut settings = empty();
    settings.set(Field::ShellCommand, &Value::Text(String::from("/bin/bash")));
    assert_eq!(
        settings.get(Field::ShellCommand),
        Value::Text(String::from("/bin/bash"))
    );
    assert!(
        settings
            .document
            .to_string()
            .contains("command = \"/bin/bash\""),
        "the value did not reach the file: {}",
        settings.document
    );

    // A value the file cannot mean: reported, and the user's text left alone.
    let mut settings = Settings {
        document: Document::parse("[shell]\ncommand = 3\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    settings.revalidate();
    assert!(
        settings.is_invalid(Field::ShellCommand),
        "an unquoted value was accepted as text"
    );
    assert_eq!(
        settings.get(Field::ShellCommand),
        Field::ShellCommand.default_value()
    );
    assert!(
        settings.document.to_string().contains("command = 3"),
        "the user's value was overwritten"
    );

    // `⌘⇧R` on one row, and on the whole section. Both remove the key rather than
    // writing the default into it (§7), so the next default we ship is inherited.
    let mut settings = empty();
    settings.set(Field::ShellCommand, &Value::Text(String::from("/bin/bash")));
    settings.reset_one(Field::ShellCommand);
    assert_eq!(
        settings.get(Field::ShellCommand),
        Field::ShellCommand.default_value()
    );
    assert!(
        !settings.document.to_string().contains("command"),
        "reset_one wrote a default instead of removing the key: {}",
        settings.document
    );

    let mut settings = empty();
    settings.set(Field::ShellCommand, &Value::Text(String::from("/bin/bash")));
    settings.set(Field::Scrollback, &Value::Int(1_000));
    settings.reset_section(Section::Shell);
    assert_eq!(
        settings.get(Field::ShellCommand),
        Field::ShellCommand.default_value(),
        "reset_section(Shell) did not reach the shell's text row"
    );
    assert_eq!(
        settings.get(Field::Scrollback),
        Field::Scrollback.default_value()
    );
}

/// The footer's `Reset all` button, and the rule that makes it safe to press: it
/// **removes** every key this build knows (§7), so the config inherits the next
/// defaults we ship rather than being frozen at today's. A key we have never heard of
/// is not ours to delete, and neither are the comments around it.
#[test]
fn reset_all_removes_every_known_key_and_keeps_the_rest() {
    let mut settings = Settings {
        document: Document::parse(HAND_WRITTEN),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    settings.set(Field::Scrollback, &Value::Int(1_000));
    settings.set(Field::ShellCommand, &Value::Text(String::from("/bin/bash")));

    settings.reset_all();

    for field in Field::ALL {
        assert_eq!(
            settings.get(field),
            field.default_value(),
            "{field:?} survived reset_all"
        );
        let (table, key) = field.path();
        assert_eq!(
            settings.document.get(table, key),
            None,
            "reset_all wrote a default for {field:?} instead of removing the key"
        );
    }
    let out = settings.document.to_string();
    assert!(
        out.contains("favourite = \"a value this build has never heard of\""),
        "an unknown key went with the reset: {out}"
    );
    assert!(
        out.contains("# my terminal"),
        "a comment went with the reset: {out}"
    );
}

/// A legacy spelling is the same setting under an older name, so it has to go with the
/// reset. Left behind, `get` would read it straight back and the row would come back
/// to life on the next open.
#[test]
fn reset_all_takes_the_legacy_spellings_too() {
    let mut settings = Settings {
        document: Document::parse("[typography]\nui_zoom = 1.15\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    assert_eq!(settings.get(Field::UiZoom), Value::Float(1.15));

    settings.reset_all();

    assert_eq!(settings.get(Field::UiZoom), Field::UiZoom.default_value());
    assert!(
        !settings.document.to_string().contains("ui_zoom"),
        "the legacy key survived: {}",
        settings.document
    );
}

/// `invalid in file` is a report about keys that are now gone, so it has to be
/// recomputed rather than carried over — a row still marked invalid after its key was
/// removed accuses the user of a value they no longer have.
#[test]
fn reset_all_clears_the_invalid_report() {
    let mut settings = Settings {
        document: Document::parse("[typography]\nfont_size = \"enormous\"\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    settings.revalidate();
    assert!(
        settings.is_invalid(Field::FontSize),
        "the fixture is not invalid"
    );

    settings.reset_all();

    assert!(!settings.is_invalid(Field::FontSize));
}

/// The reset has to reach **disk**, and every other test here builds a `Settings` with
/// no path at all — where [`save`](Settings::save) returns on its first line. Without
/// this one, deleting the `self.save()` in `reset_fields` leaves all six reset tests
/// green while `Reset all` empties the screen and writes nothing: the next launch
/// reads the old config straight back. Found by review, not by a failure.
#[test]
fn reset_all_writes_the_file_it_emptied() {
    let dir = std::env::temp_dir().join(format!("mt-reset-all-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("settings.toml");
    let mut settings = Settings {
        document: Document::parse("[shell]\nscrollback = 1000\n\n[mine]\nfavourite = 1\n"),
        path: Some(path.clone()),
        stamp: None,
        invalid: Vec::new(),
    };

    settings.reset_all();

    let written = std::fs::read_to_string(&path).expect("reset_all did not write the file");
    assert!(
        !written.contains("scrollback"),
        "the reset never reached disk: {written}"
    );
    assert!(
        written.contains("favourite = 1"),
        "an unknown key was dropped on the way to disk: {written}"
    );
    // `save` also refreshes the stamp the one-second `mtime` poll compares against.
    // Left stale, the next poll would read the file back as if someone else had
    // changed it.
    assert!(settings.stamp.is_some(), "the reset left the stamp unset");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `⌘⇧R` resets the tab that is showing, and the tabs are not [`Section`]s — so the
/// shell hands over the exact set it drew. Whatever is not in that set stays.
#[test]
fn reset_fields_touches_only_the_fields_it_is_given() {
    let mut settings = Settings {
        document: Document::parse(""),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    settings.set(Field::Scrollback, &Value::Int(1_000));
    settings.set(Field::ShellCommand, &Value::Text(String::from("/bin/bash")));

    settings.reset_fields([Field::Scrollback]);

    assert_eq!(
        settings.get(Field::Scrollback),
        Field::Scrollback.default_value()
    );
    assert_eq!(
        settings.get(Field::ShellCommand),
        Value::Text(String::from("/bin/bash")),
        "a field nobody named was reset"
    );
}

/// An empty text row reads as the program a session would actually start, so the
/// screen has something to draw. The value in the file stays empty — the placeholder
/// is a reading, not a write.
#[test]
fn an_unset_shell_reads_as_the_shell_that_would_run() {
    let shown = format_value(Field::ShellCommand, &Value::Text(String::new()));
    assert!(
        !shown.is_empty() && shown.starts_with('/'),
        "an unset shell row reads as {shown:?}"
    );
    assert_eq!(
        shown,
        crate::pty::default_shell().to_string_lossy(),
        "the placeholder is not the program that would run"
    );
    assert_eq!(
        format_value(Field::ShellCommand, &Value::Text(String::from("/bin/bash"))),
        "/bin/bash"
    );
}

/// §7's atomic write: the temp file lands in the target's own directory — a rename
/// across filesystems is not atomic — and nothing is left behind.
#[test]
fn an_atomic_write_replaces_the_file_and_leaves_no_temp() {
    let dir = std::env::temp_dir().join(format!("mt-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("settings.toml");

    write_atomic(&path, "[appearance]\ntheme = \"ember\"\n").expect("first write");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "[appearance]\ntheme = \"ember\"\n"
    );

    write_atomic(&path, "[appearance]\ntheme = \"abyss\"\n").expect("second write");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "[appearance]\ntheme = \"abyss\"\n"
    );

    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .filter(|name| name != "settings.toml")
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files were left behind: {leftovers:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// §1.3 and §3: every field is in a section, and no section is empty.
#[test]
fn every_section_has_at_least_one_row() {
    for section in Section::ALL {
        assert!(
            Field::ALL.iter().any(|field| field.section() == section),
            "{section:?} would render as an empty section"
        );
    }
}

#[test]
fn thousands_are_spaced_the_way_the_design_writes_them() {
    assert_eq!(thousands(10_000), "10 000");
    assert_eq!(thousands(500), "500");
    assert_eq!(thousands(1_250_000), "1 250 000");
}

/// `UI scale` is a stepper, like the text size directly above it, and prints one
/// decimal at every stop — `1` would read as a count rather than a multiplier.
#[test]
fn ui_scale_reads_as_a_multiplier_at_every_stop() {
    assert_eq!(control_of(Field::UiZoom), Control::Stepper);
    let (min, max, step) = range(Field::UiZoom);
    assert_eq!((min, max, step), (0.9, 1.3, 0.1));
    assert_eq!(format_value(Field::UiZoom, &Value::Float(0.9)), "0.9×");
    assert_eq!(format_value(Field::UiZoom, &Value::Float(1.0)), "1.0×");
    assert_eq!(format_value(Field::UiZoom, &Value::Float(1.3)), "1.3×");
}

#[test]
fn line_height_has_the_warp_like_default_and_ghostty_compatible_floor() {
    assert_eq!(Field::LineHeight.default_value(), Value::Float(1.2));
    assert_eq!(control_of(Field::LineHeight), Control::Stepper);
    assert_eq!(range(Field::LineHeight), (1.0, 1.4, 0.05));
    assert_eq!(format_value(Field::LineHeight, &Value::Float(1.0)), "1.00×");
    assert_eq!(format_value(Field::LineHeight, &Value::Float(1.2)), "1.20×");

    let below = Settings {
        document: Document::parse("[typography]\nline_height = 0.2\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    let above = Settings {
        document: Document::parse("[typography]\nline_height = 9.0\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    assert_eq!(below.get(Field::LineHeight), Value::Float(1.0));
    assert_eq!(above.get(Field::LineHeight), Value::Float(1.4));

    let between_stops = Settings {
        document: Document::parse("[typography]\nline_height = 1.23\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    assert_eq!(between_stops.get(Field::LineHeight), Value::Float(1.25));
    assert_eq!(normalize_line_height(1.200_000_000_000_000_2), 1.2);
    assert_eq!(normalize_line_height(f64::NAN), 1.2);
}

#[test]
fn command_duration_steps_from_always_through_thresholds_to_off() {
    assert_eq!(
        Field::CommandDuration.default_value(),
        Value::Float(COMMAND_DURATION_DEFAULT_SECONDS)
    );
    assert_eq!(control_of(Field::CommandDuration), Control::Stepper);
    assert_eq!(
        range(Field::CommandDuration),
        (0.0, COMMAND_DURATION_OFF_VALUE, 0.5)
    );
    assert_eq!(
        stepper_stops(Field::CommandDuration),
        Some(COMMAND_DURATION_STOPS.as_slice())
    );
    assert_eq!(
        format_value(Field::CommandDuration, &Value::Float(0.0)),
        "Always"
    );
    assert_eq!(
        format_value(Field::CommandDuration, &Value::Float(0.5)),
        "0.5 s"
    );
    assert_eq!(
        format_value(Field::CommandDuration, &Value::Float(1.0)),
        "1 s"
    );
    assert_eq!(
        format_value(Field::CommandDuration, &Value::Float(10.0)),
        "10 s"
    );
    assert_eq!(
        format_value(
            Field::CommandDuration,
            &Value::Float(COMMAND_DURATION_OFF_VALUE)
        ),
        "off"
    );

    let hand_edited = Settings {
        document: Document::parse("[appearance]\ncommand_duration_threshold = 1.26\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    assert_eq!(hand_edited.get(Field::CommandDuration), Value::Float(1.5));
    assert_eq!(normalize_command_duration_setting(2.6), 3.0);
    assert_eq!(normalize_command_duration_setting(4.0), 5.0);
    assert_eq!(normalize_command_duration_setting(-2.0), 0.0);
    assert_eq!(
        normalize_command_duration_setting(90.0),
        COMMAND_DURATION_OFF_VALUE
    );
    assert_eq!(
        normalize_command_duration_setting(f64::NAN),
        COMMAND_DURATION_DEFAULT_SECONDS
    );
    assert_eq!(command_duration_threshold_seconds(0.0), Some(0.0));
    assert_eq!(command_duration_threshold_seconds(10.0), Some(10.0));
    assert_eq!(command_duration_threshold_ms(0.5), Some(500));
    assert_eq!(
        command_duration_threshold_seconds(COMMAND_DURATION_OFF_VALUE),
        None
    );
    assert_eq!(
        command_duration_threshold_ms(COMMAND_DURATION_OFF_VALUE),
        None
    );

    let mut value = COMMAND_DURATION_STOPS[0];
    for expected in COMMAND_DURATION_STOPS.into_iter().skip(1) {
        value = nudge_stepper_value(Field::CommandDuration, value, 1);
        assert_eq!(value, expected);
    }
    assert_eq!(
        nudge_stepper_value(Field::CommandDuration, value, 1),
        COMMAND_DURATION_OFF_VALUE
    );
    for expected in COMMAND_DURATION_STOPS.into_iter().rev().skip(1) {
        value = nudge_stepper_value(Field::CommandDuration, value, -1);
        assert_eq!(value, expected);
    }
    assert_eq!(nudge_stepper_value(Field::CommandDuration, value, -1), 0.0);
}

#[test]
fn every_stepper_disables_only_the_button_beyond_its_endpoints() {
    for field in Field::ALL
        .into_iter()
        .filter(|field| control_of(*field) == Control::Stepper)
    {
        let (min, max, _) = range(field);
        assert!(!can_nudge_stepper_value(field, min, -1), "{field:?} −");
        assert!(can_nudge_stepper_value(field, min, 1), "{field:?} +");
        assert!(can_nudge_stepper_value(field, max, -1), "{field:?} −");
        assert!(!can_nudge_stepper_value(field, max, 1), "{field:?} +");
    }
}

/// A chip row reads as its chip's label — the fallback used to assume `Value::Text`
/// and hand back an empty string for anything else.
#[test]
fn a_chip_rows_value_reads_as_its_label() {
    assert_eq!(
        format_value(Field::CursorShape, &Value::Text(String::from("block"))),
        "block"
    );
    assert_eq!(
        format_value(Field::Scrollback, &Value::Int(10_000)),
        "10 000 lines"
    );
}

/// The form model is data about fields, so it belongs beside them. Both the AppKit
/// screen and the Metal one read it; a second copy is a second answer to "what does
/// this row do".
#[test]
fn every_field_declares_a_control_and_reads_back() {
    for field in Field::ALL {
        let value = field.default_value();
        let text = format_value(field, &value);
        assert!(!text.is_empty(), "{field:?} formats to nothing");
        match control_of(field) {
            Control::Chips => {
                let choices = choices(field);
                assert!(!choices.is_empty(), "{field:?} is a chip row with no chips");
                // Not §4's seven-chip cap: `Keypress` carries ten and `DecayMode`
                // nine, both deliberately and both noted where they are declared.
                // What must hold is that a chip's value identifies it — a duplicate
                // would make the selected chip ambiguous and `format_value` pick the
                // first of the two.
                for (index, (label, value)) in choices.iter().enumerate() {
                    assert!(
                        !choices[..index].iter().any(|(_, other)| other == value),
                        "{field:?} offers `{label}` twice over"
                    );
                }
            }
            Control::Slider | Control::Stepper => {
                let (min, max, step) = range(field);
                assert!(max > min, "{field:?} has an empty range");
                assert!(step > 0.0, "{field:?} has a zero step");
            }
            Control::Toggle => {
                assert!(value.as_bool().is_some(), "{field:?} is not a bool");
            }
            Control::Cards => assert_eq!(field, Field::Theme),
            // A text row stores text and nothing else: `parse_value` types the file's
            // value by the shape of the default, so a text control over a `Bool`
            // default would report every string in the file as `invalid in file`.
            // `Picker` is `Text` plus a list under it (`R9g-02`) — same storage.
            Control::Text | Control::Picker => {
                assert!(value.as_text().is_some(), "{field:?} is not text");
            }
        }
    }
}

#[test]
fn background_blur_is_a_bounded_radius_with_a_real_off_value() {
    assert_eq!(Field::BackgroundBlur.default_value(), Value::Int(0));
    assert_eq!(control_of(Field::BackgroundBlur), Control::Slider);
    assert_eq!(range(Field::BackgroundBlur), (0.0, 64.0, 1.0));
    assert_eq!(format_value(Field::BackgroundBlur, &Value::Int(0)), "Off");
    assert_eq!(format_value(Field::BackgroundBlur, &Value::Int(64)), "64");

    let mut clamped = Settings {
        document: Document::parse("[window]\nbackground_blur = 900\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    clamped.revalidate();
    assert_eq!(clamped.get(Field::BackgroundBlur), Value::Int(64));
    // The visible value is already 64, but the first write still has work to do: it
    // normalizes the out-of-range raw document. Repeating the exact stop is a true no-op,
    // which lets slider callers avoid a whole-application settings broadcast.
    assert!(clamped.set(Field::BackgroundBlur, &Value::Int(64)));
    assert!(!clamped.set(Field::BackgroundBlur, &Value::Int(64)));
    assert_eq!(
        clamped.document.get("window", "background_blur"),
        Some("64")
    );

    for (old, radius) in [
        ("off", 0),
        ("subtle", 16),
        ("medium", 32),
        ("strong", 48),
        ("full", 64),
        ("under-window", 64),
        ("under-page", 64),
        ("window", 64),
        ("sheet", 64),
        ("content", 64),
    ] {
        let mut migrated = Settings {
            document: Document::parse(&format!("[window]\nbackground_blur = \"{old}\"\n")),
            path: None,
            stamp: None,
            invalid: Vec::new(),
        };
        migrated.migrate();
        migrated.revalidate();
        assert_eq!(
            migrated.get(Field::BackgroundBlur),
            Value::Int(radius),
            "legacy `{old}`"
        );
    }

    let mut unknown = Settings {
        document: Document::parse("[window]\nbackground_blur = \"maximum-ish\"\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    unknown.migrate();
    unknown.revalidate();
    assert_eq!(unknown.get(Field::BackgroundBlur), Value::Int(0));
    assert_eq!(
        unknown.document.get("window", "background_blur"),
        Some("\"maximum-ish\"")
    );
}

#[test]
fn transparent_bars_default_on_and_round_trip_as_a_window_toggle() {
    assert_eq!(Field::TransparentBars.default_value(), Value::Bool(true));
    assert_eq!(
        Field::TransparentBars.path(),
        ("window", "transparent_bars")
    );
    assert_eq!(Field::TransparentBars.section(), Section::Appearance);
    assert_eq!(Field::TransparentBars.apply(), Apply::Live);
    assert_eq!(control_of(Field::TransparentBars), Control::Toggle);
    assert_eq!(Field::TransparentBars.label(), "Transparent bars");
    assert_eq!(
        Field::TransparentBars.sublabel(),
        "window opacity includes header and status"
    );

    let mut settings = Settings::default();
    assert_eq!(settings.get(Field::TransparentBars), Value::Bool(true));
    assert!(settings.set(Field::TransparentBars, &Value::Bool(false)));
    assert_eq!(settings.get(Field::TransparentBars), Value::Bool(false));
    assert_eq!(
        settings.document.get("window", "transparent_bars"),
        Some("false")
    );
    assert!(!settings.set(Field::TransparentBars, &Value::Bool(false)));
}

/// §5: labels are 1–3 words with no trailing colon; sub-labels are ≤ 6 lower-case
/// words.
#[test]
fn the_copy_rules_hold() {
    for field in Field::ALL {
        let label = field.label();
        assert!(!label.ends_with(':'), "`{label}` has a trailing colon");
        let words = label.split_whitespace().count();
        assert!((1..=3).contains(&words), "`{label}` is {words} words");

        // Lower case means "does not start a sentence", not "contains no acronym":
        // `DECSCUSR` is the name of a thing and lowercasing it would be a different
        // and wrong claim, wherever in the clause it falls.
        let sub = field.sublabel();
        let first = sub.split_whitespace().next().unwrap_or_default();
        let acronym = first.len() > 1 && first.chars().all(|c| c.is_uppercase() || c == '_');
        assert!(
            acronym || sub.starts_with(|c: char| c.is_lowercase()),
            "`{sub}` is not lower case"
        );
        // The `·` joins two clauses; it is punctuation, not one of the six words.
        assert!(
            sub.split_whitespace().filter(|w| *w != "\u{b7}").count() <= 6,
            "`{sub}` is longer than six words"
        );
        assert!(!sub.contains('!'), "`{sub}` has an exclamation mark");
    }
}

/// `shell.startup_command` says so when the shell a session would start reads none of
/// it — the row's answer to `R9e-04`.
///
/// The **effective** shell decides it, not the configured string: an empty
/// `shell.command` falls through to `$SHELL`, so a machine whose `$SHELL` is
/// `/bin/tcsh` and whose config names nothing is exactly the silently-inert case.
/// Driven through `Settings` rather than by calling the predicate with a string, so a
/// note wired to the wrong key would show.
#[test]
fn the_startup_command_row_says_when_the_shell_will_not_run_it() {
    let with = |shell: &str| {
        let mut settings = Settings {
            document: Document::parse(""),
            path: None,
            stamp: None,
            invalid: Vec::new(),
        };
        settings.set(Field::ShellCommand, &Value::Text(String::from(shell)));
        row_note(Field::ShellStartupCommand, &settings)
    };
    for integrated in [
        "/bin/zsh",
        "/bin/bash",
        "/usr/local/bin/fish",
        "/opt/homebrew/bin/bash",
        "/opt/homebrew/bin/nu",
    ] {
        assert_eq!(
            with(integrated),
            Field::ShellStartupCommand.sublabel(),
            "{integrated} has an integration and the row hedged anyway"
        );
    }
    for bare in ["/bin/tcsh", "/bin/ksh", "/usr/bin/login", "/bin/sh"] {
        assert_eq!(
            with(bare),
            "needs zsh, bash, fish or nu",
            "{bare} evaluates no METALTERM_STARTUP and the row said nothing"
        );
    }

    // The predicate itself, on the two shapes a path takes.
    assert!(shell_runs_startup_command("zsh"));
    assert!(!shell_runs_startup_command(""));
    // Every note the row can draw is one this build actually offers to draw.
    assert_eq!(
        row_notes(Field::ShellStartupCommand),
        vec![
            Field::ShellStartupCommand.sublabel(),
            "needs zsh, bash, fish or nu"
        ]
    );
    // And only the rows that have something to hedge about do: `row_note` is the
    // sub-label everywhere else. `WindowOpacity` **was** the other one and is not any
    // more — `R9h-02` gave the substrate its own alpha, so the setting works on all
    // twenty-two palettes and there is nothing left to hedge. It is in this sweep
    // deliberately: if the caveat ever comes back without the mechanism coming back
    // with it, this is what says so.
    for field in Field::ALL {
        if matches!(field, Field::ShellStartupCommand) {
            continue;
        }
        assert_eq!(row_notes(field), vec![field.sublabel()], "{field:?}");
    }
    // The same fact from the side the UI reads: whatever palette is configured, the
    // opacity row draws its own sub-label. A material theme is the case that used to
    // differ (`R9e-06`'s `flat palettes only`).
    for key in [
        "anodised-obsidian",
        "smoked-glass",
        "bone-china",
        "metalterm",
        "graphite",
    ] {
        let mut settings = Settings::default();
        settings.set(Field::Theme, &Value::Text(String::from(key)));
        assert_eq!(
            row_note(Field::WindowOpacity, &settings),
            Field::WindowOpacity.sublabel(),
            "the opacity row still hedges on {key}"
        );
    }
}

/// `Apply` is drawn, and it says what the call sites say.
///
/// The classification itself is measured in `mt-gpu` —
/// `regrid_rows_move_the_grid_and_no_live_row_does` drives `apply_setting` and
/// watches `GridLayout` — because a table asserting its own contents here would be the
/// documentation `R9e-01` found: `apply()` had one caller, a test, and both non-`Live`
/// variants were prose.
#[test]
fn every_row_that_defers_its_change_carries_a_tag_saying_so() {
    let tagged: Vec<(Field, &str)> = Field::ALL
        .into_iter()
        .filter_map(|field| field.apply_hint().map(|hint| (field, hint)))
        .collect();
    assert_eq!(
        tagged,
        vec![
            (Field::UiZoom, "resizes the grid"),
            (Field::WindowRestoreWindows, "applies on next launch"),
            (Field::FontSize, "resizes the grid"),
            (Field::LineHeight, "resizes the grid"),
            (Field::FontFamily, "resizes the grid"),
            (Field::ShellCommand, "applies to new tabs"),
            (Field::InputDock, "restart required"),
            (Field::ShellWorkingDirectory, "applies to new tabs"),
            (Field::ShellStartupCommand, "applies to new tabs"),
        ],
        "the rows whose change does not land where the user is looking"
    );
    // The other side of it: a `Live` row draws no tag at all. Twenty-seven tags would
    // say nothing about any of them.
    for field in Field::ALL {
        assert_eq!(
            field.apply_hint().is_none(),
            field.apply() == Apply::Live,
            "{field:?} disagrees with its own `Apply`"
        );
    }
}

/// A hand-written config file with a scrollback value beyond the UI slider's range
/// (which is 0–50,000) must clamp to the range, not flow through unclamped to
/// Screen::set_scrollback_limit.
#[test]
fn a_hand_edited_scrollback_value_beyond_the_slider_range_is_clamped() {
    let settings = Settings {
        document: Document::parse("[shell]\nscrollback = 10000000\n"),
        path: None,
        stamp: None,
        invalid: Vec::new(),
    };
    let value = settings.get(Field::Scrollback);
    assert_eq!(
        value,
        Value::Int(50_000),
        "must clamp to the same range the UI slider uses (0–50,000)"
    );
}

#[test]
fn confirm_close_defaults_safe_and_parses_all_three_policies() {
    assert_eq!(
        Field::WindowConfirmClose.default_value(),
        Value::Text(String::from("running"))
    );
    for (stored, expected) in [
        ("never", ConfirmCloseMode::Never),
        ("running", ConfirmCloseMode::Running),
        ("always", ConfirmCloseMode::Always),
        ("future-value", ConfirmCloseMode::Running),
    ] {
        assert_eq!(
            ConfirmCloseMode::parse(&Value::Text(String::from(stored))),
            expected
        );
    }
}
