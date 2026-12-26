# Atoll's patches to GNOME Camera

`atoll-51` is upstream's [snapshot](https://gitlab.gnome.org/GNOME/snapshot) tag `51.0` (the version in Debian sid) plus
the commits below, rebased onto every upstream tag. Every commit is written so that it could go upstream; offering one
there is done by hand, not by an agent.

| Commit | From | State |
| --- | --- | --- |
| aperture: Make V4L2 hardware recordings usable | upstream `main`, f56e6231 | drop with the next release |
| aperture: Scale the recording bitrate with the frame size | upstream `main`, 6a81ba8 | drop with the next release |
| aperture: Rotate captures to match the device orientation | upstream !475, ea6a8e04, not merged | drop when it is |
| viewfinder: Turn the preview with the screen | Atoll | carried, belongs to !475 |
| camera: Zoom with two fingers, a button or keys | Atoll | carried |
| gallery: Free pictures that are far away | Atoll | carried |
| gallery: Zoom into pictures | Atoll | carried, upstream issues #200 and #201 |
| gallery: Undo the deletion of a picture | Atoll | carried |
| gallery: Share and delete at the bottom | Atoll | carried |
| window: Run the camera only while it is visible | Atoll | carried, fixes two bugs of upstream's |
| camera: Swipe between the modes | Atoll | carried |
| window: Take pictures with the volume keys | Atoll | carried, needs shell-atoll or VibeOS's shell |
| window: Buttons and menus for a finger | Atoll | carried, until Priel has it (atoll-os/priel#50) |
| aperture: Record with a lighter encoder on ARM | Atoll | carried |
| aperture: Use the encoder of the phone's chip | Atoll | carried |
| aperture: Zoom while recording without ending the video | Atoll | carried, belongs to the zoom |
| aperture: Take pictures in the camera's largest size | Atoll | carried, off unless a device turns it on |
| camera: One back camera with several lenses | Atoll | carried, only where a device describes its lenses |
| Update German translation | Atoll | carried |
| tests: Use the app with fingers | Atoll | stays here |
| docs: Describe Atoll's changes | Atoll | stays here |

What they change and why is in [docs/atoll-mobile.md](docs/atoll-mobile.md). There are no new crates; `ashpd` is built
with its features `email` and `open_uri`.

## Only together with the udev rule of atoll-phone

The app uses the H.264 encoder of a phone's chip as soon as the user may open its device, and tries it at its start. On a
kernel where Venus is not safe that can stall the storage until the phone is switched off hard. The app can't tell; the
rule in `atoll-phone` closes the device there. So don't ship this app to a phone without that rule, and not before the
rule covers every phone with this encoder, not only the OnePlus 6T: the OnePlus 6 and others with an SDM845 have it too.
A kernel on which the rule leaves the device open also needs atoll-os/linux-fajita#32, or recordings get far too large.

## Tests

`cargo test --workspace` covers the calculations: the turn of the screen, the crop, how far a picture moves, which ones
stay in memory, the order of the modes.

`tests/phone/run.sh` uses the installed app with virtual fingers at 360x780, with two cameras in a PipeWire of its own
and mocks of the lock screen, the sensor, the screen, the volume keys and the portals. It needs `mutter`, `gjs`,
`gir1.2-gtk-4.0`, `gstreamer1.0-plugins-ugly`, `pipewire`, `wireplumber`, `ffmpeg`, `python3-gi` and the GStreamer
plugins. The made-up encoder is written in Python and needs `gstreamer1.0-python3-plugin-loader` and `libpython3-dev`:
the loader looks for `libpython3.x.so`, which only the latter has.
`APP=/usr/bin/snapshot tests/phone/run.sh` runs the same with Debian's app, which has to fail.

The tests draw with Cairo (`GSK_RENDERER=cairo`): with software GL in a container both the unchanged and this app crash
when they take a picture.

`tests/phone/record-bench.py` measures on the phone itself where a recording loses frames. `cargo test` checks the choice
of the encoder only with `x264enc`, `openh264enc` and `camerabin` installed, and says so if it skips it.

## Upstream, to file by hand

- A recording that is stopped before its first frame never ends, and the shutter stays busy. `wrappercamerabinsrc` gives
  up the recording without telling `camerabin` (GStreamer, gst-plugins-bad 1.28, and GNOME/snapshot 51.0).
- `camerabin` keeps the encoder open between recordings, only set to READY. Venus then gives no frame of the next one,
  which is a fault below the app, but it also keeps the device from everyone else (GStreamer, gst-plugins-bad 1.28).
- Opening the gallery during a recording leaves a video without an end, which no player opens (GNOME/snapshot, 51.0).
- Coming back to the window while the gallery is open starts the camera (GNOME/snapshot, 51.0).
- A video recorded after the camera was stopped and started again, for example by a visit to the gallery, is empty.
  Seen with 51.0, with this app, and with `camerabin` and `pipewiresrc` alone; not with `videotestsrc`. So far only with
  the test camera of `tests/phone` (PipeWire or GStreamer, after a check with a real camera).
- "Open with" of `GtkFileLauncher:always-ask` opens the default app without asking outside of a sandbox (GNOME/gtk).
