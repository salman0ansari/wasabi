#!/bin/sh
# Try site/install against made-up releases served on this computer. Only a
# temporary folder is written to.
#   sh packaging/test-install.sh [shell to run the installer with]
# The shell is left unquoted (it may be two words), and the made-up `uname` is
# written with its $1 as it is.
# shellcheck disable=SC2086,SC2016
set -eu
cd "$(dirname "$0")/.."
root=$PWD
run_with=${1:-sh}
# Without it, "nothing was installed" would be true for the wrong reason.
$run_with -c : || { echo "can't run $run_with" >&2; exit 1; }

work=$(mktemp -d)
server=
trap 'if [ -n "$server" ]; then kill "$server" 2>/dev/null || true; fi; rm -rf "${work:?}"' EXIT

case $(uname -s) in
Linux) os=linux ;;
Darwin) os=macos ;;
*) echo "site/install is for Linux and macOS" >&2; exit 1 ;;
esac
case $(uname -m) in
x86_64 | amd64) arch=x86_64 ;;
*) arch=aarch64 ;;
esac

site=$work/site
mkdir -p "$site/api" "$site/download" "$work/tmp"

sums() {
    if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

# A release of version $1 whose program says $1. $2 is the C library it asks for.
release() {
    dir=$site/download/v$1
    stage=$work/stage-$1
    rm -rf "${work:?}/stage-$1" "${work:?}/site/download/v$1"
    mkdir -p "$dir" "$stage"
    if [ "$os" = linux ]; then
        top=wasabi-$1-$arch-linux
        mkdir -p "$stage/$top/bin" "$stage/$top/lib/wasabi" "$stage/$top/share/applications" \
            "$stage/$top/share/icons/hicolor/scalable/apps" "$stage/$top/share/icons/hicolor/128x128/apps"
        printf '#!/bin/sh\necho %s\n' "$1" >"$stage/$top/bin/wasabi"
        for f in ffmpeg ffprobe; do echo "$f" >"$stage/$top/lib/wasabi/$f"; done
        cp packaging/install.sh "$stage/$top/install.sh"
        cp packaging/install.sh "$stage/$top/lib/wasabi/uninstall.sh"
        cp packaging/wasabi.desktop "$stage/$top/share/applications/"
        cp assets/icon.svg "$stage/$top/share/icons/hicolor/scalable/apps/wasabi.svg"
        cp assets/icon.png "$stage/$top/share/icons/hicolor/128x128/apps/wasabi.png"
        echo "${2:-2.0}" >"$stage/$top/GLIBC"
        chmod 755 "$stage/$top/bin/wasabi"
    else
        top=wasabi.app
        mkdir -p "$stage/$top/Contents/MacOS"
        sed "s/@VERSION@/$1/g" packaging/Info.plist >"$stage/$top/Contents/Info.plist"
        printf '#!/bin/sh\necho %s\n' "$1" >"$stage/$top/Contents/MacOS/wasabi"
        chmod 755 "$stage/$top/Contents/MacOS/wasabi"
    fi
    file=wasabi-$1-$arch-$os.tar.gz
    tar -C "$stage" -czf "$dir/$file" "$top"
    (cd "$dir" && sums "$file" >SHA256SUMS)
}

# What GitHub would answer: the full release $1 (or none), then all of them.
publish() {
    rm -f "${site:?}/api/latest" "${site:?}/api/index.html"
    if [ -n "$1" ]; then
        printf '{\n  "tag_name": "v%s",\n  "body": "\\"tag_name\\": \\"v6.6.6\\""\n}\n' "$1" >"$site/api/latest"
    fi
    shift
    {
        printf '['
        for v in "$@"; do printf '{"tag_name":"v%s","prerelease":true},' "$v"; done
        printf '{}]\n'
    } >"$site/api/index.html"
}

cat >"$work/serve.py" <<'PY'
import functools, http.server, sys
class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args): pass
httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Quiet, directory=sys.argv[1]))
with open(sys.argv[2], "w") as port:
    port.write(str(httpd.server_port))
