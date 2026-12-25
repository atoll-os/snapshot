#!/usr/bin/python3
# SPDX-FileCopyrightText: 2026 The Atoll authors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Where a recording loses frames on a OnePlus 6T: the camera, the encoder or the queue between them.

Runs on the phone as the user of the session, with the camera app closed and the charger connected:
    python3 record-bench.py            the camera
    python3 record-bench.py --test     a made-up picture that moves instead of the camera. It waits for the encoder instead
                                       of losing frames: only the encoder's time and the queue say something then.

Six runs, less than a minute in all, a hard limit ends it. Only the software encoders x264enc and openh264enc, never the
chip's; no microphone. Stops when the charger is not online. Writes to a folder of its own in /tmp: the videos are deleted
after each run, results.txt stays."""

import argparse
import glob
import os
import sys
import tempfile
import threading
import time

LIMIT = 58
CHARGER = "/sys/class/power_supply/pmi8998-charger/online"
QUEUE = "queue max-size-buffers=200 max-size-bytes=10485760 max-size-time=1000000000"
LONG_QUEUE = "queue max-size-buffers=20 max-size-bytes=0 max-size-time=0"
OPENH264 = "openh264enc bitrate=6220800"
ULTRAFAST = "x264enc tune=zerolatency speed-preset=ultrafast bitrate=9112"
RUNS = [
    # name, height, queue, encoder
    ("camera alone", 1080, QUEUE, None),
    ("openh264, as in 51.0-2+atoll1", 1080, QUEUE, OPENH264),
    ("openh264, 20 frames of queue", 1080, LONG_QUEUE, OPENH264),
    ("openh264 low", 1080, QUEUE, OPENH264 + " complexity=low"),
    ("x264 ultrafast", 1080, QUEUE, ULTRAFAST),
    ("x264 ultrafast 720p", 720, QUEUE, ULTRAFAST.replace("9112", "4050")),
]


def online(path):
    try:
        with open(path) as f:
            return f.read().strip() == "1"
    except OSError:
        return False


def read(path, default=0):
    try:
        with open(path) as f:
            return int(f.read())
    except (OSError, ValueError):
        return default


def busy():
    """CPU time of the whole phone, in seconds: the camera's own work is in another process"""
    with open("/proc/stat") as f:
        v = [int(x) for x in f.readline().split()[1:9]]
    return (sum(v) - v[3] - v[4]) / os.sysconf("SC_CLK_TCK")


def frames(times):
    """Frames per second, gaps and the distances in frames of timestamps in seconds"""
    if len(times) < 2:
        return f"{len(times)} frames", ""
    d = [b - a for a, b in zip(times, times[1:])]
    text = (f"{len(d) / (times[-1] - times[0]):4.1f} fps, {sum(x > .1 for x in d)} gaps > 100 ms, "
            f"{sum(x > .25 for x in d)} > 250 ms, longest {max(d) * 1000:.0f} ms")
    return text, " ".join(str(round(x * 30)) for x in d)


