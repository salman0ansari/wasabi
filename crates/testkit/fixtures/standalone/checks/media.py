"""Synthetic GStreamer codec checks. No hardware capture, portals or WhatsApp account."""
import math
import shutil
import struct
import subprocess
import tempfile
import unittest
from pathlib import Path


def launch(folder, pipeline):
    run = subprocess.run(["gst-launch-1.0", "-q", *pipeline.split()], cwd=folder,
                         timeout=30, capture_output=True, text=True)
    if run.returncode or "CRITICAL" in run.stderr:
        raise RuntimeError(f"{pipeline}\n{run.stdout}\n{run.stderr}")


class CodecChecks(unittest.TestCase):
    def test_voice_note(self):
        with tempfile.TemporaryDirectory() as folder:
            launch(folder, "audiotestsrc num-buffers=50 samplesperbuffer=960 wave=sine freq=440 "
                           "! audio/x-raw,format=S16LE,rate=48000,channels=1 "
                           "! opusenc ! oggmux ! filesink location=tone.ogg")
            launch(folder, "filesrc location=tone.ogg ! oggdemux ! opusdec "
                           "! audioconvert ! audio/x-raw,format=S16LE,channels=1,rate=48000 "
                           "! filesink location=decoded.pcm")
            data = Path(folder, "decoded.pcm").read_bytes()
            self.assertEqual(len(data), 96000)
            samples = struct.unpack("<48000h", data)
            rms = math.sqrt(sum(v*v for v in samples) / len(samples))
            self.assertGreater(rms, 1000)
            upwards = sum(a <= 0 < b for a, b in zip(samples, samples[1:]))
            self.assertAlmostEqual(upwards, 440, delta=5)

    def test_h264_annex_b(self):
        with tempfile.TemporaryDirectory() as folder:
            launch(folder, "videotestsrc num-buffers=12 pattern=ball "
                           "! video/x-raw,width=160,height=120,format=I420,framerate=12/1 "
                           "! x264enc tune=zerolatency speed-preset=ultrafast "
                           "! video/x-h264,stream-format=byte-stream,alignment=au "
                           "! filesink location=clip.h264")
            encoded = Path(folder, "clip.h264").read_bytes()
            self.assertTrue(encoded.startswith((b"\x00\x00\x00\x01", b"\x00\x00\x01")))
            has_openh264 = subprocess.run(["gst-inspect-1.0", "openh264dec"],
                capture_output=True, timeout=10).returncode == 0
            decoder = "openh264dec" if has_openh264 else "avdec_h264"
            launch(folder, f"filesrc location=clip.h264 ! h264parse ! {decoder} "
                           "! video/x-raw,format=I420 ! filesink location=decoded.yuv")
            data = Path(folder, "decoded.yuv").read_bytes()
            stride = 160 * 120 * 3 // 2
            self.assertEqual(len(data), 12 * stride)
            frames = {data[i:i+stride] for i in range(0, len(data), stride)}
            self.assertGreater(len(frames), 6, "video appears frozen")


if __name__ == "__main__":
    for tool in ("gst-launch-1.0", "gst-inspect-1.0"):
        if not shutil.which(tool):
            raise SystemExit(f"Missing required tool {tool}")
    unittest.main(verbosity=2)
