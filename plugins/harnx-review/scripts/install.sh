#!/bin/sh
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Installs the harnx-review binary and its review page from the latest harnx release.
# Writes only to --bin-dir, harnx's data directory and a temporary directory.

set -eu

REPO=dobesv/harnx
RELEASES_URL="https://api.github.com/repos/$REPO/releases?per_page=20"

tmp=
new_binary=
new_assets=

usage() {
    cat <<'USAGE'
Usage: install.sh [--upgrade] [--bin-dir DIR]

Installs harnx-review and its review page from the latest harnx release.

  --upgrade      Install the latest release even if harnx-review is already on PATH.
  --bin-dir DIR  Where to put the binary. Default: ~/.local/bin
USAGE
}

fail() {
    printf 'install.sh: %s\n' "$*" >&2
    exit 1
}

# Exits with a message, then how to build the program and its page together. The page in a release may
# not match a program built from newer source.
fail_to_source() {
    printf 'install.sh: %s\n' "$*" >&2
    cat >&2 <<EOM
Build harnx-review and its review page from source instead. This needs git, Rust,
Node.js, and Corepack with its pnpm shim on PATH:
  git clone https://github.com/$REPO
  cd harnx
  cargo xtask install harnx-review
It puts the program in Cargo's bin directory and the page in:
  $assets_dir
EOM
    exit 1
}

# Prints the version and path of an installed harnx-review.
describe() {
    described=$("$1" --version 2>/dev/null) || described="harnx-review (unknown version)"
    printf 'Installed now: %s at %s\n' "$described" "$1"
}

usage_error() {
    printf 'install.sh: %s\n' "$*" >&2
    usage >&2
    exit 2
}

# Whether anything is at a path, including a link that leads nowhere.
exists() {
    [ -e "$1" ] || [ -L "$1" ]
}

cleanup() {
    if [ -n "$tmp" ]; then rm -rf -- "$tmp"; fi
    if [ -n "$new_binary" ]; then rm -f -- "$new_binary"; fi
    if [ -n "$new_assets" ]; then
        # Stopped between moving the old review page out and the new one in: put the old one back.
        if exists "$new_assets/old" && ! exists "$assets_dir" &&
            ! mv -- "$new_assets/old" "$assets_dir"; then
            printf 'install.sh: restoring %s failed; the previous review page is in %s\n' \
                "$assets_dir" "$new_assets/old" >&2
            return
        fi
        rm -rf -- "$new_assets"
    fi
}

# The target in the release's archive names. Fails on a platform with no archive this script can
# install.
platform_target() {
    case "$(uname -s)-$(uname -m)" in
        Linux-x86_64) echo x86_64-unknown-linux-musl ;;
        Linux-aarch64 | Linux-arm64) echo aarch64-unknown-linux-musl ;;
        Darwin-arm64) echo aarch64-apple-darwin ;;
        *) return 1 ;;
    esac
}

# Where harnx-review looks for the review page: the same lookup as the binary's own.
data_dir() {
    if [ -n "${HARNX_DATA_DIR:-}" ]; then
        printf '%s\n' "$HARNX_DATA_DIR"
    elif [ -n "${XDG_DATA_HOME:-}" ]; then
        printf '%s\n' "$XDG_DATA_HOME/harnx"
    elif [ "$(uname -s)" = Darwin ]; then
        printf '%s\n' "$HOME/Library/Application Support/harnx"
    else
        printf '%s\n' "$HOME/.local/share/harnx"
    fi
}

download() {
    curl -fsSL --proto '=https' --proto-redir '=https' --retry 2 -o "$2" "$1"
}

# Reads GitHub's release list, newest first and one JSON field per line. Prints the version, then
# the binary archive's digest and URL, then the assets archive's digest and URL, for the first
# release that has both archives. A release that is still being built has only some of them.
find_release() {
    awk -F '"' -v target="$1" '
        $2 == "tag_name" {
            version = ""
            binary = ""
            assets = ""
            if (index($4, "harnx/v") == 1) version = substr($4, length("harnx/") + 1)
        }
        $2 == "draft" || $2 == "prerelease" { if ($3 ~ /true/) version = "" }
        $2 == "name" { name = $4; digest = "" }
        $2 == "digest" { digest = $4 }
        $2 == "browser_download_url" && version != "" {
            if (name == "harnx-review-" version "-" target ".tar.gz") binary = digest "\n" $4
            if (name == "harnx-review-web-assets-" version ".tar.gz") assets = digest "\n" $4
            if (binary != "" && assets != "") {
                print version "\n" binary "\n" assets
                exit
            }
        }
    ' "$2"
}

# Compares a file with the "sha256:<hex>" digest GitHub recorded when it was uploaded.
verify() {
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum <"$1")
    elif command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 <"$1")
    else
        fail "checking the downloads failed: neither sha256sum nor shasum is installed"
    fi
    [ "sha256:${actual%% *}" = "$2" ] ||
        fail "checking the downloads failed: $3 doesn't match the release's SHA-256 digest"
}

upgrade=false
bin_dir=
while [ $# -gt 0 ]; do
    case "$1" in
        --upgrade) upgrade=true ;;
        --bin-dir)
            [ $# -ge 2 ] || usage_error "--bin-dir needs a directory"
            shift
            bin_dir=$1
            [ -n "$bin_dir" ] || usage_error "--bin-dir needs a directory"
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *) usage_error "unknown argument: $1" ;;
    esac
    shift
done

if [ -z "$bin_dir" ] || [ -z "${HARNX_DATA_DIR:-}${XDG_DATA_HOME:-}" ]; then
    [ -n "${HOME:-}" ] || fail "HOME is not set"