def run(gst, folder, name, height, queue, encoder, args, say):
    width = height * 16 // 9
    if args.test:
        source = "videotestsrc is-live=true pattern=zone-plate kx2=20 ky2=20 kt=1 ! " \
                 f"video/x-raw,format=BGRx,width={width},height={height},framerate=30/1"
    else:
        source = f"pipewiresrc name=camera ! video/x-raw,width={width},height={height}"
    path = os.path.join(folder, "video.mp4")
    end = f"{queue} name=q ! videoconvert ! {encoder} name=encoder ! h264parse ! mp4mux ! filesink location={path}" \
        if encoder else "fakesink name=encoder sync=false"
    pipeline = gst.parse_launch(f"{source} ! identity name=source silent=true ! videoconvert ! "
                                f"video/x-raw,format=(string){{I420,NV12}} ! {end}")
    came, went, start, took = [], [], [], []

    def source_probe(_pad, info):
        came.append(info.get_buffer().pts / gst.SECOND)
        return gst.PadProbeReturn.OK

    # frames leave these encoders in the order they came in; x264enc shifts the timestamps, so they don't match
    def in_probe(_pad, _info):
        start.append(time.monotonic())
        return gst.PadProbeReturn.OK

    def out_probe(_pad, info):
        went.append(info.get_buffer().pts / gst.SECOND)
        took.append((time.monotonic() - start.pop(0)) * 1000)
        return gst.PadProbeReturn.OK

    pipeline.get_by_name("source").get_static_pad("src").add_probe(gst.PadProbeType.BUFFER, source_probe)
    if encoder:
        element = pipeline.get_by_name("encoder")
        element.get_static_pad("sink").add_probe(gst.PadProbeType.BUFFER, in_probe)
        element.get_static_pad("src").add_probe(gst.PadProbeType.BUFFER, out_probe)
    bus = pipeline.get_bus()
    error = None
    pipeline.set_state(gst.State.PLAYING)
    # the camera needs a moment to start: count from the first frame
    until = time.monotonic() + 4
    while not came and time.monotonic() < until and not error:
        message = bus.timed_pop_filtered(50 * gst.MSECOND, gst.MessageType.ERROR)
        error = message and message.parse_error()[0].message
    cpu, own, t = busy(), sum(os.times()[:2]), time.monotonic()
    fill, clock, heat = [], [], 0
    while came and not error and time.monotonic() < t + args.seconds and online(args.charger):
        message = bus.timed_pop_filtered(100 * gst.MSECOND, gst.MessageType.ERROR)
        error = message and message.parse_error()[0].message
        if encoder:
            fill.append(pipeline.get_by_name("q").get_property("current-level-buffers"))
        clock.append([read(f) // 1000 for f in sorted(glob.glob("/sys/devices/system/cpu/cpufreq/policy*/scaling_cur_freq"))])
        heat = max([heat] + [read(f) // 1000 for f in glob.glob("/sys/class/thermal/thermal_zone*/temp")])
    seconds = time.monotonic() - t
    cpu, own = busy() - cpu, sum(os.times()[:2]) - own
    # no wait for the end of the stream: a software encoder needs none, and the file is not kept
    pipeline.set_state(gst.State.NULL)
    if os.path.exists(path):
        os.unlink(path)

    say(f"\n== {name}")
    if error or not came:
        say(f"  failed: {error or 'no frame'}")
        return
    text, distances = frames(came)
    say(f"  camera:  {text}")
    if encoder:
        text, distances = frames(went)
        say(f"  encoder: {text}")
        took.sort()
        if took:
            say(f"  one frame takes the encoder {took[len(took) // 2]:.0f} ms (median), {took[-1]:.0f} ms (longest); "
                f"queue {sum(fill) / len(fill):.1f} on average, {max(fill)} at most")
    if seconds > 0 and clock:
        say(f"  CPU: {own / seconds * 100:.0f} % here, {cpu / seconds * 100:.0f} % in all; "
            f"MHz on average {[sum(c) // len(clock) for c in zip(*clock)]}; hottest {heat} °C")
    say(f"  distances in frames: {distances}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--test", action="store_true", help="a made-up picture instead of the camera")
    parser.add_argument("--seconds", type=float, default=5, help="length of a run, 6 at most")
    parser.add_argument("--charger", default=CHARGER, help=argparse.SUPPRESS)
    args = parser.parse_args()
    args.seconds = min(args.seconds, 6)

    if not online(args.charger):
        sys.exit(f"record-bench.py: the charger is not online ({args.charger}), nothing was started")
    registry = os.path.join(os.environ.get("XDG_CACHE_HOME") or os.path.expanduser("~/.cache"),
                            "gstreamer-1.0", f"registry.{os.uname().machine}.bin")
    if not os.path.exists(registry):
        sys.exit(f"record-bench.py: no {registry}. Making one opens the chip's encoder, which this must not do.")
    # an existing registry as it is: looking for plugins again opens the chip's encoder and writes into the home folder
    os.environ["GST_REGISTRY_UPDATE"] = "no"

    begin = time.monotonic()
    import gi
    gi.require_version("Gst", "1.0")
    from gi.repository import Gst
    Gst.init(None)
    needed = ["x264enc", "openh264enc", "h264parse", "mp4mux", "videotestsrc" if args.test else "pipewiresrc"]
    missing = [name for name in needed if not Gst.ElementFactory.find(name)]
    if missing:
        sys.exit(f"record-bench.py: GStreamer lacks {', '.join(missing)}, nothing was started")

    folder = tempfile.mkdtemp(prefix="record-bench-", dir="/tmp")

    def limit():
        for video in glob.glob(os.path.join(folder, "*.mp4")):
            os.unlink(video)
        os._exit(3)

    guard = threading.Timer(LIMIT - (time.monotonic() - begin), limit)
    guard.daemon = True
    guard.start()
    with open(os.path.join(folder, "results.txt"), "w") as results:
        def say(text):
            print(text, flush=True)
            print(text, file=results, flush=True)
        say(f"{'made-up picture' if args.test else 'camera'}, {args.seconds:.0f} s a run")
        for name, height, queue, encoder in RUNS:
            if not online(args.charger):
                say("\nthe charger went offline, stopped")
                break
            if time.monotonic() - begin + args.seconds + 5 > LIMIT:
                say(f"\n== {name}\n  left out, the minute is over")
                continue
            run(Gst, folder, name, height, queue, encoder, args, say)
        print(f"\n{results.name}")


if __name__ == "__main__":
    main()
