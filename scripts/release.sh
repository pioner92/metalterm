#!/usr/bin/env bash
# Cuts a release end to end: bump, gate, commit, build+sign+notarize+staple+dmg,
# appcast, upload, publish the site, tag and push.
#
# The expensive middle already lives in `cargo xtask release` / `cargo xtask appcast`.
# Nothing here reimplements it; this adds the preflight, the ordering, and the publish
# steps that were done by hand.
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

VERSION=""; ONLY=""; FROM=""; NOTES=""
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
  case "$reply" in [yY]|[yY][eE][sS]) return 0 ;; *) die "остановлено пользователем" ;; esac
}

usage() {
  cat <<'EOF'
usage: scripts/release.sh VERSION [options]

  VERSION          the version to cut, e.g. 0.1.2 — never auto-incremented

options:
  --yes            do not ask before the two irreversible pushes
  --skip-gate      do not run `cargo xtask gate` (only when it was just run green)
  --skip-oracle    run every gate step except `oracle` (it drives a Zig toolchain)
  --notes FILE     HTML release notes (не проверено на живом релизе; худший случай —
                   generate_appcast его не подхватит и фид просто останется без описания)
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
    --dry-run)     DRY_RUN=1 ;;
    --notes)       NOTES="${2:-}"; shift ;;
    --from)        FROM="${2:-}"; shift ;;
    --only)        ONLY="${2:-}"; shift ;;
    --site)        MT_APPCAST_DIR="${2:-}"; export MT_APPCAST_DIR; shift ;;
    -*)            die "неизвестный флаг $1 — см. --help" ;;
    *)             [ -n "$VERSION" ] && die "версия задана дважды: $VERSION и $1"
                   VERSION="$1" ;;
  esac
  shift
done

[ -n "$VERSION" ] || die "нужна версия: scripts/release.sh 0.1.2"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "версия '$VERSION' не вида МАЖОР.МИНОР.ПАТЧ"

known_step() { local s; for s in "${STEPS[@]}"; do [ "$s" = "$1" ] && return 0; done; return 1; }
[ -n "$ONLY" ] && { known_step "$ONLY" || die "неизвестный шаг '$ONLY'"; }
[ -n "$FROM" ] && { known_step "$FROM" || die "неизвестный шаг '$FROM'"; }
[ -n "$ONLY" ] && [ -n "$FROM" ] && die "--only и --from вместе не работают"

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
step_preflight() {
  info "preflight"
  local tool
  for tool in cargo git gh xcrun codesign ditto hdiutil plutil awk; do
    command -v "$tool" >/dev/null || die "нет утилиты $tool в PATH"
  done

  # The signing identity has to be the Developer ID one. The Apple Development certs in
  # the same keychain carry a different team and cannot distribute outside the App Store.
  security find-identity -v -p codesigning 2>/dev/null | grep -qF "$MT_SIGN_IDENTITY" \
    || die "сертификата нет в связке ключей: $MT_SIGN_IDENTITY"

  # Seconds now versus minutes of build before the submission finds out.
  xcrun notarytool history --keychain-profile "$MT_NOTARY_PROFILE" >/dev/null 2>&1 \
    || die "нотарный профиль '$MT_NOTARY_PROFILE' не работает. Создать заново:
    xcrun notarytool store-credentials
  Команда сама спросит имя профиля и учётные данные."

  [ -x "$ROOT/assets/sparkle-tools/generate_appcast" ] \
    || die "нет assets/sparkle-tools/generate_appcast — распакуй bin/ из тарбола Sparkle туда (каталог в gitignore)"

  [ -n "$NOTES" ] && { [ -f "$NOTES" ] || die "файла заметок нет: $NOTES"; }

  # --- source checkout ---
  local branch
  branch="$(git -C "$ROOT" rev-parse --abbrev-ref HEAD)"
  [ "$branch" = "master" ] || die "релиз режется с master, а HEAD на '$branch'"
  [ -z "$(git -C "$ROOT" status --porcelain)" ] \
    || die "рабочее дерево грязное. Сборка штампует MTBuildCommit из коммита, и грязный билд xtask отклонит"
  run git -C "$ROOT" fetch --quiet origin || die "git fetch не прошёл"
  git -C "$ROOT" merge-base --is-ancestor origin/master HEAD \
    || die "master отстал от origin/master — сначала подтяни"

  local cur; cur="$(current_version)"
  info "версия: $cur → $VERSION"
  [ "$cur" = "$VERSION" ] && warn "Cargo.toml уже на $VERSION — шаг bump ничего не сделает"
  git -C "$ROOT" rev-parse -q --verify "refs/tags/v$VERSION" >/dev/null \
    && warn "тег v$VERSION уже существует локально — шаг push его не тронет"

  # --- site checkout ---
  [ -d "$MT_APPCAST_DIR/.git" ] || die "MT_APPCAST_DIR не чекаут git: $MT_APPCAST_DIR"
  [ -f "$MT_APPCAST_DIR/appcast.xml" ] \
    || die "в $MT_APPCAST_DIR нет appcast.xml. generate_appcast читает существующий фид и дописывает; пустой каталог выкинет из фида все прошлые версии"
  [ -z "$(git -C "$MT_APPCAST_DIR" status --porcelain)" ] \
    || die "чекаут сайта грязный: $MT_APPCAST_DIR"
  # Not merely clean — current. A stale feed loses entries when generate_appcast appends.
  run git -C "$MT_APPCAST_DIR" pull --ff-only --quiet \
    || die "не удалось подтянуть сайт fast-forward"
  git -C "$MT_APPCAST_DIR" check-ignore -q "old_updates/" \
    || die "в .gitignore сайта нет old_updates/ — иначе первый же git add закоммитит dmg в историю сайта"
  grep -qF "<title>$VERSION</title>" "$MT_APPCAST_DIR/appcast.xml" \
    && warn "в appcast.xml уже есть запись $VERSION — generate_appcast её перезапишет"

  # --- publishing ---
  gh auth status >/dev/null 2>&1 || die "gh не авторизован — запусти: gh auth login"
  gh release view "$RELEASE_TAG" --repo "$SITE_REPO" >/dev/null 2>&1 \
    || die "нет релиза '$RELEASE_TAG' в $SITE_REPO — на нём копятся все dmg"

  bold "preflight пройден"
}

