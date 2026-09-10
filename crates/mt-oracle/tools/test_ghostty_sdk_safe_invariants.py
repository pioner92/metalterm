from __future__ import annotations

from contextlib import ExitStack, contextmanager
import hashlib
import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

import test_ghostty_sdk_safe_verify as existing

verify = existing.verify
completed = existing.completed


@contextmanager
def pipeline():
    """Run the complete verifier with real files/hashes and a controlled child boundary."""
    with tempfile.TemporaryDirectory() as directory, ExitStack() as patches:
        root = Path(directory)
        zig = root / "toolchain/zig-0.15.2/zig"
        lib = zig.parent / "lib"
        sdk = root / "MacOSX15.4.sdk"
        work = root / "work"
        sdk.mkdir()
        work.mkdir()
        for name, path in (
            ("ZIG_SHA256", zig),
            ("BUILD_API_SHA256", lib / "std/Build.zig"),
            ("BUILD_RUNNER_SHA256", lib / "compiler/build_runner.zig"),
        ):
            path.parent.mkdir(parents=True, exist_ok=True)
            data = name.encode()
            path.write_bytes(data)
            patches.enter_context(mock.patch.object(verify, name, hashlib.sha256(data).hexdigest()))
        state = SimpleNamespace(
            zig=zig, lib=lib, sdk=sdk, work=work, calls=[],
            identity_fault=None, parent_code=0, parent_error="",
            link_code=0, output="file", runner_code=0,
            runner_stdout="", runner_stderr="", truncate_after_run=False,
        )
        def run(argv, *, cwd, environment):
            state.calls.append(argv)
            replies = {
                "/usr/bin/uname -s": "Darwin\n",
                "/usr/bin/uname -m": "arm64\n",
                "/usr/bin/sw_vers -productVersion": "26.6.2\n",
                str(zig) + " version": "0.15.2\n",
            }
            key = " ".join(argv[2:])
            if key in replies:
                if state.identity_fault and state.identity_fault[0] == key:
                    return completed(argv, *state.identity_fault[1:])
                return completed(argv, 0, replies[key])
            if argv[3] == "build":
                cache = work / "local-cache/o/runner"
                runtime = work / "global-cache/o/runtime/libcompiler_rt.a"
                cache.mkdir(parents=True)
                runtime.parent.mkdir(parents=True)
                runner = cache / "build"
                runner.write_bytes(b"stale parent output")
                (cache / "build_zcu.o").write_bytes(b"stock runner object")
                runtime.write_bytes(b"compiler runtime")
                link = ["zig", "ld", "-dynamic", "-platform_version", "macos", "26.6.2", "15.4",
                        "-syslibroot", str(sdk), "-e", "_main", "-o", str(runner),
                        str(cache / "build_zcu.o"), "-lSystem", str(runtime)]
                return completed(argv, state.parent_code, shlex.join(link), state.parent_error)
            if argv[2] == "/usr/bin/ld":
                runner = Path(argv[argv.index("-o") + 1])
                # Reusing the parent's output must never let a broken relink pass.
                if state.output != "missing":
                    if state.output == "symlink":
                        runner.symlink_to(zig)
                    elif state.output == "directory":
                        runner.mkdir()
                    else:
                        runner.write_bytes(b"" if state.output == "empty" else b"linked")
                        runner.chmod(0o755)
                return completed(argv, state.link_code, stderr="link failure" if state.link_code else "")
            if state.truncate_after_run:
                Path(argv[2]).write_bytes(b"")
            return completed(argv, state.runner_code, state.runner_stdout, state.runner_stderr)
        patches.enter_context(mock.patch.object(verify, "_run", side_effect=run))
        patches.enter_context(mock.patch.object(verify.sys, "platform", "darwin"))
        patches.enter_context(mock.patch.object(verify.platform, "system", return_value="Darwin"))
        prefix = f"{zig.parent.parent / 'shim'}:{zig.parent}:/usr/bin:/bin"
        patches.enter_context(mock.patch.dict(os.environ, {"PATH": prefix}, clear=True))
        state.invoke = lambda: verify.verify(state.zig, state.lib, state.sdk, state.work)
        yield state


