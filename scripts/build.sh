#!/bin/sh
set -eu

CDPATH='' cd -P "$(dirname "$0")/.."

log() {
    printf '%s\n' "herdr-lens: $*" >&2
}

build_from_source() {
    if ! command -v cargo >/dev/null 2>&1; then
        log "Cargo is required to build from source. Install Rust and Cargo (https://rustup.rs/) and rerun the installation."
        exit 1
    fi
    # The manifest's pane commands expect the executable in this checkout.
    exec cargo build --release --locked --target-dir target
}

download() {
    if command -v curl >/dev/null 2>&1; then
        curl --fail --silent --show-error --location --retry 2 \
            --connect-timeout 10 --max-time 90 --output "$2" "$1"
    elif command -v wget >/dev/null 2>&1; then
        wget -q --timeout=15 --tries=2 -O "$2" "$1"
    else
        log "Downloading a prebuilt binary requires curl or wget."
        return 1
    fi
}

verify_archive() {
    expected=$(awk -v name="$2" '
        NF == 2 && ($2 == name || $2 == "*" name) {
            if (length($1) != 64 || $1 ~ /[^0-9a-fA-F]/) exit 1
            hash = tolower($1)
            matches++
        }
        END {
            if (matches != 1) exit 1
            print hash
        }
    ' "$1") || return 1
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum < "$3") || return 1
    elif command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 < "$3") || return 1
    else
        log "Verifying a prebuilt binary requires sha256sum or shasum."
        return 1
    fi
    [ "${actual%% *}" = "$expected" ]
}

install_prebuilt() (
    case "$(uname -s)/$(uname -m)" in
        Darwin/arm64) target=aarch64-apple-darwin ;;
        Darwin/x86_64) target=x86_64-apple-darwin ;;
        Linux/x86_64) target=x86_64-unknown-linux-musl ;;
        Linux/aarch64|Linux/arm64) target=aarch64-unknown-linux-musl ;;
        *)
            log "No prebuilt binary is available for this platform."
            return 1 ;;
    esac
    version=$(awk -F '"' '
        /^[[:space:]]*\[/ { exit }
        /^[[:space:]]*version[[:space:]]*=/ { print $2; exit }
    ' herdr-plugin.toml) || return 1
    case "$version" in
        ''|*[!0-9A-Za-z.+-]*)
            log "Could not read the release version from herdr-plugin.toml."
            return 1 ;;
    esac

    # Stage beside the final executable so a successful install replaces it atomically.
    mkdir -p target/release || return 1
    tmp=$(mktemp -d target/release/.herdr-lens.XXXXXX) || return 1
    trap 'rm -rf "$tmp"' 0
    trap 'exit 1' HUP INT TERM

    tag="v$version"
    archive="herdr-lens-$tag-$target.tar.gz"
    base="https://github.com/tokisakiyuu/herdr-lens/releases/download/$tag"
    log "Downloading $archive."
    if ! download "$base/$archive" "$tmp/$archive" ||
        ! download "$base/SHA256SUMS.txt" "$tmp/SHA256SUMS.txt"; then
        log "Could not download the release archive or its checksums."
        return 1
    fi
    if ! verify_archive "$tmp/SHA256SUMS.txt" "$archive" "$tmp/$archive"; then
        log "SHA-256 verification failed for $archive."
        return 1
    fi
    # Extract only the executable to stdout, away from any paths in the archive.
    if ! tar -xzOf "$tmp/$archive" herdr-lens > "$tmp/herdr-lens" ||
        ! test -s "$tmp/herdr-lens" ||
        ! chmod 755 "$tmp/herdr-lens" ||
        test -d target/release/herdr-lens ||
        ! mv -f "$tmp/herdr-lens" target/release/herdr-lens; then
        log "Could not install the verified release archive."
        return 1
    fi
    log "Installed the verified binary at target/release/herdr-lens."
)

if [ "${HERDR_LENS_BUILD_FROM_SOURCE:-}" = 1 ]; then
    log "Source build requested via HERDR_LENS_BUILD_FROM_SOURCE."
else
    if install_prebuilt; then
        exit 0
    fi
    log "Falling back to a local Cargo build."
fi
build_from_source
