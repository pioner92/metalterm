//! User-authored flat themes and import adapters.
//!
//! Nothing in this module runs implicitly. Callers deliberately enter it only after the
//! Custom settings tab is opened or a `custom:` theme is selected, keeping the built-in
//! startup and render paths byte-for-byte free of filesystem work.

use std::collections::BinaryHeap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::Theme;

pub const KEY_PREFIX: &str = "custom:";
const MAX_THEME_BYTES: u64 = 64 * 1024;
pub const MAX_THEMES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeFormat {
    Ghostty,
    Kitty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomTheme {
    pub key: String,
    pub name: String,
    pub note: String,
    pub theme: Theme,
    pub ansi: [u32; 16],
    pub source: PathBuf,
    pub format: ThemeFormat,
}

impl CustomTheme {
    #[must_use]
    pub fn slug(&self) -> &str {
        self.key.strip_prefix(KEY_PREFIX).unwrap_or(&self.key)
    }
}

#[derive(Default)]
struct Parsed {
    name: Option<String>,
    note: Option<String>,
    background: Option<u32>,
    foreground: Option<u32>,
    dim: Option<u32>,
    accent: Option<u32>,
    link: Option<u32>,
    warning: Option<u32>,
    error: Option<u32>,
    success: Option<u32>,
    colours: [Option<u32>; 16],
}

#[must_use]
pub fn themes_dir() -> Option<PathBuf> {
    Some(crate::settings::config_dir()?.join("themes"))
}

/// Scan the custom directory. This is intentionally explicit and bounded.
pub fn load_directory(path: &Path) -> io::Result<(Vec<CustomTheme>, usize)> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(error) => return Err(error),
    };
    // Keep the lexicographically first bounded set rather than `take(MAX_THEMES)` from
    // `read_dir`'s unspecified order. A huge directory can cost explicit scan time, but
    // never unbounded memory, and opening it twice produces the same catalogue.
    let mut paths = BinaryHeap::with_capacity(MAX_THEMES + 1);
    let mut rejected = 0;
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(_) => {
                rejected += 1;
                continue;
            }
        };
        if !path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("theme"))
        {
            continue;
        }
        if paths.len() < MAX_THEMES {
            paths.push(path);
        } else {
            rejected += 1;
            if paths.peek().is_some_and(|largest| path < *largest) {
                paths.pop();
                paths.push(path);
            }
        }
    }
    let mut paths = paths.into_vec();
    paths.sort_unstable();
    let mut themes = Vec::with_capacity(paths.len());
    for path in paths {
        match load_file(&path) {
            Ok(theme)
                if !themes
                    .iter()
                    .any(|loaded: &CustomTheme| loaded.key == theme.key) =>
            {
                themes.push(theme);
            }
            Ok(_) | Err(_) => rejected += 1,
        }
    }
    Ok((themes, rejected))
}

/// Load the canonical file for a persisted `custom:<slug>` key without scanning.
pub fn load_key(path: &Path, key: &str) -> io::Result<CustomTheme> {
    let slug = key
        .strip_prefix(KEY_PREFIX)
        .filter(|slug| valid_slug(slug))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid custom theme key"))?;
    load_file(&path.join(format!("{slug}.theme")))
}

pub fn load_file(path: &Path) -> io::Result<CustomTheme> {
    // Validate the opened handle, not the path before opening it: otherwise a concurrent
    // replacement between `metadata` and `open` could turn a small regular file into a
    // pipe or a different object.
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_THEME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "theme must be a regular file no larger than 64 KiB",
        ));
    }
    let mut source = String::with_capacity(metadata.len() as usize);
    file.take(MAX_THEME_BYTES + 1).read_to_string(&mut source)?;
    if source.len() as u64 > MAX_THEME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "theme must be no larger than 64 KiB",
        ));
    }
    let slug = slug_from_path(path)?;
    parse(&source, &slug, path.to_path_buf())
}

/// Import Ghostty or Kitty syntax and write a normalized, editable `.theme` file.
pub fn import_file(source: &Path, destination: &Path) -> io::Result<PathBuf> {
    let imported = load_file(source)?;
    fs::create_dir_all(destination)?;
    create_unique(
        destination,
        imported.slug(),
        &serialize(
            &imported.name,
            &imported.note,
            &imported.theme,
            imported.ansi,
        ),
    )
}

/// Create an editable theme initialized from the active palette.
pub fn create_template(destination: &Path, active: Theme, ansi: [u32; 16]) -> io::Result<PathBuf> {
    fs::create_dir_all(destination)?;
    create_unique(
        destination,
        "my-theme",
        &serialize("My Theme", "custom flat theme", &active, ansi),
    )
}

