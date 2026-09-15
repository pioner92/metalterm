//! The one `Settings` in the process.
//!
//! The design makes this a property of the application, not of a session: two tabs
//! and the settings window all read and write the same object. Before this, every
//! [`Renderer`](crate::Renderer) loaded its own copy and the one-second `mtime` poll was
//! the only thing bringing them back together — which made two tabs agree on a delay, and
//! only if the change round-tripped through the file.
//!
//! Thread-local rather than global for the same reason as [`GpuContext`](crate::context):
//! everything that touches it is main-thread-only by construction.

use std::cell::RefCell;
use std::rc::Rc;

use mt_core::CustomTheme;
use mt_core::settings::Settings;

pub type SharedSettings = Rc<RefCell<Settings>>;

struct CustomState {
    themes: Rc<[CustomTheme]>,
    status: Option<String>,
}

thread_local! {
    static STORE: RefCell<Option<SharedSettings>> = const { RefCell::new(None) };
    // `None` is the complete built-in-theme state. The Box keeps only one pointer in TLS:
    // no CustomState/Vec/Rc/String allocation, environment read, or filesystem read happens
    // until Custom is explicitly entered or a persisted `custom:` key is selected.
    static CUSTOM: RefCell<Option<Box<CustomState>>> = const { RefCell::new(None) };
}

/// The process's settings, read from disk on first use.
#[must_use]
pub fn shared() -> SharedSettings {
    STORE.with_borrow_mut(|slot| {
        Rc::clone(slot.get_or_insert_with(|| Rc::new(RefCell::new(Settings::load()))))
    })
}

/// Points the store at a fresh `Settings`. Tests only: they redirect `XDG_CONFIG_HOME`
/// per test, and a lazily-loaded store would otherwise hand the second test the first
/// test's file.
pub fn replace_for_tests(settings: Settings) {
    STORE.with_borrow_mut(|slot| *slot = Some(Rc::new(RefCell::new(settings))));
    CUSTOM.with_borrow_mut(|slot| *slot = None);
}

/// Replaces the already-loaded custom catalogue without touching disk. App integration
/// probes use this to model an edited selected theme whose key and background stay unchanged.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn replace_custom_themes_for_probe(themes: Vec<CustomTheme>) {
    CUSTOM.with_borrow_mut(|slot| {
        *slot = Some(Box::new(CustomState {
            themes: themes.into(),
            status: None,
        }));
    });
}

/// Resolve a theme without touching custom state for every built-in key.
#[must_use]
#[inline]
pub fn theme_by_key(key: &str) -> Option<mt_core::Theme> {
    if let Some(theme) = mt_core::theme::by_key(key) {
        return Some(theme);
    }
    if !key.starts_with(mt_core::custom_theme::KEY_PREFIX) {
        return None;
    }
    custom_theme_by_key(key).map(|(theme, _)| theme)
}

/// Resolve the visual theme and, for a custom theme, its exact imported ANSI table.
/// A built-in key takes exactly the original compile-time lookup path and returns before
/// any custom prefix check, thread-local access, allocation, or filesystem operation.
#[must_use]
#[inline]
pub fn resolved_theme(key: &str) -> Option<(mt_core::Theme, Option<[u32; 16]>)> {
    if let Some(theme) = mt_core::theme::by_key(key) {
        return Some((theme, None));
    }
    if !key.starts_with(mt_core::custom_theme::KEY_PREFIX) {
        return None;
    }
    custom_theme_by_key(key).map(|(theme, ansi)| (theme, Some(ansi)))
}

fn custom_theme_by_key(key: &str) -> Option<(mt_core::Theme, [u32; 16])> {
    if let Some(theme) = CUSTOM.with_borrow(|slot| {
        slot.as_ref()
            .and_then(|state| state.themes.iter().find(|theme| theme.key == key))
            .map(|theme| (theme.theme, theme.ansi))
    }) {
        return Some(theme);
    }

    // Persisted custom themes take the direct `<slug>.theme` path. Startup therefore
    // opens one known file and never scans the directory.
    let directory = mt_core::custom_theme::themes_dir()?;
    let loaded = mt_core::custom_theme::load_key(&directory, key).ok()?;
    let resolved = (loaded.theme, loaded.ansi);
    cache_loaded_custom(loaded);
    Some(resolved)
}

fn cache_loaded_custom(loaded: CustomTheme) {
    CUSTOM.with_borrow_mut(|slot| {
        let mut themes = slot
            .as_ref()
            .map_or_else(Vec::new, |state| state.themes.iter().cloned().collect());
        themes.retain(|candidate| candidate.key != loaded.key);
        if themes.len() >= mt_core::custom_theme::MAX_THEMES {
            // Direct persisted-key loads can name a valid file omitted by the bounded
            // catalogue. Keep the selected theme visible, but evict one older cached
            // entry so repeated manual key changes cannot grow process memory forever.
            themes.remove(0);
        }
        themes.push(loaded);
        let status = slot.as_mut().and_then(|state| state.status.take());
        *slot = Some(Box::new(CustomState {
            themes: themes.into(),
            status,
        }));
    });
}

