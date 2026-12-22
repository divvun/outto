#!/usr/bin/env bash
# Make macOS installers with a built outto, and install, update, fail to
# update and uninstall a signed bundle with them, once for each architecture:
# on Apple silicon, Intel's runs under Rosetta. Everything happens in a
# temporary folder that is also $HOME, as an ordinary user.
#
# Usage:
#   scripts/check-macos-installer.sh <toolkit> [architecture...]
# where <toolkit> holds bin/outto and libexec/outto-{gui,uninstall,sfx-macos},
# as a release's archive does. All four must be universal. It fails if this Mac
# can't run an architecture named; without any, it uses those it can run.

set -euo pipefail

if [[ $# -lt 1 ]]; then
    echo "Usage: $0 <toolkit> [architecture...]" >&2
    exit 2
fi
TOOLKIT="$(cd "$1" && pwd)"
shift
ARCHS=("$@")
if [[ ${#ARCHS[@]} -eq 0 ]]; then
    for arch in arm64 x86_64; do
        if arch "-$arch" /usr/bin/true 2>/dev/null; then ARCHS+=("$arch"); fi
    done
fi

TMP="$(cd "$(mktemp -d)" && pwd -P)"
trap 'rm -rf "$TMP"' EXIT
export HOME="$TMP/home" TMPDIR="$TMP/tmp"
mkdir -p "$HOME" "$TMPDIR"

ID=no.divvun.outto.check
SERVICES="$HOME/Library/Services"
BUNDLE="$SERVICES/$ID.bundle"
RECORDS="$HOME/Library/no.divvun.install"
UNINSTALLER="$RECORDS/packages/$ID/uninstall.app/Contents/MacOS/Uninstall"

fail() {
    echo "FAILED: $*" >&2
    find "$HOME" >&2
    exit 1
}

universal() {
    local archs
    archs=" $(lipo -archs "$1") "
    [[ "$archs" == *" arm64 "* && "$archs" == *" x86_64 "* ]] || fail "$1 is for$archs only"
}

info_plist() {
    cat <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$1</string>
<key>CFBundlePackageType</key><string>$2</string>
<key>CFBundleShortVersionString</key><string>$3</string>
<key>CFBundleVersion</key><string>1</string>
${4:+<key>CFBundleExecutable</key><string>$4</string>}
</dict></plist>
PLIST
}

# make_bundle <path> <version>
# With a versioned framework, which is made of symlinks its signature covers.
make_bundle() {
    local framework="$1/Contents/Frameworks/Check.framework"
    mkdir -p "$1/Contents/Resources" "$framework/Versions/A/Resources"
    info_plist "$ID" BNDL "$2" > "$1/Contents/Info.plist"
    echo "$2" > "$1/Contents/Resources/check.drb"
    cp /usr/bin/true "$framework/Versions/A/Check"
    info_plist "$ID.framework" FMWK "$2" Check > "$framework/Versions/A/Resources/Info.plist"
    ln -s A "$framework/Versions/Current"
    ln -s Versions/Current/Check "$framework/Check"
    ln -s Versions/Current/Resources "$framework/Resources"
    codesign --force --sign - "$framework" "$1"
}

# make_installer <version> [outto build arguments...]
# The last version's installer fails once everything is in place.
make_installer() {
    local version=$1 stage="$TMP/stage-$1"
    shift
    mkdir -p "$stage"
    make_bundle "$stage/$ID.bundle" "$version"
    cat > "$TMP/$version.toml" <<TOML
[package]
id = "$ID"
name = "Outto check"
version = "$version"
default_dir = "#{user_library}/Services/$ID.bundle"

[[files]]
source = "$ID.bundle"
dest = "#{user_library}/Services"
bundle = true
overwrite = "always"
TOML
    if [[ "$version" == 3.0.0 ]]; then
        cat >> "$TMP/$version.toml" <<TOML

[[run]]
phase = "after_install"
command = "/usr/bin/false"
required = true
TOML
    fi
    "$TOOLKIT/bin/outto" build --config "$TMP/$version.toml" --source "$stage" \
        --output "$TMP/$version.app" "$@"
}

# Every file's hash, every link's target and every folder in $1.
contents() {
    (cd "$1" && find . -type l -exec readlink {} \; -o -type f -exec shasum {} \; -o -print | sort)
}

assert_installed() {
    diff <(contents "$TMP/stage-$1/$ID.bundle") <(contents "$BUNDLE") || fail "$BUNDLE is not $1's"
    codesign --verify --deep --strict "$BUNDLE" || fail "$BUNDLE's signature broke"
    grep -q "\"version\": \"$1\"" "$RECORDS/packages/$ID/receipt.json" || fail "the receipt is not $1's"
    [[ "$(ls -A "$SERVICES")" == "$ID.bundle" ]] || fail "something else is in $SERVICES"
    universal "$UNINSTALLER"
}

uninstall() {
    arch "-$1" "$UNINSTALLER" --very-silent
    [[ ! -e "$RECORDS" ]] || fail "$RECORDS is left"
    [[ ! -e "$SERVICES" ]] || fail "$SERVICES is left"
}

for name in bin/outto libexec/outto-gui libexec/outto-uninstall libexec/outto-sfx-macos; do
    universal "$TOOLKIT/$name"
done

make_installer 1.0.0
make_installer 2.0.0 --compress
make_installer 3.0.0
universal "$TMP/1.0.0.app/Contents/MacOS/installer"
universal "$TMP/2.0.0.app/Contents/MacOS/sfx"

for arch in "${ARCHS[@]}"; do
    arch "-$arch" /usr/bin/true || fail "this Mac can't run $arch"
    echo "==> $arch: installing"
    arch "-$arch" "$TMP/1.0.0.app/Contents/MacOS/installer" --very-silent
    assert_installed 1.0.0

    echo "==> $arch: updating"
    arch "-$arch" "$TMP/2.0.0.app/Contents/MacOS/sfx" --very-silent
    assert_installed 2.0.0

    echo "==> $arch: updating with one that fails"
    status=0
    arch "-$arch" "$TMP/3.0.0.app/Contents/MacOS/installer" --very-silent || status=$?
    [[ $status -eq 1 ]] || fail "exit status $status, not 1: failed, and everything as it was"
    assert_installed 2.0.0

    echo "==> $arch: uninstalling"
    uninstall "$arch"

    # What crates/macos/src/trust.rs has root run: the program and its payload,
    # copied out of the app without anything else of it.
    echo "==> $arch: installing from a bare copy"
    bare="$TMP/bare-$arch/Contents"
    mkdir -p "$bare/MacOS" "$bare/Resources"
    cat "$TMP/1.0.0.app/Contents/MacOS/installer" > "$bare/MacOS/installer"
    cat "$TMP/1.0.0.app/Contents/Resources/payload.box" > "$bare/Resources/payload.box"
    chmod 700 "$bare/MacOS/installer"
    arch "-$arch" "$bare/MacOS/installer" --very-silent
    assert_installed 1.0.0
    uninstall "$arch"
done
echo "==> Passed on ${ARCHS[*]}"
