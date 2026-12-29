#!/bin/sh
# Build the small ffmpeg that ships with wasabi: it decodes what people send
# each other on WhatsApp, files and video calls, reads the camera and screen, and encodes
# with the system's own H.264 encoder where there is one (macOS and Windows).
# LGPL parts only. Runs on Linux, macOS and Windows (an MSYS2 MinGW shell).
# Leaves ffmpeg, ffprobe, their licence and the source in target/ffmpeg.
set -eu
cd "$(dirname "$0")/.."
version=9.0.2
sha256=8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e
# The oldest macOS wasabi runs on.
MACOSX_DEPLOYMENT_TARGET=13.0
export MACOSX_DEPLOYMENT_TARGET
out=$PWD/target/ffmpeg
system=$(uname -s)
source=ffmpeg-$version.tar.xz

# macOS has `shasum` where others have `sha256sum`.
sha256() {
    if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

exe=
case $system in
Linux) ;;
Darwin) ;;
MINGW*) exe=.exe ;;
*) echo "Don't know how to build ffmpeg on $system" >&2; exit 1 ;;
esac

stamp=$(sha256 packaging/ffmpeg.sh | cut -d' ' -f1)-$system-$(uname -m)
[ "$(cat "$out/stamp" 2>/dev/null)" = "$stamp" ] && exit 0

mkdir -p "$out"
rm -f "$out/stamp"
check() { [ -f "$out/$source" ] && [ "$(sha256 "$out/$source" | cut -d' ' -f1)" = "$sha256" ]; }
check || curl -fL --retry 3 -o "$out/$source" "https://ffmpeg.org/releases/$source"
check || { echo "$source doesn't match its checksum" >&2; exit 1; }

# Built outside target/, which may be on a drive without Unix permissions.
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
tar -C "$build" --strip-components=1 -xf "$out/$source"
set -- \
    --disable-everything --disable-autodetect --disable-network \
    --disable-doc --disable-debug --disable-ffplay \
    --enable-protocol=file,pipe,fd \
    --enable-bsf=extract_extradata \
    --enable-demuxer=mov,matroska,mp3,aac,wav,flac,ogg,amr,h264,rawvideo \
    --enable-parser=h264,hevc,h263,mpeg4video,vp8,vp9,aac,amr,mpegaudio,opus,vorbis,flac,mjpeg \
    --enable-decoder=h264,hevc,h263,mpeg4,vp8,vp9,mjpeg,rawvideo,wrapped_avframe \
    --enable-decoder=aac,mp3float,opus,vorbis,flac,alac,amrnb,amrwb \
    --enable-decoder=pcm_u8,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le \
    --enable-muxer=rawvideo,pcm_f32le,flv --enable-encoder=rawvideo,pcm_f32le \
    --enable-filter=fps,scale,crop,pad,format,transpose,hflip,vflip,rotate,trim,null \
    --enable-filter=aresample,aformat,atempo,atrim,anull \
    --enable-filter=color,testsrc2
# The camera, and the system's H.264 encoder. `lavfi` gives the made-up
# pictures an encoder is tried with.
case $system in
Linux)
    set -- "$@" --enable-indev=v4l2,lavfi
    ;;
Darwin)
    set -- "$@" --enable-pthreads --enable-avfoundation --enable-videotoolbox \
        --enable-indev=avfoundation,lavfi --enable-encoder=h264_videotoolbox
    ;;
MINGW*)
    # Linked whole, so no DLLs have to come with it.
    set -- "$@" --enable-w32threads --enable-mediafoundation --enable-d3d11va \
        --enable-indev=dshow,gdigrab,lavfi --enable-encoder=h264_mf --extra-ldflags=-static
    ;;
esac
(
    cd "$build"
    ./configure "$@" >/dev/null || { tail -n 20 ffbuild/config.log >&2; exit 1; }
    make -j"$(getconf _NPROCESSORS_ONLN)" "ffmpeg$exe" "ffprobe$exe" >make.log 2>&1 ||
        { tail -n 40 make.log >&2; exit 1; }
)
cp "$build/ffmpeg$exe" "$build/ffprobe$exe" "$out/"
chmod 755 "$out/ffmpeg$exe" "$out/ffprobe$exe"
{
    echo "wasabi comes with ffmpeg and ffprobe from FFmpeg $version, unchanged, to play"
    echo "videos and audio and for video calls. They are separate programs under the GNU"
    echo "Lesser General Public License, version 2.1 or later, which follows. The source is"
    echo "offered beside wasabi's download as $source, and at"
    echo "https://ffmpeg.org/releases/$source. Built with packaging/ffmpeg.sh:"
    echo "./configure $*"
    echo
    cat "$build/COPYING.LGPLv2.1"
} >"$out/FFmpeg-LICENSE.txt"
echo "$stamp" >"$out/stamp"
