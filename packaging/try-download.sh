#!/bin/sh
# Install what was just built in target/dist with site/install, as someone who
# has nothing, into a temporary folder. Proves the download and the installer
# fit each other.
set -eu
cd "$(dirname "$0")/.."
root=$PWD
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)

work=$(mktemp -d)
server=
trap 'if [ -n "$server" ]; then kill "$server" 2>/dev/null || true; fi; rm -rf "${work:?}"' EXIT
release=$work/site/download/v$version
mkdir -p "$release" "$work/the home" "$work/the apps"
cp target/dist/wasabi-"$version"-*.tar.gz "$release/"
if command -v sha256sum >/dev/null; then
    (cd "$release" && sha256sum wasabi-* >SHA256SUMS)
else
    (cd "$release" && shasum -a 256 wasabi-* >SHA256SUMS)
fi

port=8137
python3 -I -m http.server "$port" --bind 127.0.0.1 --directory "$work/site" >/dev/null 2>&1 &
server=$!
url=http://127.0.0.1:$port
# It can take a while to start on macOS.
curl -sf -o /dev/null --retry 60 --retry-delay 1 --retry-connrefused "$url/"

install_it() {
    env -u PREFIX -u XDG_DATA_HOME -u WASABI_DATA HOME="$work/the home" WASABI_APPS="$work/the apps" \
        WASABI_DOWNLOADS="$url/download" sh "$root/site/install" "$@"
}
install_it --version "$version"
case $(uname -s) in
Linux)
    bin=$work/the\ home/.local
    "$bin/lib/wasabi/ffmpeg" -version | head -n1
    "$bin/lib/wasabi/ffprobe" -version | head -n1
    [ -x "$bin/bin/wasabi" ]
    ;;
Darwin)
    app=$work/the\ apps/wasabi.app
    codesign --verify --deep --strict --verbose=2 "$app"
    "$app/Contents/Resources/ffmpeg" -version | head -n1
    "$app/Contents/Resources/ffprobe" -version | head -n1
    [ -x "$app/Contents/MacOS/wasabi" ]
    ;;
esac
install_it --uninstall
