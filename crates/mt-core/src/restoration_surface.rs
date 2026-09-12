//! A cold, bounded copy of the visible terminal surface for window restoration.
//!
//! This is intentionally not a terminal checkpoint: it has no PTY, parser, modes,
//! cursor, history, selection, or command semantics.  It is only the pixels' text
//! source while a new shell starts, and is dropped as soon as that shell paints content.

use std::collections::HashMap;

use crate::screen::{Marks, NO_MARKS, NO_UL_COLOUR};
use crate::{GridSource, SourceCell};

const MAGIC: &[u8; 4] = b"MTPS";
const VERSION: u8 = 1;
const HEADER_BYTES: usize = 15;
const CELL_BYTES: usize = 37;
/// A restoration archive must never turn a pathological drawable size into a huge walk.
const MAX_CELLS: usize = 65_536;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Cell {
    index: u32,
    ch: char,
    fg: u32,
    bg: u32,
    flags: u16,
    ext: u8,
    marks: Marks,
    cluster: u16,
    ul_colour: u32,
}

/// A sparse, immutable visual source. It can be rendered but never receives input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestorationSurface {
    cols: u16,
    rows: u16,
    cells: Vec<Cell>,
    clusters: Vec<Vec<char>>,
}

impl RestorationSurface {
    /// Captures visible cells. `max_bytes` is enforced against the canonical wire form.
    /// A failed cap returns no snapshot rather than a partial or misleading screen.
    pub fn capture(source: &dyn GridSource, max_bytes: usize) -> Option<Self> {
        let cols = source.cols();
        let rows = source.rows();
        let total = usize::from(cols).checked_mul(usize::from(rows))?;
        if cols == 0 || rows == 0 || total > MAX_CELLS || max_bytes < HEADER_BYTES {
            return None;
        }
        let mut cells = Vec::new();
        let mut clusters = Vec::new();
        let mut cluster_ids = HashMap::<u32, u16>::new();
        let mut cluster_bytes = 0usize;
        for row in 0..rows {
            for col in 0..cols {
                let Some(cell) = source.cell(col, row) else {
                    continue;
                };
                // `Screen::cell` returns an erased cell for every in-range coordinate.
                // Those cells are visually identical to the renderer's own blank fill,
                // so keeping them would turn an almost-empty 120x40 terminal into a
                // 177 KiB archive. Preserve only cells that can affect pixels.
                if !cell_affects_pixels(&cell) {
                    continue;
                }
                let cluster = if cell.cluster == crate::NO_CLUSTER {
                    0
                } else if let Some(&id) = cluster_ids.get(&cell.cluster) {
                    id
                } else {
                    let text = source.cluster(cell.cluster);
                    let text_bytes = text.iter().map(|ch| ch.len_utf8()).sum::<usize>();
                    if text.is_empty()
                        || clusters.len() >= u16::MAX as usize
                        || text_bytes > u16::MAX as usize
                        || HEADER_BYTES
                            .saturating_add(cells.len().saturating_add(1) * CELL_BYTES)
                            .saturating_add(cluster_bytes)
                            .saturating_add(text_bytes + 2)
                            > max_bytes
                    {
                        return None;
                    }
                    let id = u16::try_from(clusters.len() + 1).ok()?;
                    clusters.push(text.to_vec());
                    cluster_bytes = cluster_bytes.saturating_add(text_bytes + 2);
                    cluster_ids.insert(cell.cluster, id);
                    id
                };
                cells.push(Cell {
                    index: u32::try_from(usize::from(row) * usize::from(cols) + usize::from(col))
                        .ok()?,
                    ch: cell.ch,
                    fg: cell.fg,
                    bg: cell.bg,
                    flags: cell.flags,
                    ext: cell.ext,
                    marks: cell.marks,
                    cluster,
                    ul_colour: cell.ul_colour,
                });
                if HEADER_BYTES
                    .saturating_add(cluster_bytes)
                    .saturating_add(cells.len() * CELL_BYTES)
                    > max_bytes
                {
                    return None;
                }
            }
        }
        let snapshot = Self {
            cols,
            rows,
            cells,
            clusters,
        };
        snapshot.encode(max_bytes).map(|_| snapshot)
    }

