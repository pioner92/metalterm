from __future__ import annotations

import importlib.util
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock


TOOLS = Path(__file__).resolve().parent
HELPER = TOOLS / "ghostty-sdk-safe-verify.py"
SPEC = importlib.util.spec_from_file_location("ghostty_sdk_safe_verify", HELPER)
assert SPEC is not None and SPEC.loader is not None
verify = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(verify)


def completed(argv: list[str], code: int, stdout: str = "", stderr: str = ""):
    return subprocess.CompletedProcess(argv, code, stdout, stderr)


class LinkShapeTests(unittest.TestCase):
    def fixture(self, root: Path) -> tuple[str, Path, Path, Path, Path]:
        cache = root / "local"
        global_cache = root / "global"
        runner_dir = cache / "o/runner"
        runtime_dir = global_cache / "o/runtime"
        runner_dir.mkdir(parents=True)
        runtime_dir.mkdir(parents=True)
        runner = runner_dir / "build"
        runner_object = runner_dir / "build_zcu.o"
        runtime = runtime_dir / "libcompiler_rt.a"
        runner.write_bytes(b"stock")
        runner_object.write_bytes(b"object")
        runtime.write_bytes(b"archive")
        sdk = root / "MacOSX15.4.sdk"
        sdk.mkdir()
        diagnostics = (
            "zig ld -dynamic -platform_version macos 26.6.2 15.4 "
            f"-syslibroot {sdk} -e _main -o {runner} {runner_object} "
            f"-lSystem {runtime}"
        )
        return diagnostics, cache, global_cache, sdk, runner

    def test_exact_native_link_argv_is_sdk_bound(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            diagnostics, cache, global_cache, sdk, runner = self.fixture(root)
            argv, parsed_runner, runner_object, sdk_version = verify._parse_runner_link(
                diagnostics,
                cache=cache,
                global_cache=global_cache,
                sdk=sdk,
                host_version="26.6.2",
                machine="arm64",
            )
            self.assertEqual(parsed_runner, runner)
            self.assertEqual(runner_object, runner.parent / "build_zcu.o")
            self.assertEqual(sdk_version, "15.4")
            self.assertEqual(
                argv,
                [
                    "rtk",
                    "proxy",
                    "/usr/bin/ld",
                    "-dynamic",
                    "-arch",
                    "arm64",
                    "-platform_version",
                    "macos",
                    "15.4",
                    "15.4",
                    "-syslibroot",
                    str(sdk),
                    "-e",
                    "_main",
                    "-o",
                    str(runner),
                    str(runner.parent / "build_zcu.o"),
                    "-lSystem",
                    str(global_cache / "o/runtime/libcompiler_rt.a"),
                ],
            )

    def test_changed_link_or_foreign_runner_object_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            diagnostics, cache, global_cache, sdk, _runner = self.fixture(root)
            with self.assertRaisesRegex(verify.VerifyError, "one exact"):
                verify._parse_runner_link(
                    diagnostics + "\n" + diagnostics,
                    cache=cache,
                    global_cache=global_cache,
                    sdk=sdk,
                    host_version="26.6.2",
                    machine="arm64",
                )
            foreign = root / "foreign/build_zcu.o"
            foreign.parent.mkdir()
            foreign.write_bytes(b"foreign")
            mutated = diagnostics.replace(str(cache / "o/runner/build_zcu.o"), str(foreign))
            with self.assertRaisesRegex(verify.VerifyError, "escaped"):
                verify._parse_runner_link(
                    mutated,
                    cache=cache,
                    global_cache=global_cache,
                    sdk=sdk,
                    host_version="26.6.2",
                    machine="arm64",
                )

    def test_invalid_sdk_host_and_architecture_fail_closed(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            diagnostics, cache, global_cache, sdk, _runner = self.fixture(root)
            for mutation, message in (
                (diagnostics.replace("15.4 -syslibroot", "sdk -syslibroot"), "SDK version"),
                (diagnostics.replace("macos", "linux", 1), "one exact"),
            ):
                with self.subTest(message=message), self.assertRaisesRegex(
                    verify.VerifyError, message
                ):
                    verify._parse_runner_link(
                        mutation,
                        cache=cache,
                        global_cache=global_cache,
                        sdk=sdk,
                        host_version="26.6.2",
                        machine="arm64",
                    )
            with self.assertRaisesRegex(verify.VerifyError, "unsupported"):
                verify._parse_runner_link(
                    diagnostics,
                    cache=cache,
                    global_cache=global_cache,
                    sdk=sdk,
                    host_version="26.6.2",
                    machine="x86_64",
                )


class CommandContractTests(unittest.TestCase):
    def test_raw_non_rtk_child_is_rejected(self) -> None:
        with self.assertRaisesRegex(verify.VerifyError, "raw non-RTK"):
            verify._run(
                ["/usr/bin/ld", "-v"], cwd=Path("/private/tmp"), environment={}
            )

    def test_exact_argv_cwd_environment_and_receipt(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            toolchain = root / "toolchain"
            zig = toolchain / "zig-0.15.2/zig"
            zig.parent.mkdir(parents=True)
            zig_lib = zig.parent / "lib"
            zig_lib.mkdir()
            (toolchain / "shim").mkdir()
            sdk = root / "MacOSX15.4.sdk"
            sdk.mkdir()
            work = root / "work"
            work.mkdir()
            path_value = f"{toolchain / 'shim'}:{zig.parent}:/usr/bin:/bin"
            calls: list[tuple[list[str], Path, dict[str, str]]] = []

            def fake_run(argv, *, cwd, environment):
                calls.append((list(argv), cwd, dict(environment)))
                if argv[-2:] == ["/usr/bin/uname", "-s"]:
                    return completed(argv, 0, "Darwin\n")
                if argv[-2:] == ["/usr/bin/uname", "-m"]:
                    return completed(argv, 0, "arm64\n")
                if argv[-2:] == ["/usr/bin/sw_vers", "-productVersion"]:
                    return completed(argv, 0, "26.6.2\n")
                if argv[-1] == "version":
                    return completed(argv, 0, "0.15.2\n")
                if len(argv) > 3 and argv[3] == "build":
                    cache = work / "local-cache"
                    global_cache = work / "global-cache"
                    runner_dir = cache / "o/runner"
                    runtime_dir = global_cache / "o/runtime"
                    runner_dir.mkdir(parents=True)
                    runtime_dir.mkdir(parents=True)
                    runner = runner_dir / "build"
                    runner.write_bytes(b"stock")
                    runner_object = runner_dir / "build_zcu.o"
                    runner_object.write_bytes(b"object")
                    runtime = runtime_dir / "libcompiler_rt.a"
                    runtime.write_bytes(b"archive")
                    line = (
                        "zig ld -dynamic -platform_version macos 26.6.2 15.4 "
                        f"-syslibroot {sdk} -e _main -o {runner} {runner_object} "
                        f"-lSystem {runtime}\n"
                    )
                    return completed(argv, 0, line)
                if argv[2] == "/usr/bin/ld":
                    Path(argv[argv.index("-o") + 1]).write_bytes(b"linked")
                    return completed(argv, 0)
                return completed(argv, 0)

            with mock.patch.object(verify, "_identity"), mock.patch.object(
                verify, "_run", side_effect=fake_run
            ), mock.patch.object(verify.sys, "platform", "darwin"), mock.patch.object(
                verify.platform, "system", return_value="Darwin"
            ), mock.patch.dict(os.environ, {"PATH": path_value}, clear=True):
                receipt = verify.verify(zig, zig_lib, sdk, work)

            source = work / "source"
            cache = work / "local-cache"
            global_cache = work / "global-cache"
            runner = cache / "o/runner/build"
            self.assertEqual(
                receipt,
                "zig 0.15.2 + MacOSX15.4 SDK-safe runner verified: "
                "host-min=26.6.2 linked=6 bytes",
            )
            expected = [
                ["rtk", "proxy", "/usr/bin/uname", "-s"],
                ["rtk", "proxy", "/usr/bin/uname", "-m"],
                ["rtk", "proxy", "/usr/bin/sw_vers", "-productVersion"],
                ["rtk", "proxy", str(zig), "version"],
                [
                    "rtk",
                    "proxy",
                    str(zig),
                    "build",
                    "--cache-dir",
                    str(cache),
                    "--global-cache-dir",
                    str(global_cache),
                    "--verbose-link",
                ],
                [
                    "rtk",
                    "proxy",
                    "/usr/bin/ld",
                    "-dynamic",
                    "-arch",
                    "arm64",
                    "-platform_version",
                    "macos",
                    "15.4",
                    "15.4",
                    "-syslibroot",
                    str(sdk),
                    "-e",
                    "_main",
                    "-o",
                    str(runner),
                    str(runner.parent / "build_zcu.o"),
                    "-lSystem",
                    str(global_cache / "o/runtime/libcompiler_rt.a"),
                ],
                [
                    "rtk",
                    "proxy",
                    str(runner),
                    str(zig),
                    str(zig_lib),
                    str(source),
                    str(cache),
                    str(global_cache),
                ],
            ]
            self.assertEqual([argv for argv, _cwd, _env in calls], expected)
            self.assertTrue(all(cwd == source for _argv, cwd, _env in calls))
            self.assertTrue(
                all(
                    env == {"PATH": path_value, "PYTHONDONTWRITEBYTECODE": "1"}
                    for _argv, _cwd, env in calls
                )
            )

    def test_disabled_relink_restores_zero_byte_failure(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            toolchain = root / "toolchain"
            zig = toolchain / "zig-0.15.2/zig"
            zig.parent.mkdir(parents=True)
            zig_lib = zig.parent / "lib"
            zig_lib.mkdir()
            (toolchain / "shim").mkdir()
            sdk = root / "MacOSX15.4.sdk"
            sdk.mkdir()
            work = root / "work"
            work.mkdir()
            path_value = f"{toolchain / 'shim'}:{zig.parent}:/usr/bin"

            def fake_run(argv, *, cwd, environment):
                if argv[-2:] == ["/usr/bin/uname", "-s"]:
                    return completed(argv, 0, "Darwin\n")
                if argv[-2:] == ["/usr/bin/uname", "-m"]:
                    return completed(argv, 0, "arm64\n")
                if argv[-2:] == ["/usr/bin/sw_vers", "-productVersion"]:
                    return completed(argv, 0, "26.6.2\n")
                if argv[-1] == "version":
                    return completed(argv, 0, "0.15.2\n")
                if len(argv) > 3 and argv[3] == "build":
                    cache = work / "local-cache"
                    global_cache = work / "global-cache"
                    runner_dir = cache / "o/runner"
                    runtime_dir = global_cache / "o/runtime"
                    runner_dir.mkdir(parents=True)
                    runtime_dir.mkdir(parents=True)
                    runner = runner_dir / "build"
                    runner.write_bytes(b"stock")
                    runner_object = runner_dir / "build_zcu.o"
                    runner_object.write_bytes(b"object")
                    runtime = runtime_dir / "libcompiler_rt.a"
                    runtime.write_bytes(b"archive")
                    line = (
                        "zig ld -dynamic -platform_version macos 26.6.2 15.4 "
                        f"-syslibroot {sdk} -e _main -o {runner} {runner_object} "
                        f"-lSystem {runtime}\n"
                    )
                    return completed(argv, 0, line)
                if argv[2] == "/usr/bin/ld":
                    Path(argv[argv.index("-o") + 1]).write_bytes(b"")
                    return completed(argv, 0)
                return completed(argv, 0)

            with mock.patch.object(verify, "_identity"), mock.patch.object(
                verify, "_run", side_effect=fake_run
            ), mock.patch.object(verify.sys, "platform", "darwin"), mock.patch.object(
                verify.platform, "system", return_value="Darwin"
            ), mock.patch.dict(os.environ, {"PATH": path_value}, clear=True), self.assertRaisesRegex(
                verify.VerifyError, "is empty"
            ):
                verify.verify(zig, zig_lib, sdk, work)


if __name__ == "__main__":
    unittest.main()
