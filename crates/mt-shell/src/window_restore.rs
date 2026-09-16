//! Compact, bounded terminal-window state layered on top of AppKit restoration.
//!
//! AppKit owns the window frame, ordering, launch snapshot and Space. This module adds the
//! terminal-specific pieces it cannot infer: custom-tab order/selection, pane trees,
//! divider ratios, focus, local working directories, and a bounded visual surface shown
//! while each fresh shell starts. It is encoded only when AppKit asks and decoded only
//! during launch; no input, parser or PTY hot path reads it.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{ClassType, Message};
use objc2_app_kit::{NSSplitView, NSView, NSWindow};
use objc2_foundation::{NSCoder, NSData, NSString};

use mt_core::RestorationSurface;

use crate::view::TerminalView;

const STATE_KEY: &str = "MTTerminalWindowState";
const MAGIC: &[u8; 4] = b"MTRS";
const LEGACY_VERSION: u8 = 1;
const VERSION: u8 = 2;
const TABS_VERSION: u8 = 3;
const MAX_STATE_BYTES: usize = 768 * 1024;
const MAX_SURFACE_BYTES: usize = 192 * 1024;
pub(crate) const MAX_PANES: usize = 64;
pub(crate) const MAX_DEPTH: usize = 32;
const MAX_CWD_BYTES: usize = 4096;
const MAX_TITLE_BYTES: usize = 4096;
const MAX_TABS: usize = 64;
const MIN_RATIO: f64 = 0.01;
const MAX_RATIO: f64 = 0.99;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WindowState {
    pub(crate) root: LayoutNode,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TabState {
    pub(crate) title: String,
    pub(crate) rename: Option<String>,
    pub(crate) root: LayoutNode,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WindowArchive {
    pub(crate) tabs: Vec<TabState>,
    pub(crate) selected: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LayoutNode {
    Pane {
        cwd: Option<String>,
        surface: Option<RestorationSurface>,
        focused: bool,
        maximized: bool,
    },
    Split {
        vertical: bool,
        ratio: f64,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
}

impl WindowState {
    pub(crate) fn single() -> Self {
        Self {
            root: LayoutNode::Pane {
                cwd: None,
                surface: None,
                focused: true,
                maximized: false,
            },
        }
    }

    fn encode(&self) -> Option<Vec<u8>> {
        let mut bytes = Vec::with_capacity(128);
        bytes.extend_from_slice(MAGIC);
        bytes.push(VERSION);
        let mut limits = Limits::default();
        encode_node(&self.root, 0, &mut limits, &mut bytes)?;
        // Visual surfaces are an optional tail, so a large pane can never crowd out the
        // structural state. Each one is all-or-nothing and the whole window stays bounded.
        let count_at = bytes.len();
        bytes.extend_from_slice(&0u16.to_le_bytes());
        let mut pane_index = 0u16;
        let mut encoded_surfaces = 0u16;
        append_surfaces(
            &self.root,
            &mut pane_index,
            &mut encoded_surfaces,
            &mut bytes,
        );
        bytes[count_at..count_at + 2].copy_from_slice(&encoded_surfaces.to_le_bytes());
        (bytes.len() <= MAX_STATE_BYTES).then_some(bytes)
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_STATE_BYTES {
            return None;
        }
        let mut reader = Reader::new(bytes);
        if reader.take(MAGIC.len())? != MAGIC {
            return None;
        }
        let version = reader.u8()?;
        if version != LEGACY_VERSION && version != VERSION {
            return None;
        }
        let mut limits = Limits::default();
        let mut root = decode_node(&mut reader, 0, &mut limits)?;
        if limits.focused > 1 || limits.maximized > 1 {
            return None;
        }
        if version == LEGACY_VERSION {
            return reader.is_empty().then_some(Self { root });
        }
        let surface_count = usize::from(reader.u16()?);
        let mut previous = None;
        for _ in 0..surface_count {
            let pane = reader.u16()?;
            let len = usize::try_from(reader.u32()?).ok()?;
            if usize::from(pane) >= limits.panes
                || previous.is_some_and(|before| before >= pane)
                || len > MAX_SURFACE_BYTES
            {
                return None;
            }
            previous = Some(pane);
            let bytes = reader.take(len)?;
            if let Some(surface) = RestorationSurface::decode(bytes, MAX_SURFACE_BYTES) {
                let mut index = 0u16;
                let mut surface = Some(surface);
                attach_surface(&mut root, pane, &mut index, &mut surface);
            }
        }
        if !reader.is_empty() {
            return None;
        }
        Some(Self { root })
    }
}

impl WindowArchive {
    pub(crate) fn single() -> Self {
        Self {
            tabs: vec![TabState {
                title: String::new(),
                rename: None,
                root: WindowState::single().root,
            }],
            selected: 0,
        }
    }

    fn encode(&self) -> Option<Vec<u8>> {
        if self.tabs.is_empty() || self.tabs.len() > MAX_TABS || self.selected >= self.tabs.len() {
            return None;
        }
        let mut total_panes = 0usize;
        let mut encoded = Vec::with_capacity(self.tabs.len());
        for tab in &self.tabs {
            let title = restorable_title(&tab.title).unwrap_or("");
            let rename = tab.rename.as_deref().and_then(restorable_title);
            let mut metadata = Vec::with_capacity(title.len() + rename.map_or(0, str::len) + 5);
            // Titles are presentation metadata, never a reason to discard the terminal
            // tree. OSC titles are externally supplied and a very long title (or an
            // embedded NUL) must degrade to the normal empty/folder label while the
            // sessions, split geometry, and selection still restore.
            encode_string(title, &mut metadata)?;
            match rename {
                Some(rename) => {
                    metadata.push(1);
                    encode_string(rename, &mut metadata)?;
                }
                None => metadata.push(0),
            }
            let state = WindowState {
                root: tab.root.clone(),
            };
            let pane_count = count_panes(&state.root)?;
            total_panes = total_panes.checked_add(pane_count)?;
            if total_panes > MAX_PANES {
                return None;
            }
            let full = state.encode()?;
            let structural = WindowState {
                root: without_surfaces(&state.root),
            }
            .encode()?;
            encoded.push((metadata, structural, full));
        }
        let header_len = MAGIC.len() + 1 + 2 + 2;
        let mut remaining_structural =
            encoded
                .iter()
                .try_fold(0usize, |sum, (meta, structural, _)| {
                    sum.checked_add(meta.len())?
                        .checked_add(4)?
                        .checked_add(structural.len())
                })?;
        if header_len.checked_add(remaining_structural)? > MAX_STATE_BYTES {
            return None;
        }
        let mut bytes = Vec::with_capacity(MAX_STATE_BYTES.min(header_len + remaining_structural));
        bytes.extend_from_slice(MAGIC);
        bytes.push(TABS_VERSION);
        bytes.extend_from_slice(&u16::try_from(self.tabs.len()).ok()?.to_le_bytes());
        bytes.extend_from_slice(&u16::try_from(self.selected).ok()?.to_le_bytes());
        for (metadata, structural, full) in encoded {
            let structural_entry = metadata.len() + 4 + structural.len();
            remaining_structural -= structural_entry;
            let payload = if bytes
                .len()
                .checked_add(metadata.len() + 4 + full.len())?
                .checked_add(remaining_structural)?
                <= MAX_STATE_BYTES
            {
                full
            } else {
                structural
            };
            bytes.extend_from_slice(&metadata);
            bytes.extend_from_slice(&u32::try_from(payload.len()).ok()?.to_le_bytes());
            bytes.extend_from_slice(&payload);
        }
        Some(bytes)
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_STATE_BYTES || bytes.get(..4)? != MAGIC {
            return None;
        }
        match *bytes.get(4)? {
            LEGACY_VERSION | VERSION => {
                let state = WindowState::decode(bytes)?;
                Some(Self {
                    tabs: vec![TabState {
                        title: String::new(),
                        rename: None,
                        root: state.root,
                    }],
                    selected: 0,
                })
            }
            TABS_VERSION => {
                let mut reader = Reader::new(&bytes[5..]);
                let count = usize::from(reader.u16()?);
                let selected = usize::from(reader.u16()?);
                if count == 0 || count > MAX_TABS || selected >= count {
                    return None;
                }
                let mut tabs = Vec::with_capacity(count);
                let mut total_panes = 0usize;
                for _ in 0..count {
                    // Presentation metadata is not authoritative for terminal lifetime.
                    // A malformed OSC title in an otherwise structurally valid archive
                    // degrades to the untitled/folder fallback instead of discarding every
                    // session and split stored after it.
                    let title = decode_restorable_title(&mut reader)?.unwrap_or_default();
                    let rename = match reader.u8()? {
                        0 => None,
                        1 => decode_restorable_title(&mut reader)?,
                        _ => return None,
                    };
                    let len = usize::try_from(reader.u32()?).ok()?;
                    let state = WindowState::decode(reader.take(len)?)?;
                    total_panes = total_panes.checked_add(count_panes(&state.root)?)?;
                    if total_panes > MAX_PANES {
                        return None;
                    }
                    tabs.push(TabState {
                        title,
                        rename,
                        root: state.root,
                    });
                }
                reader.is_empty().then_some(Self { tabs, selected })
            }
            _ => None,
        }
    }
}

fn encode_string(value: &str, out: &mut Vec<u8>) -> Option<()> {
    if value.len() > MAX_TITLE_BYTES || value.as_bytes().contains(&0) {
        return None;
    }
    out.extend_from_slice(&u16::try_from(value.len()).ok()?.to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    Some(())
}

fn restorable_title(value: &str) -> Option<&str> {
    (value.len() <= MAX_TITLE_BYTES && !value.as_bytes().contains(&0)).then_some(value)
}

/// Copies presentation metadata only after enforcing the archive boundary. Capture runs
/// on AppKit's main thread, so an untrusted multi-megabyte OSC title must not be duplicated
/// merely to be discarded by [`WindowArchive::encode`] one call later.
pub(crate) fn restorable_title_owned(value: &str) -> Option<String> {
    restorable_title(value).map(str::to_owned)
}

fn decode_restorable_title(reader: &mut Reader<'_>) -> Option<Option<String>> {
    let len = usize::from(reader.u16()?);
    let bytes = reader.take(len)?;
    let value = (len <= MAX_TITLE_BYTES)
        .then(|| std::str::from_utf8(bytes).ok())
        .flatten()
        .filter(|value| !value.as_bytes().contains(&0))
        .map(str::to_owned);
    Some(value)
}

fn count_panes(node: &LayoutNode) -> Option<usize> {
    match node {
        LayoutNode::Pane { .. } => Some(1),
        LayoutNode::Split { first, second, .. } => {
            count_panes(first)?.checked_add(count_panes(second)?)
        }
    }
}

fn without_surfaces(node: &LayoutNode) -> LayoutNode {
    match node {
        LayoutNode::Pane {
            cwd,
            focused,
            maximized,
            ..
        } => LayoutNode::Pane {
            cwd: cwd.clone(),
            surface: None,
            focused: *focused,
            maximized: *maximized,
        },
        LayoutNode::Split {
            vertical,
            ratio,
            first,
            second,
        } => LayoutNode::Split {
            vertical: *vertical,
            ratio: *ratio,
            first: Box::new(without_surfaces(first)),
            second: Box::new(without_surfaces(second)),
        },
    }
}

#[derive(Default)]
struct Limits {
    panes: usize,
    focused: usize,
    maximized: usize,
}

fn encode_node(
    node: &LayoutNode,
    depth: usize,
    limits: &mut Limits,
    out: &mut Vec<u8>,
) -> Option<()> {
    if depth > MAX_DEPTH || out.len() > MAX_STATE_BYTES {
        return None;
    }
    match node {
        LayoutNode::Pane {
            cwd,
            surface: _,
            focused,
            maximized,
        } => {
            limits.panes += 1;
            limits.focused += usize::from(*focused);
            limits.maximized += usize::from(*maximized);
            if limits.panes > MAX_PANES || limits.focused > 1 || limits.maximized > 1 {
                return None;
            }
            out.push(0);
            out.push(u8::from(*focused) | (u8::from(*maximized) << 1));
            let cwd = cwd
                .as_deref()
                .filter(|cwd| cwd.len() <= MAX_CWD_BYTES && !cwd.as_bytes().contains(&0));
            let len = cwd.map_or(0, str::len);
            out.extend_from_slice(&(len as u16).to_le_bytes());
            if let Some(cwd) = cwd {
                out.extend_from_slice(cwd.as_bytes());
            }
        }
        LayoutNode::Split {
            vertical,
            ratio,
            first,
            second,
        } => {
            if !ratio.is_finite() || !(MIN_RATIO..=MAX_RATIO).contains(ratio) {
                return None;
            }
            out.push(1);
            out.push(u8::from(*vertical));
            out.extend_from_slice(&ratio.to_le_bytes());
            encode_node(first, depth + 1, limits, out)?;
            encode_node(second, depth + 1, limits, out)?;
        }
    }
    Some(())
}

fn decode_node(reader: &mut Reader<'_>, depth: usize, limits: &mut Limits) -> Option<LayoutNode> {
    if depth > MAX_DEPTH {
        return None;
    }
    match reader.u8()? {
        0 => {
            limits.panes += 1;
            if limits.panes > MAX_PANES {
                return None;
            }
            let flags = reader.u8()?;
            if flags & !0b11 != 0 {
                return None;
            }
            let focused = flags & 1 != 0;
            let maximized = flags & 2 != 0;
            limits.focused += usize::from(focused);
            limits.maximized += usize::from(maximized);
            if limits.focused > 1 || limits.maximized > 1 {
                return None;
            }
            let len = usize::from(reader.u16()?);
            if len > MAX_CWD_BYTES {
                return None;
            }
            let cwd = if len == 0 {
                None
            } else {
                let value = std::str::from_utf8(reader.take(len)?).ok()?;
                if value.as_bytes().contains(&0) {
                    return None;
                }
                Some(value.to_owned())
            };
            Some(LayoutNode::Pane {
                cwd,
                surface: None,
                focused,
                maximized,
            })
        }
        1 => {
            let vertical = match reader.u8()? {
                0 => false,
                1 => true,
                _ => return None,
            };
            let ratio = reader.f64()?;
            if !ratio.is_finite() || !(MIN_RATIO..=MAX_RATIO).contains(&ratio) {
                return None;
            }
            let first = Box::new(decode_node(reader, depth + 1, limits)?);
            let second = Box::new(decode_node(reader, depth + 1, limits)?);
            Some(LayoutNode::Split {
                vertical,
                ratio,
                first,
                second,
            })
        }
        _ => None,
    }
}

fn append_surfaces(node: &LayoutNode, pane_index: &mut u16, count: &mut u16, out: &mut Vec<u8>) {
    match node {
        LayoutNode::Pane { surface, .. } => {
            let index = *pane_index;
            *pane_index = (*pane_index).saturating_add(1);
            let Some(bytes) = surface
                .as_ref()
                .and_then(|surface| surface.encode(MAX_SURFACE_BYTES))
            else {
                return;
            };
            let needed = 2usize.saturating_add(4).saturating_add(bytes.len());
            if out.len().saturating_add(needed) > MAX_STATE_BYTES {
                return;
            }
            out.extend_from_slice(&index.to_le_bytes());
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(&bytes);
            *count = (*count).saturating_add(1);
        }
        LayoutNode::Split { first, second, .. } => {
            append_surfaces(first, pane_index, count, out);
            append_surfaces(second, pane_index, count, out);
        }
    }
}

fn attach_surface(
    node: &mut LayoutNode,
    wanted: u16,
    index: &mut u16,
    surface: &mut Option<RestorationSurface>,
) -> bool {
    match node {
        LayoutNode::Pane {
            surface: target, ..
        } => {
            let matches = *index == wanted;
            *index = (*index).saturating_add(1);
            if matches {
                *target = surface.take();
            }
            matches
        }
        LayoutNode::Split { first, second, .. } => {
            if attach_surface(first, wanted, index, surface) {
                true
            } else {
                attach_surface(second, wanted, index, surface)
            }
        }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(len)?;
        let value = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(value)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn is_empty(&self) -> bool {
        self.offset == self.bytes.len()
    }
}

/// Encodes terminal-specific state into AppKit's secure window archive.
pub(crate) fn encode_window(window: &NSWindow, coder: &NSCoder) {
    let Some(state) = capture_window(window) else {
        return;
    };
    let Some(bytes) = state.encode() else {
        return;
    };
    let data = NSData::with_bytes(&bytes);
    let data: &AnyObject = &data;
    let key = NSString::from_str(STATE_KEY);
    // SAFETY: NSData supports NSSecureCoding and the keyed archive owns it after encoding.
    unsafe { coder.encodeObject_forKey(Some(data), &key) };
}

/// Decodes a bounded payload. Old archives and malformed future data fall back to one pane.
pub(crate) fn decode_window(coder: &NSCoder) -> Option<WindowArchive> {
    let key = NSString::from_str(STATE_KEY);
    // A legacy AppKit archive has no private key. More importantly, do not turn absence
    // into a top-level decoding error on the NSCoder AppKit still owns.
    if !unsafe { coder.containsValueForKey(&key) } {
        return None;
    }
    // `decodeObjectOfClass:` poisons a shared keyed decoder after a wrong-class payload;
    // every later AppKit frame/tab/Space read then returns nil/zero. The top-level form
    // contains that failure in its returned NSError and restores the coder for siblings.
    // SAFETY: secure decoding admits only NSData for our private key.
    let object =
        unsafe { coder.decodeTopLevelObjectOfClass_forKey_error(NSData::class(), &key) }.ok()?;
    let data = object.downcast::<NSData>().ok()?;
    // SAFETY: `data` is retained and immutable for the lifetime of the returned slice.
    WindowArchive::decode(unsafe { data.as_bytes_unchecked() })
}

fn capture_window(window: &NSWindow) -> Option<WindowArchive> {
    let snapshots = crate::window_background::tab_state_snapshots(window);
    let selected = snapshots.iter().position(|tab| tab.selected)?;
    let mut pane_counts = Vec::with_capacity(snapshots.len());
    let mut tabs = Vec::with_capacity(snapshots.len());
    for tab in snapshots {
        let maximized = find_maximized(&tab.pane_root);
        let mut limits = Limits::default();
        let root = capture_node(
            &tab.pane_root,
            maximized.as_deref(),
            tab.focus.as_deref(),
            0,
            &mut limits,
        )?;
        pane_counts.push(limits.panes);
        tabs.push(Some(TabState {
            title: tab.title,
            rename: tab.rename,
            root,
        }));
    }
    let (kept, selected) = archive_tab_subset(&pane_counts, selected)?;
    let tabs = kept
        .into_iter()
        .filter_map(|index| tabs.get_mut(index).and_then(Option::take))
        .collect();
    Some(WindowArchive { tabs, selected })
}

/// The tabs one bounded archive keeps when a live window has outgrown it.
///
/// Live tab and pane admission no longer depends on the archive (restoration is opt-in and
/// off by default), so a window can hold more than one archive describes. Degrading keeps
/// the selected tab and then as many others as fit in visible order; refusing the whole
/// archive instead would restore a single fresh pane in place of every tab.
fn archive_tab_subset(pane_counts: &[usize], selected: usize) -> Option<(Vec<usize>, usize)> {
    let selected_panes = *pane_counts.get(selected)?;
    if selected_panes == 0 || selected_panes > MAX_PANES {
        return None;
    }
    let mut keep = vec![false; pane_counts.len()];
    keep[selected] = true;
    let (mut tabs, mut panes) = (1usize, selected_panes);
    for (index, &count) in pane_counts.iter().enumerate() {
        if index == selected || count == 0 || tabs >= MAX_TABS {
            continue;
        }
        if let Some(total) = panes.checked_add(count)
            && total <= MAX_PANES
        {
            keep[index] = true;
            tabs += 1;
            panes = total;
        }
    }
    let kept: Vec<usize> = (0..keep.len()).filter(|index| keep[*index]).collect();
    let selected = kept.iter().position(|index| *index == selected)?;
    Some((kept, selected))
}

/// Which surviving tab a restored window selects when some archived tabs cannot be rebuilt.
///
/// Returns its position among the survivors: the archived selection itself, else the next
/// survivor after it, else the last one before it — the same neighbour a live close picks.
pub(crate) fn surviving_tab_selection(built: &[bool], selected: usize) -> Option<usize> {
    let survivors: Vec<usize> = (0..built.len()).filter(|index| built[*index]).collect();
    if survivors.is_empty() {
        return None;
    }
    Some(
        survivors
            .iter()
            .position(|index| *index >= selected)
            .unwrap_or(survivors.len() - 1),
    )
}

fn find_maximized(view: &NSView) -> Option<Retained<TerminalView>> {
    if let Some(pane) = view.downcast_ref::<TerminalView>()
        && pane.is_maximized_for_restoration()
    {
        return Some(pane.retain());
    }
    view.subviews()
        .iter()
        .find_map(|child| find_maximized(&child))
}

fn capture_node(
    view: &NSView,
    maximized: Option<&TerminalView>,
    focused: Option<&NSView>,
    depth: usize,
    limits: &mut Limits,
) -> Option<LayoutNode> {
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        limits.panes += 1;
        if limits.panes > MAX_PANES {
            return None;
        }
        let focused = focused.is_some_and(|candidate| {
            let pane: &NSView = pane;
            std::ptr::eq(candidate, pane)
        });
        let is_maximized = maximized.is_some_and(|candidate| std::ptr::eq(candidate, pane));
        limits.focused += usize::from(focused);
        limits.maximized += usize::from(is_maximized);
        return Some(LayoutNode::Pane {
            cwd: pane.session_cwd(),
            surface: pane.restoration_surface(MAX_SURFACE_BYTES),
            focused,
            maximized: is_maximized,
        });
    }

    let split = view.downcast_ref::<NSSplitView>()?;
    let subviews = split.subviews();
    if subviews.len() != 2 {
        return None;
    }
    let mut children = subviews.iter();
    let first = children.next()?;
    let second = children.next()?;
    let ratio = maximized
        .and_then(|pane| pane.ratio_before_maximize(split))
        .or_else(|| visible_ratio(split))?
        .clamp(MIN_RATIO, MAX_RATIO);
    Some(LayoutNode::Split {
        vertical: split.isVertical(),
        ratio,
        first: Box::new(capture_node(&first, maximized, focused, depth + 1, limits)?),
        second: Box::new(capture_node(
            &second,
            maximized,
            focused,
            depth + 1,
            limits,
        )?),
    })
}

fn visible_ratio(split: &NSSplitView) -> Option<f64> {
    let subviews = split.subviews();
    let mut subviews = subviews.iter();
    let first = subviews.next()?.frame().size;
    let second = subviews.next()?.frame().size;
    let (first, second) = if split.isVertical() {
        (first.width, second.width)
    } else {
        (first.height, second.height)
    };
    let available = first + second;
    (available.is_finite() && available > 0.0).then_some(first / available)
}

/// Whether replacing `pane` by one binary split remains inside the archive's hard
/// structural bounds. This is called only by the explicit split action, never by input,
/// parsing, layout, or drawing.
pub(crate) fn can_split(window: &NSWindow, pane: &TerminalView) -> bool {
    let Some(root) = crate::window_background::tab_pane_root(pane) else {
        return false;
    };
    let mut panes = 0usize;
    let mut wanted_depth = None;
    if !live_layout_stats(&root, pane, 0, &mut panes, &mut wanted_depth) {
        return false;
    }
    let bounded = archive_bounds_live_windows();
    let window_panes = if bounded {
        crate::window_background::tab_pane_count(window)
    } else {
        panes
    };
    let budget = split_budget_panes(bounded, panes, window_panes);
    wanted_depth.is_some_and(|depth| within_split_capacity(budget, depth))
}

/// Whether the one-window archive's tab and pane budget constrains live creation now.
///
/// Restoration is opt-in and off by default, and a native tab used to be a window with a
/// 64-pane budget of its own. Holding every tab of every window to one shared archive
/// budget while nothing will ever be archived removed that capacity for no benefit; with
/// restoration on, refusing one discrete creation at the boundary is still preferable to
/// a live state the archive can only describe in part ([`archive_tab_subset`]).
fn archive_bounds_live_windows() -> bool {
    crate::app::window_restoration_enabled()
}

fn single_pane_tab_fits(bounded: bool, existing_tabs: usize, existing_panes: usize) -> bool {
    !bounded || within_tab_capacity(existing_tabs, existing_panes, 1, 1)
}

/// The pane count a split is checked against: its own tab's, as each native tab-window
/// had, or the whole window's while the archive bounds live windows.
fn split_budget_panes(bounded: bool, tab_panes: usize, window_panes: usize) -> usize {
    if bounded { window_panes } else { tab_panes }
}

pub(crate) fn can_add_tab(window: &NSWindow, root: &NSView) -> bool {
    can_admit_live_tab(window, root, false)
}

/// Cheap admission for the ordinary one-pane New Tab path. This runs before renderer,
/// view, session or PTY construction, and is also the shared enabled state for the
/// custom plus control and the File menu.
pub(crate) fn can_add_single_pane_tab(window: &NSWindow) -> bool {
    let bounded = archive_bounds_live_windows();
    !bounded
        || single_pane_tab_fits(
            bounded,
            crate::window_background::tab_count(window),
            crate::window_background::tab_pane_count(window),
        )
}

/// Validates the complete moved live tree before a cross-window transfer extracts it.
/// A seeded detach destination already reserves the tab identity but owns no panes, so
/// replacing that placeholder adds only the moved panes.
pub(crate) fn can_admit_live_tab(window: &NSWindow, root: &NSView, seeded: bool) -> bool {
    // The moved tree's own shape (depth and per-tab pane count) is checked either way; it
    // is the invariant every split already obeys.
    let mut added_panes = 0usize;
    if !count_live_panes(root, 0, &mut added_panes) || added_panes == 0 {
        return false;
    }
    if !archive_bounds_live_windows() {
        return true;
    }
    let existing_tabs = crate::window_background::tab_count(window);
    let added_tabs = usize::from(!seeded);
    within_tab_capacity(
        existing_tabs,
        crate::window_background::tab_pane_count(window),
        added_tabs,
        added_panes,
    )
}

fn count_live_panes(view: &NSView, depth: usize, panes: &mut usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    if view.downcast_ref::<TerminalView>().is_some() {
        *panes = panes.saturating_add(1);
        return *panes <= MAX_PANES;
    }
    let children = view.subviews();
    !children.is_empty()
        && children
            .iter()
            .all(|child| count_live_panes(&child, depth + 1, panes))
}

fn within_add_capacity(existing: usize, added: usize) -> bool {
    added > 0
        && existing
            .checked_add(added)
            .is_some_and(|total| total <= MAX_PANES)
}

fn within_tab_capacity(
    existing_tabs: usize,
    existing_panes: usize,
    added_tabs: usize,
    added_panes: usize,
) -> bool {
    added_panes > 0
        && existing_tabs
            .checked_add(added_tabs)
            .is_some_and(|tabs| tabs <= MAX_TABS)
        && within_add_capacity(existing_panes, added_panes)
}

fn within_split_capacity(panes: usize, pane_depth: usize) -> bool {
    panes < MAX_PANES && pane_depth < MAX_DEPTH
}

fn live_layout_stats(
    view: &NSView,
    wanted: &TerminalView,
    depth: usize,
    panes: &mut usize,
    wanted_depth: &mut Option<usize>,
) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        *panes = (*panes).saturating_add(1);
        if std::ptr::eq(pane, wanted) {
            *wanted_depth = Some(depth);
        }
        return *panes <= MAX_PANES;
    }
    let Some(split) = view.downcast_ref::<NSSplitView>() else {
        return false;
    };
    let children = split.subviews();
    if children.len() != 2 {
        return false;
    }
    children
        .iter()
        .all(|child| live_layout_stats(&child, wanted, depth + 1, panes, wanted_depth))
}

#[cfg(test)]
mod tests {
    use super::{
        LEGACY_VERSION, LayoutNode, MAGIC, MAX_CWD_BYTES, MAX_DEPTH, MAX_PANES, MAX_RATIO,
        MAX_STATE_BYTES, MAX_SURFACE_BYTES, MIN_RATIO, TABS_VERSION, TabState, VERSION,
        WindowArchive, WindowState, within_add_capacity, within_split_capacity,
        within_tab_capacity,
    };
    use mt_core::{RestorationSurface, StaticGrid};

    fn pane(cwd: Option<&str>, focused: bool, maximized: bool) -> LayoutNode {
        LayoutNode::Pane {
            cwd: cwd.map(str::to_owned),
            surface: None,
            focused,
            maximized,
        }
    }

    fn visual_surface(cols: u16, rows: u16) -> RestorationSurface {
        let line = "x".repeat(usize::from(cols));
        let lines = vec![line; usize::from(rows)];
        let source = StaticGrid::new(&lines, cols, rows, 0xefec_e7ff);
        RestorationSurface::capture(&source, MAX_SURFACE_BYTES).expect("bounded visual surface")
    }

    fn raw_archive(node: Vec<u8>) -> Vec<u8> {
        [
            MAGIC.as_slice(),
            &[VERSION],
            node.as_slice(),
            &0u16.to_le_bytes(),
        ]
        .concat()
    }

    fn raw_legacy_archive(node: Vec<u8>) -> Vec<u8> {
        [MAGIC.as_slice(), &[LEGACY_VERSION], node.as_slice()].concat()
    }

    fn raw_pane(flags: u8, cwd: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0, flags];
        bytes.extend_from_slice(&(cwd.len() as u16).to_le_bytes());
        bytes.extend_from_slice(cwd);
        bytes
    }

    fn raw_split(vertical: u8, ratio: f64, first: Vec<u8>, second: Vec<u8>) -> Vec<u8> {
        let mut bytes = vec![1, vertical];
        bytes.extend_from_slice(&ratio.to_le_bytes());
        bytes.extend(first);
        bytes.extend(second);
        bytes
    }

    fn raw_chain(depth: usize) -> Vec<u8> {
        if depth == 0 {
            return raw_pane(0, &[]);
        }
        raw_split(1, 0.5, raw_pane(0, &[]), raw_chain(depth - 1))
    }

    fn raw_full_tree(depth: usize) -> Vec<u8> {
        if depth == 0 {
            return raw_pane(0, &[]);
        }
        raw_split(0, 0.5, raw_full_tree(depth - 1), raw_full_tree(depth - 1))
    }

    #[test]
    fn nested_layout_round_trips_exactly() {
        let state = WindowState {
            root: LayoutNode::Split {
                vertical: true,
                ratio: 0.37,
                first: Box::new(pane(Some("/tmp/left"), false, false)),
                second: Box::new(LayoutNode::Split {
                    vertical: false,
                    ratio: 0.61,
                    first: Box::new(pane(Some("/tmp/top"), true, true)),
                    second: Box::new(pane(None, false, false)),
                }),
            },
        };
        let bytes = state.encode().expect("encodable state");
        assert_eq!(WindowState::decode(&bytes), Some(state));
    }

    #[test]
    fn legacy_layout_without_visual_surfaces_still_decodes() {
        let bytes = raw_legacy_archive(raw_pane(1, b"/tmp/legacy"));
        assert_eq!(
            WindowState::decode(&bytes),
            Some(WindowState {
                root: pane(Some("/tmp/legacy"), true, false),
            })
        );
    }

    #[test]
    fn visual_surface_round_trips_and_corruption_drops_only_the_surface() {
        let state = WindowState {
            root: LayoutNode::Pane {
                cwd: Some("/tmp/surface".into()),
                surface: Some(visual_surface(20, 4)),
                focused: true,
                maximized: false,
            },
        };
        let bytes = state.encode().expect("state with surface");
        assert_eq!(WindowState::decode(&bytes), Some(state.clone()));

        let mut corrupt = bytes;
        let at = corrupt
            .windows(4)
            .position(|window| window == b"MTPS")
            .expect("surface magic");
        corrupt[at] ^= 0xff;
        let decoded = WindowState::decode(&corrupt).expect("layout survives surface damage");
        assert_eq!(decoded.root, pane(Some("/tmp/surface"), true, false));
    }

    #[test]
    fn window_budget_omits_late_surfaces_without_losing_the_layout() {
        fn tree(depth: usize, surface: &RestorationSurface) -> LayoutNode {
            if depth == 0 {
                return LayoutNode::Pane {
                    cwd: None,
                    surface: Some(surface.clone()),
                    focused: false,
                    maximized: false,
                };
            }
            LayoutNode::Split {
                vertical: depth.is_multiple_of(2),
                ratio: 0.5,
                first: Box::new(tree(depth - 1, surface)),
                second: Box::new(tree(depth - 1, surface)),
            }
        }
        fn counts(node: &LayoutNode) -> (usize, usize) {
            match node {
                LayoutNode::Pane { surface, .. } => (1, usize::from(surface.is_some())),
                LayoutNode::Split { first, second, .. } => {
                    let first = counts(first);
                    let second = counts(second);
                    (first.0 + second.0, first.1 + second.1)
                }
            }
        }

        let surface = visual_surface(100, 40);
        let state = WindowState {
            root: tree(3, &surface),
        };
        let bytes = state.encode().expect("layout always fits");
        let decoded = WindowState::decode(&bytes).expect("bounded state");
        let (panes, surfaces) = counts(&decoded.root);
        assert_eq!(panes, 8);
        assert!(
            surfaces > 0 && surfaces < panes,
            "surfaces retained: {surfaces}"
        );
        assert!(bytes.len() <= MAX_STATE_BYTES);
    }

    #[test]
    fn malformed_and_unknown_archives_are_rejected() {
        let valid = WindowState::single().encode().expect("single pane");
        for bytes in [
            Vec::new(),
            b"MTRS\x02".to_vec(),
            valid[..valid.len() - 1].to_vec(),
            [valid.clone(), vec![0]].concat(),
        ] {
            assert!(WindowState::decode(&bytes).is_none(), "accepted {bytes:?}");
        }

        for end in 0..valid.len() {
            assert!(
                WindowState::decode(&valid[..end]).is_none(),
                "accepted truncation at byte {end}"
            );
        }
        assert!(WindowState::decode(&vec![0; MAX_STATE_BYTES + 1]).is_none());
    }

    #[test]
    fn decoder_rejects_every_invalid_field_encoding() {
        let invalid_nodes = [
            vec![2],
            raw_pane(0b100, &[]),
            raw_pane(0, &[0xff]),
            raw_pane(0, b"a\0b"),
            raw_pane(0, &vec![b'x'; MAX_CWD_BYTES + 1]),
            raw_split(2, 0.5, raw_pane(0, &[]), raw_pane(0, &[])),
            raw_split(1, f64::NAN, raw_pane(0, &[]), raw_pane(0, &[])),
            raw_split(1, f64::INFINITY, raw_pane(0, &[]), raw_pane(0, &[])),
            raw_split(1, 0.0, raw_pane(0, &[]), raw_pane(0, &[])),
            raw_split(1, 1.0, raw_pane(0, &[]), raw_pane(0, &[])),
        ];
        for node in invalid_nodes {
            let bytes = raw_archive(node);
            assert!(WindowState::decode(&bytes).is_none(), "accepted {bytes:?}");
        }
    }

    #[test]
    fn duplicate_focus_and_maximize_are_rejected() {
        for state in [
            WindowState {
                root: LayoutNode::Split {
                    vertical: true,
                    ratio: 0.5,
                    first: Box::new(pane(None, true, false)),
                    second: Box::new(pane(None, true, false)),
                },
            },
            WindowState {
                root: LayoutNode::Split {
                    vertical: true,
                    ratio: 0.5,
                    first: Box::new(pane(None, false, true)),
                    second: Box::new(pane(None, false, true)),
                },
            },
        ] {
            assert!(state.encode().is_none());
        }

        for node in [
            raw_split(1, 0.5, raw_pane(1, &[]), raw_pane(1, &[])),
            raw_split(1, 0.5, raw_pane(2, &[]), raw_pane(2, &[])),
        ] {
            assert!(WindowState::decode(&raw_archive(node)).is_none());
        }
    }

    #[test]
    fn pane_and_depth_budgets_are_hard_limits() {
        let max_depth = raw_archive(raw_chain(MAX_DEPTH));
        assert!(WindowState::decode(&max_depth).is_some());
        let mut too_deep = pane(None, false, false);
        for _ in 0..=MAX_DEPTH {
            too_deep = LayoutNode::Split {
                vertical: true,
                ratio: 0.5,
                first: Box::new(pane(None, false, false)),
                second: Box::new(too_deep),
            };
        }
        assert!(WindowState { root: too_deep }.encode().is_none());

        fn full_tree(depth: usize) -> LayoutNode {
            if depth == 0 {
                return pane(None, false, false);
            }
            LayoutNode::Split {
                vertical: false,
                ratio: 0.5,
                first: Box::new(full_tree(depth - 1)),
                second: Box::new(full_tree(depth - 1)),
            }
        }
        let max_panes = WindowState {
            root: full_tree(MAX_PANES.ilog2() as usize),
        };
        let max_panes = max_panes.encode().expect("exact pane budget is valid");
        assert!(WindowState::decode(&max_panes).is_some());
        let too_many = full_tree(MAX_PANES.ilog2() as usize + 1);
        assert!(WindowState { root: too_many }.encode().is_none());

        assert!(WindowState::decode(&raw_archive(raw_chain(MAX_DEPTH + 1))).is_none());
        assert!(
            WindowState::decode(&raw_archive(raw_full_tree(MAX_PANES.ilog2() as usize + 1)))
                .is_none()
        );
    }

    #[test]
    fn invalid_ratios_and_oversized_cwds_do_not_enter_the_archive() {
        for ratio in [f64::NAN, 0.0, 1.0] {
            let state = WindowState {
                root: LayoutNode::Split {
                    vertical: true,
                    ratio,
                    first: Box::new(pane(None, false, false)),
                    second: Box::new(pane(None, false, false)),
                },
            };
            assert!(state.encode().is_none());
        }

        let state = WindowState {
            root: pane(Some(&"x".repeat(5000)), true, false),
        };
        let decoded = WindowState::decode(&state.encode().expect("cwd is optional")).unwrap();
        assert_eq!(decoded, WindowState::single());
    }

    #[test]
    fn untrusted_tab_titles_cannot_discard_restorable_sessions() {
        for title in ["x".repeat(super::MAX_TITLE_BYTES + 1), "bad\0title".into()] {
            let archive = WindowArchive {
                tabs: vec![TabState {
                    title: title.clone(),
                    rename: Some(title),
                    root: pane(Some("/tmp/keep-me"), true, false),
                }],
                selected: 0,
            };
            let decoded = WindowArchive::decode(
                &archive
                    .encode()
                    .expect("presentation metadata must not drop layout"),
            )
            .expect("sanitized archive");
            assert_eq!(decoded.tabs[0].title, "");
            assert_eq!(decoded.tabs[0].rename, None);
            assert_eq!(
                decoded.tabs[0].root,
                pane(Some("/tmp/keep-me"), true, false)
            );
        }
    }

    #[test]
    fn title_copy_boundary_rejects_untrusted_metadata_before_allocation() {
        let exact = "x".repeat(super::MAX_TITLE_BYTES);
        let oversized = "x".repeat(super::MAX_TITLE_BYTES + 1);
        let copied = super::restorable_title_owned(&exact).expect("boundary title");
        assert_eq!(copied.len(), super::MAX_TITLE_BYTES);
        assert!(super::restorable_title_owned(&oversized).is_none());
        assert!(super::restorable_title_owned("bad\0title").is_none());
    }

    #[test]
    fn malformed_decoded_titles_degrade_without_discarding_structural_state() {
        let archive = WindowArchive {
            tabs: vec![TabState {
                title: "shell-title".into(),
                rename: Some("pinned-rename".into()),
                root: pane(Some("/tmp/keep-structure"), true, false),
            }],
            selected: 0,
        };
        let valid = archive.encode().expect("valid v3 archive");

        let mut invalid_title = valid.clone();
        let title_at = invalid_title
            .windows(b"shell-title".len())
            .position(|window| window == b"shell-title")
            .expect("title bytes");
        invalid_title[title_at] = 0xff;
        let decoded = WindowArchive::decode(&invalid_title).expect("layout survives bad title");
        assert_eq!(decoded.tabs[0].title, "");
        assert_eq!(decoded.tabs[0].rename.as_deref(), Some("pinned-rename"));
        assert_eq!(
            decoded.tabs[0].root,
            pane(Some("/tmp/keep-structure"), true, false)
        );

        let mut invalid_rename = valid;
        let rename_at = invalid_rename
            .windows(b"pinned-rename".len())
            .position(|window| window == b"pinned-rename")
            .expect("rename bytes");
        invalid_rename[rename_at] = 0;
        let decoded = WindowArchive::decode(&invalid_rename).expect("layout survives bad rename");
        assert_eq!(decoded.tabs[0].title, "shell-title");
        assert_eq!(decoded.tabs[0].rename, None);
        assert_eq!(
            decoded.tabs[0].root,
            pane(Some("/tmp/keep-structure"), true, false)
        );
    }

    #[test]
    fn boundary_values_and_absent_selection_round_trip() {
        let cwd = "x".repeat(MAX_CWD_BYTES);
        let state = WindowState {
            root: LayoutNode::Split {
                vertical: false,
                ratio: MIN_RATIO,
                first: Box::new(pane(Some(&cwd), false, false)),
                second: Box::new(LayoutNode::Split {
                    vertical: true,
                    ratio: MAX_RATIO,
                    first: Box::new(pane(None, false, false)),
                    second: Box::new(pane(None, false, false)),
                }),
            },
        };
        let bytes = state.encode().expect("boundary state is valid");
        assert!(bytes.len() <= MAX_STATE_BYTES);
        assert_eq!(WindowState::decode(&bytes), Some(state));
    }

    #[test]
    fn live_split_limit_matches_the_codec_limit_exactly() {
        assert!(within_split_capacity(MAX_PANES - 1, MAX_DEPTH - 1));
        assert!(!within_split_capacity(MAX_PANES, 0));
        assert!(!within_split_capacity(1, MAX_DEPTH));
        assert!(within_add_capacity(MAX_PANES - 1, 1));
        assert!(!within_add_capacity(MAX_PANES, 1));
        assert!(!within_add_capacity(0, 0));
    }

    #[test]
    fn tab_admission_covers_transfer_and_seeded_detach_boundaries() {
        assert!(within_tab_capacity(
            super::MAX_TABS - 1,
            MAX_PANES - 1,
            1,
            1,
        ));
        assert!(!within_tab_capacity(super::MAX_TABS, MAX_PANES - 1, 1, 1,));
        assert!(!within_tab_capacity(1, MAX_PANES - 1, 1, 2));
        assert!(within_tab_capacity(1, MAX_PANES - 2, 1, 2));

        // A detach destination already contains one identity-only seed. Replacing it
        // adds no tab order entry, but the full moved split still consumes pane budget.
        assert!(within_tab_capacity(1, 0, 0, MAX_PANES));
        assert!(!within_tab_capacity(1, 1, 0, MAX_PANES));

        // Invalid or overflowing arithmetic must fail closed before source extraction.
        assert!(!within_tab_capacity(0, 0, 1, 0));
        assert!(!within_tab_capacity(usize::MAX, 0, 1, 1));
        assert!(!within_tab_capacity(0, usize::MAX, 1, 1));
    }

    #[test]
    fn custom_tab_order_selection_titles_and_per_tab_focus_round_trip() {
        let archive = WindowArchive {
            tabs: vec![
                TabState {
                    title: "/tmp/one".into(),
                    rename: Some("build".into()),
                    root: pane(Some("/tmp/one"), true, false),
                },
                TabState {
                    title: "/tmp/two".into(),
                    rename: None,
                    root: LayoutNode::Split {
                        vertical: true,
                        ratio: 0.42,
                        first: Box::new(pane(None, false, false)),
                        second: Box::new(pane(Some("/tmp/two"), true, true)),
                    },
                },
            ],
            selected: 1,
        };
        let bytes = archive.encode().expect("multi-tab archive");
        assert_eq!(bytes[4], TABS_VERSION);
        assert_eq!(WindowArchive::decode(&bytes), Some(archive));
    }

    #[test]
    fn legacy_single_tab_archives_migrate_without_native_tab_state() {
        for bytes in [
            WindowState {
                root: pane(Some("/tmp/v2"), true, false),
            }
            .encode()
            .unwrap(),
            raw_legacy_archive(raw_pane(1, b"/tmp/v1")),
        ] {
            let archive = WindowArchive::decode(&bytes).expect("legacy migration");
            assert_eq!(archive.tabs.len(), 1);
            assert_eq!(archive.selected, 0);
            assert!(archive.tabs[0].title.is_empty());
            assert!(archive.tabs[0].rename.is_none());
        }
    }

    #[test]
    fn multi_tab_archive_rejects_empty_out_of_range_and_global_pane_overflow() {
        assert!(
            WindowArchive {
                tabs: Vec::new(),
                selected: 0
            }
            .encode()
            .is_none()
        );
        assert!(
            WindowArchive {
                tabs: vec![TabState {
                    title: String::new(),
                    rename: None,
                    root: pane(None, true, false),
                }],
                selected: 1,
            }
            .encode()
            .is_none()
        );
        let tabs = (0..=MAX_PANES)
            .map(|_| TabState {
                title: String::new(),
                rename: None,
                root: pane(None, true, false),
            })
            .collect();
        assert!(WindowArchive { tabs, selected: 0 }.encode().is_none());
    }

    #[test]
    fn an_over_budget_window_archives_the_selected_tab_first_then_visible_order() {
        // 30 selected + 30 fit; neither remaining tab fits after them, so the archive keeps
        // two tabs in their original relative order and remaps the selection to them.
        assert_eq!(
            super::archive_tab_subset(&[30, 20, 10, 30], 3),
            Some((vec![0, 3], 1))
        );
        assert_eq!(
            super::archive_tab_subset(&[1, 1, 1], 1),
            Some((vec![0, 1, 2], 1))
        );
        let many = vec![1; super::MAX_TABS + 6];
        let (kept, selected) =
            super::archive_tab_subset(&many, many.len() - 1).expect("selected tab fits");
        assert_eq!(kept.len(), super::MAX_TABS);
        assert_eq!(kept.last(), Some(&(many.len() - 1)));
        assert_eq!(selected, super::MAX_TABS - 1);
        assert_eq!(super::archive_tab_subset(&[MAX_PANES + 1], 0), None);
        assert_eq!(super::archive_tab_subset(&[], 0), None);
    }

    #[test]
    fn live_windows_are_bounded_by_the_archive_only_while_restoration_is_on() {
        assert!(super::single_pane_tab_fits(
            false,
            super::MAX_TABS,
            MAX_PANES
        ));
        assert!(!super::single_pane_tab_fits(
            true,
            super::MAX_TABS,
            MAX_PANES - 1
        ));
        assert!(!super::single_pane_tab_fits(true, 1, MAX_PANES));
        assert!(super::single_pane_tab_fits(true, 1, MAX_PANES - 1));
        // Splits always count their own tab, as each native tab-window did; only an
        // enabled archive widens the budget to every tab in the window.
        assert_eq!(super::split_budget_panes(false, 3, 60), 3);
        assert_eq!(super::split_budget_panes(true, 3, 60), 60);
    }

    #[test]
    fn a_tab_that_cannot_be_rebuilt_is_skipped_without_losing_the_window() {
        assert_eq!(
            super::surviving_tab_selection(&[true, false, true], 1),
            Some(1)
        );
        assert_eq!(
            super::surviving_tab_selection(&[true, true, false], 2),
            Some(1)
        );
        assert_eq!(
            super::surviving_tab_selection(&[false, true, true], 2),
            Some(1)
        );
        assert_eq!(
            super::surviving_tab_selection(&[true, true, true], 0),
            Some(0)
        );
        assert_eq!(super::surviving_tab_selection(&[false, false], 0), None);
    }
}