    pub fn encode(&self, max_bytes: usize) -> Option<Vec<u8>> {
        if self.cols == 0 || self.rows == 0 || self.cells.len() > u32::MAX as usize {
            return None;
        }
        let total = usize::from(self.cols).checked_mul(usize::from(self.rows))?;
        let fixed_bytes = HEADER_BYTES.checked_add(self.cells.len().checked_mul(CELL_BYTES)?)?;
        if fixed_bytes > max_bytes {
            return None;
        }
        let mut out = Vec::with_capacity(fixed_bytes);
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        out.extend_from_slice(&self.cols.to_le_bytes());
        out.extend_from_slice(&self.rows.to_le_bytes());
        out.extend_from_slice(&(self.cells.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.clusters.len() as u16).to_le_bytes());
        for cluster in &self.clusters {
            if cluster.iter().any(|&ch| !valid_char(ch)) {
                return None;
            }
            let text: String = cluster.iter().collect();
            let bytes = text.as_bytes();
            if bytes.is_empty() || bytes.len() > u16::MAX as usize {
                return None;
            }
            push(
                &mut out,
                &u16::try_from(bytes.len()).ok()?.to_le_bytes(),
                max_bytes,
            )?;
            push(&mut out, bytes, max_bytes)?;
        }
        let mut previous = None;
        for cell in &self.cells {
            if usize::try_from(cell.index).ok()? >= total
                || previous.is_some_and(|before| before >= cell.index)
                || !valid_char(cell.ch)
                || cell.ext > 0b111
                || cell
                    .marks
                    .iter()
                    .any(|&mark| mark != '\0' && !valid_char(mark))
                || usize::from(cell.cluster) > self.clusters.len()
            {
                return None;
            }
            previous = Some(cell.index);
            push(&mut out, &cell.index.to_le_bytes(), max_bytes)?;
            push(&mut out, &(cell.ch as u32).to_le_bytes(), max_bytes)?;
            push(&mut out, &cell.fg.to_le_bytes(), max_bytes)?;
            push(&mut out, &cell.bg.to_le_bytes(), max_bytes)?;
            push(&mut out, &cell.flags.to_le_bytes(), max_bytes)?;
            push(&mut out, &[cell.ext], max_bytes)?;
            for mark in cell.marks {
                push(&mut out, &(mark as u32).to_le_bytes(), max_bytes)?;
            }
            push(&mut out, &cell.cluster.to_le_bytes(), max_bytes)?;
            push(&mut out, &cell.ul_colour.to_le_bytes(), max_bytes)?;
        }
        (out.len() <= max_bytes).then_some(out)
    }

    pub fn decode(bytes: &[u8], max_bytes: usize) -> Option<Self> {
        if bytes.len() > max_bytes || bytes.len() < HEADER_BYTES {
            return None;
        }
        let mut reader = Reader { bytes, offset: 0 };
        if reader.take(4)? != MAGIC || reader.u8()? != VERSION {
            return None;
        }
        let cols = reader.u16()?;
        let rows = reader.u16()?;
        let count = usize::try_from(reader.u32()?).ok()?;
        let cluster_count = usize::from(reader.u16()?);
        let total = usize::from(cols).checked_mul(usize::from(rows))?;
        if cols == 0 || rows == 0 || total > MAX_CELLS || count > total {
            return None;
        }
        // Reject impossible headers before their attacker-controlled counts become Vec
        // capacities. Every cluster needs a two-byte length plus at least one UTF-8 byte,
        // and every sparse cell has a fixed canonical size.
        let minimum_tail = count
            .checked_mul(CELL_BYTES)?
            .checked_add(cluster_count.checked_mul(3)?)?;
        if minimum_tail > reader.remaining() {
            return None;
        }
        let mut clusters = Vec::with_capacity(cluster_count);
        for _ in 0..cluster_count {
            let len = usize::from(reader.u16()?);
            if len == 0 {
                return None;
            }
            let text = std::str::from_utf8(reader.take(len)?).ok()?;
            let chars: Vec<char> = text.chars().collect();
            if chars.is_empty() || chars.iter().any(|&ch| !valid_char(ch)) {
                return None;
            }
            clusters.push(chars);
        }
        let mut cells = Vec::with_capacity(count);
        let mut previous = None;
        for _ in 0..count {
            let index = reader.u32()?;
            let ch = char::from_u32(reader.u32()?)?;
            let fg = reader.u32()?;
            let bg = reader.u32()?;
            let flags = reader.u16()?;
            let ext = reader.u8()?;
            let mut marks = NO_MARKS;
            for mark in &mut marks {
                *mark = char::from_u32(reader.u32()?)?;
            }
            let cluster = reader.u16()?;
            let ul_colour = reader.u32()?;
            if usize::try_from(index).ok()? >= total
                || previous.is_some_and(|before| before >= index)
                || usize::from(cluster) > clusters.len()
                || !valid_char(ch)
                || ext > 0b111
                || marks.iter().any(|&mark| mark != '\0' && !valid_char(mark))
            {
                return None;
            }
            previous = Some(index);
            cells.push(Cell {
                index,
                ch,
                fg,
                bg,
                flags,
                ext,
                marks,
                cluster,
                ul_colour,
            });
        }
        reader.empty().then_some(Self {
            cols,
            rows,
            cells,
            clusters,
        })
    }

