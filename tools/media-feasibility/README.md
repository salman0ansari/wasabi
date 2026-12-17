# Wasabi M0 · Headless codec fixture

This standalone probe runs two bounded, synthetic GStreamer round trips. It does not link the Wasabi app, start the SDK, connect to a server, open an OS media device or produce a fixture file.

- **Ogg Opus:** a generated 440 Hz mono tone enters the encoder; the actual Ogg bytes are handed through `appsrc` to the decoder. The probe verifies Ogg/Opus headers, output caps, 11,520 samples and expected signal energy/frequency.
- **Annex-B H.264:** a moving synthetic pattern enters x264; 12 complete access units are handed through `appsrc` to OpenH264. The probe verifies caps, current access-unit framing, initial IDR/SPS/PPS, picture dimensions, complete I420 frames and motion.

The graphs use only these explicit local GStreamer plug-ins. No input media, file source or sink, `decodebin`, hardware acceleration, microphone/camera/audio output, displays, device or network element is selectable. A disposable local GStreamer registry prevents user registry/plugin discovery from changing the selected graph. Each graph has a five-second application deadline, 64-buffer and 512-KiB payload limits at the probe boundary. Use an outer process timeout to catch a stalled native plugin during teardown.

## Run

Prerequisites: Linux Python 3, existing GStreamer 1.x, GLib and GstApp shared runtime, and the installed plug-ins `coreelements`, `app`, `audiotestsrc`, `opus`, `ogg`, `videotestsrc`, `x264`, `videoparsersbad`, and `openh264`. Pass a trusted system/package plugin directory, not an untrusted download. No Rust, Python GI, GStreamer CLI, or compiler development package is needed. For example on x86-64 Debian:

```sh
timeout --kill-after=2s 25s python3 -B tools/media-feasibility/probe.py \
  --plugin-dir /usr/lib/x86_64-linux-gnu/gstreamer-1.0
```

Each codec reports `available_valid_synthetic`, `unavailable`, or `failed`; codecs are evaluated independently. The exit code is respectively 0 for both valid, 2 for any unavailable without failure, and 1 for any failed check. A machine with audio plug-ins but no video plug-in still gets the audio result. JSON reports format, exact runtime and loaded plug-in versions; encoded sizes are observations, not portable goldens.

**Evidence boundary:** this exercises host codec plumbing only. It is not an AV-01, CALL, or FILE acceptance pass, SDK interoperability, actual capture/playback, screen sharing, or proof that a package can ship these codecs. It does not unlock uploads, incoming-call decline, or group event creation.
