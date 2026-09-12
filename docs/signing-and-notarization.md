# Signing and notarization

Two separate things, and Gatekeeper distinguishes them. A Developer ID signature says who
built the app; notarization says Apple scanned it. A signed but unnotarized bundle is
rejected on any machine that did not build it, with `source=Unnotarized Developer ID` —
which is the exact state to expect between the two steps, not a failure.

Identity: `Developer ID Application: Oleksandr Shumihin (ZWH5674R5H)`. Note the team is
`ZWH5674R5H`; the older `Apple Development` certificates in the same keychain carry
`XXXXXXXXXX` and are not valid for distribution outside the App Store.

## One-time setup

`notarytool` needs credentials in the keychain. This is run by hand, once, and never from
a build script — it takes an app-specific password or an App Store Connect key, and
neither belongs in this repo or in shell history.

`store-credentials` validates against Apple **before** it writes, so a run that prints an
error stores nothing at all. If a later `release` says the profile is missing, the cause is
almost always that this step failed and the error scrolled past.

Run it with no credential options. It then prompts for each value in turn, which keeps
secrets out of shell history and out of this file:

```bash
xcrun notarytool store-credentials metalterm-notary
```

The first prompt is the path to an App Store Connect API private key. Answering it is the
sturdier route — a key does not expire with a password change and does not care which Apple
ID is signed in where. The key comes from App Store Connect → Users and Access →
Integrations → App Store Connect API with the Developer role, and the `.p8` downloads
exactly once.

Leaving that prompt empty switches to the Apple ID route, which then asks for the Apple ID,
an app-specific password, and the team. The Apple ID must be the one carrying the
membership, the password must be app-specific (from appleid.apple.com → Sign-In and
Security — the ordinary account password is rejected), and the team is `ZWH5674R5H`.

`metalterm-notary` is just the profile name; `xtask` only ever passes it through.

Do not copy a command with `<placeholders>` into zsh. The angle brackets are redirection,
so it dies with `parse error near '\n'` before Apple is ever contacted — which looks like a
credential failure and is not one.

## Cutting a release

```bash
MT_SIGN_IDENTITY="Developer ID Application: Oleksandr Shumihin (ZWH5674R5H)" MT_NOTARY_PROFILE=metalterm-notary cargo run -p xtask -- release
```

One command, and on the other side `dist/` holds three things ready to hand to someone:
`Metalterm.app`, `Metalterm.zip`, `Metalterm-<version>.dmg`.

