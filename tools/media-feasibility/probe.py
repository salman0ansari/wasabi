#!/usr/bin/env python3
"""Standalone M0 synthetic codec probe. No user media or device integration."""

import argparse
import ctypes as c
import json
import os
from pathlib import Path
import re
import statistics
import struct
import tempfile
import time


FRAME_LIMIT = 64
TOTAL_LIMIT = 512 * 1024
FRAME_BYTES = 64 * 48 * 3 // 2
WIDTH, HEIGHT, VIDEO_FRAMES = 64, 48, 12
SAMPLE_RATE, BUFFER_SAMPLES, AUDIO_BUFFERS = 48_000, 960, 12
AUDIO_SAMPLES = BUFFER_SAMPLES * AUDIO_BUFFERS
PIPELINE_SECONDS = 5
P = c.c_void_p
S = c.c_char_p
N = c.c_size_t
U64 = c.c_uint64
I = c.c_int
GST_STATE_NULL, GST_STATE_PLAYING = 1, 4
GST_MESSAGE_ERROR = 1 << 1
SINK = "appsink name=probe_sink sync=false max-buffers=4"
AUDIO_RAW = "audio/x-raw,format=S16LE,rate=48000,channels=1"
VIDEO_RAW = "video/x-raw,format=I420,width=64,height=48,framerate=12/1"
VIDEO_AU = "video/x-h264,stream-format=byte-stream,alignment=au"
COMMON = ("app", "coreelements")
AUDIO = ("audiotestsrc", "opus", "ogg")
VIDEO = ("videotestsrc", "x264", "videoparsersbad", "openh264")


class Unavailable(Exception):
    """A trusted native runtime or required element is not installed."""


class ProbeFailure(Exception):
    """Installed pipeline failed to satisfy its synthetic contract."""


def binding(lib, name, result, *args):
    f = getattr(lib, name)
    f.restype, f.argtypes = result, args
    return f


