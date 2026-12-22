#!/bin/sh
# Build the small ffmpeg that ships with wasabi: it only decodes, and only
# what people send each other on WhatsApp, files and video calls. LGPL parts
# only.
# Leaves ffmpeg, ffprobe, their licence and the source in target/ffmpeg.
set -eu
cd "$(dirname "$0")/.."
version=9.0.2
sha256=8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e
out=$PWD/target/ffmpeg
stamp=$(sha256sum packaging/ffmpeg.sh | cut -d' ' -f1)-$(uname -m)
source=ffmpeg-$version.tar.xz
[ "$(cat "$out/stamp" 2>/dev/null)" = "$stamp" ] && exit 0

mkdir -p "$out"
rm -f "$out/stamp"
check() { echo "$sha256  $out/$source" | sha256sum -c --status 2>/dev/null; }
check || curl -fL --retry 3 -o "$out/$source" "https://ffmpeg.org/releases/$source"
check || { echo "$source doesn't match its checksum" >&2; exit 1; }

# Built outside target/, which may be on a drive without Unix permissions.
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
tar -C "$build" --strip-components=1 -xf "$out/$source"
set -- \
    --disable-everything --disable-autodetect --disable-network \
    --disable-doc --disable-debug --disable-ffplay --disable-avdevice \
    --enable-protocol=file,pipe \
    --enable-demuxer=mov,matroska,mp3,aac,wav,flac,ogg,amr,h264 \
    --enable-parser=h264,hevc,h263,mpeg4video,vp8,vp9,aac,amr,mpegaudio,opus,vorbis,flac \
    --enable-decoder=h264,hevc,h263,mpeg4,vp8,vp9 \
    --enable-decoder=aac,mp3float,opus,vorbis,flac,alac,amrnb,amrwb \
    --enable-decoder=pcm_u8,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le \
    --enable-muxer=rawvideo,pcm_f32le --enable-encoder=rawvideo,pcm_f32le \
    --enable-filter=fps,scale,format,transpose,hflip,vflip,rotate,trim,null \
    --enable-filter=aresample,aformat,atempo,atrim,anull
(
    cd "$build"
    ./configure "$@" >/dev/null || { tail -n 20 ffbuild/config.log >&2; exit 1; }
    make -j"$(nproc)" ffmpeg ffprobe >make.log 2>&1 || { tail -n 40 make.log >&2; exit 1; }
)
install -m755 "$build/ffmpeg" "$build/ffprobe" "$out/"
{
    echo "wasabi comes with ffmpeg and ffprobe from FFmpeg $version, unchanged, to play"
    echo "videos, audio and video calls. They are separate programs under the GNU Lesser General"
    echo "Public License, version 2.1 or later, which follows. The source is offered"
    echo "beside wasabi's download as $source, and at"
    echo "https://ffmpeg.org/releases/$source. Built with packaging/ffmpeg.sh:"
    echo "./configure $*"
    echo
    cat "$build/COPYING.LGPLv2.1"
} >"$out/FFmpeg-LICENSE.txt"
echo "$stamp" >"$out/stamp"
