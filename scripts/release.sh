#!/usr/bin/env bash
# Cuts a release end to end: bump, gate, commit, build+sign+notarize+staple+dmg,
# appcast, upload, publish the site, tag and push.
#
# The expensive middle already lives in `cargo xtask release` / `cargo xtask appcast`.
# Nothing here reimplements it; this adds the preflight, the ordering, and the publishing
# steps that used to be done by hand.
#
#   scripts/release.sh 0.1.2
#   scripts/release.sh 0.1.2 --skip-gate --from build
#   scripts/release.sh 0.1.2 --only upload
#
# Every step is idempotent, so a run that dies in notarization can be re-run as-is.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SITE_DEFAULT="$HOME/Documents/metalterm-site"
SITE_REPO="pioner92/metalterm-site"
RELEASE_TAG="downloads"          # one immutable tag; the assets accumulate on it
APP_NAME="Metalterm"

: "${MT_SIGN_IDENTITY:=Developer ID Application: Oleksandr Shumihin (ZWH5674R5H)}"
: "${MT_NOTARY_PROFILE:=metalterm-notary}"
: "${MT_APPCAST_DIR:=$SITE_DEFAULT}"
export MT_SIGN_IDENTITY MT_NOTARY_PROFILE MT_APPCAST_DIR

STEPS=(preflight bump gate commit build appcast upload site push)

# The files a version bump legitimately touches. `crates/mt-oracle/Cargo.lock` is on the
# list because mt-oracle is excluded from the workspace but depends on mt-core by path, so
# its own lock carries the workspace version and moves with it. Leaving it off cost a
# release: the commit step refused a tree that was exactly right.
BUMP_FILES=(Cargo.toml Cargo.lock crates/mt-oracle/Cargo.lock)

VERSION=""; ONLY=""; FROM=""; NOTES=""; WAIVE=""
SKIP_GATE=0; SKIP_ORACLE=0; ASSUME_YES=0; DRY_RUN=0

bold() { printf '\033[1m%s\033[0m\n' "$*"; }
info() { printf '\033[36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[33mwarn:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[31mrelease: %s\033[0m\n' "$*" >&2; exit 1; }

run() {
  if [ "$DRY_RUN" = 1 ]; then printf '   [dry-run] %s\n' "$*"; return 0; fi
  "$@"
}

confirm() {
  [ "$ASSUME_YES" = 1 ] && return 0
  [ "$DRY_RUN" = 1 ] && return 0
  local reply
  printf '\033[33m?\033[0m %s [y/N] ' "$1"
  read -r reply </dev/tty || reply=""
  case "$reply" in [yY]|[yY][eE][sS]) return 0 ;; *) die "stopped at your request" ;; esac
}

usage() {
  cat <<'EOF'
usage: scripts/release.sh VERSION [options]

  VERSION          the version to cut, e.g. 0.1.2 — never auto-incremented

options:
  --yes            do not ask before the two irreversible pushes
  --skip-gate      do not run `cargo xtask gate` (only when it was just run green)
  --skip-oracle    run every gate step except `oracle` (it drives a Zig toolchain)
  --waive CAPS     passed to gate: capabilities this machine does not have, comma
                   separated (`other-shell`, or `model:other-shell` for one step).
                   A waived run reports PARTIAL and this script stops to ask.
  --notes FILE     HTML release notes for the Sparkle dialog. Untested on a live
                   release; worst case generate_appcast ignores it and the feed
                   entry simply carries no description.
  --from STEP      start at STEP and run everything after it (resume a failed run)
  --only STEP      run exactly one step
  --site DIR       the metalterm-site checkout (default ~/Documents/metalterm-site)
  --dry-run        print what would run, change nothing
  -h, --help       this text

steps: preflight bump gate commit build appcast upload site push
EOF
}

