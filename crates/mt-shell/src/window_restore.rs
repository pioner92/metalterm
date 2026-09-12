//! Compact, bounded terminal-window state layered on top of AppKit restoration.
//!
//! AppKit owns the window frame, native-tab membership, ordering, launch snapshot and Space.
//! This module adds the terminal-specific pieces it cannot infer: pane tree, divider ratios,
//! focus, local working directories, and a bounded visual surface shown while each fresh
//! shell starts. It is encoded only when AppKit asks and decoded only during launch; no
//! input, parser or PTY hot path reads it.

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
const MAX_STATE_BYTES: usize = 768 * 1024;
const MAX_SURFACE_BYTES: usize = 192 * 1024;
pub(crate) const MAX_PANES: usize = 64;
pub(crate) const MAX_DEPTH: usize = 32;
const MAX_CWD_BYTES: usize = 4096;
const MIN_RATIO: f64 = 0.01;
const MAX_RATIO: f64 = 0.99;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WindowState {
    pub(crate) root: LayoutNode,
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
pub(crate) fn decode_window(coder: &NSCoder) -> Option<WindowState> {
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
    WindowState::decode(unsafe { data.as_bytes_unchecked() })
}

fn capture_window(window: &NSWindow) -> Option<WindowState> {
    let root = crate::window_background::pane_root(window)?;
    let maximized = find_maximized(&root);
    let mut limits = Limits::default();
    let root = capture_node(&root, maximized.as_deref(), 0, &mut limits)?;
    Some(WindowState { root })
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
        let focused = pane.is_key_pane();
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
        first: Box::new(capture_node(&first, maximized, depth + 1, limits)?),
        second: Box::new(capture_node(&second, maximized, depth + 1, limits)?),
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
    let Some(root) = crate::window_background::pane_root(window) else {
        return false;
    };
    let mut panes = 0usize;
    let mut wanted_depth = None;
    if !live_layout_stats(&root, pane, 0, &mut panes, &mut wanted_depth) {
        return false;
    }
    wanted_depth.is_some_and(|depth| within_split_capacity(panes, depth))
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
        MAX_STATE_BYTES, MAX_SURFACE_BYTES, MIN_RATIO, VERSION, WindowState, within_split_capacity,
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
                vertical: depth % 2 == 0,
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
    }
}
