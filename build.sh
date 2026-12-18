#!/usr/bin/env bash
# Builds dexd and dex-cli as single, self-contained programs for Linux (x86_64, static musl: runs on any distribution)
# and Windows (x86_64, 10 or later), and raises the version by 0.0.1 each time.
#
#   ./build.sh                 bump the patch version, run the tests, build both platforms into dist/<version>/
#   ./build.sh --no-bump       rebuild the current version (for example after a fix to this script)
#   ./build.sh --skip-tests    do not run `cargo test --workspace` first
#   ./build.sh --only linux    (or --only windows) build one platform
#   ./build.sh --no-upload     build only: do not publish a GitHub release
#   ./build.sh --yes           publish without asking (the question comes before the build starts)
#   ./build.sh --dry-run       build, then show what the release would be, but change nothing on GitHub
#   ./build.sh --mac           also have GitHub Actions build the macOS programs and put them in the release
#                              (TEMPORARILY off by default: GitHub had no macOS runner free on 2026-12-18. To turn
#                              it back on for good, set MAC=1 below. --no-mac is still accepted.)
#   ./build.sh --make-key      make the release signing key once (kept outside the repository) and show its public half
#
# Releases are signed: SHA256SUMS.sig is a signature of SHA256SUMS made with the key in $DEX_RELEASE_KEY (default
# ~/.config/dexd/release-key.pem). Installed copies of dexd only accept an update signed by the matching public key,
# which must be listed in crates/dex-update/src/key.rs before the build. Keep the key private and back it up: whoever has
# it can make updates that every installed dexd will accept, and if it is lost, installed copies cannot be updated.
#
# macOS programs (Intel and Apple Silicon) need Apple's libraries, so a release has GitHub Actions build them
# (.github/workflows/macos.yml) from the exact commit being released: build.sh pushes that commit, starts the workflow,
# waits, downloads the programs and signs them in with the rest. The signing key never leaves this computer.
#
# After a good build it publishes a GitHub release (default richardltc/dexd, tag v<version>): it commits the version
# change, pushes main, and uploads both platforms' programs, SHA256SUMS and BUILD-INFO.txt. It asks first, before the build starts (so you can walk away). It needs the
# gh tool logged in as the owner (DEX_GH_USER, default richardltc), a clean working tree on branch main, and the tests.
#
# If anything fails, Cargo.toml and Cargo.lock are put back exactly as they were, so a failed build uses no version.
# Needs: rustup (with the targets, added automatically) and zig, which does the C compiling and linking for both
# targets (tools/zig/ holds the small wrappers that make rustc and zig agree). With --no-upload nothing is committed
# or published.

set -euo pipefail
cd "$(dirname "$0")"
ROOT=$PWD
export PATH="$ROOT/tools/zig:$HOME/.cargo/bin:$PATH"

BUMP=1; TESTS=1; ONLY=""; UPLOAD=1; YES=0; DRY=0; MAKEKEY=0; MAC=0; PUSHED=0 # MAC=0: macOS is left out unless --mac is given (see the header)
KEY="${DEX_RELEASE_KEY:-$HOME/.config/dexd/release-key.pem}"
KEYS_RS=crates/dex-update/src/key.rs
GH_USER="${DEX_GH_USER:-richardltc}"; GH_REPO="${DEX_GH_REPO:-richardltc/dexd}"
while [ $# -gt 0 ]; do
  case "$1" in
    --no-bump) BUMP=0 ;;
    --skip-tests) TESTS=0 ;;
    --only) ONLY="${2:-}"; shift ;;
    --no-upload) UPLOAD=0 ;;
    --yes) YES=1 ;;
    --dry-run) DRY=1 ;;
    --make-key) MAKEKEY=1 ;;
    --mac) MAC=1 ;;
    --no-mac) MAC=0 ;;
    -h|--help) sed -n '2,33p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option: $1 (try --help)" >&2; exit 2 ;;
  esac
  shift
done
case "$ONLY" in ""|linux|windows) ;; *) echo "--only takes linux or windows" >&2; exit 2 ;; esac
[ -n "$ONLY" ] && UPLOAD=0 # a release always has both platforms

say() { printf '\n==> %s\n' "$*"; }
die() { printf '\nERROR: %s\n' "$*" >&2; exit 1; }