httpd.serve_forever()
PY
python=$(command -v python3 || command -v python)
"$python" -I "$work/serve.py" "$site" "$work/port" &
server=$!
n=0
# Python looks up this computer's name as it starts, which takes macOS a while.
while [ ! -s "$work/port" ]; do
    n=$((n + 1))
    [ $n -lt 600 ] || { echo "the test server didn't start" >&2; exit 1; }
    sleep 0.1
done
url=http://127.0.0.1:$(cat "$work/port")

failures=0
fail() {
    echo "FAIL: $*"
    sed 's/^/    | /' "$work/out"
    failures=$((failures + 1))
}
ok() { echo "ok: $*"; }

# A fresh, made-up person, with spaces in the path.
new_home() {
    rm -rf "${work:?}/the home" "${work:?}/the apps"
    mkdir -p "$work/the home"
}

# The installer's surroundings: nothing of the real person's.
isolated() {
    env -u PREFIX -u XDG_DATA_HOME -u WASABI_DATA \
        HOME="$work/the home" TMPDIR="$work/tmp" \
        WASABI_APPS="$work/the apps" \
        WASABI_API="${api:-$url/api}" WASABI_DOWNLOADS="$url/download" \
        "$@"
}

# Run the installer as `curl | sh` would, keeping what it says. $run_with is
# left unquoted, as it may be two words ("busybox sh").
installer() {
    status=0
    isolated $run_with -s -- "$@" <"$root/site/install" >"$work/out" 2>&1 || status=$?
}

# The version of what is installed, or nothing.
installed() {
    if [ "$os" = linux ]; then
        p="$work/the home/.local/bin/wasabi"
    else
        p="$work/the apps/wasabi.app/Contents/MacOS/wasabi"
    fi
    if [ -x "$p" ]; then "$p"; fi
}

# expect <what> <ok|no> <version installed after> [words in the output]
expect() {
    what=$1
    good=yes
    if [ "$2" = ok ]; then [ "$status" = 0 ] || good=no; else [ "$status" != 0 ] || good=no; fi
    [ "$(installed)" = "$3" ] || good=no
    if [ -n "${4:-}" ]; then grep -F -- "$4" "$work/out" >/dev/null || good=no; fi
    [ -z "$(ls -A "$work/tmp")" ] || { good=no; echo "temporary files were left behind" >>"$work/out"; }
    if [ $good = yes ]; then ok "$what"; else fail "$what (status $status, installed '$(installed)')"; fi
}

release 1.0.0
publish 1.0.0 1.0.0
new_home
installer
expect "fresh install" ok 1.0.0 "is installed"
steps=$(sed -n 's/^\[\([1-5]\)\/5\].*/\1/p' "$work/out" | tr -d '\n')
[ "$steps" = 12345 ] || fail "install steps out of order"
if grep -q "$(printf '\r')" "$work/out"; then fail "download meter in redirected output"; fi
if [ "$os" = linux ]; then
    [ -x "$work/the home/.local/lib/wasabi/ffmpeg" ] || fail "ffmpeg wasn't installed"
    grep "Exec=\"$work/the home/.local/bin/wasabi\"" "$work/the home/.local/share/applications/wasabi.desktop" >/dev/null ||
        fail "the menu entry doesn't point at the program"
fi

release 1.1.0
publish 1.1.0 1.1.0 1.0.0
installer
expect "update by running again" ok 1.1.0

installer --version 1.0.0
expect "a chosen version" ok 1.0.0
installer --version v1.1.0
expect "a chosen version with a v" ok 1.1.0

release 2.0.0-rc.1
publish 1.1.0 2.0.0-rc.1 1.1.0
installer
expect "an early version isn't taken by itself" ok 1.1.0
installer --pre
expect "an early version when asked" ok 2.0.0-rc.1

new_home
publish "" 2.0.0-rc.1
installer
expect "an early version when there is no other" ok 2.0.0-rc.1

new_home
publish "" 0.2.0-alpha.3
installer
expect "releases without downloads count as none" no "" "No release of wasabi is out yet"
publish ""
installer
expect "no release at all" no "" "No release of wasabi is out yet"