class PipelineInvariants(unittest.TestCase):
    def test_real_file_identities_and_source_are_checked(self):
        with pipeline() as state:
            self.assertIn("linked=6 bytes", state.invoke())
            self.assertEqual((state.work / "source/build.zig").read_bytes(), verify.BUILD_ZIG)
        for item in ("zig", "api", "runner"):
            for kind in ("changed", "empty", "symlink", "missing"):
                with self.subTest(item=item, kind=kind), pipeline() as state:
                    path = {"zig": state.zig, "api": state.lib / "std/Build.zig",
                            "runner": state.lib / "compiler/build_runner.zig"}[item]
                    if kind == "changed":
                        path.write_bytes(b"changed")
                    elif kind == "empty":
                        path.write_bytes(b"")
                    else:
                        data = path.read_bytes()
                        path.unlink()
                        if kind == "symlink":
                            target = state.work.parent / "identity-target"
                            target.write_bytes(data)
                            path.symlink_to(target)
                    with self.assertRaises(verify.VerifyError):
                        state.invoke()
                    self.assertEqual(state.calls, [], "identity failure launched a child")

    def test_absolute_paths_library_sdk_and_fresh_work_are_required(self):
        for fault in ("zig-relative", "lib-relative", "sdk-relative", "work-relative",
                      "lib-foreign", "sdk-missing", "work-missing", "work-dirty", "work-symlink"):
            with self.subTest(fault=fault), pipeline() as state:
                if fault.endswith("-relative"):
                    setattr(state, fault.split("-")[0], Path("relative"))
                elif fault == "lib-foreign":
                    state.lib = state.work
                elif fault == "sdk-missing":
                    state.sdk.rmdir()
                elif fault == "work-missing":
                    state.work.rmdir()
                elif fault == "work-dirty":
                    (state.work / "sentinel").write_bytes(b"preserve")
                else:
                    actual = state.work.with_name("actual-work")
                    state.work.rename(actual)
                    state.work.symlink_to(actual, target_is_directory=True)
                with self.assertRaises(verify.VerifyError):
                    state.invoke()
                self.assertEqual(state.calls, [])
                if fault == "work-dirty":
                    self.assertEqual((state.work / "sentinel").read_bytes(), b"preserve")

    def test_pinned_path_and_generated_source_are_required(self):
        with pipeline() as state, mock.patch.dict(os.environ, {"PATH": "/usr/bin"}):
            with self.assertRaisesRegex(verify.VerifyError, "PATH identity"):
                state.invoke()
            self.assertEqual(state.calls, [])
        with pipeline() as state, mock.patch.object(verify, "BUILD_ZIG", b"changed"):
            with self.assertRaisesRegex(verify.VerifyError, "source identity"):
                state.invoke()
            self.assertEqual(state.calls, [])

    def test_system_commands_must_succeed_quietly_with_pinned_identity(self):
        for command in ("/usr/bin/uname -s", "/usr/bin/uname -m",
                        "/usr/bin/sw_vers -productVersion", "zig version"):
            for code, stdout, stderr in ((1, "", ""), (0, "", "warning"), (0, "wrong", "")):
                with self.subTest(command=command, response=(code, stdout, stderr)), pipeline() as state:
                    key = str(state.zig) + " version" if command == "zig version" else command
                    state.identity_fault = (key, code, stdout, stderr)
                    with self.assertRaises(verify.VerifyError):
                        state.invoke()
                    self.assertFalse(any(call[2] == "/usr/bin/ld" for call in state.calls))

    def test_only_the_known_parent_link_failure_is_recoverable(self):
        with pipeline() as state:
            state.parent_code = 1
            state.parent_error = "error: undefined symbol: _abort"
            self.assertIn("verified", state.invoke())
        with pipeline() as state:
            state.parent_code = 1
            state.parent_error = "unrelated compilation error"
            with self.assertRaisesRegex(verify.VerifyError, "before the known"):
                state.invoke()
            self.assertFalse(any(call[2] == "/usr/bin/ld" for call in state.calls))

    def test_python_host_must_also_be_macos(self):
        for target, attribute, value in ((verify.sys, "platform", "linux"),
                                         (verify.platform, "system", lambda: "Linux")):
            with self.subTest(attribute=attribute), pipeline() as state:
                with mock.patch.object(target, attribute, value):
                    with self.assertRaisesRegex(verify.VerifyError, "macOS host"):
                        state.invoke()
                self.assertFalse(any(call[2] == "/usr/bin/ld" for call in state.calls))

    def test_relink_must_replace_stale_output_with_nonempty_regular_file(self):
        for fault in ("failed", "empty", "missing", "symlink", "directory"):
            with self.subTest(fault=fault), pipeline() as state:
                state.output = fault if fault != "failed" else "file"
                state.link_code = 1 if fault == "failed" else 0
                with self.assertRaises(verify.VerifyError):
                    state.invoke()
                self.assertEqual(state.calls[-1][2], "/usr/bin/ld", "invalid runner was executed")

    def test_runner_must_succeed_quietly_and_remain_nonempty(self):
        for fault in ("runner_code", "runner_stdout", "runner_stderr", "truncate_after_run"):
            with self.subTest(fault=fault), pipeline() as state:
                value = {"runner_code": 1, "truncate_after_run": True}.get(fault, "unexpected")
                setattr(state, fault, value)
                with self.assertRaises(verify.VerifyError):
                    state.invoke()

    def test_cli_failure_never_prints_a_success_receipt(self):
        for failure in (verify.VerifyError("bad identity"), OSError("cannot execute")):
            with self.subTest(failure=failure), mock.patch.object(verify, "verify", side_effect=failure), \
                    mock.patch("sys.stdout") as stdout, mock.patch("sys.stderr") as stderr:
                self.assertEqual(verify.main(["--zig", "/zig", "--zig-lib", "/lib",
                                             "--sdk", "/sdk", "--work-dir", "/work"]), 1)
                stdout.write.assert_not_called()
                self.assertIn("FATAL:", "".join(call.args[0] for call in stderr.write.call_args_list))