pubhex() { openssl pkey -in "$KEY" -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n'; }

if [ "$MAKEKEY" = 1 ]; then
  command -v openssl >/dev/null || die "openssl not found"
  [ ! -e "$KEY" ] || die "$KEY already exists: not overwriting a signing key. Its public half is: $(pubhex)"
  mkdir -p "$(dirname "$KEY")"; chmod 700 "$(dirname "$KEY")"
  ( umask 077; openssl genpkey -algorithm ed25519 -out "$KEY" )
  chmod 600 "$KEY"
  say "release key made: $KEY"
  echo "Back this file up somewhere safe and private (a password manager or an encrypted drive). It is never committed or uploaded."
  echo
  echo "Put this public key in $KEYS_RS, in the list KEYS_HEX:"
  echo "    \"$(pubhex)\","
  echo "Then commit that change before building a release. Releases before the one that contains it cannot update themselves."
  exit 0
fi

# ---- tools
command -v cargo >/dev/null || die "cargo not found (install rustup from https://rustup.rs)"
command -v rustup >/dev/null || die "rustup not found: the musl and Windows targets need it"
command -v zig >/dev/null || die "zig not found: it is used as the C compiler and linker for the Linux and Windows builds"
for t in x86_64-unknown-linux-musl x86_64-pc-windows-gnu; do
  rustup target list --installed | grep -qx "$t" || { say "adding the Rust target $t"; rustup target add "$t"; }
done

# ---- a release needs a clean tree on main, the tests, and gh logged in as the owner: say so before the long build
if [ "$UPLOAD" = 1 ]; then
  command -v gh >/dev/null || die "gh not found (needed to publish the release; use --no-upload to only build)"
  command -v git >/dev/null || die "git not found"
  [ "$TESTS" = 1 ] || die "a release must pass the tests: do not combine --skip-tests with a release (or use --no-upload)"
  [ "$(git rev-parse --abbrev-ref HEAD)" = main ] || die "releases are made from the main branch (you are on $(git rev-parse --abbrev-ref HEAD))"
  [ -z "$(git status --porcelain)" ] || die "the working tree has uncommitted changes; commit them first so the release matches the code (or use --no-upload)"
  GH_TOKEN="$(gh auth token --user "$GH_USER" 2>/dev/null)" || die "gh is not logged in as $GH_USER (gh auth login)"
  [ -n "$GH_TOKEN" ] || die "gh is not logged in as $GH_USER (gh auth login)"
  export GH_TOKEN
  if [ "$MAC" = 1 ]; then
    gh api -i user 2>/dev/null | tr -d '\r' | grep -i '^x-oauth-scopes:' | grep -qw workflow || die "the $GH_USER login for gh lacks the 'workflow' permission, which pushing and starting the macOS workflow needs. Run: gh auth refresh -h github.com -s workflow  (or use --no-mac)"
  fi
  command -v openssl >/dev/null || die "openssl not found (it signs the release)"
  [ -f "$KEY" ] || die "no release signing key at $KEY. Make one once with: ./build.sh --make-key"
  grep -q "\"$(pubhex)\"" "$KEYS_RS" || die "the public half of $KEY ($(pubhex)) is not listed in $KEYS_RS, so installed copies would refuse this release. Add it (./build.sh --make-key shows the line), commit, and run again"
fi

# ---- version
current=$(awk '/^\[workspace.package\]/{s=1;next} /^\[/{s=0} s && /^version *=/{gsub(/[" ]/,"",$0); sub(/version=/,"",$0); print; exit}' Cargo.toml)
[[ "$current" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]] || die "cannot read a version like 1.2.3 from [workspace.package] in Cargo.toml (got '$current')"
if [ "$BUMP" = 1 ]; then
  version="${BASH_REMATCH[1]}.${BASH_REMATCH[2]}.$((BASH_REMATCH[3] + 1))"
else
  version="$current"
fi

# ---- say what a release would do and ask now, so nobody has to wait for the build to answer
CONFIRMED=0
if [ "$UPLOAD" = 1 ]; then
  tag="v$version"
  if gh release view "$tag" --repo "$GH_REPO" >/dev/null 2>&1; then die "release $tag already exists on $GH_REPO"; fi
  say "plan: release $tag on $GH_REPO"
  echo "After the tests pass and both platforms are built and signed, this will: commit the version change,"
  echo "push main to $GH_REPO, $([ "$MAC" = 1 ] && echo "have GitHub Actions build the macOS programs, ")and publish release $tag publicly with the programs, SHA256SUMS and its signature."
  if [ "$DRY" = 1 ]; then
    echo "(dry run: it will stop before committing, pushing or publishing)"
  elif [ "$YES" = 1 ]; then
    CONFIRMED=1
  else
    read -r -p "Publish it as soon as the build succeeds? [y/N] " answer
    case "$answer" in y|Y|yes|YES) CONFIRMED=1 ;; *) echo "OK: building only, nothing will be published."; UPLOAD=0 ;; esac
  fi
