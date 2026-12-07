#!/bin/sh
# Fetch the latest released NPLAY (a single static binary) into DIR and check
# it against the release's SHA256SUMS. Used by CI and the release workflow for
# the end-to-end test. The tag is resolved once, so the binary and the sums
# always come from the same release, and pruning old NPLAY releases cannot
# break the download.
#
# Usage: tests/fetch-nplay.sh DIR
set -eu
DIR=$1
REPO=https://github.com/nirucon/nplay
mkdir -p "$DIR"
# /releases/latest redirects to /releases/tag/vX.Y.Z of the newest release.
url=$(curl -fsSIL --retry 3 -o /dev/null -w '%{url_effective}' "$REPO/releases/latest")
tag=${url##*/}
case $tag in
v[0-9]*) ;;
*) echo "fetch-nplay: cannot resolve the latest NPLAY release (got $url)" >&2; exit 1 ;;
esac
base=$REPO/releases/download/$tag
curl -fsSL --retry 3 -o "$DIR/nplay" "$base/nplay"
curl -fsSL --retry 3 -o "$DIR/SHA256SUMS" "$base/SHA256SUMS"
(cd "$DIR" && grep ' nplay$' SHA256SUMS | sha256sum -c -)
chmod +x "$DIR/nplay"
echo "fetch-nplay: NPLAY $tag in $DIR"
