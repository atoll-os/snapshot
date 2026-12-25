#!/usr/bin/python3
# SPDX-FileCopyrightText: 2026 The Atoll authors
# SPDX-License-Identifier: GPL-3.0-or-later
"""camera.py NAME LOCATION PATTERN [WxH] [ROTATION]: a PipeWire camera node (Video/Source), fed by videotestsrc,
that looks like a libcamera one to camera apps. Runs until killed."""
import os, sys, gi
gi.require_version('Gst', '1.0')
from gi.repository import Gst, GLib
Gst.init(None)
name, location, pattern = sys.argv[1:4]
w, h = (sys.argv[4] if len(sys.argv) > 4 else '1280x720').split('x')
text = f'textoverlay text="{name}" font-desc="Sans 40" ! timeoverlay font-desc="Sans 30" ! '
p = Gst.parse_launch(
    f'videotestsrc is-live=true pattern={pattern} ! video/x-raw,format=BGRx,width={w},height={h},framerate={os.environ.get("CAMERA_RATE", "15/1")} ! {text}'
    f'pipewiresink name=s mode=provide sync=false')
props = Gst.Structure.new_empty('props')
for k, v in {'media.class': 'Video/Source', 'media.role': 'Camera', 'node.name': 'test-' + location, 'node.nick': 'test-' + location,
             'node.description': name, 'api.libcamera.location': location, 'device.api': 'libcamera'}.items():
    props.set_value(k, v)
p.get_by_name('s').set_property('stream-properties', props)
p.set_state(Gst.State.PLAYING)
bus = p.get_bus(); bus.add_signal_watch()
bus.connect('message::error', lambda b, m: print('error', m.parse_error(), flush=True))
GLib.MainLoop().run()