fi

BACKUP=$(mktemp -d "${TMPDIR:-/tmp}/dex-build.XXXXXX")
cp Cargo.toml "$BACKUP/Cargo.toml"
[ -f Cargo.lock ] && cp Cargo.lock "$BACKUP/Cargo.lock"
FINISHED=0
OUT=""
restore() {
  if [ "$FINISHED" != 1 ]; then
    [ -n "$OUT" ] && rm -rf "$OUT"
    cp "$BACKUP/Cargo.toml" Cargo.toml
    [ -f "$BACKUP/Cargo.lock" ] && cp "$BACKUP/Cargo.lock" Cargo.lock
    printf '\nBuild failed: Cargo.toml and Cargo.lock are back at version %s.\n' "$current" >&2
  fi
  rm -rf "$BACKUP"
}
trap restore EXIT

if [ "$BUMP" = 1 ]; then
  say "version $current -> $version"
  awk -v v="$version" '/^\[workspace.package\]/{s=1} /^\[/ && !/^\[workspace.package\]/{s=0} s && /^version *=/ && !done {print "version = \"" v "\""; done=1; next} {print}' "$BACKUP/Cargo.toml" > Cargo.toml
  grep -q "^version = \"$version\"" Cargo.toml || die "could not write the new version into Cargo.toml"
else
  say "version $version (not bumped)"
fi

# ---- tests (on this machine's own platform; the cross builds are checked below)
if [ "$TESTS" = 1 ]; then
  say "running the tests"
  cargo test --workspace
fi

# ---- build
OUT="$ROOT/dist/$version"
rm -rf "$OUT"; mkdir -p "$OUT"
LINUX=x86_64-unknown-linux-musl
WIN=x86_64-pc-windows-gnu

if [ "$ONLY" != windows ]; then
  say "building for Linux ($LINUX, static)"
  CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$ROOT/tools/zig/cc-linux-musl" \
  CC_x86_64_unknown_linux_musl="$ROOT/tools/zig/cc-linux-musl" AR_x86_64_unknown_linux_musl="$ROOT/tools/zig/ar" \
    cargo build --release --target "$LINUX" -p dexd -p dex-cli
  for b in dexd dex-cli; do cp "target/$LINUX/release/$b" "$OUT/$b-$version-linux-x86_64"; done
fi

if [ "$ONLY" != linux ]; then
  say "building for Windows ($WIN)"
  CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$ROOT/tools/zig/cc-windows" \
  CC_x86_64_pc_windows_gnu="$ROOT/tools/zig/cc-windows" AR_x86_64_pc_windows_gnu="$ROOT/tools/zig/ar" \
    cargo build --release --target "$WIN" -p dexd -p dex-cli
  for b in dexd dex-cli; do cp "target/$WIN/release/$b.exe" "$OUT/$b-$version-windows-x86_64.exe"; done
fi

# ---- checks: do these really run anywhere?
say "checking the results"
if [ "$ONLY" != windows ]; then
  for b in dexd dex-cli; do
    f="$OUT/$b-$version-linux-x86_64"
    file "$f" | grep -q "statically linked" || die "$f is not statically linked, so it would not run on every distribution"
    got=$("$f" --version | awk '{print $2}')
    [ "$got" = "$version" ] || die "$f reports version '$got', expected '$version'"
    echo "ok  $(basename "$f"): static, reports $got"
  done