fi
bin_dir=${bin_dir:-$HOME/.local/bin}
data_dir=$(data_dir)
assets_dir=$data_dir/review-web-assets

if [ "$upgrade" = false ] && installed=$(command -v harnx-review); then
    version=$("$installed" --version) || fail "running the installed $installed failed"
    printf '%s is already installed at %s\n' "$version" "$installed"
    if [ -z "${HARNX_REVIEW_WEB_ASSETS:-}" ] && [ ! -f "$assets_dir/index.html" ]; then
        printf 'The review page is missing from %s, so review links will not work.\n' "$assets_dir"
        printf 'Run this again with --upgrade to install the latest release and its page.\n'
        printf 'If you built harnx-review from source, run this in that harnx checkout instead:\n'
        printf '  cargo xtask install harnx-review\n'
    fi
    exit 0
fi

if ! target=$(platform_target); then
    fail_to_source "harnx releases have no archive this script can install on $(uname -s) $(uname -m)."
fi

[ ! -d "$bin_dir/harnx-review" ] ||
    fail "$bin_dir/harnx-review is a directory. Remove it or choose another --bin-dir."
command -v curl >/dev/null 2>&1 || fail "curl is not installed"

trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
tmp=$(mktemp -d "${TMPDIR:-/tmp}/harnx-review-install.XXXXXX") ||
    fail "making a temporary directory failed"

download "$RELEASES_URL" "$tmp/releases.json" || fail "downloading the release list failed"
release=$(find_release "$target" "$tmp/releases.json") || fail "reading the release list failed"
[ -n "$release" ] || fail "finding a release failed: no recent harnx release has harnx-review for $target"
{
    read -r version
    read -r binary_digest
    read -r binary_url
    read -r assets_digest
    read -r assets_url
} <<EOM
$release
EOM

if [ -f "$bin_dir/harnx-review" ]; then describe "$bin_dir/harnx-review"; fi
on_path=$(command -v harnx-review || true)
if [ -n "$on_path" ] && [ "$on_path" != "$bin_dir/harnx-review" ]; then describe "$on_path"; fi
printf 'Latest release: %s\n' "$version"
printf 'Downloading harnx-review %s for %s\n' "$version" "$target"
download "$binary_url" "$tmp/binary.tar.gz" || fail "downloading $binary_url failed"
download "$assets_url" "$tmp/assets.tar.gz" || fail "downloading $assets_url failed"
verify "$tmp/binary.tar.gz" "$binary_digest" "$binary_url"
verify "$tmp/assets.tar.gz" "$assets_digest" "$assets_url"

mkdir "$tmp/binary" "$tmp/assets"
tar -xzf "$tmp/binary.tar.gz" -C "$tmp/binary" || fail "unpacking the harnx-review archive failed"
tar -xzf "$tmp/assets.tar.gz" -C "$tmp/assets" || fail "unpacking the review page archive failed"
[ -f "$tmp/binary/harnx-review" ] || fail "unpacking failed: the archive has no harnx-review"
[ -f "$tmp/assets/index.html" ] || fail "unpacking failed: the review page has no index.html"

# A binary built from source can be newer than the latest release, so don't replace it with one the
# plugin can't start.
help=$("$tmp/binary/harnx-review" --help) ||
    fail "running the downloaded harnx-review failed in $tmp. If programs can't run from there," \
        "set TMPDIR to a directory that allows it."
case $help in
    *--mcp-stdio*) ;;
    *)
        fail_to_source "harnx-review $version is too old for this plugin: it has no --mcp-stdio option." \
            "Nothing was installed."
        ;;
esac

# Copy next to each destination first, so that what is moved into place is complete.
mkdir -p -- "$bin_dir" || fail "making $bin_dir failed"
mkdir -p -- "$data_dir" || fail "making $data_dir failed"
bin_path=$(CDPATH='' cd -- "$bin_dir" && pwd) || fail "opening $bin_dir failed"
bin_dir=$bin_path
new_assets=$(mktemp -d "$data_dir/.review-web-assets.XXXXXX") || fail "writing to $data_dir failed"
mkdir "$new_assets/new"
cp -R "$tmp/assets/." "$new_assets/new/" || fail "copying the review page to $data_dir failed"
new_binary=$(mktemp "$bin_dir/.harnx-review.XXXXXX") || fail "writing to $bin_dir failed"
cp "$tmp/binary/harnx-review" "$new_binary" || fail "copying harnx-review to $bin_dir failed"
chmod 755 "$new_binary"

# The binary goes last: once it is on PATH, a run without --upgrade does nothing.
if exists "$assets_dir"; then
    mv -- "$assets_dir" "$new_assets/old" || fail "replacing $assets_dir failed"
fi
mv -- "$new_assets/new" "$assets_dir" || fail "installing the review page to $assets_dir failed"
mv -f -- "$new_binary" "$bin_dir/harnx-review" || fail "installing $bin_dir/harnx-review failed"
new_binary=

printf 'Installed harnx-review %s to %s\n' "$version" "$bin_dir/harnx-review"
printf 'Installed the review page to %s\n' "$assets_dir"

case ":$PATH:" in
    *":$bin_dir:"*)
        found=$(command -v harnx-review || true)
        if [ "$found" != "$bin_dir/harnx-review" ]; then
            printf 'Another harnx-review comes first on PATH: %s\n' "$found"
        fi
        ;;
    *)
        printf '%s is not on PATH. Add it, or the plugin cannot start harnx-review.\n' "$bin_dir"
        ;;
esac
