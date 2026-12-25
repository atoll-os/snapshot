# SPDX-FileCopyrightText: 2026 The Atoll authors
# SPDX-License-Identifier: GPL-3.0-or-later
"""An encoder with the name of the one of a phone's chip, for run.sh hardware. Needs gstreamer1.0-python3-plugin-loader.

FAKE_ENCODER says what it does:
  works   encodes, with x264enc; like the OnePlus 6T's, it gives nothing for frames with a variable rate
  silent  passes the app's test, then takes the frames of recordings and gives none
  hangs   passes the test, then never comes back from a frame: the pipeline can't be stopped
  fails   passes the test, then gives an error in recordings
FAKE_DEVICE is its device, /dev/null if not set."""

import os
import time

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GLib, GObject, Gst  # noqa: E402

Gst.init(None)
BEHAVIOUR = os.environ.get("FAKE_ENCODER", "")


def template(name, direction, caps):
    return Gst.PadTemplate.new(name, direction, Gst.PadPresence.ALWAYS, Gst.Caps.from_string(caps))


class FakeV4l2Encoder(Gst.Bin):
    __gstmetadata__ = ("Fake V4L2 encoder", "Codec/Encoder/Video/Hardware", "x264enc with the habits of a chip's encoder",
                       "The Atoll authors")
    __gsttemplates__ = (template("sink", Gst.PadDirection.SINK, "video/x-raw,format=NV12"),
                        template("src", Gst.PadDirection.SRC, "video/x-h264,stream-format=byte-stream,alignment=au"))
    __gproperties__ = {
        "device": (str, "Device", "Device", None, GObject.ParamFlags.READABLE),
        "extra-controls": (Gst.Structure, "Controls", "Controls", GObject.ParamFlags.READWRITE),
    }

    def __init__(self):
        super().__init__()
        self.frames = 0
        encoder = Gst.ElementFactory.make("x264enc")
        # subme 7 tells it from the app's x264enc in the finished file
        Gst.util_set_object_arg(encoder, "tune", "zerolatency")
        Gst.util_set_object_arg(encoder, "speed-preset", "ultrafast")
        encoder.set_property("option-string", "subme=7")
        self.add(encoder)
        for name in ("sink", "src"):
            self.add_pad(Gst.GhostPad.new_from_template(name, encoder.get_static_pad(name), self.get_pad_template(name)))
        encoder.get_static_pad("sink").add_probe(Gst.PadProbeType.BUFFER, self.frame)

    def do_get_property(self, prop):
        return os.environ.get("FAKE_DEVICE", "/dev/null") if prop.name == "device" else None

    def do_set_property(self, prop, value):
        pass

    def frame(self, pad, _info):
        self.frames += 1
        # the app's test has no parent but its pipeline; a recording is in encodebin
        recording = "encodebin" in self.get_path_string()
        if recording and BEHAVIOUR == "fails":
            error = GLib.Error.new_literal(Gst.StreamError.quark(), "Failed to process frame", Gst.StreamError.ENCODE)
            self.post_message(Gst.Message.new_error(self, error, "fake"))
            return Gst.PadProbeReturn.DROP
        if recording and BEHAVIOUR == "hangs":
            while True:
                time.sleep(1)
        rate = pad.get_current_caps().get_structure(0).get_fraction("framerate")
        if (recording and BEHAVIOUR == "silent") or not rate[0] or not rate[1]:
            return Gst.PadProbeReturn.DROP
        return Gst.PadProbeReturn.OK


if BEHAVIOUR:
    GObject.type_register(FakeV4l2Encoder)
    __gstelementfactory__ = ("v4l2h264enc", Gst.Rank.NONE, FakeV4l2Encoder)