fi
if [ "$ONLY" != linux ]; then
  # only DLLs that ship with Windows 10 or later: no mingw or Visual C++ runtime to install alongside
  allowed='^(kernel32|advapi32|ntdll|userenv|ws2_32|bcrypt|bcryptprimitives|iphlpapi|oleaut32|ole32|user32|shell32|crypt32|secur32|ncrypt|api-ms-win-[a-z0-9-]+)\.dll$'
  for b in dexd dex-cli; do
    f="$OUT/$b-$version-windows-x86_64.exe"
    file "$f" | grep -q "PE32+ executable" || die "$f is not a 64-bit Windows program"
    for dll in $(objdump -p "$f" | awk '/DLL Name:/{print tolower($3)}' | sort -u); do
      [[ "$dll" =~ $allowed ]] || die "$f needs $dll, which does not ship with Windows"
    done
    echo "ok  $(basename "$f"): only Windows system DLLs"
  done
  if command -v wine >/dev/null 2>&1; then
    got=$(wine "$OUT/dexd-$version-windows-x86_64.exe" --version 2>/dev/null | tr -d '\r' | awk '{print $2}')
    [ "$got" = "$version" ] || die "the Windows dexd under wine reports '$got', expected '$version'"
    echo "ok  Windows dexd runs under wine and reports $got"
  else
    echo "note: wine is not installed, so the Windows programs were checked but not run"
  fi
fi

# ---- push the release commit (needed before the macOS build, which works from the commit on GitHub, and again when publishing)
push_release_commit() {
  [ "$PUSHED" = 1 ] && return 0
  # the commit has a generic author, never the person's own name or email; the token goes in by environment, not on a command line
  git add Cargo.toml Cargo.lock
  git diff --cached --quiet || git -c user.name="dexd authors" -c user.email="noreply@users.noreply.github.com" commit -q -m "Release $version"
  export GIT_CONFIG_COUNT=2 GIT_CONFIG_KEY_0=credential.helper GIT_CONFIG_VALUE_0="" GIT_CONFIG_KEY_1=http.extraheader
  GIT_CONFIG_VALUE_1="Authorization: Basic $(printf 'x-access-token:%s' "$GH_TOKEN" | base64 -w0)"; export GIT_CONFIG_VALUE_1
  git push "https://github.com/$GH_REPO.git" main
  PUSHED=1
}

# ---- macOS programs, built by GitHub Actions on Apple machines from the commit being released
MACRUN=""
if [ "$UPLOAD" = 1 ] && [ "$MAC" = 1 ]; then
  if [ "$DRY" = 1 ]; then
    echo "(dry run: the macOS programs would be built by GitHub Actions here)"
  else
    [ "$CONFIRMED" = 1 ] || die "not confirmed: refusing to publish"
    say "macOS programs (GitHub Actions)"
    FINISHED=1 # the version is going public now: do not put Cargo.toml back if a later step fails
    push_release_commit
    sha=$(git rev-parse HEAD)
    started=$(date -u +%Y-%m-%dT%H:%M:%SZ)
    ok=0
    for i in 1 2 3 4 5 6; do
      if gh workflow run macos.yml --repo "$GH_REPO" --ref main -f version="$version" -f sha="$sha" 2>/dev/null; then ok=1; break; fi
      echo "waiting for GitHub to notice the workflow file ($i)..."; sleep 10
    done
    [ "$ok" = 1 ] || die "could not start the macOS workflow. The commit is pushed; nothing was published. Fix the problem and run ./build.sh --no-bump again"
    for i in $(seq 1 20); do
      MACRUN=$(gh run list --repo "$GH_REPO" --workflow macos.yml --event workflow_dispatch --limit 10 --json databaseId,headSha,createdAt \
        --jq "[.[] | select(.headSha == \"$sha\" and .createdAt >= \"$started\")] | first | .databaseId // empty" 2>/dev/null || true)
      [ -n "$MACRUN" ] && break
      sleep 3
    done
    [ -n "$MACRUN" ] || die "the macOS workflow started but its run could not be found; see https://github.com/$GH_REPO/actions . Nothing was published"
    echo "watching https://github.com/$GH_REPO/actions/runs/$MACRUN"
    gh run watch "$MACRUN" --repo "$GH_REPO" --exit-status >/dev/null || die "the macOS build failed (https://github.com/$GH_REPO/actions/runs/$MACRUN). Nothing was published"
    gh run download "$MACRUN" --repo "$GH_REPO" --name macos --dir "$OUT"
    for a in aarch64 x86_64; do
      for b in dexd dex-cli; do
        f="$OUT/$b-$version-macos-$a"
        [ -f "$f" ] || die "$f is missing from the macOS build"
        file "$f" | grep -q "Mach-O 64-bit" || die "$f is not a macOS program"
        chmod +x "$f"
        echo "ok  $(basename "$f")"
      done
    done
    file "$OUT/dexd-$version-macos-aarch64" | grep -q arm64 || die "the Apple Silicon program is not arm64"
    file "$OUT/dexd-$version-macos-x86_64" | grep -q x86_64 || die "the Intel program is not x86_64"
  fi
