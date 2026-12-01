#!/bin/sh
# Install the macOS executable only. No sudo, SSH changes, or service startup.
set -eu
repo=Reid00/cc-remote-clip
releases=https://github.com/$repo/releases
fail() { printf 'cc-remote-clip: %s\n' "$*" >&2; exit 1; }
fetch() { curl -fLsS --retry 2 --connect-timeout 15 --max-time 180 --proto '=https' --proto-redir '=https' --tlsv1.2 "$@"; }

validate_tag() {
    case $1 in *[!v0-9.]* | '') fail 'invalid release tag' ;; esac
    printf '%s\n' "$1" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$' || fail 'expected a stable tag such as v0.1.0'
}

[ "$(uname -s)" = Darwin ] || fail 'this binary installer supports macOS only'
case $(uname -m) in
    arm64|aarch64) target=aarch64-apple-darwin ;;
    x86_64) target=x86_64-apple-darwin ;;
    *) fail 'unsupported Mac architecture' ;;
esac

# Resolve latest exactly once, so the checksum and executable use the same tag
# even if a new release is published in the middle of an installation.
tag=${CC_REMOTE_CLIP_VERSION:-}
if [ -n "$tag" ]; then validate_tag "$tag"; fi

asset=cc-remote-clip-$target
bin_dir=${CC_REMOTE_CLIP_INSTALL_DIR:-"$HOME/.local/bin"}
case $bin_dir in /*) ;; *) fail 'install directory must be an absolute path' ;; esac
dest=$bin_dir/cc-remote-clip
[ ! -L "$dest" ] && { [ ! -e "$dest" ] || [ -f "$dest" ]; } || fail "refusing to replace a link or non-file at $dest"

if [ -z "$tag" ]; then
    url=$(fetch -o /dev/null -w '%{url_effective}' "$releases/latest") || fail 'cannot resolve the latest GitHub Release'
    case $url in "$releases/tag/"*) tag=${url#"$releases/tag/"} ;; *) fail 'no published GitHub Release found' ;; esac
    validate_tag "$tag"
fi

umask 077
work=$(mktemp -d "${TMPDIR:-/tmp}/cc-remote-clip.XXXXXXXXXX")
staging=
cleanup() { if [ -n "$staging" ]; then rm -f "$staging"; fi; rm -rf "$work"; }
trap cleanup 0
trap 'exit 1' HUP INT TERM
fetch -o "$work/$asset" "$releases/download/$tag/$asset"
fetch -o "$work/SHA256SUMS" "$releases/download/$tag/SHA256SUMS"
expected=$(awk -v asset="$asset" 'NF==2 && $2==asset { n++; h=$1 } END { if (n!=1 || length(h)!=64 || h ~ /[^0-9a-f]/) exit 1; print h }' "$work/SHA256SUMS") || fail 'missing or invalid checksum for this architecture'
actual=$(shasum -a 256 "$work/$asset")
[ "${actual%% *}" = "$expected" ] || fail 'SHA-256 mismatch; nothing installed'

mkdir -p "$bin_dir"
staging=$(mktemp "$bin_dir/.cc-remote-clip.XXXXXXXXXX")
cat "$work/$asset" > "$staging"
chmod 755 "$staging"
mv -f "$staging" "$dest"
staging=
printf 'Installed cc-remote-clip %s (%s) at %s\n' "$tag" "$target" "$dest"
case ":$PATH:" in *":$bin_dir:"*) ;; *) printf 'Add %s to PATH, or use the absolute path above.\n' "$bin_dir" ;; esac
printf 'Run cc-remote-clip or cc-remote-clip start to start the background service; use cc-remote-clip status to check it or cc-remote-clip stop to stop it.\n'