[ $# -eq 0 ] && { usage; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help)     usage; exit 0 ;;
    --yes|-y)      ASSUME_YES=1 ;;
    --skip-gate)   SKIP_GATE=1 ;;
    --skip-oracle) SKIP_ORACLE=1 ;;
    --waive)       WAIVE="${2:-}"; shift ;;
    --dry-run)     DRY_RUN=1 ;;
    --notes)       NOTES="${2:-}"; shift ;;
    --from)        FROM="${2:-}"; shift ;;
    --only)        ONLY="${2:-}"; shift ;;
    --site)        MT_APPCAST_DIR="${2:-}"; export MT_APPCAST_DIR; shift ;;
    -*)            die "unknown flag $1 — see --help" ;;
    *)             [ -n "$VERSION" ] && die "version given twice: $VERSION and $1"
                   VERSION="$1" ;;
  esac
  shift
done

[ -n "$VERSION" ] || die "a version is required: scripts/release.sh 0.1.2"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "version '$VERSION' is not MAJOR.MINOR.PATCH"

known_step() { local s; for s in "${STEPS[@]}"; do [ "$s" = "$1" ] && return 0; done; return 1; }
[ -n "$ONLY" ] && { known_step "$ONLY" || die "unknown step '$ONLY'"; }
[ -n "$FROM" ] && { known_step "$FROM" || die "unknown step '$FROM'"; }
[ -n "$ONLY" ] && [ -n "$FROM" ] && die "--only and --from do not combine"

# --only runs one step; --from runs that step onward; otherwise everything.
STARTED=0
wanted() {
  local step="$1"
  if [ -n "$ONLY" ]; then [ "$step" = "$ONLY" ] && return 0 || return 1; fi
  if [ -n "$FROM" ]; then
    [ "$step" = "$FROM" ] && STARTED=1
    [ "$STARTED" = 1 ] && return 0 || return 1
  fi
  return 0
}

DMG="$ROOT/dist/$APP_NAME-$VERSION.dmg"
UPLOAD_DMG="$ROOT/dist/upload/$APP_NAME-$VERSION.dmg"

current_version() {
  awk '/^\[workspace\.package\]/{s=1;next} /^\[/{s=0} s && /^version *=/{gsub(/[" ]/,"",$3); print $3; exit}' \
    "$ROOT/Cargo.toml"
}