# ---------------------------------------------------------------- bump
# Only `[workspace.package]` is touched: every member says `version.workspace = true`,
# so one line carries the dmg name, CFBundleShortVersionString and the feed entry.
step_bump() {
  info "bump → $VERSION"
  local cur; cur="$(current_version)"
  if [ "$cur" = "$VERSION" ]; then bold "уже $VERSION, пропуск"; return 0; fi
  [ "$DRY_RUN" = 1 ] && { printf '   [dry-run] Cargo.toml %s → %s\n' "$cur" "$VERSION"; return 0; }

  awk -v v="$VERSION" '
    /^\[workspace\.package\]/ { s=1 }
    s && /^\[/ && !/^\[workspace\.package\]/ { s=0 }
    s && /^version *=/ && !done { print "version = \"" v "\""; done=1; next }
    { print }
  ' "$ROOT/Cargo.toml" > "$ROOT/Cargo.toml.tmp" || die "не смог переписать Cargo.toml"
  mv "$ROOT/Cargo.toml.tmp" "$ROOT/Cargo.toml"
  [ "$(current_version)" = "$VERSION" ] || die "правка Cargo.toml не применилась"

  # The lock carries the member versions; leaving it stale makes the tree dirty exactly
  # when `bundle()` stamps the plist.
  cargo update --workspace --offline --quiet 2>/dev/null \
    || cargo update --workspace --quiet \
    || die "не удалось обновить Cargo.lock"
  grep -q "version = \"$VERSION\"" "$ROOT/Cargo.lock" || die "Cargo.lock не подхватил $VERSION"
  bold "Cargo.toml и Cargo.lock на $VERSION"
}

# ---------------------------------------------------------------- gate
# Exit 2 is PARTIAL, distinct from 0 (clean) and 1 (FAILED) — worth its own message.
step_gate() {
  if [ "$SKIP_GATE" = 1 ]; then warn "gate пропущен по --skip-gate"; return 0; fi
  info "gate (полный прогон тестов, это долго)"
  # A word list, not an array: bash 3.2 refuses to expand an empty one under `set -u`,
  # and macOS ships nothing newer.
  local args=""
  if [ "$SKIP_ORACLE" = 1 ]; then
    args="seam model render shell-unit crash-report appkit stress app"
    warn "шаг oracle исключён"
  fi
  if [ "$DRY_RUN" = 1 ]; then printf '   [dry-run] cargo xtask gate %s\n' "$args"; return 0; fi
  ( cd "$ROOT" && cargo xtask gate $args )
  local rc=$?
  # Three verdicts, three codes: 0 clean, 2 PARTIAL, 1 FAILED/INCOMPLETE. Naming steps
  # positionally makes the run PARTIAL by construction — the unselected ones are carried
  # into the verdict by name — so `--skip-oracle` can never come back 0, and 2 is the
  # success it is allowed to reach.
  case $rc in
    0) bold "gate чистый" ;;
    2) if [ "$SKIP_ORACLE" = 1 ]; then
         warn "gate вернул PARTIAL — этого и ждём, раз oracle исключён"
         confirm "продолжить релиз с частичным вердиктом?"
       else
         die "gate вернул PARTIAL — часть шагов не отработала. Смотри вердикт выше; чтобы всё равно резать, перезапусти с --skip-gate"
       fi ;;
    *) die "gate упал" ;;
  esac
}