class LinkInvariants(unittest.TestCase):
    def parse(self, diagnostics, cache, global_cache, sdk):
        return verify._parse_runner_link(diagnostics, cache=cache, global_cache=global_cache,
                                         sdk=sdk, host_version="26.6.2", machine="arm64")

    def test_only_the_exact_stock_link_shape_is_accepted(self):
        for fault in ("entry", "extra-flag", "extra-object", "extra-archive", "output-name",
                      "other-object-dir", "missing-command", "truncated-sysroot", "duplicate-output",
                      "native-arch", "host", "sdk-path"):
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                line, cache, global_cache, sdk, runner = existing.LinkShapeTests().fixture(root)
                if fault == "entry":
                    line = line.replace("-e _main", "-e _other")
                elif fault in ("extra-flag", "extra-object", "extra-archive"):
                    line += {"extra-flag": " -dead_strip", "extra-object": " /foreign.o",
                             "extra-archive": " /foreign.a"}[fault]
                elif fault == "output-name":
                    line = line.replace("-o " + str(runner), "-o " + str(runner.with_name("other")))
                elif fault == "other-object-dir":
                    other = cache / "o/other/build_zcu.o"
                    other.parent.mkdir()
                    other.write_bytes(b"foreign")
                    line = line.replace(str(runner.parent / "build_zcu.o"), str(other))
                elif fault == "missing-command":
                    line = ""
                elif fault == "truncated-sysroot":
                    line = line.replace("-syslibroot " + str(sdk), "") + " -syslibroot"
                elif fault == "duplicate-output":
                    line += " -o " + str(runner)
                elif fault == "native-arch":
                    line += " -arch arm64"
                elif fault == "host":
                    line = line.replace("26.6.2", "26.5")
                else:
                    line = line.replace(str(sdk), str(root / "foreign.sdk"))
                with self.assertRaises(verify.VerifyError):
                    self.parse(line, cache, global_cache, sdk)

    def test_cache_boundaries_reject_traversal_and_symlink_parents(self):
        for item in ("runner", "object", "archive"):
            for fault in ("foreign", "traversal", "symlink-parent", "symlink-file", "symlink-root", "empty"):
                with self.subTest(item=item, fault=fault), tempfile.TemporaryDirectory() as directory:
                    root = Path(directory)
                    line, cache, global_cache, sdk, runner = existing.LinkShapeTests().fixture(root)
                    original = {"runner": runner, "object": runner.parent / "build_zcu.o",
                                "archive": global_cache / "o/runtime/libcompiler_rt.a"}[item]
                    boundary = global_cache if item == "archive" else cache
                    foreign = root / "foreign" / original.name
                    foreign.parent.mkdir()
                    foreign.write_bytes(b"foreign")
                    if fault == "foreign":
                        replacement = foreign
                    elif fault == "traversal":
                        replacement = boundary / ".." / "foreign" / original.name
                    elif fault == "symlink-parent":
                        (boundary / "alias").symlink_to(foreign.parent, target_is_directory=True)
                        replacement = boundary / "alias" / original.name
                    elif fault == "symlink-file":
                        original.unlink()
                        original.symlink_to(foreign)
                        replacement = original
                    elif fault == "symlink-root":
                        actual = root / "foreign-cache"
                        boundary.rename(actual)
                        boundary.symlink_to(actual, target_is_directory=True)
                        replacement = original
                    else:
                        if item == "runner":
                            continue  # Zig's empty old output is allowed; the relink must replace it.
                        original.write_bytes(b"")
                        replacement = original
                    line = shlex.join([
                        str(replacement) if token == str(original) else token
                        for token in shlex.split(line)
                    ])
                    with self.assertRaises(verify.VerifyError):
                        self.parse(line, cache, global_cache, sdk)