# ---------------------------------------------------------------- preflight
# Everything here is cheap and everything here runs before the twenty minutes of gate and
# double notarization. A credential that stopped working is worth seconds to find out.
step_preflight() {
  info "preflight"
  local tool
  for tool in cargo git gh xcrun codesign ditto hdiutil plutil awk; do
    command -v "$tool" >/dev/null || die "$tool is not in PATH"
  done

  # The Developer ID identity, not the Apple Development certs sharing the keychain:
  # those carry a different team and cannot distribute outside the App Store.
  security find-identity -v -p codesigning 2>/dev/null | grep -qF "$MT_SIGN_IDENTITY" \
    || die "no such certificate in the keychain: $MT_SIGN_IDENTITY"

  xcrun notarytool history --keychain-profile "$MT_NOTARY_PROFILE" >/dev/null 2>&1 \
    || die "the notary profile '$MT_NOTARY_PROFILE' does not work. Recreate it with
    xcrun notarytool store-credentials
  Run it bare — it prompts for the profile name and the credentials itself, and it
  validates against Apple before saving, so a run that printed an error stored nothing."

  [ -x "$ROOT/assets/sparkle-tools/generate_appcast" ] \
    || die "no assets/sparkle-tools/generate_appcast — unpack the Sparkle tarball's bin/ there (the directory is gitignored)"

  [ -n "$NOTES" ] && { [ -f "$NOTES" ] || die "no such notes file: $NOTES"; }

  # --- source checkout ---
  local branch
  branch="$(git -C "$ROOT" rev-parse --abbrev-ref HEAD)"
  [ "$branch" = "master" ] || die "a release is cut from master, but HEAD is on '$branch'"
  # The same command `build_stamp` uses, untracked files included — so this check and the
  # `-dirty` stamp that would sink the build later agree by construction.
  [ -z "$(git -C "$ROOT" status --porcelain)" ] \
    || die "the working tree is dirty. The build stamps MTBuildCommit from the commit, and xtask refuses to publish a -dirty build"
  run git -C "$ROOT" fetch --quiet origin || die "git fetch failed"
  git -C "$ROOT" merge-base --is-ancestor origin/master HEAD \
    || die "master is behind origin/master — pull first"

  local ahead; ahead="$(git -C "$ROOT" rev-list --count origin/master..HEAD)"
  [ "$ahead" -gt 20 ] && warn "$ahead commits are unpushed — the push step sends all of them"

  local cur; cur="$(current_version)"
  info "version: $cur -> $VERSION"
  [ "$cur" = "$VERSION" ] && warn "Cargo.toml is already at $VERSION — the bump step is a no-op"
  git -C "$ROOT" rev-parse -q --verify "refs/tags/v$VERSION" >/dev/null \
    && warn "tag v$VERSION already exists locally — the push step leaves it alone"

  # --- site checkout ---
  [ -d "$MT_APPCAST_DIR/.git" ] || die "MT_APPCAST_DIR is not a git checkout: $MT_APPCAST_DIR"
  [ -f "$MT_APPCAST_DIR/appcast.xml" ] \
    || die "no appcast.xml in $MT_APPCAST_DIR. generate_appcast reads the existing feed and appends; an empty directory would drop every earlier version out of it"
  [ -z "$(git -C "$MT_APPCAST_DIR" status --porcelain)" ] \
    || die "the site checkout is dirty: $MT_APPCAST_DIR
  If a previous run left a feed entry behind, discard it — a stale entry carries the
  signature of a dmg that no longer exists:
    git -C $MT_APPCAST_DIR checkout -- appcast.xml index.html"
  # Not merely clean but current: an out-of-date feed loses entries when generate_appcast
  # appends to it.
  run git -C "$MT_APPCAST_DIR" pull --ff-only --quiet || die "could not fast-forward the site"
  git -C "$MT_APPCAST_DIR" check-ignore -q "old_updates/" \
    || die "the site's .gitignore has no old_updates/ — without it the first git add commits dmgs into the site's history"
  grep -qF "<title>$VERSION</title>" "$MT_APPCAST_DIR/appcast.xml" \
    && warn "appcast.xml already carries a $VERSION entry — generate_appcast will rewrite it"

  # --- publishing ---
  gh auth status >/dev/null 2>&1 || die "gh is not authenticated — run: gh auth login"
  gh release view "$RELEASE_TAG" --repo "$SITE_REPO" >/dev/null 2>&1 \
    || die "no '$RELEASE_TAG' release in $SITE_REPO — every dmg accumulates on that one tag"

  bold "preflight passed"
}

