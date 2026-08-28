#!/usr/bin/env python3
"""Generate compact, test-only Unicode property ranges without network access."""

from __future__ import annotations

import argparse
import bisect
import hashlib
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
from typing import Iterable, NamedTuple

MAX_CODE_POINT = 0x10FFFF
PACK_END_SHIFT = 21
PACK_VALUE_SHIFT = 42

EAST_ASIAN_WIDTH = {"N": 0, "A": 1, "H": 2, "Na": 3, "W": 4, "F": 5}
EAST_ASIAN_WIDTH_LONG = {
    "Neutral": 0,
    "Ambiguous": 1,
    "Halfwidth": 2,
    "Narrow": 3,
    "Wide": 4,
    "Fullwidth": 5,
}
GRAPHEME_BREAK = {
    "Other": 0,
    "CR": 1,
    "LF": 2,
    "Control": 3,
    "Extend": 4,
    "Regional_Indicator": 5,
    "Prepend": 6,
    "SpacingMark": 7,
    "L": 8,
    "V": 9,
    "T": 10,
    "LV": 11,
    "LVT": 12,
    "ZWJ": 13,
}
INDIC_CONJUNCT_BREAK = {"None": 0, "Consonant": 1, "Extend": 2, "Linker": 3}


class GenerationError(RuntimeError):
    pass


