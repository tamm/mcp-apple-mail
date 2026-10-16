#!/bin/sh
# Build target/Amail.app (signed) and target/amail. Does NOT install anything.
# Install is Tamm's one line:  ditto cli/target/Amail.app ~/Applications/Amail.app
#
# The Full Disk Access grant follows the app's signer, so every build needs the same one:
# APPLE_MAIL_SIGN_ID (certificate hash or exact name) on the first build; after that the signer of
# the previous build. Ad-hoc signing (-) is refused.
set -eu
cd "$(dirname "$0")"
app=target/Amail.app
id=${APPLE_MAIL_SIGN_ID:-}
if [ -z "$id" ]; then
  for old in "$app" "$HOME/Applications/Amail.app"; do
    [ -d "$old" ] || continue
    d=$(mktemp -d); codesign -d --extract-certificates="$d/c" "$old" >/dev/null 2>&1 || true
    [ -s "$d/c0" ] && id=$(shasum -a 1 "$d/c0" | awk '{print toupper($1)}'); rm -rf "$d"
    [ -n "$id" ] && break
  done
fi
[ -n "$id" ] || { echo "set APPLE_MAIL_SIGN_ID for the first build" >&2; exit 1; }
[ "$id" != "-" ] || { echo "ad-hoc signing (-) is refused; use a certificate" >&2; exit 1; }
cargo build --release
new=$app.new
rm -rf "$new"; mkdir -p "$new/Contents/MacOS"
cp target/release/amail "$new/Contents/MacOS/amail"
cp Info.plist "$new/Contents/Info.plist"
codesign --force --sign "$id" "$new"
d=$(mktemp -d); codesign -d --extract-certificates="$d/c" "$new" >/dev/null 2>&1 || true
[ -s "$d/c0" ] || { rm -rf "$d" "$new"; echo "signature has no certificate; not kept" >&2; exit 1; }
rm -rf "$d"
codesign --verify --strict "$new"
rm -rf "$app"; mv "$new" "$app"
cp target/release/amail target/amail
echo "built $app and target/amail"