fn parse(source: &str, slug: &str, path: PathBuf) -> io::Result<CustomTheme> {
    let mut parsed = Parsed::default();
    let mut saw_ghostty_palette = false;
    let mut saw_kitty_colour = false;

    for raw in source.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = if let Some((key, value)) = line.split_once('=') {
            (key.trim(), value.trim())
        } else if let Some((key, value)) = line.split_once(char::is_whitespace) {
            (key.trim(), value.trim())
        } else {
            continue;
        };
        let value = value.split(" #").next().unwrap_or(value).trim();
        match key {
            "name" => parsed.name = clean_text(value),
            "note" => parsed.note = clean_text(value),
            "background" => parsed.background = parse_colour(value),
            "foreground" => parsed.foreground = parse_colour(value),
            "dim" => parsed.dim = parse_colour(value),
            "accent" => parsed.accent = parse_colour(value),
            "link" => parsed.link = parse_colour(value),
            "warning" => parsed.warning = parse_colour(value),
            "error" => parsed.error = parse_colour(value),
            "success" => parsed.success = parse_colour(value),
            "palette" => {
                let Some((index, colour)) = value.split_once('=') else {
                    continue;
                };
                if let Ok(index) = index.trim().parse::<usize>()
                    && index < 16
                {
                    let colour = parse_colour(colour.trim());
                    saw_ghostty_palette |= colour.is_some();
                    parsed.colours[index] = colour;
                }
            }
            _ => {
                if let Some(index) = key
                    .strip_prefix("color")
                    .and_then(|v| v.parse::<usize>().ok())
                    && index < 16
                {
                    let colour = parse_colour(value);
                    saw_kitty_colour |= colour.is_some();
                    parsed.colours[index] = colour;
                }
            }
        }
    }

    let required = |value: Option<u32>, field: &str| {
        value.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("theme is missing a valid {field} colour"),
            )
        })
    };
    let bg = required(parsed.background, "background")?;
    let fg = required(parsed.foreground, "foreground")?;
    let err = required(parsed.error.or(parsed.colours[1]), "error/red/color1")?;
    let ok = required(parsed.success.or(parsed.colours[2]), "success/green/color2")?;
    let warn = required(
        parsed.warning.or(parsed.colours[3]),
        "warning/yellow/color3",
    )?;
    let link = required(parsed.link.or(parsed.colours[4]), "link/blue/color4")?;
    let accent = required(parsed.accent.or(parsed.colours[5]), "accent/magenta/color5")?;
    let dim = parsed
        .dim
        .or(parsed.colours[8])
        .unwrap_or(parsed.colours[0].unwrap_or(fg));
    let name = parsed.name.unwrap_or_else(|| title_from_slug(slug));
    let note = parsed
        .note
        .unwrap_or_else(|| "imported flat theme".to_string());
    let format = if saw_kitty_colour && !saw_ghostty_palette {
        ThemeFormat::Kitty
    } else {
        ThemeFormat::Ghostty
    };

    let theme = Theme {
        // Runtime identity is kept by `CustomTheme::key`; these static labels avoid
        // leaking user strings merely to preserve `Theme`'s compact Copy ABI.
        key: "custom",
        name: "Custom",
        note: "user theme",
        bg,
        fg,
        dim,
        accent,
        link,
        warn,
        err,
        ok,
        material: None,
    };
    let mut ansi = theme.ansi();
    for (index, colour) in parsed.colours.into_iter().enumerate() {
        if let Some(colour) = colour {
            ansi[index] = colour;
        }
    }
    Ok(CustomTheme {
        key: format!("{KEY_PREFIX}{slug}"),
        name,
        note,
        theme,
        ansi,
        source: path,
        format,
    })
}

fn parse_colour(value: &str) -> Option<u32> {
    let hex = value.trim().strip_prefix('#').unwrap_or(value.trim());
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16)
        .ok()
        .map(|rgb| (rgb << 8) | 0xff)
}

fn clean_text(value: &str) -> Option<String> {
    let text = value.trim().trim_matches('"').trim();
    (!text.is_empty()).then(|| text.chars().take(80).collect())
}

fn slug_from_path(path: &Path) -> io::Result<String> {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "theme filename is not UTF-8"))?;
    let slug = slugify(stem);
    (!slug.is_empty())
        .then_some(slug)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "theme filename has no name"))
}