class Range(NamedTuple):
    start: int
    end: int
    value: int


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(128 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def fnv1a64(data: bytes) -> int:
    digest = 0xCBF29CE484222325
    for byte in data:
        digest ^= byte
        digest = (digest * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return digest


def load_manifest(path: Path) -> dict:
    try:
        manifest = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise GenerationError(f"cannot read manifest {path}: {error}") from error
    if manifest.get("schema_version") != 1:
        raise GenerationError("sources.json schema_version must be 1")
    if manifest.get("unicode_version") != "17.0.0":
        raise GenerationError("generator supports exactly Unicode 17.0.0")
    if not manifest.get("sources"):
        raise GenerationError("sources.json has no sources")
    return manifest


def source_map(manifest: dict, source_dir: Path) -> dict[str, Path]:
    result = {}
    root = source_dir.resolve()
    for spec in manifest["sources"]:
        path = (root / spec["path"]).resolve()
        if path != root and root not in path.parents:
            raise GenerationError(f"source path escapes source directory: {spec['path']}")
        result[spec["name"]] = path
    return result


def validate_source(spec: dict, path: Path) -> None:
    if not path.is_file():
        raise GenerationError(f"missing source {spec['name']}: {path}")
    actual = sha256_file(path)
    if actual != spec["sha256"]:
        raise GenerationError(
            f"checksum mismatch for {spec['name']}: expected {spec['sha256']}, got {actual}"
        )
    header_lines = []
    try:
        with path.open("r", encoding="utf-8", newline="") as source:
            for _ in range(64):
                line = source.readline()
                if not line:
                    break
                header_lines.append(line)
    except UnicodeDecodeError as error:
        raise GenerationError(f"source {spec['name']} is not UTF-8: {error}") from error
    header = "".join(header_lines)
    for marker in spec["version_markers"]:
        if marker not in header:
            raise GenerationError(
                f"wrong Unicode version for {spec['name']}: missing marker {marker!r}"
            )


def validate_sources(manifest: dict, paths: dict[str, Path]) -> None:
    for spec in manifest["sources"]:
        validate_source(spec, paths[spec["name"]])


def parse_codepoint_range(text: str, *, context: str) -> tuple[int, int]:
    pieces = text.strip().split("..")
    if len(pieces) not in (1, 2):
        raise GenerationError(f"invalid code point range in {context}: {text!r}")
    try:
        start = int(pieces[0], 16)
        end = int(pieces[-1], 16)
    except ValueError as error:
        raise GenerationError(f"invalid hexadecimal range in {context}: {text!r}") from error
    if not (0 <= start <= end <= MAX_CODE_POINT):
        raise GenerationError(f"out-of-range code point in {context}: {text!r}")
    return start, end


def data_fields(raw: str) -> list[str] | None:
    content = raw.split("#", 1)[0].strip()
    if not content:
        return None
    return [field.strip() for field in content.split(";")]


def normalize(ranges: Iterable[Range], *, name: str) -> list[Range]:
    ordered = sorted(ranges, key=lambda item: (item.start, item.end, item.value))
    result: list[Range] = []
    for item in ordered:
        if result and item.start <= result[-1].end:
            raise GenerationError(f"overlapping {name} ranges: {result[-1]} and {item}")
        if result and item.start == result[-1].end + 1 and item.value == result[-1].value:
            previous = result[-1]
            result[-1] = Range(previous.start, item.end, item.value)
        else:
            result.append(item)
    return result


def parse_east_asian_width(path: Path) -> tuple[list[Range], list[Range]]:
    explicit = []
    missing = []
    with path.open("r", encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            stripped = raw.strip()
            if stripped.startswith("# @missing:"):
                fields = [part.strip() for part in stripped[len("# @missing:") :].split(";")]
                if len(fields) != 2 or fields[1] not in EAST_ASIAN_WIDTH_LONG:
                    raise GenerationError(f"invalid @missing at {path}:{line_number}")
                start, end = parse_codepoint_range(fields[0], context=f"{path}:{line_number}")
                missing.append(Range(start, end, EAST_ASIAN_WIDTH_LONG[fields[1]]))
                continue
            fields = data_fields(raw)
            if fields is None:
                continue
            if len(fields) != 2 or fields[1] not in EAST_ASIAN_WIDTH:
                raise GenerationError(f"invalid East_Asian_Width record at {path}:{line_number}")
            start, end = parse_codepoint_range(fields[0], context=f"{path}:{line_number}")
            explicit.append(Range(start, end, EAST_ASIAN_WIDTH[fields[1]]))
    return normalize(explicit, name="East_Asian_Width"), missing


def parse_grapheme_break(path: Path) -> list[Range]:
    ranges = []
    with path.open("r", encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            fields = data_fields(raw)
            if fields is None:
                continue
            if len(fields) != 2 or fields[1] not in GRAPHEME_BREAK:
                raise GenerationError(f"invalid Grapheme_Cluster_Break record at {path}:{line_number}")
            start, end = parse_codepoint_range(fields[0], context=f"{path}:{line_number}")
            ranges.append(Range(start, end, GRAPHEME_BREAK[fields[1]]))
    return normalize(ranges, name="Grapheme_Cluster_Break")


def parse_incb(path: Path) -> list[Range]:
    ranges = []
    with path.open("r", encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            fields = data_fields(raw)
            if fields is None or len(fields) < 2 or fields[1] != "InCB":
                continue
            if len(fields) != 3 or fields[2] not in INDIC_CONJUNCT_BREAK:
                raise GenerationError(f"invalid Indic_Conjunct_Break record at {path}:{line_number}")
            start, end = parse_codepoint_range(fields[0], context=f"{path}:{line_number}")
            ranges.append(Range(start, end, INDIC_CONJUNCT_BREAK[fields[2]]))
    if not ranges:
        raise GenerationError("DerivedCoreProperties.txt contains no InCB records")
    return normalize(ranges, name="Indic_Conjunct_Break")


def parse_emoji(path: Path) -> dict[str, list[Range]]:
    wanted = {"Extended_Pictographic", "Emoji_Presentation", "Emoji_Modifier"}
    result = {name: [] for name in wanted}
    with path.open("r", encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            fields = data_fields(raw)
            if fields is None or len(fields) != 2 or fields[1] not in wanted:
                continue
            start, end = parse_codepoint_range(fields[0], context=f"{path}:{line_number}")
            result[fields[1]].append(Range(start, end, 1))
    for name in wanted:
        if not result[name]:
            raise GenerationError(f"emoji-data.txt contains no {name} records")
        result[name] = normalize(result[name], name=name)
    return result


def parse_emoji_variation_bases(path: Path) -> list[int]:
    selectors_by_base: dict[int, set[int]] = {}
    with path.open("r", encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            fields = data_fields(raw)
            if fields is None:
                continue
            if len(fields) == 3 and fields[2] == "":
                fields.pop()
            if len(fields) != 2 or fields[1] not in {"text style", "emoji style"}:
                raise GenerationError(
                    f"invalid emoji variation sequence at {path}:{line_number}"
                )
            sequence = fields[0].split()
            if len(sequence) != 2:
                raise GenerationError(
                    f"emoji variation sequence is not base+selector at {path}:{line_number}"
                )
            base_start, base_end = parse_codepoint_range(
                sequence[0], context=f"{path}:{line_number}"
            )
            selector_start, selector_end = parse_codepoint_range(
                sequence[1], context=f"{path}:{line_number}"
            )
            if base_start != base_end or selector_start != selector_end:
                raise GenerationError(
                    f"emoji variation sequence contains a range at {path}:{line_number}"
                )
            expected_selector = 0xFE0E if fields[1] == "text style" else 0xFE0F
            if selector_start != expected_selector:
                raise GenerationError(
                    f"emoji variation style/selector mismatch at {path}:{line_number}"
                )
            selectors_by_base.setdefault(base_start, set()).add(selector_start)
    if not selectors_by_base:
        raise GenerationError("emoji-variation-sequences.txt contains no sequences")
    expected = {0xFE0E, 0xFE0F}
    for base, selectors in selectors_by_base.items():
        if selectors != expected:
            raise GenerationError(
                f"emoji variation base U+{base:04X} does not have exact VS15/VS16 pair"
            )
    return sorted(selectors_by_base)


def value_at(ranges: list[Range], starts: list[int], codepoint: int, default: int) -> int:
    index = bisect.bisect_right(starts, codepoint) - 1
    if index >= 0 and codepoint <= ranges[index].end:
        return ranges[index].value
    return default


def complete_ranges(explicit: list[Range], missing: list[Range], default: int) -> list[Range]:
    boundaries = {0, MAX_CODE_POINT + 1}
    for item in (*explicit, *missing):
        boundaries.add(item.start)
        boundaries.add(item.end + 1)
    points = sorted(boundaries)
    explicit_starts = [item.start for item in explicit]
    result = []
    for start, next_start in zip(points, points[1:]):
        value = value_at(explicit, explicit_starts, start, -1)
        if value < 0:
            value = default
            for item in missing:
                if item.start <= start <= item.end:
                    value = item.value
        result.append(Range(start, next_start - 1, value))
    return normalize(result, name="complete property")


def combine_ranges(inputs: list[tuple[list[Range], int]], encode) -> list[Range]:
    boundaries = {0, MAX_CODE_POINT + 1}
    starts = []
    for ranges, _ in inputs:
        starts.append([item.start for item in ranges])
        for item in ranges:
            boundaries.add(item.start)
            boundaries.add(item.end + 1)
    points = sorted(boundaries)
    result = []
    for start, next_start in zip(points, points[1:]):
        values = [
            value_at(ranges, range_starts, start, default)
            for (ranges, default), range_starts in zip(inputs, starts)
        ]
        result.append(Range(start, next_start - 1, encode(values)))
    combined = normalize(result, name="combined property")
    if combined[0].start != 0 or combined[-1].end != MAX_CODE_POINT:
        raise GenerationError("combined table does not cover the full Unicode range")
    for left, right in zip(combined, combined[1:]):
        if left.end + 1 != right.start or left.value == right.value:
            raise GenerationError("combined table is not normalized and contiguous")
    return combined


def parse_grapheme_break_test(
    path: Path, grapheme_ranges: list[Range]
) -> tuple[list[tuple[list[int], list[bool]]], tuple[int, int, int]]:
    starts = [item.start for item in grapheme_ranges]
    cases: list[tuple[list[int], list[bool]]] = []
    codepoints = boundaries = 0
    with path.open("r", encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            content = raw.split("#", 1)[0].strip()
            if not content:
                continue
            tokens = content.split()
            if len(tokens) < 3 or len(tokens) % 2 == 0 or tokens[0] != "÷" or tokens[-1] != "÷":
                raise GenerationError(f"invalid GraphemeBreakTest case at {path}:{line_number}")
            case_codepoints = []
            case_boundaries = []
            for index, token in enumerate(tokens):
                if index % 2 == 0:
                    if token not in ("÷", "×"):
                        raise GenerationError(f"invalid boundary token at {path}:{line_number}")
                    case_boundaries.append(token == "÷")
                    boundaries += 1
                else:
                    start, end = parse_codepoint_range(token, context=f"{path}:{line_number}")
                    if start != end:
                        raise GenerationError(f"test token is not one code point at {path}:{line_number}")
                    value_at(grapheme_ranges, starts, start, 0)
                    case_codepoints.append(start)
                    codepoints += 1
            cases.append((case_codepoints, case_boundaries))
    if not cases:
        raise GenerationError("GraphemeBreakTest.txt contains no cases")
    return cases, (len(cases), codepoints, boundaries)


def pack(item: Range) -> int:
    return item.start | (item.end << PACK_END_SHIFT) | (item.value << PACK_VALUE_SHIFT)


def render_array(name: str, ranges: list[Range]) -> list[str]:
    lines = [f"pub(crate) const {name}: &[u64] = &[\n"]
    lines.extend(f"    0x{pack(item):013x},\n" for item in ranges)
    lines.append("];\n\n")
    return lines


def render_grapheme_break_tests(
    cases: list[tuple[list[int], list[bool]]], stats: tuple[int, int, int]
) -> bytes:
    case_count, codepoint_count, boundary_count = stats
    lines = [
        "// @generated by tools/unicode/generate.py; DO NOT EDIT.\n",
        "// Unicode 17.0.0 GraphemeBreakTest corpus; compiled only under cfg(test).\n\n",
        "use super::GraphemeState;\n\n",
        "struct Case {\n",
        "    codepoints: &'static [u32],\n",
        "    boundaries: &'static [bool],\n",
        "}\n\n",
        f"const CASE_COUNT: usize = {case_count};\n",
        f"const CODEPOINT_COUNT: usize = {codepoint_count};\n",
        f"const BOUNDARY_COUNT: usize = {boundary_count};\n\n",
        "#[rustfmt::skip]\n",
        "const CASES: &[Case] = &[\n",
    ]
    for codepoints, boundaries in cases:
        rendered_codepoints = ", ".join(f"0x{codepoint:x}" for codepoint in codepoints)
        rendered_boundaries = ", ".join("true" if boundary else "false" for boundary in boundaries)
        lines.append(
            f"    Case {{ codepoints: &[{rendered_codepoints}], boundaries: &[{rendered_boundaries}] }},\n"
        )
    lines.extend(
        [
            "];\n\n",
            "#[test]\n",
            "fn unicode_17_grapheme_break_test_is_exact() {\n",
            "    assert_eq!(CASES.len(), CASE_COUNT);\n",
            "    assert_eq!(\n",
            "        CASES\n",
            "            .iter()\n",
            "            .map(|case| case.codepoints.len())\n",
            "            .sum::<usize>(),\n",
            "        CODEPOINT_COUNT\n",
            "    );\n",
            "    assert_eq!(\n",
            "        CASES\n",
            "            .iter()\n",
            "            .map(|case| case.boundaries.len())\n",
            "            .sum::<usize>(),\n",
            "        BOUNDARY_COUNT\n",
            "    );\n",
            "    for (case_index, case) in CASES.iter().enumerate() {\n",
            "        assert_eq!(\n",
            "            case.boundaries.len(),\n",
            "            case.codepoints.len() + 1,\n",
            "            \"case {case_index}\"\n",
            "        );\n",
            "        let mut state = GraphemeState::new();\n",
            "        for (scalar_index, (&codepoint, &expected_break)) in case\n",
            "            .codepoints\n",
            "            .iter()\n",
            "            .zip(&case.boundaries[..case.codepoints.len()])\n",
            "            .enumerate()\n",
            "        {\n",
            "            let scalar = char::from_u32(codepoint).expect(\"official corpus scalar\");\n",
            "            assert_eq!(\n",
            "                !state.continues(scalar),\n",
            "                expected_break,\n",
            "                \"case {case_index}, scalar {scalar_index}, U+{codepoint:04X}\"\n",
            "            );\n",
            "        }\n",
            "        assert!(\n",
            "            case.boundaries[case.codepoints.len()],\n",
            "            \"case {case_index} GB2\"\n",
            "        );\n",
            "    }\n",
            "}\n",
        ]
    )
    return "".join(lines).encode("utf-8")


def render_generated(
    manifest_path: Path,
    generator_path: Path,
    manifest: dict,
    width_ranges: list[Range],
    grapheme_ranges: list[Range],
    emoji_variation_bases: list[int],
    fixture_stats: tuple[int, int, int],
) -> bytes:
    manifest_bytes = manifest_path.read_bytes()
    generator_bytes = generator_path.read_bytes()
    source_hashes = [(source["name"], source["sha256"]) for source in manifest["sources"]]
    cases, codepoints, boundaries = fixture_stats
    payload_bytes = (len(width_ranges) + len(grapheme_ranges)) * 8
    variation_payload_bytes = len(emoji_variation_bases) * 4
    lines = [
        "// @generated by tools/unicode/generate.py; DO NOT EDIT.\n",
        "// S062 ships the grapheme ranges; width ranges remain unused by char_width.\n",
        "#![allow(dead_code)]\n\n",
        f'pub(crate) const UNICODE_VERSION: &str = "{manifest["unicode_version"]}";\n',
        "pub(crate) const MANIFEST_SHA256: &str =\n",
        f'    "{hashlib.sha256(manifest_bytes).hexdigest()}";\n',
        f"pub(crate) const MANIFEST_FNV1A64: u64 = 0x{fnv1a64(manifest_bytes):016x};\n",
        f"pub(crate) const GENERATOR_FNV1A64: u64 = 0x{fnv1a64(generator_bytes):016x};\n",
        f"pub(crate) const WIDTH_RANGE_COUNT: usize = {len(width_ranges)};\n",
        f"pub(crate) const GRAPHEME_RANGE_COUNT: usize = {len(grapheme_ranges)};\n",
        f"pub(crate) const EMOJI_VARIATION_BASE_COUNT: usize = {len(emoji_variation_bases)};\n",
        f"pub(crate) const EMOJI_VARIATION_PAYLOAD_BYTES: usize = {variation_payload_bytes};\n",
        f"pub(crate) const PACKED_PAYLOAD_BYTES: usize = {payload_bytes};\n",
        f"pub(crate) const GRAPHEME_BREAK_TEST_CASES: usize = {cases};\n",
        f"pub(crate) const GRAPHEME_BREAK_TEST_CODEPOINTS: usize = {codepoints};\n",
        f"pub(crate) const GRAPHEME_BREAK_TEST_BOUNDARIES: usize = {boundaries};\n",
        "pub(crate) const SOURCE_SHA256S: &[(&str, &str)] = &[\n",
    ]
    for name, digest in source_hashes:
        lines.extend(["    (\n", f'        "{name}",\n', f'        "{digest}",\n', "    ),\n"])
    lines.extend(
        [
            "];\n\n",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
            "#[repr(u8)]\n",
            "pub(crate) enum EastAsianWidth {\n",
            "    Neutral = 0,\n    Ambiguous = 1,\n    Halfwidth = 2,\n",
            "    Narrow = 3,\n    Wide = 4,\n    Fullwidth = 5,\n}\n\n",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
            "#[repr(u8)]\n",
            "pub(crate) enum GraphemeClusterBreak {\n",
            "    Other = 0,\n    Cr = 1,\n    Lf = 2,\n    Control = 3,\n",
            "    Extend = 4,\n    RegionalIndicator = 5,\n    Prepend = 6,\n",
            "    SpacingMark = 7,\n    L = 8,\n    V = 9,\n    T = 10,\n",
            "    Lv = 11,\n    Lvt = 12,\n    Zwj = 13,\n}\n\n",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
            "#[repr(u8)]\n",
            "pub(crate) enum IndicConjunctBreak {\n",
            "    None = 0,\n    Consonant = 1,\n    Extend = 2,\n    Linker = 3,\n}\n\n",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
            "pub(crate) struct WidthProperties {\n",
            "    pub(crate) east_asian_width: EastAsianWidth,\n",
            "    pub(crate) emoji_presentation: bool,\n}\n\n",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
            "pub(crate) struct GraphemeProperties {\n",
            "    pub(crate) cluster_break: GraphemeClusterBreak,\n",
            "    pub(crate) indic_conjunct_break: IndicConjunctBreak,\n",
            "    pub(crate) extended_pictographic: bool,\n",
            "    pub(crate) emoji_modifier: bool,\n}\n\n",
            "const START_MASK: u64 = (1 << 21) - 1;\n",
            "const VALUE_MASK: u64 = 0xff;\n\n",
            "pub(crate) const fn unpack_start(packed: u64) -> u32 {\n",
            "    (packed & START_MASK) as u32\n}\n\n",
            "pub(crate) const fn unpack_end(packed: u64) -> u32 {\n",
            "    ((packed >> 21) & START_MASK) as u32\n}\n\n",
            "pub(crate) const fn unpack_value(packed: u64) -> u8 {\n",
            "    ((packed >> 42) & VALUE_MASK) as u8\n}\n\n",
            "#[inline]\nfn lookup(table: &[u64], codepoint: u32) -> u8 {\n",
            "    if codepoint > 0x10ffff {\n        return 0;\n    }\n",
            "    let mut low = 0;\n    let mut high = table.len();\n",
            "    while low < high {\n",
            "        let middle = low + (high - low) / 2;\n",
            "        if unpack_start(table[middle]) <= codepoint {\n",
            "            low = middle + 1;\n        } else {\n            high = middle;\n        }\n",
            "    }\n",
            "    let packed = table[low - 1];\n",
            "    debug_assert!(codepoint <= unpack_end(packed));\n",
            "    unpack_value(packed)\n}\n\n",
            "#[inline]\npub(crate) fn width_properties(codepoint: u32) -> WidthProperties {\n",
            "    let value = lookup(WIDTH_RANGES, codepoint);\n",
            "    let east_asian_width = match value & 0x07 {\n",
            "        0 => EastAsianWidth::Neutral,\n        1 => EastAsianWidth::Ambiguous,\n",
            "        2 => EastAsianWidth::Halfwidth,\n        3 => EastAsianWidth::Narrow,\n",
            "        4 => EastAsianWidth::Wide,\n        5 => EastAsianWidth::Fullwidth,\n",
            "        _ => unreachable!(),\n    };\n",
            "    WidthProperties {\n        east_asian_width,\n",
            "        emoji_presentation: value & 0x08 != 0,\n    }\n}\n\n",
            "#[inline]\npub(crate) fn grapheme_properties(codepoint: u32) -> GraphemeProperties {\n",
            "    let value = lookup(GRAPHEME_RANGES, codepoint);\n",
            "    let cluster_break = match value & 0x0f {\n",
            "        0 => GraphemeClusterBreak::Other,\n        1 => GraphemeClusterBreak::Cr,\n",
            "        2 => GraphemeClusterBreak::Lf,\n        3 => GraphemeClusterBreak::Control,\n",
            "        4 => GraphemeClusterBreak::Extend,\n        5 => GraphemeClusterBreak::RegionalIndicator,\n",
            "        6 => GraphemeClusterBreak::Prepend,\n        7 => GraphemeClusterBreak::SpacingMark,\n",
            "        8 => GraphemeClusterBreak::L,\n        9 => GraphemeClusterBreak::V,\n",
            "        10 => GraphemeClusterBreak::T,\n        11 => GraphemeClusterBreak::Lv,\n",
            "        12 => GraphemeClusterBreak::Lvt,\n        13 => GraphemeClusterBreak::Zwj,\n",
            "        _ => unreachable!(),\n    };\n",
            "    let indic_conjunct_break = match (value >> 4) & 0x03 {\n",
            "        0 => IndicConjunctBreak::None,\n        1 => IndicConjunctBreak::Consonant,\n",
            "        2 => IndicConjunctBreak::Extend,\n        3 => IndicConjunctBreak::Linker,\n",
            "        _ => unreachable!(),\n    };\n",
            "    GraphemeProperties {\n        cluster_break,\n        indic_conjunct_break,\n",
            "        extended_pictographic: value & 0x40 != 0,\n",
            "        emoji_modifier: value & 0x80 != 0,\n    }\n}\n\n",
        ]
    )
    lines.extend(
        [
            "#[inline]\npub(crate) fn is_emoji_variation_base(codepoint: u32) -> bool {\n",
            "    let mut low = 0;\n    let mut high = EMOJI_VARIATION_BASES.len();\n",
            "    while low < high {\n",
            "        let middle = low + (high - low) / 2;\n",
            "        let candidate = EMOJI_VARIATION_BASES[middle];\n",
            "        if candidate < codepoint {\n            low = middle + 1;\n",
            "        } else {\n            high = middle;\n        }\n",
            "    }\n",
            "    low < EMOJI_VARIATION_BASES.len() && EMOJI_VARIATION_BASES[low] == codepoint\n",
            "}\n\n",
            "pub(crate) const EMOJI_VARIATION_BASES: &[u32] = &[\n",
        ]
    )
    lines.extend(f"    0x{base:x},\n" for base in emoji_variation_bases)
    lines.append("];\n\n")
    lines.extend(render_array("WIDTH_RANGES", width_ranges))
    lines.extend(render_array("GRAPHEME_RANGES", grapheme_ranges))
    return ("".join(lines).rstrip() + "\n").encode("utf-8")


def generate(manifest_path: Path, generator_path: Path, source_dir: Path) -> tuple[bytes, bytes, dict]:
    manifest = load_manifest(manifest_path)
    paths = source_map(manifest, source_dir)
    validate_sources(manifest, paths)

    eaw_explicit, eaw_missing = parse_east_asian_width(paths["derived_east_asian_width"])
    eaw = complete_ranges(eaw_explicit, eaw_missing, EAST_ASIAN_WIDTH["N"])
    gcb_explicit = parse_grapheme_break(paths["grapheme_break_property"])
    gcb = complete_ranges(gcb_explicit, [], GRAPHEME_BREAK["Other"])
    incb = parse_incb(paths["derived_core_properties"])
    emoji = parse_emoji(paths["emoji_data"])
    emoji_variation_bases = parse_emoji_variation_bases(paths["emoji_variation_sequences"])

    width_ranges = combine_ranges(
        [(eaw, EAST_ASIAN_WIDTH["N"]), (emoji["Emoji_Presentation"], 0)],
        lambda values: values[0] | (values[1] << 3),
    )
    grapheme_ranges = combine_ranges(
        [
            (gcb, GRAPHEME_BREAK["Other"]),
            (incb, INDIC_CONJUNCT_BREAK["None"]),
            (emoji["Extended_Pictographic"], 0),
            (emoji["Emoji_Modifier"], 0),
        ],
        lambda values: values[0] | (values[1] << 4) | (values[2] << 6) | (values[3] << 7),
    )
    fixture_cases, fixture_stats = parse_grapheme_break_test(
        paths["grapheme_break_test"], grapheme_ranges
    )
    output = render_generated(
        manifest_path,
        generator_path,
        manifest,
        width_ranges,
        grapheme_ranges,
        emoji_variation_bases,
        fixture_stats,
    )
    stats = {
        "width_ranges": len(width_ranges),
        "grapheme_ranges": len(grapheme_ranges),
        "payload_bytes": (len(width_ranges) + len(grapheme_ranges)) * 8,
        "emoji_variation_bases": len(emoji_variation_bases),
        "emoji_variation_payload_bytes": len(emoji_variation_bases) * 4,
        "source_bytes": len(output),
        "fixture_cases": fixture_stats[0],
        "fixture_codepoints": fixture_stats[1],
        "fixture_boundaries": fixture_stats[2],
    }
    fixture_output = render_grapheme_break_tests(fixture_cases, fixture_stats)
    return output, fixture_output, stats


def self_test(manifest_path: Path, generator_path: Path, source_dir: Path) -> None:
    manifest = load_manifest(manifest_path)
    paths = source_map(manifest, source_dir)
    validate_sources(manifest, paths)
    first, first_fixture, first_stats = generate(manifest_path, generator_path, source_dir)
    second, second_fixture, second_stats = generate(manifest_path, generator_path, source_dir)
    if first != second or first_fixture != second_fixture or first_stats != second_stats:
        raise GenerationError("two in-process generations were not byte-identical")

    with tempfile.TemporaryDirectory(prefix="s060-unicode-negative-") as temporary:
        corrupt_root = Path(temporary) / "corrupt"
        shutil.copytree(source_dir, corrupt_root)
        corrupt_path = corrupt_root / manifest["sources"][0]["path"]
        with corrupt_path.open("ab") as target:
            target.write(b"\n# corrupt\n")
        try:
            validate_sources(manifest, source_map(manifest, corrupt_root))
        except GenerationError as error:
            if "checksum mismatch" not in str(error):
                raise GenerationError(f"corrupt-input test failed for the wrong reason: {error}")
        else:
            raise GenerationError("corrupt input unexpectedly passed validation")

        wrong_root = Path(temporary) / "wrong-version"
        shutil.copytree(source_dir, wrong_root)
        wrong_spec = dict(manifest["sources"][0])
        wrong_path = wrong_root / wrong_spec["path"]
        content = wrong_path.read_text(encoding="utf-8")
        marker = wrong_spec["version_markers"][0]
        if marker not in content:
            raise GenerationError("self-test could not find version marker")
        wrong_path.write_text(content.replace(marker, marker.replace("17.0.0", "16.0.0"), 1), encoding="utf-8")
        wrong_spec["sha256"] = sha256_file(wrong_path)
        try:
            validate_source(wrong_spec, wrong_path)
        except GenerationError as error:
            if "wrong Unicode version" not in str(error):
                raise GenerationError(f"wrong-version test failed for the wrong reason: {error}")
        else:
            raise GenerationError("wrong-version input unexpectedly passed validation")

    print("self-test: deterministic generation and corrupt/wrong-version failures passed")
    print(json.dumps(first_stats, sort_keys=True))


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-dir", required=True, type=Path, help="offline Unicode ucd directory")
    parser.add_argument(
        "--manifest",
        type=Path,
        default=Path(__file__).with_name("sources.json"),
        help="pinned source manifest",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=Path(__file__).resolve().parents[2] / "crates/mt-core/src/width/unicode_tables.rs",
        help="generated Rust destination",
    )
    parser.add_argument(
        "--grapheme-test-output",
        type=Path,
        default=Path(__file__).resolve().parents[2]
        / "crates/mt-core/src/width/grapheme_break_tests.rs",
        help="generated test-only GraphemeBreakTest Rust destination",
    )
    action = parser.add_mutually_exclusive_group()
    action.add_argument("--write", action="store_true", help="atomically replace generated output")
    action.add_argument("--check", action="store_true", help="fail unless output is current")
    action.add_argument("--self-test", action="store_true", help="run deterministic and negative tests")
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    manifest_path = args.manifest.resolve()
    generator_path = Path(__file__).resolve()
    source_dir = args.source_dir.resolve()
    try:
        if args.self_test:
            self_test(manifest_path, generator_path, source_dir)
            return 0
        output, fixture_output, stats = generate(manifest_path, generator_path, source_dir)
        if args.write:
            outputs = ((args.output, output), (args.grapheme_test_output, fixture_output))
            for path, contents in outputs:
                if path.is_file() and path.read_bytes() == contents:
                    continue
                path.parent.mkdir(parents=True, exist_ok=True)
                with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as temporary:
                    temporary.write(contents)
                    temporary.flush()
                    os.fsync(temporary.fileno())
                    temporary_path = Path(temporary.name)
                os.replace(temporary_path, path)
            print(f"wrote {args.output}")
            print(f"wrote {args.grapheme_test_output}")
        else:
            for path, expected in (
                (args.output, output),
                (args.grapheme_test_output, fixture_output),
            ):
                try:
                    existing = path.read_bytes()
                except OSError as error:
                    raise GenerationError(f"generated output is missing: {error}") from error
                if existing != expected:
                    raise GenerationError(
                        f"generated output is stale: run {generator_path} --source-dir ... --write"
                    )
            print(f"checked {args.output}")
            print(f"checked {args.grapheme_test_output}")
        print(json.dumps(stats, sort_keys=True))
        return 0
    except GenerationError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
