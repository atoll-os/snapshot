# SPDX-FileCopyrightText: 2026 The Atoll authors
# SPDX-License-Identifier: GPL-3.0-or-later
"""An encoder with the name of the one of a phone's chip, for run.sh hardware. Needs gstreamer1.0-python3-plugin-loader
and libpython3-dev.

FAKE_ENCODER says what it does:
  works   encodes, with x264enc. Like the OnePlus 6T's, it gives nothing for frames with a variable rate, and nothing
          of a second recording if it was not closed (NULL) after the first
  silent  passes the app's test, then takes the frames of recordings and gives none
  fails   passes the test, then gives an error in recordings
  breaks  encodes 20 frames of a recording, then gives an error
  hangs   passes the test, then never comes back from a frame: the pipeline can't be stopped
  ends    encodes a recording, then never comes back from its end
  closes  encodes a recording, then never comes back when it is closed
FAKE_DEVICE is its device, /dev/null if not set."""

import os
import threading

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GLib, GObject, Gst  # noqa: E402

Gst.init(None)
BEHAVIOUR = os.environ.get("FAKE_ENCODER", "")


def hang():
    threading.Event().wait()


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
        self.used = self.spent = False
        encoder = Gst.ElementFactory.make("x264enc")
        # subme 7 tells it from the app's x264enc in the finished file
        Gst.util_set_object_arg(encoder, "tune", "zerolatency")
        Gst.util_set_object_arg(encoder, "speed-preset", "ultrafast")
        encoder.set_property("option-string", "subme=7")
        self.add(encoder)
        for name in ("sink", "src"):
            self.add_pad(Gst.GhostPad.new_from_template(name, encoder.get_static_pad(name), self.get_pad_template(name)))
        encoder.get_static_pad("sink").add_probe(Gst.PadProbeType.BUFFER, self.frame)
        encoder.get_static_pad("sink").add_probe(Gst.PadProbeType.EVENT_DOWNSTREAM, self.event)

    def recording(self):
        # the app's test has no parent but its pipeline; a recording is in encodebin
        return "encodebin" in self.get_path_string()

    def do_change_state(self, change):
        if change == Gst.StateChange.NULL_TO_READY:
            self.spent = False
        elif change == Gst.StateChange.READY_TO_PAUSED:
            self.used, self.frames = False, 0
        elif change == Gst.StateChange.PAUSED_TO_READY and self.used:
            self.spent = True
            if self.recording() and BEHAVIOUR == "closes":
                hang()
        return Gst.Bin.do_change_state(self, change)

    def event(self, _pad, info):
        if info.get_event().type == Gst.EventType.EOS and self.recording() and BEHAVIOUR == "ends":
            hang()
        return Gst.PadProbeReturn.OK

    def do_get_property(self, prop):
        return os.environ.get("FAKE_DEVICE", "/dev/null") if prop.name == "device" else None

    def do_set_property(self, prop, value):
        pass

    def frame(self, pad, _info):
        self.frames += 1
        self.used = True
        recording = self.recording()
        if recording and (BEHAVIOUR == "fails" or (BEHAVIOUR == "breaks" and self.frames > 20)):
            error = GLib.Error.new_literal(Gst.StreamError.quark(), "Failed to process frame", Gst.StreamError.ENCODE)
            self.post_message(Gst.Message.new_error(self, error, "fake"))
            return Gst.PadProbeReturn.DROP
        if recording and BEHAVIOUR == "hangs":
            hang()
        rate = pad.get_current_caps().get_structure(0).get_fraction("framerate")
        if (recording and BEHAVIOUR == "silent") or self.spent or not rate[0] or not rate[1]:
            return Gst.PadProbeReturn.DROP
        return Gst.PadProbeReturn.OK


if BEHAVIOUR:
    GObject.type_register(FakeV4l2Encoder)
    __gstelementfactory__ = ("v4l2h264enc", Gst.Rank.NONE, FakeV4l2Encoder)