# ---------------------------------------------------------------- bump
# Only `[workspace.package]` is edited: every member says `version.workspace = true`, so
# that one line carries the dmg name, CFBundleShortVersionString and the feed entry.
step_bump() {
  info "bump -> $VERSION"
  local cur; cur="$(current_version)"
  if [ "$cur" = "$VERSION" ]; then bold "already at $VERSION, nothing to do"; return 0; fi
  [ "$DRY_RUN" = 1 ] && { printf '   [dry-run] Cargo.toml %s -> %s\n' "$cur" "$VERSION"; return 0; }

  awk -v v="$VERSION" '
    /^\[workspace\.package\]/ { s=1 }
    s && /^\[/ && !/^\[workspace\.package\]/ { s=0 }
    s && /^version *=/ && !done { print "version = \"" v "\""; done=1; next }
    { print }
  ' "$ROOT/Cargo.toml" > "$ROOT/Cargo.toml.tmp" || die "could not rewrite Cargo.toml"
  mv "$ROOT/Cargo.toml.tmp" "$ROOT/Cargo.toml"
  [ "$(current_version)" = "$VERSION" ] || die "the Cargo.toml edit did not take"

  # The lock carries the member versions; leaving it stale makes the tree dirty exactly
  # when `bundle()` stamps the plist.
  cargo update --workspace --offline --quiet 2>/dev/null \
    || cargo update --workspace --quiet \
    || die "could not refresh Cargo.lock"
  grep -q "version = \"$VERSION\"" "$ROOT/Cargo.lock" || die "Cargo.lock did not pick up $VERSION"
  bold "Cargo.toml and the lockfiles are at $VERSION"
}

# ---------------------------------------------------------------- gate
step_gate() {
  if [ "$SKIP_GATE" = 1 ]; then warn "gate skipped by --skip-gate"; return 0; fi
  info "gate (the full test run — this takes a while)"
  # A word list, not an array: bash 3.2 refuses to expand an empty one under `set -u`,
  # and macOS ships nothing newer.
  local args=""
  if [ "$SKIP_ORACLE" = 1 ]; then
    args="seam model render shell-unit crash-report appkit stress app"
    warn "the oracle step is excluded"
  fi
  # Naming a capability the machine lacks is gate's own door for it. Empty by default: a
  # release that quietly waives coverage is the one worth noticing.
  [ -n "$WAIVE" ] && args="$args --waive $WAIVE"

  if [ "$DRY_RUN" = 1 ]; then printf '   [dry-run] cargo xtask gate %s\n' "$args"; return 0; fi
  ( cd "$ROOT" && cargo xtask gate $args )
  local rc=$?
  # Three verdicts, three codes. Naming a subset of steps does NOT move the code — it only
  # changes what the report says (gate.rs, `compose`) — so 2 is reached exactly when
  # something was waived, and that is worth stopping to look at.
  case $rc in
    0) bold "gate clean" ;;
    2) warn "gate reported PARTIAL — coverage was waived, read the verdict above"
       confirm "cut the release on a partial verdict?" ;;
    *) die "gate reported FAILED or INCOMPLETE — the verdict above says which.
  FAILED names a test that ran and did not pass. A waiver does not cover it: --waive
  excuses a capability that is *absent*, not a check that failed. Fix it, or ship
  without the gate and say so, with --skip-gate.
  INCOMPLETE means tests were skipped and nothing declared that they would be. The
  usual cause is a shell the machine does not have:
    brew install fish
  If that shell is deliberately not wanted here, name the gap instead of hiding it:
    scripts/release.sh $VERSION --waive model:other-shell" ;;
  esac
}