fn slugify(input: &str) -> String {
    let mut slug = String::with_capacity(input.len().min(64));
    for character in input.chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            if slug.len() < 64 {
                slug.push(character);
            }
        } else if !slug.is_empty() && !slug.ends_with('-') && slug.len() < 64 {
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && slug
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn title_from_slug(slug: &str) -> String {
    slug.split('-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(char::to_uppercase)
                .into_iter()
                .flatten()
                .chain(chars)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn create_unique(directory: &Path, preferred: &str, contents: &str) -> io::Result<PathBuf> {
    let slug = slugify(preferred);
    for suffix in 1.. {
        let name = if suffix == 1 {
            slug.clone()
        } else {
            format!("{slug}-{suffix}")
        };
        let path = directory.join(format!("{name}.theme"));
        match create_new(&path, contents) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    unreachable!()
}

fn create_new(path: &Path, contents: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    if let Err(error) = file
        .write_all(contents.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

fn serialize(name: &str, note: &str, theme: &Theme, ansi: [u32; 16]) -> String {
    let hex = |colour: u32| format!("#{:06x}", colour >> 8);
    let mut out = format!(
        "# Metalterm custom flat theme. Compatible with Ghostty palette syntax.\n\
         name = {name}\n\
         note = {note}\n\
         background = {}\n\
         foreground = {}\n\
         dim = {}\n\
         accent = {}\n\
         link = {}\n\
         warning = {}\n\
         error = {}\n\
         success = {}\n",
        hex(theme.bg),
        hex(theme.fg),
        hex(theme.dim),
        hex(theme.accent),
        hex(theme.link),
        hex(theme.warn),
        hex(theme.err),
        hex(theme.ok)
    );
    for (index, colour) in ansi.into_iter().enumerate() {
        out.push_str(&format!("palette = {index}={}\n", hex(colour)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const GHOSTTY: &str = "background = #101112\nforeground = #f0f1f2\npalette = 0=#111111\npalette = 1=#aa0000\npalette = 2=#00aa00\npalette = 3=#aaaa00\npalette = 4=#0000aa\npalette = 5=#aa00aa\npalette = 8=#555555\n";
    const KITTY: &str = "background #101112\nforeground #f0f1f2\ncolor0 #111111\ncolor1 #aa0000\ncolor2 #00aa00\ncolor3 #aaaa00\ncolor4 #0000aa\ncolor5 #aa00aa\ncolor6 #00aabb\ncolor8 #555555\ncolor14 #12cdef\n";

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static SEQUENCE: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "metalterm-custom-theme-{label}-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, relative: &str, contents: &str) -> PathBuf {
            let path = self.0.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, contents).unwrap();
            path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn imports_ghostty_and_maps_semantic_roles() {
        let theme = parse(GHOSTTY, "night-drive", PathBuf::new()).unwrap();
        assert_eq!(theme.key, "custom:night-drive");
        assert_eq!(theme.name, "Night Drive");
        assert_eq!(theme.theme.bg, 0x1011_12ff);
        assert_eq!(theme.theme.dim, 0x5555_55ff);
        assert_eq!(theme.theme.link, 0x0000_aaff);
        assert_eq!(theme.ansi[8], 0x5555_55ff);
        assert_eq!(theme.format, ThemeFormat::Ghostty);
    }

    #[test]
    fn imports_kitty_and_ignores_unrelated_options() {
        let source = format!(
            "font_family Mono\nshell_integration = no-cursor\npalette = 0=invalid\n{KITTY}"
        );
        let theme = parse(&source, "kitty", PathBuf::new()).unwrap();
        assert_eq!(theme.theme.err, 0xaa00_00ff);
        assert_eq!(theme.theme.ok, 0x00aa_00ff);
        assert_eq!(theme.ansi[6], 0x00aa_bbff);
        assert_eq!(theme.ansi[14], 0x12cd_efff);
        assert_eq!(theme.format, ThemeFormat::Kitty);
    }

    #[test]
    fn persisted_key_cannot_escape_the_theme_directory() {
        assert!(!valid_slug("../settings"));
        assert!(!valid_slug("Night Theme"));
        assert!(valid_slug("night-theme-2"));

        let root = TestDir::new("direct-key");
        root.write("chosen.theme", GHOSTTY);
        root.write("settings.theme", "not a theme");
        assert_eq!(
            load_key(&root.0, "custom:chosen").unwrap().key,
            "custom:chosen"
        );
        assert_eq!(
            load_key(&root.0, "custom:../settings").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn missing_directory_is_empty_and_is_not_created() {
        let root = TestDir::new("missing-directory");
        let missing = root.0.join("themes");
        assert_eq!(load_directory(&missing).unwrap(), (Vec::new(), 0));
        assert!(!missing.exists(), "a read-only scan created the directory");
    }

    #[test]
    fn directory_load_is_sorted_filters_extensions_and_counts_rejections() {
        let root = TestDir::new("directory");
        root.write("Night Theme.theme", GHOSTTY);
        root.write("night-theme.theme", GHOSTTY);
        root.write("Zulu.THEME", KITTY);
        root.write("broken.theme", "background = #000000\n");
        root.write("ignored.conf", KITTY);

        let (themes, rejected) = load_directory(&root.0).unwrap();
        assert_eq!(
            themes
                .iter()
                .map(|theme| theme.key.as_str())
                .collect::<Vec<_>>(),
            ["custom:night-theme", "custom:zulu"]
        );
        assert_eq!(rejected, 2, "one duplicate and one invalid file");
    }

    #[test]
    fn directory_cap_is_deterministic_and_reported() {
        let root = TestDir::new("directory-cap");
        for index in (0..=MAX_THEMES).rev() {
            root.write(&format!("theme-{index:03}.theme"), GHOSTTY);
        }

        let (themes, rejected) = load_directory(&root.0).unwrap();
        assert_eq!(themes.len(), MAX_THEMES);
        assert_eq!(rejected, 1);
        assert_eq!(themes.first().unwrap().slug(), "theme-000");
        assert_eq!(themes.last().unwrap().slug(), "theme-255");
    }

    #[test]
    fn invalid_or_incomplete_colours_are_rejected() {
        for source in [
            "background = #xyzxyz\nforeground = #ffffff\n",
            "background = #000000\nforeground = #ffffff\npalette = 1=#ff0000\n",
            "background #000000\nforeground #ffffff\ncolor1 red\ncolor2 #00ff00\ncolor3 #ffff00\ncolor4 #0000ff\ncolor5 #ff00ff\n",
        ] {
            assert_eq!(
                parse(source, "invalid", PathBuf::new()).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn oversized_file_is_rejected_before_parsing() {
        let root = TestDir::new("oversized");
        let path = root.write("oversized.theme", &"x".repeat(MAX_THEME_BYTES as usize + 1));
        assert_eq!(
            load_file(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn kitty_import_is_normalized_and_never_overwrites() {
        let root = TestDir::new("import");
        let source = root.write("source/Dracula.conf", KITTY);
        let destination = root.0.join("destination");
        let before = fs::read(&source).unwrap();
        let expected = load_file(&source).unwrap();

        let first = import_file(&source, &destination).unwrap();
        let second = import_file(&source, &destination).unwrap();
        assert_eq!(first.file_name().unwrap(), "dracula.theme");
        assert_eq!(second.file_name().unwrap(), "dracula-2.theme");
        assert_eq!(
            fs::read(&source).unwrap(),
            before,
            "import changed its source"
        );

        let normalized = load_file(&first).unwrap();
        assert_eq!(normalized.name, expected.name);
        assert_eq!(normalized.theme, expected.theme);
        assert_eq!(normalized.ansi, expected.ansi);
        assert!(fs::read_to_string(first).unwrap().contains("palette = 15="));
    }

    #[test]
    fn generated_template_round_trips() {
        let theme = crate::default_theme();
        let mut ansi = theme.ansi();
        ansi[6] = 0x12ab_34ff;
        ansi[14] = 0xabcd_efff;
        let source = serialize("My Theme", "custom flat theme", &theme, ansi);
        let parsed = parse(&source, "my-theme", PathBuf::new()).unwrap();
        assert_eq!(parsed.name, "My Theme");
        assert_eq!(parsed.theme.bg, crate::default_theme().bg);
        assert_eq!(parsed.theme.fg, crate::default_theme().fg);
        let expected = crate::default_theme();
        assert_eq!(parsed.theme.dim, expected.dim);
        assert_eq!(parsed.theme.accent, expected.accent);
        assert_eq!(parsed.theme.link, expected.link);
        assert_eq!(parsed.theme.warn, expected.warn);
        assert_eq!(parsed.theme.err, expected.err);
        assert_eq!(parsed.theme.ok, expected.ok);
        assert_eq!(parsed.ansi, ansi);
    }

    #[test]
    fn template_creation_never_overwrites() {
        let root = TestDir::new("template");
        let theme = crate::default_theme();
        let first = create_template(&root.0, theme, theme.ansi()).unwrap();
        let second = create_template(&root.0, theme, theme.ansi()).unwrap();
        assert_eq!(first.file_name().unwrap(), "my-theme.theme");
        assert_eq!(second.file_name().unwrap(), "my-theme-2.theme");
        assert!(load_file(&first).is_ok());
    }
}