class Gst:
    def __init__(self, registry):
        for key in ("GST_PLUGIN_SYSTEM_PATH_1_0", "GST_PLUGIN_SYSTEM_PATH",
                    "GST_PLUGIN_PATH_1_0", "GST_PLUGIN_PATH"):
            os.environ[key] = ""
        os.environ["GST_REGISTRY"] = str(registry)
        os.environ["GST_REGISTRY_FORK"] = "no"
        os.environ.pop("GST_DEBUG_DUMP_DOT_DIR", None)
        os.environ.pop("GST_DEBUG_FILE", None)
        try:
            gst = c.CDLL("libgstreamer-1.0.so.0", mode=c.RTLD_GLOBAL)
            app = c.CDLL("libgstapp-1.0.so.0", mode=c.RTLD_GLOBAL)
            glib = c.CDLL("libglib-2.0.so.0")
        except OSError as exc:
            raise Unavailable("GStreamer, GstApp or GLib shared runtime missing") from exc

        self.error_free = binding(glib, "g_error_free", None, P)
        self.free = binding(glib, "g_free", None, P)
        init = binding(gst, "gst_init_check", I, P, P, c.POINTER(P))
        error = P()
        if not init(None, None, c.byref(error)):
            self.clear(error)
            raise Unavailable("GStreamer initialization failed")
        self.version = self.take_str(binding(gst, "gst_version_string", P)())
        self.load_plugin = binding(gst, "gst_plugin_load_file", P, S, c.POINTER(P))
        self.version_of = binding(gst, "gst_plugin_get_version", S, P)
        self.factory = binding(gst, "gst_element_factory_find", P, S)
        self.parse = binding(gst, "gst_parse_launch", P, S, c.POINTER(P))
        self.get = binding(gst, "gst_bin_get_by_name", P, P, S)
        self.state = binding(gst, "gst_element_set_state", I, P, I)
        self.bus = binding(gst, "gst_element_get_bus", P, P)
        self.pop = binding(gst, "gst_bus_pop_filtered", P, P, I)
        self.unref = binding(gst, "gst_object_unref", None, P)
        self.mini_unref = binding(gst, "gst_mini_object_unref", None, P)
        self.get_buffer = binding(gst, "gst_sample_get_buffer", P, P)
        self.get_caps = binding(gst, "gst_sample_get_caps", P, P)
        self.size = binding(gst, "gst_buffer_get_size", N, P)
        self.extract = binding(gst, "gst_buffer_extract", N, P, N, P, N)
        self.allocate = binding(gst, "gst_buffer_new_allocate", P, P, N, P)
        self.fill = binding(gst, "gst_buffer_fill", N, P, N, P, N)
        self.caps_string = binding(gst, "gst_caps_to_string", P, P)
        self.pull = binding(app, "gst_app_sink_try_pull_sample", P, P, U64)
        self.sink_eos = binding(app, "gst_app_sink_is_eos", I, P)
        self.push = binding(app, "gst_app_src_push_buffer", I, P, P)
        self.source_eos = binding(app, "gst_app_src_end_of_stream", I, P)
        self.plugins = {}

    def clear(self, error):
        if error:
            self.error_free(error)

    def take_str(self, ptr):
        if not ptr:
            raise ProbeFailure("GStreamer returned no string")
        try:
            return c.string_at(ptr).decode("utf-8", "replace")
        finally:
            self.free(ptr)

    def load(self, root, plugins, factories):
        for name in plugins:
            if name in self.plugins:
                continue
            path = root / f"libgst{name}.so"
            if not path.is_file():
                raise Unavailable(f"plugin missing: {name}")
            error = P()
            ptr = self.load_plugin(os.fsencode(path), c.byref(error))
            self.clear(error)
            if not ptr:
                raise Unavailable(f"plugin could not load: {name}")
            try:
                self.plugins[name] = self.version_of(ptr).decode("ascii")
            finally:
                self.unref(ptr)
        for name in factories:
            ptr = self.factory(name.encode("ascii"))
            if not ptr:
                raise Unavailable(f"element missing: {name}")
            self.unref(ptr)

    def push_fixture(self, src, chunks):
        if not chunks or len(chunks) > FRAME_LIMIT:
            raise ProbeFailure("fixture input buffer count outside cap")
        if not all(0 < len(part) <= TOTAL_LIMIT for part in chunks):
            raise ProbeFailure("fixture input buffer outside cap")
        if sum(map(len, chunks)) > TOTAL_LIMIT:
            raise ProbeFailure("fixture input total outside cap")
        for part in chunks:
            buf = self.allocate(None, len(part), None)
            if not buf:
                raise ProbeFailure("fixture allocation failed")
            if self.fill(buf, 0, part, len(part)) != len(part):
                self.mini_unref(buf)
                raise ProbeFailure("fixture buffer fill failed")
            # The C GstAppSrc API takes the buffer reference even on error.
            if self.push(src, buf) != 0:
                raise ProbeFailure("fixture appsrc push failed")
        if self.source_eos(src) != 0:
            raise ProbeFailure("fixture appsrc EOS failed")

    def read_sample(self, sample, allowance):
        buf, caps = self.get_buffer(sample), self.get_caps(sample)
        if not buf or not caps:
            raise ProbeFailure("sample missing data or media caps")
        size = self.size(buf)
        if not 0 < size <= allowance:
            raise ProbeFailure("sample size outside remaining byte cap")
        dst = c.create_string_buffer(size)
        if self.extract(buf, 0, dst, size) != size:
            raise ProbeFailure("short sample extraction")
        return self.take_str(self.caps_string(caps)), dst.raw

    def pipeline(self, description, chunks=None):
        # Callers use only literal reviewed graphs; no path/content injection.
        error = P()
        pipe = self.parse(description.encode("ascii"), c.byref(error))
        if error or not pipe:
            self.clear(error)
            if pipe:
                self.unref(pipe)
            raise ProbeFailure("could not parse fixed pipeline")
        src = sink = bus = None
        try:
            sink = self.get(pipe, b"probe_sink")
            bus = self.bus(pipe)
            src = self.get(pipe, b"probe_source") if chunks is not None else None
            if not sink or not bus or chunks is not None and not src:
                raise ProbeFailure("fixture endpoint missing")
            if self.state(pipe, GST_STATE_PLAYING) == 0:
                raise ProbeFailure("failed to start pipeline")
            if src:
                self.push_fixture(src, chunks)
            deadline = time.monotonic() + PIPELINE_SECONDS
            samples = []
            remaining = TOTAL_LIMIT
            while time.monotonic() < deadline:
                if message := self.pop(bus, GST_MESSAGE_ERROR):
                    self.mini_unref(message)
                    raise ProbeFailure("GStreamer pipeline posted an error")
                sample = self.pull(sink, 50_000_000)
                if not sample:
                    if self.sink_eos(sink):
                        if message := self.pop(bus, GST_MESSAGE_ERROR):
                            self.mini_unref(message)
                            raise ProbeFailure("GStreamer pipeline posted an error")
                        if not samples:
                            raise ProbeFailure("EOS without output")
                        return samples
                    continue
                try:
                    if len(samples) == FRAME_LIMIT:
                        raise ProbeFailure("output sample count outside cap")
                    row = self.read_sample(sample, remaining)
                    remaining -= len(row[1])
                    samples.append(row)
                finally:
                    self.mini_unref(sample)
            raise ProbeFailure("pipeline deadline exceeded")
        finally:
            self.state(pipe, GST_STATE_NULL)
            for ptr in (src, sink, bus, pipe):
                if ptr:
                    self.unref(ptr)