The release build compiles `aarch64-apple-darwin` and `x86_64-apple-darwin`, joins the two
unsigned executables with `lipo`, and only then signs the completed universal bundle. Both
Rust targets must be installed before release:

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
```

The `cargo` and `rustc` on `PATH` must come from that rustup toolchain. A Homebrew Rust
installation has a separate sysroot and cannot see targets downloaded by rustup; put
`~/.cargo/bin` first when both are installed.

There is one app, dmg, Sparkle enclosure, Homebrew cask and website download for both Apple
silicon and Intel Macs. `xtask` verifies both slices in Metalterm and every nested Sparkle
executable before codesigning, so an architecture can never disappear silently.

It checks the notary profile first — seconds, before a build that costs minutes — then
builds release, signs with the hardened runtime and a secure timestamp, archives with
`ditto`, submits, staples the ticket into the bundle, builds the dmg **around the already
stapled app**, signs and notarizes the dmg in its own right, staples that too, rebuilds the
zip from the stapled bundle, and assesses quarantined copies of both.

**Two submissions on purpose.** Notarizing only the dmg leaves the app inside without a
ticket of its own: it opens while the machine can reach Apple and fails for the one tester
who first launches it offline — the least reproducible bug report imaginable. The second
round trip costs a few minutes, once per release.

The dmg is a plain compressed image holding the app and a symlink to `/Applications`. No
background picture and no scripted Finder window: those drive AppleScript against a mounted
volume, they break when Finder is busy, and they are the part of a release pipeline that
fails at midnight.

### What the verification is actually worth

The last step assesses a **quarantined copy**, not the artifact. `spctl` on what was just
built can pass because the signing identity is in this keychain and the file never carried
the quarantine bit a download attaches. Marking a copy as downloaded is what distinguishes
a stapled ticket from a signature that only works at home.

The check discriminates — measured, not assumed. A signed but unnotarized dmg assessed this
way comes back `rejected, source=Unnotarized Developer ID`. Anything other than `accepted`
after a full `release` run means the ticket did not land.

The app is assessed as `exec`, the dmg as `open` with
`--context context:primary-signature`: an image is a document being opened, judged against
its own signature. Assessing a dmg as `exec` answers a different question and passes when
it should not.

## Local builds

`cargo xtask bundle` with no `MT_SIGN_IDENTITY` signs ad-hoc — fine here, useless anywhere
else. Entitlements are applied either way, so the file is exercised by every build instead
of first tried on release day.

`MT_HARDEN=1` turns the hardened runtime on for an ad-hoc build. That is how to find out
which resource access the runtime denies without waiting on a signing round trip; it is off
by default because a hardened debug build is a worse thing to debug.

## Entitlements

`assets/Metalterm.entitlements`, seven keys, copied from Ghostty's shipped signature and
cross-checked against Warp's. They are not permissions Metalterm wants — a terminal is the
parent process, so every TCC check a child makes is attributed to this bundle, and under
the hardened runtime a resource is denied outright unless it is declared. The matching
`NS*UsageDescription` strings live in `info_plist()`: for the hard services a missing
string is not a bad prompt but a kill.

`com.apple.security.get-task-allow` must never appear. Notarization rejects any bundle
carrying it, and `notarize` checks for it locally first — that costs a `codesign -d`
instead of a round trip that comes back as a log URL.

## Sparkle inside the bundle

`assets/Sparkle.framework` is Sparkle 2.9.6, vendored. The tarball it came from is
`Sparkle-2.9.6.tar.xz` from `github.com/sparkle-project/Sparkle/releases`, sha256
`52bf9e88cdd972fc0c81501377a880e90d47031bd8ca5462488f843e2609e192`. Vendored rather than
downloaded during the build: a release must not depend on GitHub being reachable, and the
bytes that ship should be the ones in version control. Record the hash of any replacement
here so a future copy is comparable to this one.

Stripped before vendoring, from 3.0M to 2.4M: `Headers`, `PrivateHeaders` and `Modules` are
for compiling against the framework, which nothing here does, and `XPCServices` is for
sandboxed apps per Sparkle's own INSTALL. Metalterm is not sandboxed. That removes two
Mach-O binaries from what gets signed, shipped and scanned.

**Sparkle ships ad-hoc signed** — `TeamIdentifier=not set`, measured, not assumed — so
re-signing is not optional.

Signing order is innermost first, because a bundle's signature seals the hashes of what it
contains and anything signed afterwards invalidates it:

```
Sparkle.framework/Versions/B/Updater.app
Sparkle.framework/Versions/B/Autoupdate
Sparkle.framework/Versions/B          ← the version, not the .framework
Metalterm.app
```

A versioned framework is signed at `Versions/B`. Signing the outer `.framework` directory
produces something `codesign --verify --strict` rejects.

**Only the app gets the entitlements.** Sparkle's updater has no business holding a claim on
the camera because the terminal around it does. Handing the root's entitlements to every
nested binary is exactly what `--deep` does and exactly why Apple documents it as unfit for
distribution.

What the topology should look like after `cargo xtask bundle --release` — all four with a
Developer ID authority, a team, and a secure timestamp, and the updater with no
entitlements at all:

```
Updater.app     DevID  Timestamp=…  TeamIdentifier=ZWH5674R5H   entitlements: none
Autoupdate      DevID  Timestamp=…  TeamIdentifier=ZWH5674R5H   entitlements: none
Versions/B      DevID  Timestamp=…  TeamIdentifier=ZWH5674R5H   entitlements: none
Metalterm.app   DevID  Timestamp=…  TeamIdentifier=ZWH5674R5H   entitlements: 7 keys
```

`codesign --verify --deep --strict` must name the framework in its validated list. Note
that it can pass while notarization still rejects a nested helper — the timestamp column
above is what catches that, since a helper signed without one is accepted locally and
refused by the notary service.

### The update signing key is not a build secret

`bin/generate_keys` in the Sparkle tarball creates an EdDSA key pair, puts the private half
in the login keychain and prints the public half for `SUPublicEDKey`. Alex runs it and backs
it up, and the reason is custody rather than policy: that private key is the root of trust
for every future update to every installed copy. Lose it and no update can ever be signed
for the installs already out there — they become unreachable, permanently.

### Where updates are served

The appcast lives in the public `metalterm-site` repo and is served by Pages at
`https://metalterm.dev/appcast.xml`. Each dmg is uploaded twice as a GitHub Release asset
on that repo, never committed to git: Pages has a bandwidth budget that a feed of a few
kilobytes will never touch but a dmg might. Sparkle refuses a plain-`http` feed, so all of
these URLs stay HTTPS.

The two uploads serve different contracts:

- **`downloads` is Sparkle infrastructure.** `generate_appcast` takes one
  `--download-url-prefix` for newly generated entries, so the updater's copies accumulate
  under this permanent tag and keep their stable enclosure URLs.
- **`vVERSION` is the human-facing release.** It carries the same notarized bytes, the
  Markdown release notes, and the Latest badge. The website button points here, so
  `downloads` can remain a deliberately boring storage container.

The release script checks GitHub's SHA-256 digest for both assets. A matching filename is
not enough: the appcast signature belongs to one exact byte sequence.

### Homebrew cask

`pioner92/homebrew-tap` carries `Casks/metalterm.rb`. Users install it directly with
`brew install --cask pioner92/tap/metalterm`; the fully qualified name connects the tap
automatically and trusts only this cask. Its URL deliberately remains under the permanent
`downloads` tag and interpolates the version into the filename, so routine releases change
only `version` and `sha256`.