class ShellWrapperInvariants(unittest.TestCase):
    def test_verify_dispatch_failure_status_fresh_work_and_cleanup(self):
        script = (existing.TOOLS / "ghostty-toolchain.sh").read_text()
        for mode in ("success", "failure", "missing-helper", "symlink-helper"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                sdk = root / "MacOSX15.4.sdk"
                sdk.mkdir()
                toolchain = root / "toolchain"
                (toolchain / "zig-0.15.2/lib").mkdir(parents=True)
                (toolchain / "shim").mkdir()
                for path in (toolchain / "zig-0.15.2/zig", toolchain / "shim/xcrun"):
                    path.write_text("#!/bin/sh\nexit 99\n")
                    path.chmod(0o755)
                # Bind only the fixed SDK path to the fixture; run the actual shell wrapper.
                wrapper = root / "ghostty-toolchain.sh"
                wrapper.write_text(script.replace(
                    "SDK=/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk",
                    "SDK=" + shlex.quote(str(sdk)), 1))
                shim_bin = root / "bin"
                shim_bin.mkdir()
                rtk = shim_bin / "rtk"
                rtk.write_text('#!/bin/sh\n[ "$1" = proxy ] || exit 98\nshift\nexec "$@"\n')
                rtk.chmod(0o755)
                (shim_bin / "python3").symlink_to(sys.executable)
                record = root / "helper-call.json"
                helper = root / "ghostty-sdk-safe-verify.py"
                if mode != "missing-helper":
                    helper.write_text(
                        "import json, os, pathlib, sys\n"
                        "args = dict(zip(sys.argv[1::2], sys.argv[2::2]))\n"
                        "work = pathlib.Path(args['--work-dir'])\n"
                        "assert work.is_absolute() and work.is_dir() and not list(work.iterdir())\n"
                        "pathlib.Path(os.environ['CALL_RECORD']).write_text(json.dumps(args))\n"
                        "(work / 'owned').write_bytes(b'owned')\n"
                        "raise SystemExit(42 if os.environ['TEST_FAILURE'] == '1' else 0)\n"
                    )
                    if mode == "symlink-helper":
                        target = helper.with_name("other.py")
                        helper.rename(target)
                        helper.symlink_to(target)
                environment = dict(os.environ, MT_ORACLE_TOOLCHAIN_DIR=str(toolchain),
                                   TMPDIR=str(root), CALL_RECORD=str(record),
                                   TEST_FAILURE="1" if mode == "failure" else "0",
                                   PATH=f"{shim_bin}:/usr/bin:/bin")
                result = subprocess.run(["rtk", "proxy", "/bin/sh", str(wrapper), "--verify"],
                                        env=environment, text=True, capture_output=True, check=False)
                expected_code = {"success": 0, "failure": 42}.get(mode, 1)
                self.assertEqual(result.returncode, expected_code, result.stdout + result.stderr)
                if mode in ("success", "failure"):
                    args = json.loads(record.read_text())
                    self.assertEqual(args["--zig"], str(toolchain / "zig-0.15.2/zig"))
                    self.assertEqual(args["--zig-lib"], str(toolchain / "zig-0.15.2/lib"))
                    self.assertEqual(args["--sdk"], str(sdk))
                    self.assertFalse(Path(args["--work-dir"]).exists(), "owned scratch directory leaked")
                else:
                    self.assertFalse(record.exists(), "unavailable helper was executed")
                self.assertEqual(list(root.glob("mt-oracle-sdk-safe.*")), [])


if __name__ == "__main__":
    unittest.main()