def check(condition, why):
    if not condition:
        raise ProbeFailure(why)


def audio_probe(gst, root):
    gst.load(root, AUDIO, ("audiotestsrc", "opusenc", "oggmux", "oggdemux", "opusdec"))
    encoded = gst.pipeline(f"audiotestsrc wave=sine freq=440 samplesperbuffer={BUFFER_SAMPLES} "
                           f"num-buffers={AUDIO_BUFFERS} ! {AUDIO_RAW} ! opusenc frame-size=20 "
                           f"! oggmux ! {SINK}")
    check(all(caps.startswith("audio/ogg") or caps.startswith("application/ogg")
              for caps, _ in encoded), "encoded audio caps are not Ogg")
    blob = b"".join(raw for _, raw in encoded)
    check(blob.startswith(b"OggS") and b"OpusHead" in blob[:256], "missing Ogg/Opus header")
    decoded = gst.pipeline(f"appsrc name=probe_source format=bytes caps=application/ogg "
                           f"! oggdemux ! opusdec ! {AUDIO_RAW} ! {SINK}", (blob,))
    check(all(caps.startswith("audio/x-raw") and "rate=(int)48000" in caps
              and "channels=(int)1" in caps and "format=(string)S16LE" in caps
              for caps, _ in decoded), "unexpected PCM caps")
    pcm = b"".join(raw for _, raw in decoded)
    check(len(pcm) == AUDIO_SAMPLES * 2, "decoded audio sample count differs")
    samples = [x[0] for x in struct.iter_unpack("<h", pcm)]
    peak = max(map(abs, samples))
    zc = sum((a < 0) != (b < 0) for a, b in zip(samples, samples[1:]))
    check(500 < peak <= 32768 and 195 <= zc <= 225, "decoded 440 Hz fixture is silent or wrong")
    return {"caps": "48000 Hz mono S16LE", "decoded_samples": len(samples),
            "encoded_bytes": len(blob), "zero_crossings": zc}


def nal_types(data):
    sep = re.compile(rb"\x00\x00(?:\x00)?\x01")
    chunks = sep.split(data)
    check(len(chunks) > 1 and not chunks[0] and all(chunks[1:]),
          "expected Annex-B start code and nonempty NAL units")
    return [nal[0] & 0x1f for nal in chunks[1:]]