/// Exact ANSI table carried by a loaded custom theme. Built-in callers return before
/// touching thread-local custom state.
#[must_use]
#[inline]
pub fn custom_ansi_by_key(key: &str) -> Option<[u32; 16]> {
    if !key.starts_with(mt_core::custom_theme::KEY_PREFIX) {
        return None;
    }
    custom_theme_by_key(key).map(|(_, ansi)| ansi)
}

/// Explicitly scan the custom directory. Called only by the Custom settings tab/actions.
pub fn reload_custom_themes() -> std::io::Result<(Rc<[CustomTheme]>, usize)> {
    let (themes, rejected) = match mt_core::custom_theme::themes_dir() {
        Some(directory) => mt_core::custom_theme::load_directory(&directory)?,
        None => (Vec::new(), 0),
    };
    let themes: Rc<[CustomTheme]> = themes.into();
    CUSTOM.with_borrow_mut(|slot| {
        let status = slot.as_mut().and_then(|state| state.status.take());
        *slot = Some(Box::new(CustomState {
            themes: Rc::clone(&themes),
            status,
        }));
    });
    Ok((themes, rejected))
}

/// Already-loaded themes. Does not initialize or scan anything.
#[must_use]
pub fn custom_themes() -> Option<Rc<[CustomTheme]>> {
    CUSTOM.with_borrow(|slot| slot.as_ref().map(|state| Rc::clone(&state.themes)))
}

pub fn set_custom_status(message: String) {
    CUSTOM.with_borrow_mut(|slot| {
        if let Some(state) = slot {
            state.status = Some(message);
        } else {
            *slot = Some(Box::new(CustomState {
                themes: Vec::new().into(),
                status: Some(message),
            }));
        }
    });
}

#[must_use]
pub fn custom_status() -> Option<String> {
    CUSTOM.with_borrow(|slot| slot.as_ref().and_then(|state| state.status.clone()))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn reset_custom() {
        CUSTOM.with_borrow_mut(|slot| *slot = None);
    }

    #[test]
    fn built_in_and_unknown_keys_do_not_initialize_custom_state() {
        reset_custom();
        let built_in = mt_core::theme::by_key("metalterm").unwrap();
        assert_eq!(resolved_theme("metalterm"), Some((built_in, None)));
        assert!(resolved_theme("not-a-theme").is_none());
        assert!(custom_ansi_by_key("metalterm").is_none());
        assert!(CUSTOM.with_borrow(Option::is_none));
    }

    #[test]
    fn cached_custom_theme_resolves_with_its_exact_ansi_table() {
        reset_custom();
        let theme = mt_core::Theme {
            key: "custom",
            name: "Custom",
            note: "user theme",
            material: None,
            ..mt_core::default_theme()
        };
        let mut ansi = theme.ansi();
        ansi[6] = 0x12cd_efff;
        ansi[14] = 0xabcd_efff;
        let custom = CustomTheme {
            key: "custom:cached".to_string(),
            name: "Cached".to_string(),
            note: "test theme".to_string(),
            theme,
            ansi,
            source: PathBuf::from("cached.theme"),
            format: mt_core::ThemeFormat::Kitty,
        };
        CUSTOM.with_borrow_mut(|slot| {
            *slot = Some(Box::new(CustomState {
                themes: vec![custom].into(),
                status: None,
            }));
        });

        assert_eq!(theme_by_key("custom:cached"), Some(theme));
        assert_eq!(custom_ansi_by_key("custom:cached"), Some(ansi));
        assert_eq!(resolved_theme("custom:cached"), Some((theme, Some(ansi))));
        reset_custom();
    }

    #[test]
    fn direct_custom_cache_never_grows_past_the_catalogue_limit() {
        reset_custom();
        let base = mt_core::Theme {
            key: "custom",
            name: "Custom",
            note: "user theme",
            material: None,
            ..mt_core::default_theme()
        };
        let themes = (0..mt_core::custom_theme::MAX_THEMES)
            .map(|index| CustomTheme {
                key: format!("custom:cached-{index}"),
                name: format!("Cached {index}"),
                note: "test theme".to_string(),
                theme: base,
                ansi: base.ansi(),
                source: PathBuf::from(format!("cached-{index}.theme")),
                format: mt_core::ThemeFormat::Ghostty,
            })
            .collect::<Vec<_>>();
        CUSTOM.with_borrow_mut(|slot| {
            *slot = Some(Box::new(CustomState {
                themes: themes.into(),
                status: Some("keep me".to_string()),
            }));
        });

        cache_loaded_custom(CustomTheme {
            key: "custom:selected".to_string(),
            name: "Selected".to_string(),
            note: "test theme".to_string(),
            theme: base,
            ansi: base.ansi(),
            source: PathBuf::from("selected.theme"),
            format: mt_core::ThemeFormat::Kitty,
        });

        CUSTOM.with_borrow(|slot| {
            let state = slot.as_ref().unwrap();
            assert_eq!(state.themes.len(), mt_core::custom_theme::MAX_THEMES);
            assert_eq!(state.themes.last().unwrap().key, "custom:selected");
            assert!(
                state
                    .themes
                    .iter()
                    .all(|theme| theme.key != "custom:cached-0")
            );
            assert_eq!(state.status.as_deref(), Some("keep me"));
        });
        reset_custom();
    }
}