# ---------------------------------------------------------------- commit
# Before the build, not after: `bundle()` stamps MTBuildCommit from HEAD and xtask refuses
# to publish a `-dirty` stamp, and `build_number()` — Sparkle's CFBundleVersion, the number
# it compares to decide one build is newer — is `git rev-list --count HEAD`.
step_commit() {
  info "commit"
  if [ -z "$(git -C "$ROOT" status --porcelain)" ]; then bold "nothing to commit"; return 0; fi

  local f present=()
  for f in "${BUMP_FILES[@]}"; do
    [ -f "$ROOT/$f" ] && present+=("$f")
  done
  # bash 3.2 aborts on expanding an empty array under `set -u`, and the error names the
  # variable rather than the problem.
  [ ${#present[@]} -gt 0 ] || die "none of the version-bump files exist under $ROOT"
  run git -C "$ROOT" add "${present[@]}" || die "git add"

  # Anything the bump did not touch is not part of a release commit. Checked after
  # staging, so the message can name what is actually in the way.
  local stray
  stray="$(git -C "$ROOT" status --porcelain --untracked-files=no | grep -v '^[AM]')"
  if [ "$DRY_RUN" != 1 ] && [ -n "$stray" ]; then
    die "the tree holds changes beyond the version bump — deal with them first:
$stray"
  fi
  run git -C "$ROOT" commit -q -m "release: $VERSION" || die "git commit"
  bold "committed release: $VERSION"
}

# ---------------------------------------------------------------- build
# `cargo xtask release` does the whole middle: release build, sign, notarize the app,
# staple it, build the dmg around the stapled app, notarize and staple that too, then
# assess a quarantined copy of each. Two submissions on purpose — notarizing only the dmg
# leaves the app inside without a ticket of its own, which fails for whoever first opens
# it offline.
step_build() {
  info "build + sign + notarize + staple (twenty minutes, two round trips to Apple)"
  if [ "$DRY_RUN" = 1 ]; then printf '   [dry-run] cargo xtask release\n'; return 0; fi
  ( cd "$ROOT" && cargo xtask release ) || die "cargo xtask release failed"
  [ -f "$DMG" ] || die "no $DMG — xtask reported success but produced no image"
  # Independent of xtask's own verification: a feed entry pointing at an unstapled dmg is
  # an update that fails to open on the machine it lands on.
  xcrun stapler validate "$DMG" >/dev/null || die "the dmg carries no notarization ticket"
  bold "built $DMG"
}

# ---------------------------------------------------------------- appcast
# Notes, when given, are placed next to the dmg in the archives directory: generate_appcast
# picks up `Metalterm-VERSION.html` and puts it in the feed as the update's description.
# Removed afterwards so it never lands in the site's history.
step_appcast() {
  info "appcast"
  [ "$DRY_RUN" != 1 ] && [ ! -f "$DMG" ] && die "no $DMG — run the build step first"

  # A leftover entry from a failed run carries the EdDSA signature of a dmg that no longer
  # exists, and generate_appcast appends rather than replacing wholesale. Discarding it is
  # the only safe start.
  if [ "$DRY_RUN" != 1 ] && [ -n "$(git -C "$MT_APPCAST_DIR" status --porcelain)" ]; then
    die "the site checkout has uncommitted changes. If they are the remains of an earlier
  release attempt, discard them — a stale entry signs a dmg that is gone:
    git -C $MT_APPCAST_DIR checkout -- appcast.xml index.html"
  fi

  local notes_dst="$MT_APPCAST_DIR/$APP_NAME-$VERSION.html"
  [ -n "$NOTES" ] && { run cp "$NOTES" "$notes_dst" || die "could not stage the notes"; }

  if [ "$DRY_RUN" = 1 ]; then
    printf '   [dry-run] cargo xtask appcast (MT_APPCAST_DIR=%s)\n' "$MT_APPCAST_DIR"
    bold "feed updated, dmg staged in dist/upload"
    return 0
  fi

  ( cd "$ROOT" && cargo xtask appcast )
  local rc=$?
  [ -n "$NOTES" ] && rm -f "$notes_dst"

  if [ $rc -ne 0 ]; then
    # The failure can arrive late. `generate_appcast` writes the feed and the dmg is moved
    # out of the checkout *before* the download button is rewritten, so a non-zero exit
    # does not mean nothing happened — and re-running blindly on a half-done state is how
    # a stale signature reaches the feed. Say which parts stand.
    warn "cargo xtask appcast failed — here is what it had already done:"
    grep -qF "<title>$VERSION</title>" "$MT_APPCAST_DIR/appcast.xml" \
      && warn "  appcast.xml DID gain the $VERSION entry" \
      || warn "  appcast.xml has no $VERSION entry"
    [ -f "$UPLOAD_DMG" ] \
      && warn "  the dmg IS staged at $UPLOAD_DMG" \
      || warn "  the dmg is not staged"
    die "fix the cause, then resume with --from appcast after discarding the site's
  partial changes, or --from upload if both lines above say the work stands"
  fi

  [ -f "$UPLOAD_DMG" ] || die "no $UPLOAD_DMG — xtask should have moved the dmg out of the site checkout"
  grep -qF "<title>$VERSION</title>" "$MT_APPCAST_DIR/appcast.xml" \
    || die "appcast.xml gained no $VERSION entry"
  bold "feed updated, dmg staged in dist/upload"
}

# ---------------------------------------------------------------- upload
# Before the site push, deliberately: the feed the site serves points at this asset, and a
# feed live ahead of its binary is a 404 for whoever updates in that window.
step_upload() {
  info "upload -> the '$RELEASE_TAG' release on $SITE_REPO"
  [ "$DRY_RUN" != 1 ] && [ ! -f "$UPLOAD_DMG" ] && die "no $UPLOAD_DMG — run the appcast step first"
  run gh release upload "$RELEASE_TAG" "$UPLOAD_DMG" --repo "$SITE_REPO" --clobber \
    || die "the upload failed"
  if [ "$DRY_RUN" != 1 ]; then
    gh release view "$RELEASE_TAG" --repo "$SITE_REPO" --json assets \
      --jq '.assets[].name' | grep -qx "$APP_NAME-$VERSION.dmg" \
      || die "the asset $APP_NAME-$VERSION.dmg is not visible on the release"
  fi
  bold "dmg published"
}

# ---------------------------------------------------------------- site
step_site() {
  info "publish the site"
  local changed
  changed="$(git -C "$MT_APPCAST_DIR" status --porcelain)"
  if [ -z "$changed" ]; then bold "nothing to commit in the site"; return 0; fi
  printf '%s\n' "$changed" | sed 's/^/     /'
  # A dmg in that list means the ignore rule slipped, and committing one is exactly what
  # the whole hosting design exists to avoid.
  printf '%s\n' "$changed" | grep -q '\.dmg' \
    && die "a .dmg appears in the site's changes — it must not be committed, check .gitignore"
  confirm "commit and push the site (this makes the feed live for everyone)?"
  run git -C "$MT_APPCAST_DIR" add appcast.xml || die "git add in the site"
  # index.html is optional: the directory is allowed to be a bare feed host.
  [ -f "$MT_APPCAST_DIR/index.html" ] && { run git -C "$MT_APPCAST_DIR" add index.html || die "git add index.html"; }
  run git -C "$MT_APPCAST_DIR" commit -q -m "release: $VERSION" || die "git commit in the site"
  run git -C "$MT_APPCAST_DIR" push --quiet || die "git push of the site"
  bold "site published"
}

# ---------------------------------------------------------------- push
# The tag is created here, after the notarization and the upload have both succeeded. A tag
# made earlier survives a failed run and has to be deleted by hand.
step_push() {
  info "tag and push the source"
  local ahead; ahead="$(git -C "$ROOT" rev-list --count origin/master..HEAD)"
  confirm "push $ahead commit(s) on master and the tag v$VERSION to origin?"
  if ! git -C "$ROOT" rev-parse -q --verify "refs/tags/v$VERSION" >/dev/null; then
    run git -C "$ROOT" tag -a "v$VERSION" -m "$APP_NAME $VERSION" || die "git tag"
  else
    warn "tag v$VERSION already exists, leaving it as it is"
  fi
  run git -C "$ROOT" push --quiet origin master || die "git push"
  run git -C "$ROOT" push --quiet origin "refs/tags/v$VERSION" || die "git push of the tag"
  bold "source and tag are on origin"
}

# ---------------------------------------------------------------- main
bold "$APP_NAME $VERSION"
[ "$DRY_RUN" = 1 ] && warn "dry run — nothing is changed"

for step in "${STEPS[@]}"; do
  wanted "$step" || continue
  "step_$step" || exit 1
done

bold "done: $APP_NAME $VERSION"
cat <<EOF

  dmg      $UPLOAD_DMG
  feed     https://metalterm.dev/appcast.xml
  release  https://github.com/$SITE_REPO/releases/tag/$RELEASE_TAG

To confirm an update actually reaches people, launch the previous version from
/Applications and press "Check for Updates".
EOF
