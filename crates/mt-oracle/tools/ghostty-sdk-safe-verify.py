#!/usr/bin/env python3
"""Verify pinned Zig through its stock macOS build runner.

The host can be newer than the SDK understood by Zig 0.15.2.  Zig still emits
the stock build-runner object, but its native link records the live host as the
minimum and the older SDK as the SDK version.  This verifier accepts only that
diagnosed shape, relinks that one object at the SDK version with Apple's
linker, and executes the unchanged stock runner.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import platform
import re
import shlex
import stat
import subprocess
import sys
from pathlib import Path


ZIG_VERSION = "0.15.2"
ZIG_SHA256 = "c65cd34917923f575448cc0603dd7c2326da0af0e5c323043d090662dcdf351c"
BUILD_API_SHA256 = "cb4c3b7698108d2bfadcd05867713ef837d309f00c41ce8dd5c9786f5f47f0a9"
BUILD_RUNNER_SHA256 = "efb7b81c3510d4cccba674b390263bfd7b7b20a161b194f13bd3a5c6e57ffad1"
BUILD_ZIG = b'const std = @import("std");\n\npub fn build(b: *std.Build) void {\n    _ = b;\n}\n'
BUILD_ZIG_SHA256 = "9e5874c2b15c761ff8666d42ab903d9d72018e9d3dbee1f91e8b0a861b7dd44d"
RTK_PREFIX = ("rtk", "proxy")
VERSION_RE = re.compile(r"[0-9]+(?:\.[0-9]+){1,2}")


class VerifyError(Exception):
    pass


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    try:
        with path.open("rb") as handle:
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(chunk)
    except OSError as exc:
        raise VerifyError(f"cannot hash {path}: {exc}") from exc
    return digest.hexdigest()


def _regular(path: Path, label: str, *, nonempty: bool = False) -> None:
    try:
        metadata = path.lstat()
    except OSError as exc:
        raise VerifyError(f"cannot inspect {label} {path}: {exc}") from exc
    if not stat.S_ISREG(metadata.st_mode) or stat.S_ISLNK(metadata.st_mode):
        raise VerifyError(f"{label} must be a regular non-symlink file: {path}")
    if nonempty and metadata.st_size == 0:
        raise VerifyError(f"{label} is empty: {path}")


def _inside(path: Path, root: Path, label: str) -> None:
    if root.is_symlink():
        raise VerifyError(f"{label} escaped its fresh cache root: {path}")
    try:
        relative = path.relative_to(root)
    except ValueError as exc:
        raise VerifyError(f"{label} escaped its fresh cache root: {path}") from exc
    current = root
    for part in relative.parts:
        current /= part
        if part == ".." or current.is_symlink():
            raise VerifyError(f"{label} escaped its fresh cache root: {path}")


def _run(
    argv: list[str], *, cwd: Path, environment: dict[str, str]
) -> subprocess.CompletedProcess[str]:
    if tuple(argv[:2]) != RTK_PREFIX:
        raise VerifyError("SDK-safe verifier refused a raw non-RTK child command")
    return subprocess.run(
        argv,
        cwd=cwd,
        env=environment,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )


def _identity(path: Path, expected: str, label: str) -> None:
    _regular(path, label, nonempty=True)
    if _sha256(path) != expected:
        raise VerifyError(f"{label} identity changed: {path}")


def _prepare_source(work_dir: Path) -> tuple[Path, Path, Path]:
    if not work_dir.is_absolute() or not work_dir.is_dir() or work_dir.is_symlink():
        raise VerifyError(
            "verification work directory must be an existing absolute non-symlink directory"
        )
    if any(work_dir.iterdir()):
        raise VerifyError("verification work directory must be fresh and empty")
    source = work_dir / "source"
    cache = work_dir / "local-cache"
    global_cache = work_dir / "global-cache"
    source.mkdir()
    build_zig = source / "build.zig"
    build_zig.write_bytes(BUILD_ZIG)
    if build_zig.read_bytes() != BUILD_ZIG or _sha256(build_zig) != BUILD_ZIG_SHA256:
        raise VerifyError("verification source identity changed")
    return source, cache, global_cache


def _parse_runner_link(
    diagnostics: str,
    *,
    cache: Path,
    global_cache: Path,
    sdk: Path,
    host_version: str,
    machine: str,
) -> tuple[list[str], Path, Path, str]:
    candidates = [
        line.strip()
        for line in diagnostics.splitlines()
        if line.startswith("zig ld -dynamic -platform_version macos ")
        and "build_zcu.o" in line
    ]
    if len(candidates) != 1:
        raise VerifyError(
            "Zig host link seam did not expose one exact build-runner link command"
        )
    try:
        link = shlex.split(candidates[0])
    except ValueError as exc:
        raise VerifyError("Zig build-runner link command is not valid shell argv") from exc
    if link[:3] != ["zig", "ld", "-dynamic"]:
        raise VerifyError("Zig build-runner link command prefix changed")
    for token in ("-platform_version", "-syslibroot", "-o", "-e", "-lSystem"):
        if link.count(token) != 1:
            raise VerifyError(f"Zig build-runner link command changed at {token}")
    if "-arch" in link:
        raise VerifyError("Zig build-runner unexpectedly supplied a native architecture")
    # This is a pinned stock runner, not a general-purpose linker wrapper. Validate
    # the whole diagnosed argv before indexing operands or forwarding anything to ld.
    if (
        len(link) != 16
        or link[3:5] != ["-platform_version", "macos"]
        or link[7] != "-syslibroot"
        or link[9:12] != ["-e", "_main", "-o"]
        or link[14] != "-lSystem"
    ):
        raise VerifyError("Zig build-runner link command shape changed")
    platform_index = link.index("-platform_version")
    sysroot_index = link.index("-syslibroot")
    output_index = link.index("-o")
    if platform_index + 3 >= len(link) or link[platform_index + 1] != "macos":
        raise VerifyError("Zig build-runner platform is not macOS")
    host_minimum = link[platform_index + 2]
    sdk_version = link[platform_index + 3]
    if not VERSION_RE.fullmatch(host_minimum) or host_minimum != host_version:
        raise VerifyError("Zig build-runner host minimum changed")
    if not VERSION_RE.fullmatch(sdk_version):
        raise VerifyError("Zig build-runner SDK version is invalid")
    if sdk.name != f"MacOSX{sdk_version}.sdk" or link[sysroot_index + 1] != str(sdk):
        raise VerifyError("Zig build-runner SDK identity changed")
    if machine != "arm64":
        raise VerifyError(f"unsupported macOS host architecture: {machine}")

    runner = Path(link[output_index + 1])
    objects = [Path(token) for token in link if token.endswith("/build_zcu.o")]
    archives = [Path(token) for token in link if token.endswith("/libcompiler_rt.a")]
    if not runner.is_absolute() or len(objects) != 1 or len(archives) != 1:
        raise VerifyError("Zig build-runner output/object/archive shape changed")
    runner_object = objects[0]
    _inside(runner, cache, "Zig build runner")
    _inside(runner_object, cache, "Zig build-runner object")
    _inside(archives[0], global_cache, "Zig compiler runtime archive")
    if runner.name != "build" or runner_object != runner.with_name("build_zcu.o"):
        raise VerifyError("Zig build-runner output/object shape changed")
    _regular(runner_object, "Zig build-runner object", nonempty=True)
    _regular(archives[0], "Zig compiler runtime archive", nonempty=True)

    link[platform_index + 2] = sdk_version
    native_link = [
        "rtk",
        "proxy",
        "/usr/bin/ld",
        link[2],
        "-arch",
        machine,
        *link[3:],
    ]
    return native_link, runner, runner_object, sdk_version


def verify(zig: Path, zig_lib: Path, sdk: Path, work_dir: Path) -> str:
    for path, label in ((zig, "Zig executable"), (zig_lib, "Zig library"), (sdk, "SDK")):
        if not path.is_absolute():
            raise VerifyError(f"{label} path must be absolute")
    if zig_lib != zig.parent / "lib" or not zig_lib.is_dir():
        raise VerifyError("Zig library identity changed")
    if not sdk.is_dir():
        raise VerifyError(f"SDK directory is absent: {sdk}")
    _identity(zig, ZIG_SHA256, "Zig executable")
    _identity(zig_lib / "std/Build.zig", BUILD_API_SHA256, "Zig build API")
    _identity(
        zig_lib / "compiler/build_runner.zig",
        BUILD_RUNNER_SHA256,
        "Zig stock build-runner source",
    )

    source, cache, global_cache = _prepare_source(work_dir)
    expected_prefix = f"{zig.parent.parent / 'shim'}:{zig.parent}:"
    environment = os.environ.copy()
    if not environment.get("PATH", "").startswith(expected_prefix):
        raise VerifyError("pinned Zig/xcrun PATH identity changed")
    environment["PYTHONDONTWRITEBYTECODE"] = "1"

    system = _run(
        ["rtk", "proxy", "/usr/bin/uname", "-s"], cwd=source, environment=environment
    )
    machine = _run(
        ["rtk", "proxy", "/usr/bin/uname", "-m"], cwd=source, environment=environment
    )
    host = _run(
        ["rtk", "proxy", "/usr/bin/sw_vers", "-productVersion"],
        cwd=source,
        environment=environment,
    )
    version = _run(
        ["rtk", "proxy", str(zig), "version"], cwd=source, environment=environment
    )
    identities = (system, machine, host, version)
    if any(item.returncode != 0 or item.stderr for item in identities):
        raise VerifyError("Zig/system identity command failed")
    system_name = system.stdout.strip()
    machine_name = machine.stdout.strip()
    host_version = host.stdout.strip()
    if system_name != "Darwin" or sys.platform != "darwin" or platform.system() != "Darwin":
        raise VerifyError("SDK-safe Zig verification requires a macOS host")
    if version.stdout.strip() != ZIG_VERSION:
        raise VerifyError("pinned Zig version changed")
    if not VERSION_RE.fullmatch(host_version):
        raise VerifyError("macOS host version is invalid")

    parent_argv = [
        "rtk",
        "proxy",
        str(zig),
        "build",
        "--cache-dir",
        str(cache),
        "--global-cache-dir",
        str(global_cache),
        "--verbose-link",
    ]
    parent = _run(parent_argv, cwd=source, environment=environment)
    diagnostics = "\n".join((parent.stdout, parent.stderr)).strip()
    if parent.returncode != 0 and "undefined symbol: _abort" not in diagnostics:
        raise VerifyError(
            f"Zig verification failed before the known host link seam: {diagnostics}"
        )
    native_link, runner, _runner_object, sdk_version = _parse_runner_link(
        diagnostics,
        cache=cache,
        global_cache=global_cache,
        sdk=sdk,
        host_version=host_version,
        machine=machine_name,
    )
    if runner.exists():
        runner.unlink()
    linked = _run(native_link, cwd=source, environment=environment)
    if linked.returncode != 0:
        raise VerifyError(
            f"SDK-bound Zig build-runner relink failed: {linked.stderr.strip()}"
        )
    _regular(runner, "SDK-bound Zig build runner", nonempty=True)

    runner_argv = [
        "rtk",
        "proxy",
        str(runner),
        str(zig),
        str(zig_lib),
        str(source),
        str(cache),
        str(global_cache),
    ]
    completed = _run(runner_argv, cwd=source, environment=environment)
    if completed.returncode != 0 or completed.stdout or completed.stderr:
        diagnostics = "\n".join((completed.stdout, completed.stderr)).strip()
        raise VerifyError(f"SDK-bound Zig build runner failed: {diagnostics}")
    linked_bytes = runner.stat().st_size
    if linked_bytes <= 0:
        raise VerifyError("SDK-bound Zig build runner produced no verification output")
    return (
        f"zig {ZIG_VERSION} + MacOSX{sdk_version} SDK-safe runner verified: "
        f"host-min={host_version} linked={linked_bytes} bytes"
    )


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--zig", required=True, type=Path)
    parser.add_argument("--zig-lib", required=True, type=Path)
    parser.add_argument("--sdk", required=True, type=Path)
    parser.add_argument("--work-dir", required=True, type=Path)
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    try:
        receipt = verify(args.zig, args.zig_lib, args.sdk, args.work_dir)
    except (OSError, VerifyError) as exc:
        print(f"FATAL: {exc}", file=sys.stderr)
        return 1
    print(receipt)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