    pub fn has_visible_content(&self) -> bool {
        !self.cells.is_empty()
    }
}

impl GridSource for RestorationSurface {
    fn cols(&self) -> u16 {
        self.cols
    }
    fn rows(&self) -> u16 {
        self.rows
    }
    fn cell(&self, col: u16, row: u16) -> Option<SourceCell> {
        if col >= self.cols || row >= self.rows {
            return None;
        }
        let index =
            u32::try_from(usize::from(row) * usize::from(self.cols) + usize::from(col)).ok()?;
        let cell = self
            .cells
            .binary_search_by_key(&index, |cell| cell.index)
            .ok()
            .map(|i| &self.cells[i])?;
        Some(SourceCell {
            ch: cell.ch,
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags,
            ext: cell.ext,
            birth_ms: 0,
            marks: cell.marks,
            cluster: u32::from(cell.cluster),
            ul_colour: cell.ul_colour,
        })
    }
    fn cluster(&self, id: crate::ClusterId) -> &[char] {
        id.checked_sub(1)
            .and_then(|index| self.clusters.get(index as usize))
            .map_or(&[], Vec::as_slice)
    }
}

fn valid_char(ch: char) -> bool {
    ch != '\0'
}

/// Matches the renderer's implicit blank fill. Foreground alone cannot affect a space,
/// while background, decorations, width metadata, clusters and combining marks can.
#[inline]
pub fn cell_affects_pixels(cell: &SourceCell) -> bool {
    cell.ch != ' '
        || cell.bg != 0
        || cell.flags != 0
        || cell.ext != 0
        || cell.marks != NO_MARKS
        || cell.cluster != crate::NO_CLUSTER
        || cell.ul_colour != NO_UL_COLOUR
}
fn push(out: &mut Vec<u8>, bytes: &[u8], limit: usize) -> Option<()> {
    out.len()
        .checked_add(bytes.len())
        .filter(|&len| len <= limit)?;
    out.extend_from_slice(bytes);
    Some(())
}
struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(len)?;
        let result = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(result)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn empty(&self) -> bool {
        self.offset == self.bytes.len()
    }
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Source {
        cols: u16,
        rows: u16,
        cells: Vec<Option<SourceCell>>,
        clusters: Vec<Vec<char>>,
    }
    impl GridSource for Source {
        fn cols(&self) -> u16 {
            self.cols
        }
        fn rows(&self) -> u16 {
            self.rows
        }
        fn cell(&self, col: u16, row: u16) -> Option<SourceCell> {
            self.cells
                .get(usize::from(row) * usize::from(self.cols) + usize::from(col))
                .copied()
                .flatten()
        }
        fn cluster(&self, id: u32) -> &[char] {
            id.checked_sub(1)
                .and_then(|id| self.clusters.get(id as usize))
                .map_or(&[], Vec::as_slice)
        }
    }
    #[test]
    fn visual_cells_and_clusters_round_trip() {
        let mut cell = SourceCell::new('x', 0x010203ff);
        cell.bg = 0x040506ff;
        cell.flags = 9;
        cell.ext = 2;
        cell.marks = ['\u{301}', '\0', '\0'];
        cell.cluster = 1;
        cell.ul_colour = 0x112233ff;
        let source = Source {
            cols: 3,
            rows: 2,
            cells: vec![None, Some(cell), None, None, None, None],
            clusters: vec![vec!['👩', '\u{200d}', '💻']],
        };
        let surface = RestorationSurface::capture(&source, 4096).unwrap();
        let encoded = surface.encode(4096).unwrap();
        let decoded = RestorationSurface::decode(&encoded, 4096).unwrap();
        assert_eq!(decoded, surface);
        assert_eq!(decoded.cell(1, 0).unwrap().marks, cell.marks);
        assert_eq!(decoded.cluster(1), source.clusters[0]);
    }
    #[test]
    fn decode_rejects_truncation_duplicates_and_budget_overrun() {
        let source = Source {
            cols: 1,
            rows: 1,
            cells: vec![Some(SourceCell::new('x', 1))],
            clusters: vec![],
        };
        let bytes = RestorationSurface::capture(&source, 4096)
            .unwrap()
            .encode(4096)
            .unwrap();
        assert!(RestorationSurface::decode(&bytes[..bytes.len() - 1], 4096).is_none());
        assert!(RestorationSurface::decode(&bytes, bytes.len() - 1).is_none());
        let mut duplicate = bytes.clone();
        duplicate.extend_from_slice(&bytes[17..]);
        assert!(RestorationSurface::decode(&duplicate, 4096).is_none());

        let mut invalid_ext = bytes.clone();
        invalid_ext[HEADER_BYTES + 18] = u8::MAX;
        assert!(RestorationSurface::decode(&invalid_ext, 4096).is_none());

        let mut impossible_counts = Vec::from(*MAGIC);
        impossible_counts.push(VERSION);
        impossible_counts.extend_from_slice(&1u16.to_le_bytes());
        impossible_counts.extend_from_slice(&1u16.to_le_bytes());
        impossible_counts.extend_from_slice(&1u32.to_le_bytes());
        impossible_counts.extend_from_slice(&u16::MAX.to_le_bytes());
        assert!(RestorationSurface::decode(&impossible_counts, 4096).is_none());
    }

    #[test]
    fn capture_rejects_invalid_cluster_scalars() {
        let mut cell = SourceCell::new('x', 1);
        cell.cluster = 1;
        let source = Source {
            cols: 1,
            rows: 1,
            cells: vec![Some(cell)],
            clusters: vec![vec!['\0']],
        };
        assert!(RestorationSurface::capture(&source, 4096).is_none());
    }
    #[test]
    fn cap_is_all_or_nothing() {
        let source = Source {
            cols: 80,
            rows: 1,
            cells: (0..80).map(|_| Some(SourceCell::new('x', 1))).collect(),
            clusters: vec![],
        };
        assert!(RestorationSurface::capture(&source, 32).is_none());
    }

    #[test]
    fn ordinary_blank_cells_cost_no_payload_entries() {
        let source = Source {
            cols: 120,
            rows: 40,
            cells: (0..4_800)
                .map(|_| Some(SourceCell::new(' ', 0xefec_e7ff)))
                .collect(),
            clusters: vec![],
        };
        let surface = RestorationSurface::capture(&source, HEADER_BYTES).unwrap();
        assert_eq!(surface.cells.len(), 0);
        assert_eq!(surface.encode(HEADER_BYTES).unwrap().len(), HEADER_BYTES);
    }

    #[test]
    fn background_only_cells_are_visible_content() {
        let mut cell = SourceCell::new(' ', 0xefec_e7ff);
        cell.bg = 0x1122_33ff;
        let source = Source {
            cols: 1,
            rows: 1,
            cells: vec![Some(cell)],
            clusters: vec![],
        };
        let surface = RestorationSurface::capture(&source, 4096).unwrap();
        assert!(surface.has_visible_content());
        assert_eq!(surface.cell(0, 0).unwrap().bg, cell.bg);
    }
}