publish 1.1.0 1.1.0
installer --version 9.9.9
expect "a version that isn't there" no "" "can't be checked"

file=wasabi-1.1.0-$arch-$os.tar.gz
echo tampered >>"$site/download/v1.1.0/$file"
installer
expect "a changed download is refused" no "" "doesn't match its checksum"
if grep -Fq '[4/5]' "$work/out"; then fail "unpacking reported after checksum failure"; fi
rm "${site:?}/download/v1.1.0/$file"
installer
expect "a missing download is refused" no "" "is missing"
release 1.1.0
echo "0000  something-else.tar.gz" >"$site/download/v1.1.0/SHA256SUMS"
installer
expect "a download without a checksum is refused" no "" "no download for this system"
rm "${site:?}/download/v1.1.0/SHA256SUMS"
installer
expect "a release without checksums is refused" no "" "can't be checked"
release 1.1.0

# Cut off anywhere, the script must do nothing: every byte near the end, where
# the call is, and places all through the rest.
size=$(($(wc -c <"$root/site/install")))
cut=1
tried=0
status=0
while [ "$cut" -lt $((size - 1)) ]; do
    head -c "$cut" "$root/site/install" | isolated $run_with >"$work/out" 2>&1 || true
    if [ -n "$(installed)" ] || grep Downloading "$work/out" >/dev/null; then
        status=$cut
        break
    fi
    tried=$((tried + 1))
    if [ "$cut" -lt $((size - 40)) ]; then
        cut=$((cut + 211))
        [ "$cut" -lt $((size - 40)) ] || cut=$((size - 40))
    else
        cut=$((cut + 1))
    fi
done
expect "cut off at $tried places, it does nothing" ok ""

# A system we don't make: a made-up `uname` says so. BusyBox's shell runs its
# own whatever the PATH says, so there it can't be made up.
new_home
mkdir -p "$work/fake"
printf '#!/bin/sh\ncase $1 in -s) echo FreeBSD ;; *) echo x86_64 ;; esac\n' >"$work/fake/uname"
chmod 755 "$work/fake/uname"
usual_path=$PATH
PATH="$work/fake:$usual_path"
if [ "$($run_with -c 'uname -s')" = FreeBSD ]; then
    installer
    expect "an unsupported system" no "" "Linux and macOS"
    printf '#!/bin/sh\ncase $1 in -s) echo Linux ;; *) echo riscv64 ;; esac\n' >"$work/fake/uname"
    installer
    expect "an unsupported processor" no "" "isn't made for this processor"
else
    echo "skipped: unsupported systems, as $run_with has its own uname"
fi
PATH=$usual_path

if [ "$os" = linux ]; then
    release 3.0.0 99.0
    installer --version 3.0.0
    expect "a C library that is too old" no "" "needs glibc 99.0"
fi

api=http://example.com/api
installer
expect "plain http is refused" no "" "Only https"
api=http://localhost:80@example.com
installer
expect "an address dressed up as this computer is refused" no "" "Only https"
api=

installer --help
expect "help" ok "" "--uninstall"
installer --nonsense
expect "an unknown option" no "" "Unknown option"

publish 1.1.0 1.1.0
new_home
installer
if [ "$os" = linux ]; then
    chats="$work/the home/.local/share/wasabi"
else
    chats="$work/the home/Library/Application Support/wasabi"
fi
mkdir -p "$chats"
echo chat >"$chats/keep"
installer --uninstall
expect "uninstall" ok "" "Your chats are kept, in $chats"
[ -f "$chats/keep" ] || fail "uninstall removed the chats"
installer --uninstall
expect "uninstall twice" ok "" "isn't installed"

if [ "$os" = macos ]; then
    mkdir -p "$work/the apps/wasabi.app/Contents"
    echo "some other app" >"$work/the apps/wasabi.app/Contents/Info.plist"
    installer
    expect "another app called wasabi is left alone" no "" "some other app"
    installer --uninstall
    [ -f "$work/the apps/wasabi.app/Contents/Info.plist" ] || fail "removed another app"
fi

[ $failures = 0 ] || { echo "$failures failed" >&2; exit 1; }
echo "All passed with $run_with."