# ---------------------------------------------------------------- commit
# Before the build, not after: `bundle()` stamps MTBuildCommit from HEAD and xtask
# refuses to publish a `-dirty` stamp, and `build_number()` — Sparkle's sparkle:version —
# is `git rev-list --count HEAD`.
step_commit() {
  info "commit"
  if [ -z "$(git -C "$ROOT" status --porcelain)" ]; then bold "коммитить нечего"; return 0; fi
  run git -C "$ROOT" add Cargo.toml Cargo.lock || die "git add"
  if [ "$DRY_RUN" != 1 ] && \
     [ -n "$(git -C "$ROOT" status --porcelain --untracked-files=no | grep -v '^[AM]')" ]; then
    die "в дереве есть изменения помимо Cargo.toml/Cargo.lock — разберись с ними вручную"
  fi
  run git -C "$ROOT" commit -q -m "release: $VERSION" || die "git commit"
  bold "коммит release: $VERSION"
}

# ---------------------------------------------------------------- build
# `cargo xtask release` does the whole middle: release build, sign, notarize the app,
# staple it, build the dmg around the stapled app, notarize and staple that too, then
# assess a quarantined copy of each. Two submissions on purpose.
step_build() {
  info "build + sign + notarize + staple (двадцать минут, две отправки в Apple)"
  if [ "$DRY_RUN" = 1 ]; then printf '   [dry-run] cargo xtask release\n'; return 0; fi
  ( cd "$ROOT" && cargo xtask release ) || die "cargo xtask release упал"
  [ -f "$DMG" ] || die "нет $DMG — xtask отчитался успехом, но образа нет"
  xcrun stapler validate "$DMG" >/dev/null || die "на dmg нет тикета нотаризации"
  bold "готов $DMG"
}

# ---------------------------------------------------------------- appcast
# Notes, when given, go next to the dmg in the archives dir: generate_appcast picks up
# `Metalterm-VERSION.html` and puts it in the feed as the update's description. It is
# removed afterwards so it never lands in the site's history.
step_appcast() {
  info "appcast"
  [ "$DRY_RUN" != 1 ] && [ ! -f "$DMG" ] && die "нет $DMG — сначала шаг build"
  local notes_dst="$MT_APPCAST_DIR/$APP_NAME-$VERSION.html"
  if [ -n "$NOTES" ]; then
    run cp "$NOTES" "$notes_dst" || die "не скопировал заметки"
  fi
  if [ "$DRY_RUN" = 1 ]; then
    printf '   [dry-run] cargo xtask appcast (MT_APPCAST_DIR=%s)\n' "$MT_APPCAST_DIR"
  else
    ( cd "$ROOT" && cargo xtask appcast )
    local rc=$?
    [ -n "$NOTES" ] && rm -f "$notes_dst"
    [ $rc -eq 0 ] || die "cargo xtask appcast упал"
    [ -f "$UPLOAD_DMG" ] || die "нет $UPLOAD_DMG — xtask должен был вынести dmg из чекаута сайта"
    grep -qF "<title>$VERSION</title>" "$MT_APPCAST_DIR/appcast.xml" \
      || die "в appcast.xml не появилась запись $VERSION"
  fi
  bold "фид обновлён, dmg вынесен в dist/upload"
}