fi

# ---- hand over
( cd "$OUT" && sha256sum -- * > SHA256SUMS )
if [ -f "$KEY" ] && command -v openssl >/dev/null; then
  say "signing SHA256SUMS"
  openssl pkeyutl -sign -inkey "$KEY" -rawin -in "$OUT/SHA256SUMS" -out "$OUT/SHA256SUMS.sig"
  pubpem=$(mktemp); openssl pkey -in "$KEY" -pubout -out "$pubpem"
  openssl pkeyutl -verify -pubin -inkey "$pubpem" -rawin -in "$OUT/SHA256SUMS" -sigfile "$OUT/SHA256SUMS.sig" >/dev/null || die "the signature does not verify"
  rm -f "$pubpem"
  [ "$(stat -c %s "$OUT/SHA256SUMS.sig")" = 64 ] || die "the signature is not 64 bytes"
  echo "ok  SHA256SUMS.sig (ed25519, public key $(pubhex))"
elif [ "$UPLOAD" = 1 ]; then
  die "cannot sign the release"
else
  echo "note: no release key at $KEY, so this build is not signed (fine for your own use; installed copies would not accept it as an update)"
fi
{
  echo "dexd $version"
  echo "built  $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "rustc  $(rustc --version)"
  echo "zig    $(zig version)"
  echo "tests  $([ "$TESTS" = 1 ] && echo passed || echo skipped)"
  [ -n "$MACRUN" ] && echo "macOS  built by GitHub Actions, https://github.com/$GH_REPO/actions/runs/$MACRUN"
  true
} > "$OUT/BUILD-INFO.txt"

FINISHED=1
say "done: dist/$version/"
ls -l "$OUT" | awk 'NR>1 {printf "  %10d  %s\n", $5, $9}'

# ---- publish the release
if [ "$UPLOAD" = 1 ]; then
  tag="v$version"
  say "release $tag on $GH_REPO"
  echo "Publishing now (you said yes before the build started)."
  if [ "$DRY" = 1 ]; then
    cp "$BACKUP/Cargo.toml" Cargo.toml; [ -f "$BACKUP/Cargo.lock" ] && cp "$BACKUP/Cargo.lock" Cargo.lock
    echo "(dry run: nothing was committed or published, and Cargo.toml is back at $current)"; exit 0
  fi
  [ "$CONFIRMED" = 1 ] || die "not confirmed: refusing to publish"
  push_release_commit
  notes="$(mktemp)"
  {
    echo "dexd $version: a peer-to-peer atomic-swap exchange daemon."
    echo
    echo "- Linux (x86_64, static, runs on any distribution): \`dexd-$version-linux-x86_64\`, \`dex-cli-$version-linux-x86_64\`"
    echo "- Windows 10 or later (x86_64): \`dexd-$version-windows-x86_64.exe\`, \`dex-cli-$version-windows-x86_64.exe\`"
    if [ -n "$MACRUN" ]; then
      echo "- macOS, Apple Silicon (M1 and later): \`dexd-$version-macos-aarch64\`, \`dex-cli-$version-macos-aarch64\`"
      echo "- macOS, Intel: \`dexd-$version-macos-x86_64\`, \`dex-cli-$version-macos-x86_64\`"
      echo "  The macOS programs are not notarised by Apple, so a browser download is blocked at first. Run \`chmod +x\` on them and either right-click and choose Open, or remove the block with \`xattr -d com.apple.quarantine <file>\`. They are untested on real Macs until reports come in."
    fi
    echo
    echo "Run dexd, then \`dex-cli ui\` to open the web page. Check a download against \`SHA256SUMS\` (\`sha256sum -c SHA256SUMS\`)."
    echo "Back up your recovery words before you trade, and keep dexd running until a swap has finished."
  } > "$notes"
  gh release create "$tag" --repo "$GH_REPO" --target "$(git rev-parse HEAD)" --title "dexd $version" --notes-file "$notes" "$OUT"/*
  rm -f "$notes"
  say "published: https://github.com/$GH_REPO/releases/tag/$tag"
fi