The release script discovers the checkout with `brew --repo pioner92/tap` (or accepts
`--tap DIR`), requires its `main` branch to be clean and current, and updates it only after
the `downloads` asset has been uploaded and verified. Before committing, it runs both:

```bash
brew audit --cask --strict --git pioner92/tap/metalterm
brew fetch --force --retry --cask pioner92/tap/metalterm
```

The forced fetch is load-bearing: it downloads the published dmg through the cask URL and
lets Homebrew verify the new SHA-256 instead of trusting that the Ruby file merely looks
right. The release step also removes the legacy `depends_on arch: :arm64` stanza and refuses
any other architecture restriction: the same cask must expose both slices of the universal
app. The tap commit is `metalterm: VERSION`. A failed push can be resumed without making a
second commit; any unrelated tap change stops the release.

### Publishing an update

Review the entries accumulated by Codex and Claude in `release-notes/next.md`, rename it to
`release-notes/VERSION.md`, recreate the empty `next.md` template, and commit both. Then
run:

```bash
scripts/release.sh VERSION
```

`--notes FILE` selects a different Markdown file. Notes are required, embedded in the
appcast for Sparkle, and used unchanged as the body of the public GitHub Release.

The lower-level `cargo xtask appcast` command still requires `MT_APPCAST_DIR`; the release
script supplies its `~/Documents/metalterm-site` default or accepts `--site DIR`.
`generate_appcast` is incremental — it reads the `appcast.xml` already in that directory
and appends to it — so pointing it at a scratch folder produces a feed containing only the
newest version, which silently strands everyone whose installed build the feed no longer
mentions. The checkout that serves the feed is the only correct answer.

The site checkout must ignore `old_updates/` — the task refuses otherwise. `generate_appcast`
moves superseded updates into that directory, so without the rule the first `git add -A`
after a second release commits dmgs into the site's history, which is exactly what the
hosting design exists to avoid, arriving quietly two releases later.

The task refuses to run while `SPARKLE_PUBLIC_KEY` is empty, checks the dmg carries a
notarization ticket before adding it to the feed — an entry pointing at an unstapled dmg is
an update that fails to open on arrival — and refuses a build stamped `-dirty`, because
nothing it produces can be traced to a commit and appcast entries are permanent: publishing
one for a build that is then rebuilt leaves the feed pointing at a dmg nobody uploads.

Afterwards it moves the dmg out of the checkout into `dist/upload/` and rewrites the site's
download button and the facts under it from the real artifact. The script uploads the
Sparkle copy first, creates the versioned public Release second, updates and verifies the
Homebrew cask third, and only then pushes the site and feed. Every URL is therefore live
before a page, cask, or appcast can advertise it.
These are mechanisms rather than instructions: "do not commit the dmg" and "remember to
update the button" are the steps someone forgets on the release they cut at midnight. A
missing `index.html` is fine; a missing marker inside one that exists is an error, so a
redesign that drops it stops the release instead of leaving it stale.

### What a generated item looks like

```xml
<sparkle:version>231</sparkle:version>
<sparkle:shortVersionString>0.1.0</sparkle:shortVersionString>
<sparkle:minimumSystemVersion>14.0</sparkle:minimumSystemVersion>
<sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>
<enclosure url="…/releases/download/downloads/Metalterm-0.1.0.dmg"
           length="2599727" sparkle:edSignature="…"/>
```

Two lines there are load-bearing and both are inferred from the bundle rather than written
by us. `sparkle:version` is the commit count, which is the entire reason `CFBundleVersion`
was split off from the crate version — it is what the updater compares. And
`hardwareRequirements` means **"Apple Silicon only" is enforced by the feed**, not merely
stated on the website: an Intel Mac is never offered a build it cannot launch. Same for
`minimumSystemVersion` and anything older than Sonoma.

Verified about the URL prefix rather than assumed: `generate_appcast` offers no per-item
URL override. `--download-url-prefix`, `--release-notes-url-prefix`,
`--full-release-notes-url` and `--link` are the only URL options it has, and `--versions`
chooses which versions to generate, not where they live. The single rolling tag remains
the safe shape for Sparkle's copy; the separate versioned copy exists for GitHub's Release
UI and the website.

The tools come from the Sparkle tarball's `bin/`, unpacked into `assets/sparkle-tools/`.
That directory is **gitignored** — the framework is vendored because it ships and must be
byte-identical to what was signed, while the tools are 6M run once per release on one
machine. `BinaryDelta` belongs there too: `generate_appcast` looks for it beside itself to
build delta updates.

The EdDSA private key is read out of the keychain by the tools themselves. It is never an
argument, never in the environment, and never written anywhere by this repo.

## Versions

`CFBundleShortVersionString` is the crate version, for humans. `CFBundleVersion` is the
commit count, because Sparkle compares that key to decide one build is newer than another
— with both set to the crate version, two releases cut at `0.1.0` would be
indistinguishable to the updater and the second would never install.