# ---------------------------------------------------------------- upload
# Before the site push, deliberately: the feed the site serves points at this asset, and
# a feed live ahead of its binary is a 404 for whoever updates in that window.
step_upload() {
  info "upload → релиз '$RELEASE_TAG' в $SITE_REPO"
  [ "$DRY_RUN" != 1 ] && [ ! -f "$UPLOAD_DMG" ] && die "нет $UPLOAD_DMG — сначала шаг appcast"
  run gh release upload "$RELEASE_TAG" "$UPLOAD_DMG" --repo "$SITE_REPO" --clobber \
    || die "загрузка не прошла"
  if [ "$DRY_RUN" != 1 ]; then
    gh release view "$RELEASE_TAG" --repo "$SITE_REPO" --json assets \
      --jq '.assets[].name' | grep -qx "$APP_NAME-$VERSION.dmg" \
      || die "ассет $APP_NAME-$VERSION.dmg в релизе не виден"
  fi
  bold "dmg опубликован"
}

# ---------------------------------------------------------------- site
step_site() {
  info "публикация сайта"
  local changed
  changed="$(git -C "$MT_APPCAST_DIR" status --porcelain)"
  if [ -z "$changed" ]; then bold "в сайте нечего коммитить"; return 0; fi
  printf '%s\n' "$changed" | sed 's/^/     /'
  # A dmg in this list means the ignore rule slipped; committing one is the exact thing
  # the whole hosting design exists to avoid.
  printf '%s\n' "$changed" | grep -q '\.dmg' \
    && die "в изменениях сайта есть .dmg — коммитить нельзя, проверь .gitignore"
  confirm "закоммитить и запушить сайт (фид станет живым для всех)?"
  run git -C "$MT_APPCAST_DIR" add appcast.xml || die "git add в сайте"
  # index.html is optional: the directory is allowed to be a bare feed host.
  [ -f "$MT_APPCAST_DIR/index.html" ] && { run git -C "$MT_APPCAST_DIR" add index.html || die "git add index.html"; }
  run git -C "$MT_APPCAST_DIR" commit -q -m "release: $VERSION" || die "git commit в сайте"
  run git -C "$MT_APPCAST_DIR" push --quiet || die "git push сайта"
  bold "сайт опубликован"
}

# ---------------------------------------------------------------- push
# The tag is created here, after the notarization and the upload have both succeeded —
# a tag made earlier survives a failed run and has to be deleted by hand.
step_push() {
  info "тег и пуш исходников"
  confirm "запушить master и тег v$VERSION в origin?"
  if ! git -C "$ROOT" rev-parse -q --verify "refs/tags/v$VERSION" >/dev/null; then
    run git -C "$ROOT" tag -a "v$VERSION" -m "$APP_NAME $VERSION" || die "git tag"
  else
    warn "тег v$VERSION уже есть, оставляю как есть"
  fi
  run git -C "$ROOT" push --quiet origin master || die "git push"
  run git -C "$ROOT" push --quiet origin "refs/tags/v$VERSION" || die "git push тега"
  bold "исходники и тег в origin"
}

# ---------------------------------------------------------------- main
bold "$APP_NAME $VERSION"
[ "$DRY_RUN" = 1 ] && warn "холостой прогон — ничего не меняется"

for step in "${STEPS[@]}"; do
  wanted "$step" || continue
  "step_$step" || exit 1
done

bold "готово: $APP_NAME $VERSION"
cat <<EOF

  dmg      $UPLOAD_DMG
  фид      https://metalterm.dev/appcast.xml
  релиз    https://github.com/$SITE_REPO/releases/tag/$RELEASE_TAG

Проверить, что обновление реально доходит: запусти прошлую версию из /Applications
и нажми "Check for Updates".
EOF
