#!/bin/sh
# The third lineage's toolchain, pinned so it stops being a hand-made shim.
#
# `libghostty-vt-sys` 0.2.1 pins ghostty `a887df42`, whose `build.zig` calls `requireZig`
# with **exactly** 0.15.2 — Homebrew's 0.16.0 is rejected outright. Zig 0.15.2 in turn
# cannot safely link a native build runner when the live macOS host is newer than that SDK.
# Depending on ambient cache state, the old direct `build-exe` probe produced either a real
# binary or a **0-byte file at mode 755 that ran and exited 0**. `--verify` therefore uses a
# fresh stock build runner, accepts only the diagnosed host/SDK link shape, relinks that one
# runner with Apple's linker at Zig's own SDK version, and requires nonzero output.
#
# Two sessions have now reconstructed this by hand (R2, and R1e which wrote this file). The
# point of the script is that there is not a third.
#
# Usage:
#   ghostty-toolchain.sh --provision   fetch + verify + install + shim, then --verify
#   ghostty-toolchain.sh --verify      prove the shim links (exits 1 with a reason if not)
#   ghostty-toolchain.sh --print-path  echo the PATH prefix, nothing else
#   ghostty-toolchain.sh --run-oracle  the gate's `oracle` step; see the comment there
#
# `--provision` downloads 48 MB from ziglang.org and is never run implicitly: a gate step
# that silently fetches a compiler is worse than one that says it cannot run.

set -eu

ZIG_VERSION=0.15.2
ZIG_SHA256=3cc2bab367e185cdfb27501c4b30b1b0653c28d9f73df8dc91488e66ece5fa6b
ZIG_URL="https://ziglang.org/download/${ZIG_VERSION}/zig-aarch64-macos-${ZIG_VERSION}.tar.xz"

# The one SDK Zig 0.15.2 can parse on this host. `xcrun` answers with MacOSX26.5.sdk, which
# is the whole problem the shim exists to solve.
SDK=/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk

