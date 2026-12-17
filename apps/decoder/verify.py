#!/usr/bin/env python3
"""Run only generated synthetic PNG fixtures against a trusted local decoder."""
import argparse
import json
from pathlib import Path
import re
import struct
import subprocess
import time
import zlib

PNG = b"\x89PNG\r\n\x1a\n"
CHILD_ENV = {"LANG": "C", "LC_ALL": "C"}
MAX_INPUT = 4 * 1024 * 1024


def chunk(kind, body, bad_crc=False):
    checksum = zlib.crc32(kind + body) ^ int(bad_crc)
    return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", checksum)


def png(width, height, compressed, channels=4, middle=b"", bad_crc=False):
    header = struct.pack(">IIBBBBB", width, height, 8, {3: 2, 4: 6}[channels], 0, 0, 0)
    return (PNG + chunk(b"IHDR", header) + middle
            + chunk(b"IDAT", compressed, bad_crc) + chunk(b"IEND", b""))


def request(data):
    return b"WDP1" + struct.pack(">I", len(data)) + data


def run(exe, framed):
    return subprocess.run([exe], input=framed, capture_output=True,
                          close_fds=True, env=CHILD_ENV, timeout=3, check=False)


def exact(exe, fixture, width, height, expected):
    result = run(exe, request(fixture))
    assert result.returncode == 0 and not result.stderr, result.returncode
    header = b"WDR1" + struct.pack(">III", width, height, len(expected))
    assert result.stdout == header + expected


def refusals(exe, fixtures):
    for name, framed, code in fixtures:
        result = run(exe, framed)
        assert (result.returncode, result.stdout, result.stderr) == (code, b"", b""), (
            name, result.returncode, len(result.stdout), len(result.stderr))
    return [name for name, _, _ in fixtures]


def actual_limits(exe):
    # Hold the synthetic child on empty stdin, observe kernel state, then prove
    # supervisor-owned elapsed deadline kills even when the CPU limit cannot.
    child = subprocess.Popen([exe], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE, close_fds=True, env=CHILD_ENV)
    expected = {"Max cpu time": 2, "Max address space": 96 * 1024 * 1024,
                "Max core file size": 0, "Max open files": 3, "Max file size": 0}
    try:
        deadline = time.monotonic() + 1
        found = {}
        no_new_privs = False
        while time.monotonic() < deadline:
            limits = Path(f"/proc/{child.pid}/limits").read_text()
            status = Path(f"/proc/{child.pid}/status").read_text()
            found = {}
            for name in expected:
                match = re.search(rf"^{name}\s+(\d+)\s+(\d+)\s", limits, re.MULTILINE)
                if match:
                    found[name] = tuple(map(int, match.groups()))
            no_new_privs = bool(re.search(r"^NoNewPrivs:\s+1\s*$", status, re.MULTILINE))
            if no_new_privs and all(found.get(k) == (v, v) for k, v in expected.items()):
                break
            time.sleep(.01)
        assert all(found.get(k) == (v, v) for k, v in expected.items()), found
        assert no_new_privs
        try:
            child.wait(timeout=.12)
        except subprocess.TimeoutExpired:
            pass
        else:
            raise AssertionError("stalled stdin child exited before the wall deadline")
        child.kill()
        out, err = child.communicate(timeout=1)
        assert not out and not err and child.returncode < 0
        return {"limits": expected, "no_new_privileges": True, "stalled_child_killed": True}
    finally:
        if child.poll() is None:
            child.kill()
            child.communicate(timeout=1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("decoder", help="trusted installed/testing decoder executable")
    exe = str(Path(parser.parse_args().decoder).resolve(strict=True))
    rgba = bytes((1, 2, 3, 4, 10, 20, 30, 40, 200, 22, 33, 0, 100, 255, 1, 255))
    raw = b"\0" + rgba[:8] + b"\0" + rgba[8:]
    compressed = zlib.compress(raw)
    valid = png(2, 2, compressed)
    exact(exe, valid, 2, 2, rgba)
    rgb = bytes((1, 2, 3, 254, 16, 22))
    exact(exe, png(2, 1, zlib.compress(b"\0" + rgb), channels=3),
          2, 1, rgb[:3] + b"\xff" + rgb[3:] + b"\xff")
    row = bytes((3, 99, 250, 19)) * 1024
    exact(exe, png(1024, 1024, zlib.compress((b"\0" + row) * 1024)),
          1024, 1024, row * 1024)
    damaged_adler = compressed[:-1] + bytes((compressed[-1] ^ 1,))
    failures = refusals(exe, [
        ("bad frame magic", b"FAIL" + struct.pack(">I", len(valid)) + valid, 2),
        ("declared length beyond cap", b"WDP1" + struct.pack(">I", MAX_INPUT + 1), 3),
        ("truncated pipe request", request(valid)[:-1], 2),
        ("bytes after the framed request", request(valid) + b"x", 2),
        ("truncated PNG IEND", request(valid[:-1]), 2),
        ("bytes after PNG IEND", request(valid + b"x"), 2),
        ("wrong PNG CRC", request(png(2, 2, compressed, bad_crc=True)), 2),
        ("wrong zlib Adler32", request(png(2, 2, damaged_adler)), 2),
        ("extra compressed bytes", request(png(2, 2, compressed + b"x")), 2),
        ("incomplete compressed raster", request(png(2, 2, compressed[:-1])), 2),
        ("excess raster bytes", request(png(2, 2, zlib.compress(raw + b"x"))), 2),
        ("oversized width", request(png(1025, 2, compressed)), 3),
        ("ancillary metadata", request(png(2, 2, compressed, middle=chunk(b"tEXt", b"k\0v"))), 2),
        ("animation metadata", request(png(2, 2, compressed,
                                    middle=chunk(b"acTL", struct.pack(">II", 1, 0)))), 2),
    ])
    print(json.dumps({"exact_outputs": ["RGBA8 2x2", "RGB8 2x1 -> RGBA8", "RGBA8 1024x1024"],
                      "rejected_without_stdout": failures,
                      "process": actual_limits(exe),
                      "qualification": "synthetic process/codec only, not a production sandbox"}, sort_keys=True))


if __name__ == "__main__":
    main()
