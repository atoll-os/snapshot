#!/usr/bin/python3
# SPDX-FileCopyrightText: 2026 The Atoll authors
# SPDX-License-Identifier: GPL-3.0-or-later
"""camera.py NAME LOCATION PATTERN [WxH] [ROTATION]: a PipeWire camera node (Video/Source), fed by videotestsrc,
that looks like a libcamera one to camera apps. LENS=wide:atoll.camera.zoom=0.6 names one of several lenses and gives
it a property. Runs until killed. Says "stalled" when it gives no more frames."""
import os, sys, time, gi
gi.require_version('Gst', '1.0')
from gi.repository import Gst, GLib
Gst.init(None)
name, location, pattern = sys.argv[1:4]
w, h = (sys.argv[4] if len(sys.argv) > 4 else '1280x720').split('x')
text = f'textoverlay text="{name}" font-desc="Sans 40" ! timeoverlay font-desc="Sans 30" ! '
p = Gst.parse_launch(
    f'videotestsrc is-live=true pattern={pattern} ! video/x-raw,format=BGRx,width={w},height={h},framerate={os.environ.get("CAMERA_RATE", "15/1")} ! {text}'
    f'pipewiresink name=s mode=provide sync=false')
lens, _, described = os.environ.get('LENS', '').partition(':')
node = 'test-' + (lens or location)
props = Gst.Structure.new_empty('props')
for k, v in {'media.class': 'Video/Source', 'media.role': 'Camera', 'node.name': node, 'node.nick': node,
             'node.description': name, 'api.libcamera.location': location, 'device.api': 'libcamera',
             **dict([described.split('=')] if described else [])}.items():
    props.set_value(k, v)
p.get_by_name('s').set_property('stream-properties', props)
p.set_state(Gst.State.PLAYING)
bus = p.get_bus(); bus.add_signal_watch()
bus.connect('message::error', lambda b, m: print('error', m.parse_error(), flush=True))
# pipewiresink sometimes runs out of buffers for good when a reader leaves abruptly, also without any camera app
last = [time.monotonic()]
def frame(*_):
    last[0] = time.monotonic()
    return Gst.PadProbeReturn.OK
def check():
    if time.monotonic() - last[0] > 4:
        print('stalled', flush=True)
        return False
    return True
p.get_by_name('s').get_static_pad('sink').add_probe(Gst.PadProbeType.BUFFER, frame)
GLib.timeout_add(500, check)
GLib.MainLoop().run()
