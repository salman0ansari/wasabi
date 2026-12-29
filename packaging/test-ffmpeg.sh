#!/bin/sh
# Try the ffmpeg in target/ffmpeg the way wasabi uses it for the camera: a made
# up picture in, raw frames out, and those encoded with the system's H.264
# encoder where ours has one. No camera is opened.
set -eu
cd "$(dirname "$0")/.."
ffmpeg=$PWD/target/ffmpeg/ffmpeg
# wasabi hands a file over as `fd:` on Windows and macOS. Inputs are listed
# first, up to "Output:".
"$ffmpeg" -hide_banner -protocols | tr -d '\r' | sed -n '/^Input:/,/^Output:/p' | grep -x ' *fd' >/dev/null ||
    { echo "the fd protocol wasn't built" >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT

"$ffmpeg" -hide_banner -devices
# The flv writer adds it by itself when an encoder gives no parameter sets up
# front, as Windows' may.
"$ffmpeg" -hide_banner -bsfs | grep extract_extradata || { echo "extract_extradata wasn't built" >&2; exit 1; }
"$ffmpeg" -hide_banner -loglevel error -nostdin -f lavfi -i testsrc2=size=640x480:rate=30 -frames:v 30 \
    -an -vf scale=640:360:force_original_aspect_ratio=increase,crop=640:360 -pix_fmt rgba -f rawvideo \
    "$work/frames"
[ "$(($(wc -c <"$work/frames")))" = $((30 * 640 * 360 * 4)) ] || { echo "wrong frames" >&2; exit 1; }
# A screen is sent whole, with bars at its sides.
"$ffmpeg" -hide_banner -loglevel error -nostdin -f lavfi -i testsrc2=size=1920x1200:rate=20 -frames:v 5 \
    -an -vf "scale=1280:720:force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2" \
    -pix_fmt rgba -f rawvideo "$work/screen"
[ "$(($(wc -c <"$work/screen")))" = $((5 * 1280 * 720 * 4)) ] || { echo "wrong screen frames" >&2; exit 1; }
case $(uname -s) in
MINGW*) "$ffmpeg" -hide_banner -devices | grep gdigrab >/dev/null || { echo "gdigrab wasn't built" >&2; exit 1; } ;;
esac

case $(uname -s) in
Darwin) encoder=h264_videotoolbox ;;
MINGW*) encoder=h264_mf ;;
*) echo "Frames are right. Ours has no H.264 encoder on Linux."; exit 0 ;;
esac
"$ffmpeg" -hide_banner -encoders | grep "$encoder" >/dev/null || { echo "$encoder wasn't built" >&2; exit 1; }
# Whether it encodes depends on the machine; a virtual one may not.
encode() {
    "$ffmpeg" -hide_banner -loglevel error -nostdin -f rawvideo -pixel_format rgba -video_size 640x360 \
        -framerate 20 -i "$work/frames" -vf format=nv12 -c:v "$encoder" "$@" -b:v 600k -g 40 -bf 0 \
        -f flv -y "$work/out.flv" && [ -s "$work/out.flv" ]
}
if encode; then
    echo "$encoder encodes here."
elif [ "$encoder" = h264_videotoolbox ] && encode -allow_sw 1; then
    echo "::warning::$encoder encodes here only with -allow_sw 1: there is no hardware encoder"
else
    echo "::warning::$encoder is built in but did not encode on this machine"
fi
