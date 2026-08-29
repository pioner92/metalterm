#!/usr/bin/env python3
"""Fail-closed S011 retained-sample runner and analyzer.

This script never deletes or truncates evidence. `init` requires an absent raw path; every
other command appends complete process output or reads it. A failed child is recorded and
stops the window, so there is no selective retry path.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import statistics
import subprocess
import sys
from pathlib import Path
from typing import Any

ORDER_SCHEDULE = tuple("BF" if pair % 2 else "FB" for pair in range(1, 33))
SCALE_SCHEDULE = tuple("SL" if pair % 2 else "LS" for pair in range(1, 11))
CPU_LIMITS = {
    "ascii": 1.010,
    "unicode": 1.010,
    "control-query": 1.020,
    "product-ris": 1.100,
}
LAYOUTS = {
    "SourceCell": 40,
    "Screen": 576,
    "TermState": 2808,
    "Term": 4240,
}
RSS_RATIO_LIMIT = 1.05
RSS_BYTES_LIMIT = 1_048_576
PRODUCT_SCALE_LIMIT = 1.10
STRICT_NORMALIZED_SCALE_LIMIT = 1.20
STRICT_ABSOLUTE_NS = {"debug": 2_000_000.0, "release": 1_000_000.0}
BINARY_LIMITS = {
    "rlib_bytes": 32 * 1024,
    "rmeta_bytes": 24 * 1024,
    "object_bytes": 16 * 1024,
    "app_bytes": 16 * 1024,
}
PREFIX = {
    "cpu": "s011_cpu",
    "alloc": "s011_alloc",
    "ram": "s011_ram",
    "scaling": "s011_scaling",
    "layout": "s011_layout",
}


def append(raw: Path, record: dict[str, Any]) -> None:
    if not raw.is_file():
        raise SystemExit(f"raw evidence path is absent: {raw}")
    with raw.open("a", encoding="utf-8") as stream:
        stream.write(json.dumps(record, sort_keys=True, separators=(",", ":")) + "\n")
        stream.flush()
        os.fsync(stream.fileno())


def records(raw: Path) -> list[dict[str, Any]]:
    with raw.open(encoding="utf-8") as stream:
        return [json.loads(line) for line in stream if line.strip()]


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def parse_metrics(line: str, expected_prefix: str) -> dict[str, Any]:
    fields = line.strip().split()
    if not fields or fields[0] != expected_prefix:
        raise ValueError(f"expected {expected_prefix!r}, got {line!r}")
    parsed: dict[str, Any] = {}
    for field in fields[1:]:
        key, value = field.split("=", 1)
        try:
            parsed[key] = int(value)
        except ValueError:
            parsed[key] = value
    return parsed


def invoke(
    raw: Path,
    binary: Path,
    phase: str,
    profile: str,
    axis: str,
    pair: int,
    order: str,
    side: str,
    iterations: int,
    warm: int,
    scale: str | None = None,
) -> None:
    environment = os.environ.copy()
    environment.update(
        {
            "S011_PHASE": phase,
            "S011_AXIS": axis,
            "S011_ITERS": str(iterations),
            "S011_WARM_ITERS": str(warm),
        }
    )
    if scale is not None:
        environment["S011_SCALE"] = scale
    command = [str(binary)]
    if phase == "ram":
        command = ["/usr/bin/time", "-l", str(binary)]
    completed = subprocess.run(command, env=environment, capture_output=True, text=True)
    record: dict[str, Any] = {
        "kind": "sample",
        "phase": phase,
        "profile": profile,
        "axis": axis,
        "pair": pair,
        "order": order,
        "side": side,
        "iterations": iterations,
        "warm": warm,
        "scale": scale,
        "binary": str(binary.resolve()),
        "returncode": completed.returncode,
        "stdout": completed.stdout,
        "stderr": completed.stderr,
    }
    if completed.returncode == 0:
        matching = [
            line
            for line in completed.stdout.splitlines()
            if line.startswith(PREFIX[phase] + " ")
        ]
        if len(matching) != 1:
            record["parse_error"] = (
                f"expected exactly one {PREFIX[phase]} line, found {len(matching)}"
            )
        else:
            try:
                record["metrics"] = parse_metrics(matching[0], PREFIX[phase])
            except (ValueError, TypeError) as error:
                record["parse_error"] = str(error)
        if phase == "ram":
            checkpoints = [
                line
                for line in completed.stdout.splitlines()
                if line.startswith("s011_ram_checkpoint ")
            ]
            if len(checkpoints) == 1:
                checkpoint = parse_metrics(checkpoints[0], "s011_ram_checkpoint")
                record.setdefault("metrics", {})["checkpoint_rss_bytes"] = checkpoint[
                    "rss_bytes"
                ]
            else:
                record["parse_error"] = (
                    f"expected one s011_ram_checkpoint line, found {len(checkpoints)}"
                )
            matches = re.findall(r"^\s*(\d+)\s+maximum resident set size\s*$", completed.stderr, re.M)
            if len(matches) == 1:
                record.setdefault("metrics", {})["max_rss_bytes"] = int(matches[0])
            else:
                record["parse_error"] = (
                    f"expected one maximum resident set size line, found {len(matches)}"
                )
    append(raw, record)
    if completed.returncode != 0 or "parse_error" in record:
        raise SystemExit(
            f"retained child failed; raw evidence preserved, no retry: {record}"
        )


def init(args: argparse.Namespace) -> None:
    raw = args.raw.resolve()
    raw.parent.mkdir(parents=True, exist_ok=True)
    try:
        with raw.open("x", encoding="utf-8") as stream:
            stream.write(
                json.dumps(
                    {
                        "kind": "header",
                        "schema": "S011-measure-v1",
                        "base": args.base,
                        "final": args.final,
                        "rust_harness_sha256": args.rust_sha256,
                        "runner_sha256": args.runner_sha256,
                        "order_schedule": ORDER_SCHEDULE,
                        "scale_schedule": SCALE_SCHEDULE,
                    },
                    sort_keys=True,
                    separators=(",", ":"),
                )
                + "\n"
            )
            stream.flush()
            os.fsync(stream.fileno())
    except FileExistsError as error:
        raise SystemExit(f"raw path must be initially absent: {raw}") from error


def run_pairs(args: argparse.Namespace) -> None:
    if args.pairs > len(ORDER_SCHEDULE):
        raise SystemExit(f"pair count exceeds frozen schedule: {args.pairs}")
    raw = args.raw.resolve()
    if select(raw, args.phase, args.profile, args.axis):
        raise SystemExit("this retained phase/profile/axis already has samples; no retry")
    binaries = {"B": args.base.resolve(), "F": args.final.resolve()}
    for pair, order in enumerate(ORDER_SCHEDULE[: args.pairs], 1):
        for side in order:
            invoke(
                raw,
                binaries[side],
                args.phase,
                args.profile,
                args.axis,
                pair,
                order,
                side,
                args.iterations,
                args.warm,
            )


def run_scaling(args: argparse.Namespace) -> None:
    raw = args.raw.resolve()
    if select(raw, "scaling", args.profile, args.axis):
        raise SystemExit("this retained scaling profile/axis already has samples; no retry")
    binaries = {"B": args.base.resolve(), "F": args.final.resolve()}
    for pair, (order, scale_order) in enumerate(zip(ORDER_SCHEDULE, SCALE_SCHEDULE), 1):
        for side in order:
            for scale_code in scale_order:
                scale = "small" if scale_code == "S" else "large"
                invoke(
                    raw,
                    binaries[side],
                    "scaling",
                    args.profile,
                    args.axis,
                    pair,
                    f"{order}/{scale_order}",
                    side,
                    args.iterations,
                    args.warm,
                    scale,
                )


def record_binary(args: argparse.Namespace) -> None:
    raw = args.raw.resolve()
    duplicate = [
        record
        for record in select(raw, "binary", "release", "binary")
        if record["pair"] == args.batch and record["side"] == args.side
    ]
    if duplicate:
        raise SystemExit("this binary batch/side is already recorded; no retry")
    target = args.target.resolve()
    rlibs = list((target / "release" / "deps").glob("libmt_core-*.rlib"))
    if len(rlibs) != 1:
        raise SystemExit(f"expected exactly one mt-core rlib, found {rlibs}")
    rlib = rlibs[0]
    app = target / "release" / "metalterm"
    if not app.is_file():
        raise SystemExit(f"shipped app is absent: {app}")
    archive = subprocess.run(
        ["/usr/bin/ar", "-tv", str(rlib)], capture_output=True, text=True
    )
    if archive.returncode != 0:
        raise SystemExit(f"ar failed: {archive.stderr}")
    members: list[dict[str, Any]] = []
    for line in archive.stdout.splitlines():
        fields = line.split()
        if len(fields) < 8:
            raise SystemExit(f"unparsed ar line: {line!r}")
        members.append({"name": fields[-1], "bytes": int(fields[2])})
    rmeta = [member for member in members if member["name"] == "lib.rmeta"]
    if len(rmeta) != 1:
        raise SystemExit(f"expected one lib.rmeta member, found {rmeta}")
    metrics = {
        "rlib_bytes": rlib.stat().st_size,
        "rmeta_bytes": rmeta[0]["bytes"],
        "object_bytes": sum(
            member["bytes"] for member in members if member["name"].endswith(".o")
        ),
        "app_bytes": app.stat().st_size,
    }
    append(
        raw,
        {
            "kind": "sample",
            "phase": "binary",
            "profile": "release",
            "axis": "binary",
            "pair": args.batch,
            "order": "BF" if args.batch == 1 else "FB",
            "side": args.side,
            "target": str(target),
            "rlib": str(rlib),
            "app": str(app),
            "rlib_sha256": sha256(rlib),
            "app_sha256": sha256(app),
            "members": members,
            "metrics": metrics,
            "returncode": 0,
            "stdout": archive.stdout,
            "stderr": archive.stderr,
        },
    )


def compile_harness(args: argparse.Namespace) -> None:
    target = args.target.resolve()
    profile_dir = target / ("debug" if args.profile == "debug" else "release") / "deps"
    rlibs = list(profile_dir.glob("libmt_core-*.rlib"))
    if len(rlibs) != 1:
        raise SystemExit(f"expected exactly one mt-core rlib, found {rlibs}")
    output = args.output.resolve()
    output.parent.mkdir(parents=True, exist_ok=True)
    command = [
        "/Users/alex/.cargo/bin/rustc",
        "--edition=2024",
        str(args.source.resolve()),
        "-L",
        f"dependency={profile_dir}",
        "--extern",
        f"mt_core={rlibs[0]}",
    ]
    if args.profile == "debug":
        command.extend(
            ["-C", "debuginfo=0", "-C", "codegen-units=16", "-C", "opt-level=0"]
        )
    else:
        command.extend(
            [
                "-C",
                "opt-level=3",
                "-C",
                "lto=thin",
                "-C",
                "codegen-units=1",
                "-C",
                "panic=unwind",
                "-C",
                "debuginfo=1",
            ]
        )
    command.extend(["-o", str(output)])
    completed = subprocess.run(command, capture_output=True, text=True)
    if completed.returncode != 0:
        raise SystemExit(
            f"harness compile failed: command={command} stdout={completed.stdout!r} "
            f"stderr={completed.stderr!r}"
        )
    print(
        json.dumps(
            {
                "profile": args.profile,
                "rlib": str(rlibs[0]),
                "rlib_sha256": sha256(rlibs[0]),
                "output": str(output),
                "output_sha256": sha256(output),
                "command": command,
            },
            sort_keys=True,
        )
    )


def select(
    raw: Path, phase: str, profile: str, axis: str
) -> list[dict[str, Any]]:
    selected = [
        record
        for record in records(raw)
        if record.get("kind") == "sample"
        and record.get("phase") == phase
        and record.get("profile") == profile
        and record.get("axis") == axis
    ]
    failed = [
        record
        for record in selected
        if record.get("returncode") != 0 or "parse_error" in record
    ]
    if failed:
        raise SystemExit(f"raw evidence contains failed retained samples: {failed}")
    return selected


def exact_pair_counts(samples: list[dict[str, Any]], pairs: int) -> None:
    expected = set(range(1, pairs + 1))
    for side in "BF":
        side_samples = [sample for sample in samples if sample["side"] == side]
        if len(side_samples) != pairs:
            raise SystemExit(f"expected {pairs} {side} samples, found {len(side_samples)}")
        actual = {sample["pair"] for sample in side_samples}
        if actual != expected:
            raise SystemExit(f"{side} pair ids differ: {sorted(actual)}")
    for sample in samples:
        expected_order = ORDER_SCHEDULE[sample["pair"] - 1]
        if not str(sample["order"]).startswith(expected_order):
            raise SystemExit(
                f"pair {sample['pair']} order {sample['order']} != {expected_order}"
            )


def median_metric(samples: list[dict[str, Any]], side: str, metric: str) -> float:
    return statistics.median(
        sample["metrics"][metric] for sample in samples if sample["side"] == side
    )


def analyze_cpu(args: argparse.Namespace) -> None:
    samples = select(args.raw.resolve(), "cpu", args.profile, args.axis)
    exact_pair_counts(samples, 32)
    base = median_metric(samples, "B", "elapsed_ns")
    final = median_metric(samples, "F", "elapsed_ns")
    by_key = {(sample["pair"], sample["side"]): sample for sample in samples}
    paired = statistics.median(
        by_key[(pair, "F")]["metrics"]["elapsed_ns"]
        / by_key[(pair, "B")]["metrics"]["elapsed_ns"]
        for pair in range(1, 33)
    )
    side_ratio = final / base
    if args.axis == "strict-ris":
        final_per_ris = statistics.median(
            sample["metrics"]["elapsed_ns"] / sample["metrics"]["iterations"]
            for sample in samples
            if sample["side"] == "F"
        )
        limit = STRICT_ABSOLUTE_NS[args.profile]
        print(
            f"cpu profile={args.profile} axis=strict-ris F_ns_per_ris={final_per_ris:.3f} "
            f"absolute_limit_ns={limit:.0f} B_reference_median={base} F_median={final}"
        )
        if final_per_ris > limit:
            raise SystemExit("strict RIS absolute CPU budget failed; hard stop, no retry")
        return
    limit = CPU_LIMITS[args.axis]
    print(
        f"cpu profile={args.profile} axis={args.axis} B_median={base} "
        f"F_median={final} side_ratio={side_ratio:.9f} paired_ratio={paired:.9f} "
        f"limit={limit:.3f}"
    )
    if side_ratio > limit or paired > limit:
        raise SystemExit("CPU budget failed; hard stop, no retry")


def analyze_alloc(args: argparse.Namespace) -> None:
    samples = select(args.raw.resolve(), "alloc", args.profile, args.axis)
    exact_pair_counts(samples, args.pairs)
    for sample in samples:
        if args.axis in {"product-ris", "strict-ris"} and sample["side"] == "B":
            continue
        metrics = sample["metrics"]
        tuple_ = (
            metrics["alloc"],
            metrics["alloc_zeroed"],
            metrics["realloc"],
            metrics["requested_bytes"],
        )
        if tuple_ != (0, 0, 0, 0):
            raise SystemExit(f"allocation budget failed: {sample}; hard stop, no retry")
    print(
        f"alloc profile={args.profile} axis={args.axis} samples={len(samples)} "
        + (
            "F allocation/request tuples=0/0/0/0; B retained as attributed observation"
            if args.axis in {"product-ris", "strict-ris"}
            else "all B/F allocation/request tuples=0/0/0/0"
        )
    )


def analyze_ram(args: argparse.Namespace) -> None:
    samples = select(args.raw.resolve(), "ram", args.profile, args.axis)
    exact_pair_counts(samples, args.pairs)
    for sample in samples:
        checkpoint = sample["metrics"]["checkpoint_rss_bytes"]
        final = sample["metrics"]["final_rss_bytes"]
        if final > checkpoint * RSS_RATIO_LIMIT or final > checkpoint + RSS_BYTES_LIMIT:
            raise SystemExit(
                f"repeated-RIS retained-growth budget failed: {sample}; hard stop, no retry"
            )
    for metric in [
        "cold_rss_bytes",
        "steady_rss_bytes",
        "checkpoint_rss_bytes",
        "final_rss_bytes",
        "max_rss_bytes",
    ]:
        base = median_metric(samples, "B", metric)
        final = median_metric(samples, "F", metric)
        ratio_limit = base * RSS_RATIO_LIMIT
        byte_limit = base + RSS_BYTES_LIMIT
        passed = final <= ratio_limit and final <= byte_limit
        print(
            f"ram profile={args.profile} axis={args.axis} metric={metric} B={base} F={final} "
            f"ratio={final / base:.9f} delta={final - base} pass={passed}"
        )
        if not passed:
            raise SystemExit("RSS budget failed; hard stop, no retry")


def analyze_scaling(args: argparse.Namespace) -> None:
    samples = select(args.raw.resolve(), "scaling", args.profile, args.axis)
    expected = 10 * 2 * 2
    if len(samples) != expected:
        raise SystemExit(f"expected {expected} scaling samples, found {len(samples)}")
    for pair in range(1, 11):
        pair_samples = [sample for sample in samples if sample["pair"] == pair]
        expected_order = ORDER_SCHEDULE[pair - 1]
        expected_scale = SCALE_SCHEDULE[pair - 1]
        if len(pair_samples) != 4:
            raise SystemExit(f"scaling pair {pair} has {len(pair_samples)} samples, expected 4")
        for side in "BF":
            for scale in ["small", "large"]:
                matching = [
                    sample
                    for sample in pair_samples
                    if sample["side"] == side and sample["scale"] == scale
                ]
                if len(matching) != 1:
                    raise SystemExit(
                        f"scaling pair {pair} {side}/{scale} count={len(matching)}"
                    )
                if matching[0]["order"] != f"{expected_order}/{expected_scale}":
                    raise SystemExit(f"scaling pair {pair} order changed: {matching[0]}")
    final = [sample for sample in samples if sample["side"] == "F"]
    small = statistics.median(
        sample["metrics"]["elapsed_ns"] for sample in final if sample["scale"] == "small"
    )
    large = statistics.median(
        sample["metrics"]["elapsed_ns"] for sample in final if sample["scale"] == "large"
    )
    if args.axis == "product-ris":
        ratio = large / small
        limit = PRODUCT_SCALE_LIMIT
    else:
        ratio = (large / 10_240) / (small / 1_024)
        limit = STRICT_NORMALIZED_SCALE_LIMIT
    print(
        f"scaling axis={args.axis} F_small={small} F_large={large} "
        f"ratio={ratio:.9f} limit={limit:.3f}"
    )
    if ratio > limit:
        raise SystemExit("scaling budget failed; hard stop, no retry")


def analyze_layout(args: argparse.Namespace) -> None:
    samples = select(args.raw.resolve(), "layout", args.profile, "layout")
    exact_pair_counts(samples, args.pairs)
    for sample in samples:
        metrics = sample["metrics"]
        for name, expected in LAYOUTS.items():
            if metrics.get(name) != expected:
                raise SystemExit(
                    f"layout budget failed: {sample['side']} {name}={metrics.get(name)} "
                    f"expected={expected}"
                )
    for name in samples[0]["metrics"]:
        if name in LAYOUTS:
            continue
        base = {sample["metrics"][name] for sample in samples if sample["side"] == "B"}
        final = {sample["metrics"][name] for sample in samples if sample["side"] == "F"}
        if len(base) != 1 or final != base:
            raise SystemExit(f"critical layout grew or varied: {name} B={base} F={final}")
    print(f"layout profile={args.profile} exact frozen layouts and zero critical growth")


def analyze_binary(args: argparse.Namespace) -> None:
    samples = select(args.raw.resolve(), "binary", "release", "binary")
    expected = 2 * args.batches
    if len(samples) != expected:
        raise SystemExit(f"expected {expected} binary snapshots, found {len(samples)}")
    for batch in range(1, args.batches + 1):
        by_side = {
            sample["side"]: sample
            for sample in samples
            if sample["pair"] == batch
        }
        if set(by_side) != {"B", "F"}:
            raise SystemExit(f"binary batch {batch} is incomplete: {by_side}")
        for metric, limit in BINARY_LIMITS.items():
            base = by_side["B"]["metrics"][metric]
            final = by_side["F"]["metrics"][metric]
            delta = final - base
            passed = delta <= limit
            print(
                f"binary batch={batch} metric={metric} B={base} F={final} "
                f"delta={delta} limit={limit} pass={passed}"
            )
            if not passed:
                raise SystemExit("binary budget failed; hard stop, no retry")


def parser() -> argparse.ArgumentParser:
    root = argparse.ArgumentParser()
    commands = root.add_subparsers(dest="command", required=True)

    init_parser = commands.add_parser("init")
    init_parser.add_argument("--raw", type=Path, required=True)
    init_parser.add_argument("--base", required=True)
    init_parser.add_argument("--final", required=True)
    init_parser.add_argument("--rust-sha256", required=True)
    init_parser.add_argument("--runner-sha256", required=True)
    init_parser.set_defaults(function=init)

    pair_parser = commands.add_parser("run-pairs")
    pair_parser.add_argument("--raw", type=Path, required=True)
    pair_parser.add_argument("--base", type=Path, required=True)
    pair_parser.add_argument("--final", type=Path, required=True)
    pair_parser.add_argument("--profile", choices=["debug", "release"], required=True)
    pair_parser.add_argument("--phase", choices=["cpu", "alloc", "ram", "layout"], required=True)
    pair_parser.add_argument("--axis", required=True)
    pair_parser.add_argument("--pairs", type=int, required=True)
    pair_parser.add_argument("--iterations", type=int, required=True)
    pair_parser.add_argument("--warm", type=int, required=True)
    pair_parser.set_defaults(function=run_pairs)

    scaling_parser = commands.add_parser("run-scaling")
    scaling_parser.add_argument("--raw", type=Path, required=True)
    scaling_parser.add_argument("--base", type=Path, required=True)
    scaling_parser.add_argument("--final", type=Path, required=True)
    scaling_parser.add_argument("--profile", choices=["debug", "release"], required=True)
    scaling_parser.add_argument("--axis", choices=["product-ris", "strict-ris"], required=True)
    scaling_parser.add_argument("--iterations", type=int, required=True)
    scaling_parser.add_argument("--warm", type=int, required=True)
    scaling_parser.set_defaults(function=run_scaling)

    compile_parser = commands.add_parser("compile-harness")
    compile_parser.add_argument("--source", type=Path, required=True)
    compile_parser.add_argument("--target", type=Path, required=True)
    compile_parser.add_argument("--output", type=Path, required=True)
    compile_parser.add_argument("--profile", choices=["debug", "release"], required=True)
    compile_parser.set_defaults(function=compile_harness)

    binary_parser = commands.add_parser("record-binary")
    binary_parser.add_argument("--raw", type=Path, required=True)
    binary_parser.add_argument("--batch", type=int, choices=[1, 2], required=True)
    binary_parser.add_argument("--side", choices=["B", "F"], required=True)
    binary_parser.add_argument("--target", type=Path, required=True)
    binary_parser.set_defaults(function=record_binary)

    for name, function in [
        ("analyze-cpu", analyze_cpu),
        ("analyze-alloc", analyze_alloc),
        ("analyze-ram", analyze_ram),
        ("analyze-scaling", analyze_scaling),
        ("analyze-layout", analyze_layout),
        ("analyze-binary", analyze_binary),
    ]:
        analyze_parser = commands.add_parser(name)
        analyze_parser.add_argument("--raw", type=Path, required=True)
        analyze_parser.add_argument("--profile", choices=["debug", "release"], required=True)
        analyze_parser.add_argument("--axis", required=True)
        analyze_parser.add_argument("--pairs", type=int, default=32)
        analyze_parser.add_argument("--batches", type=int, choices=[1, 2], default=2)
        analyze_parser.set_defaults(function=function)
    return root


def main() -> None:
    args = parser().parse_args()
    args.function(args)


if __name__ == "__main__":
    main()