def video_probe(gst, root):
    gst.load(root, VIDEO, ("videotestsrc", "x264enc", "h264parse", "openh264dec"))
    encoded = gst.pipeline(f"videotestsrc pattern=ball num-buffers={VIDEO_FRAMES} ! {VIDEO_RAW} "
                           f"! x264enc byte-stream=true bframes=0 key-int-max={VIDEO_FRAMES} "
                           f"tune=zerolatency speed-preset=ultrafast ! h264parse ! {VIDEO_AU} ! {SINK}")
    check(len(encoded) == VIDEO_FRAMES, "unexpected H.264 access-unit count")
    check(all(caps.startswith("video/x-h264") and "stream-format=(string)byte-stream" in caps
              and "alignment=(string)au" in caps for caps, _ in encoded), "unexpected H.264 caps")
    access_units = tuple(raw for _, raw in encoded)
    types = [nal_types(blob) for blob in access_units]
    check(all(any(nal in (1, 5) for nal in unit) for unit in types), "access unit has no video slice")
    check(set((5, 7, 8)).issubset(types[0]), "initial access unit lacks IDR, SPS or PPS")
    decoded = gst.pipeline("appsrc name=probe_source format=time "
                           'caps="video/x-h264,stream-format=byte-stream,alignment=au,framerate=12/1" '
                           f"! h264parse ! openh264dec ! {VIDEO_RAW} ! {SINK}", access_units)
    check(len(decoded) == VIDEO_FRAMES, "decoded video frame count differs")
    check(all(caps.startswith("video/x-raw") and "format=(string)I420" in caps
              and "width=(int)64" in caps and "height=(int)48" in caps and len(raw) == FRAME_BYTES
              for caps, raw in decoded), "unexpected decoded video caps or frame size")
    luma = [raw[:WIDTH * HEIGHT] for _, raw in decoded]
    check(all(statistics.pstdev(plane) > 5 for plane in luma)
          and len(set(luma)) >= VIDEO_FRAMES // 2, "decoded moving fixture is flat or frozen")
    return {"caps": "64x48 I420, 12/1 fps", "access_units": len(access_units),
            "decoded_frames": len(decoded), "encoded_bytes": sum(map(len, access_units)),
            "distinct_luma_frames": len(set(luma))}


def attempt(gst, root, probe):
    try:
        gst.load(root, COMMON, ("appsrc", "appsink", "capsfilter"))
        return {"result": "available_valid_synthetic", **probe(gst, root)}
    except Unavailable as exc:
        return {"result": "unavailable", "reason": str(exc)}
    except (ProbeFailure, OSError, AttributeError) as exc:
        return {"result": "failed", "reason": str(exc)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--plugin-dir", required=True, type=Path,
                        help="trusted installed GStreamer plugin directory; not media input")
    args = parser.parse_args()
    root = args.plugin_dir.resolve()
    report = {"classification": "M0 fixture infrastructure, not AV-01 or product parity",
              "inputs": "GStreamer synthetic sources only"}
    # One disposable registry; no outputs, installed metadata or user media.
    with tempfile.TemporaryDirectory(prefix="wasabi-media-fixture-") as here:
        try:
            gst = Gst(Path(here) / "registry.bin")
            report["runtime"] = gst.version
            report["ogg_opus"] = attempt(gst, root, audio_probe)
            report["h264_annex_b"] = attempt(gst, root, video_probe)
            report["plugins"] = gst.plugins
        except Unavailable as exc:
            result = {"result": "unavailable", "reason": str(exc)}
            report["ogg_opus"] = report["h264_annex_b"] = result
        except (ProbeFailure, OSError, AttributeError) as exc:
            result = {"result": "failed", "reason": str(exc)}
            report["ogg_opus"] = report["h264_annex_b"] = result
    print(json.dumps(report, sort_keys=True))
    results = (report["ogg_opus"]["result"], report["h264_annex_b"]["result"])
    return 1 if "failed" in results else 2 if "unavailable" in results else 0


if __name__ == "__main__":
    raise SystemExit(main())