ROOT="${MT_ORACLE_TOOLCHAIN_DIR:-$HOME/.local/share/mt-oracle}"
ZIG_DIR="$ROOT/zig-$ZIG_VERSION"
SHIM_DIR="$ROOT/shim"
case "$0" in
    */*) SCRIPT_DIR=${0%/*} ;;
    *) SCRIPT_DIR=. ;;
esac
SCRIPT_DIR=$(CDPATH= cd -- "$SCRIPT_DIR" && pwd)
VERIFY_HELPER="$SCRIPT_DIR/ghostty-sdk-safe-verify.py"

# What a caller prepends to PATH. Order matters twice over: the shim must precede
# /usr/bin so `xcrun` resolves to ours, and this whole prefix must precede Homebrew so
# `zig` resolves to 0.15.2 rather than to whatever `brew` currently ships.
path_prefix() { printf '%s:%s' "$SHIM_DIR" "$ZIG_DIR"; }

# Absent toolchain is a *capability*, not a failure — the message is shaped so the gate's
# skip scanner counts it and `Cap::Zig` classifies it. Any change to the wording has to
# stay matchable by `classify()` in xtask/src/gate.rs.
missing() {
    printf 'no zig %s toolchain for libghostty (%s); skipping\n' "$ZIG_VERSION" "$1"
}

have_toolchain() {
    [ -x "$ZIG_DIR/zig" ] && [ -d "$ZIG_DIR/lib" ] && [ -x "$SHIM_DIR/xcrun" ] &&
        [ -f "$VERIFY_HELPER" ] && [ ! -L "$VERIFY_HELPER" ] && [ -d "$SDK" ]
}

install_shim() {
    mkdir -p "$SHIM_DIR"
    # Answer the SDK queries with an SDK zig can read, pass everything else through
    # untouched. `--sysroot` on `zig build` is NOT a substitute — it reaches the target
    # build but not the host build-runner, which is the half that actually fails to link.
    #
    # **Scan every argument, do not test `$1`.** Zig invokes this as
    # `xcrun --sdk macosx --show-sdk-path`, so a shim keyed on `$1` never matches, falls
    # through to the real `xcrun`, and reports the Tahoe SDK — which reproduces the
    # unshimmed failure exactly (eight undefined libc symbols, 0-byte output at mode 755).
    # Measured here on 2026-08-17; the earlier hand-written shims were `$1`-keyed.
    cat >"$SHIM_DIR/xcrun" <<'SHIM'
#!/bin/sh
for a in "$@"; do
    case "$a" in
        --show-sdk-path)    echo /Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk; exit 0 ;;
        --show-sdk-version) echo 15.4; exit 0 ;;
    esac
done
exec /usr/bin/xcrun "$@"
SHIM
    chmod +x "$SHIM_DIR/xcrun"
}

provision() {
    if [ ! -d "$SDK" ]; then
        echo "FATAL: $SDK is absent — install the Command Line Tools 15.4 SDK." >&2
        exit 1
    fi
    if [ ! -x "$ZIG_DIR/zig" ]; then
        mkdir -p "$ROOT"
        tarball="$ROOT/zig-$ZIG_VERSION.tar.xz"
        [ -f "$tarball" ] || curl -sSL -o "$tarball" "$ZIG_URL"
        got=$(shasum -a 256 "$tarball" | cut -d' ' -f1)
        if [ "$got" != "$ZIG_SHA256" ]; then
            echo "FATAL: sha256 mismatch for $tarball: got $got, want $ZIG_SHA256" >&2
            exit 1
        fi
        rm -rf "$ZIG_DIR" && mkdir -p "$ZIG_DIR"
        tar -xJf "$tarball" -C "$ZIG_DIR" --strip-components=1
        rm -f "$tarball"
    fi
    install_shim
    verify
}

# The positive control for the SDK-safe host seam. It uses fresh local/global caches, checks
# the stock runner source and emitted object/link identities, relinks only that runner at
# Zig's own SDK version, executes it unchanged, and requires nonzero linked output.
verify() {
    have_toolchain || { missing "not installed at $ROOT"; exit 1; }
    tmp=$(rtk proxy /usr/bin/mktemp -d "${TMPDIR:-/private/tmp}/mt-oracle-sdk-safe.XXXXXX")
    trap 'rtk proxy /bin/rm -rf "$tmp"' EXIT
    PATH="$(path_prefix):$PATH" rtk proxy /usr/bin/env PYTHONDONTWRITEBYTECODE=1 \
        python3 "$VERIFY_HELPER" \
        --zig "$ZIG_DIR/zig" \
        --zig-lib "$ZIG_DIR/lib" \
        --sdk "$SDK" \
        --work-dir "$tmp"
}

# The gate's `oracle` step. Deliberately one step rather than two: a separate
# `oracle-ghostty` step would be invisible to every caller that already names `oracle` —
# CI's `headless` job and the standing `cargo xtask gate seam model app oracle` command —
# and re-creating that invisibility is precisely the failure R2x-07 records.
#
# NOT `--release`: the ghostty feature SIGBUSes there (KERN_PROTECTION_FAILURE in rio-vt's
# simdutf path, on the larger sweeps), absent in debug and absent without the feature.
run_oracle() {
    base="cargo test --manifest-path crates/mt-oracle/Cargo.toml --no-fail-fast"
    if have_toolchain; then
        echo "+ PATH=$(path_prefix):\$PATH $base --features ghostty -- --nocapture"
        PATH="$(path_prefix):$PATH" sh -c "$base --features ghostty -- --nocapture"
    else
        missing "run crates/mt-oracle/tools/ghostty-toolchain.sh --provision"
        echo "+ $base -- --nocapture"
        sh -c "$base -- --nocapture"
    fi
}

case "${1:---verify}" in
    --provision)  provision ;;
    --verify)     verify ;;
    --print-path) path_prefix ;;
    --run-oracle) run_oracle ;;
    *) echo "usage: $0 [--provision|--verify|--print-path|--run-oracle]" >&2; exit 2 ;;
esac
