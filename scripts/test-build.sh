#!/bin/sh
set -eu

root=$(CDPATH='' cd -P "$(dirname "$0")/.." && pwd)
test_dir=$(mktemp -d)
trap 'rm -rf "$test_dir"' 0
trap 'exit 1' HUP INT TERM

checkout="$test_dir/checkout"
tools="$test_dir/tools"
release="$test_dir/release"
mkdir -p "$checkout/scripts" "$tools" "$release"
cp "$root/scripts/build.sh" "$checkout/scripts/"
# Use a distinct fixture version to catch hardcoded release URLs.
printf 'id = "herdr-lens"\nversion = "2.3.4"\n' > "$checkout/herdr-plugin.toml"

export MOCK_STATE="$test_dir" MOCK_RELEASE="$release"
for tool in awk chmod cp dirname gzip mkdir mktemp mv rm tar; do
    if command -v "$tool" >/dev/null 2>&1; then
        ln -s "$(command -v "$tool")" "$tools/$tool"
    fi
done
if command -v sha256sum >/dev/null 2>&1; then
    ln -s "$(command -v sha256sum)" "$tools/sha256sum"
    hash() { sha256sum "$@"; }
else
    ln -s "$(command -v shasum)" "$tools/shasum"
    hash() { shasum -a 256 "$@"; }
fi

cat > "$tools/uname" <<'MOCK'
#!/bin/sh
case "$1" in
    -s) printf '%s\n' "$MOCK_SYSTEM" ;;
    -m) printf '%s\n' "$MOCK_MACHINE" ;;
    *) exit 2 ;;
esac
MOCK
cat > "$tools/cargo" <<'MOCK'
#!/bin/sh
printf '%s\n' "$*" > "$MOCK_STATE/cargo.log"
MOCK
cat > "$tools/curl" <<'MOCK'
#!/bin/sh
set -eu
destination=
url=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --output|-O) destination=$2; shift ;;
        https://*) url=$1 ;;
    esac
    shift
done
prefix=https://github.com/tokisakiyuu/herdr-lens/releases/download/v2.3.4/
case "$url" in
    "$prefix"*) asset=${url#"$prefix"} ;;
    *) exit 2 ;;
esac
printf '%s %s\n' "${0##*/}" "$asset" >> "$MOCK_STATE/download.log"
[ "${MOCK_FAIL_DOWNLOAD:-}" != 1 ] || exit 22
cp "$MOCK_RELEASE/$asset" "$destination"
MOCK
cp "$tools/curl" "$tools/wget"
chmod +x "$tools/uname" "$tools/cargo" "$tools/curl" "$tools/wget"

printf '#!/bin/sh\nprintf "prebuilt fixture\\n"\n' > "$test_dir/herdr-lens"
for target in aarch64-apple-darwin x86_64-apple-darwin \
    x86_64-unknown-linux-musl aarch64-unknown-linux-musl; do
    tar -czf "$release/herdr-lens-v2.3.4-$target.tar.gz" -C "$test_dir" herdr-lens
done
(cd "$release" && hash ./*.tar.gz | sed 's|  \./|  |') > "$release/SHA256SUMS.txt"

run_installer() {
    rm -rf "$checkout/target"
    : > "$test_dir/download.log"
    rm -f "$test_dir/cargo.log"
    PATH="$tools" MOCK_SYSTEM="$1" MOCK_MACHINE="$2" HERDR_LENS_BUILD_FROM_SOURCE="$3" \
        MOCK_FAIL_DOWNLOAD="${4:-0}" /bin/sh "$checkout/scripts/build.sh" > "$test_dir/build.log" 2>&1
}

expect_prebuilt() {
    run_installer "$1" "$2" 0
    grep -Fx "${4:-curl} herdr-lens-v2.3.4-$3.tar.gz" "$test_dir/download.log" >/dev/null
    grep -Fx "${4:-curl} SHA256SUMS.txt" "$test_dir/download.log" >/dev/null
    test ! -f "$test_dir/cargo.log"
    test "$("$checkout/target/release/herdr-lens")" = "prebuilt fixture"
}

expect_cargo() {
    grep -Fx 'build --release --locked --target-dir target' "$test_dir/cargo.log" >/dev/null
    test ! -f "$checkout/target/release/herdr-lens"
}

expect_prebuilt Darwin arm64 aarch64-apple-darwin
expect_prebuilt Darwin x86_64 x86_64-apple-darwin
expect_prebuilt Linux x86_64 x86_64-unknown-linux-musl
expect_prebuilt Linux aarch64 aarch64-unknown-linux-musl
expect_prebuilt Linux arm64 aarch64-unknown-linux-musl
mv "$tools/curl" "$test_dir/curl"
expect_prebuilt Linux x86_64 x86_64-unknown-linux-musl wget
mv "$test_dir/curl" "$tools/curl"

run_installer Linux x86_64 1
expect_cargo
test ! -s "$test_dir/download.log"

run_installer Linux riscv64 0
expect_cargo
test ! -s "$test_dir/download.log"

run_installer Linux x86_64 0 1
expect_cargo
grep -F 'Could not download' "$test_dir/build.log" >/dev/null

# An otherwise valid executable must never be installed with a bad checksum.
printf '%064d  herdr-lens-v2.3.4-x86_64-unknown-linux-musl.tar.gz\n' 0 > "$release/SHA256SUMS.txt"
run_installer Linux x86_64 0
expect_cargo
grep -F 'SHA-256 verification failed' "$test_dir/build.log" >/dev/null

rm "$tools/cargo"
if run_installer Linux riscv64 0; then
    echo "Expected installation to fail without Cargo" >&2
    exit 1
fi
grep -F 'Install Rust and Cargo' "$test_dir/build.log" >/dev/null

printf '%s\n' "Installer tests passed."
