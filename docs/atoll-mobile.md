# Camera on a phone

What Atoll changes in GNOME Camera 51 and why. Measured in a Debian sid container at 360x780 and 780x360 logical pixels in
German, with test pictures instead of cameras. The pictures are on the `media` branch. Not yet tested on a phone.

The quality of the picture is not a topic here, that is libcamera's part.

## What gets in the way

| On a phone I want to | Camera 51.0 |
| --- | --- |
| hold it sideways and get an upright photo | the photo lies on its side, the preview too when the screen turns |
| get closer | no zoom, not in the viewfinder and not in a picture |
| see if a picture is sharp | open another app |
| delete a picture | a menu in the upper corner; the file is gone at once |
| send a picture to someone | copy, or open the default app |
| switch to video with the thumb | a switcher at the top |
| save the battery | the camera runs behind the lock screen, and behind the gallery after coming back |
| look through many pictures | every one stays in memory, 151 MB for 25 of 1920x1080 |

There already: self-timer, guidelines, QR codes, switching between cameras, landscape layouts.

## What changes

| Change | With | Second way |
| --- | --- | --- |
| Photos and videos are upright, however the phone is held | iio-sensor-proxy, `image-orientation` | - |
| The preview turns with the screen | Mutter's `DisplayConfig` | - |
| Zoom up to 4x in photos and videos, also during a recording | two fingers | button 1x/2x, Ctrl++, Ctrl+-, Ctrl+0 |
| Zoom up to 8x in pictures | two fingers, double tap | Ctrl and mouse wheel, the same keys |
| Share: email, open with, copy; and delete at the bottom of narrow windows | portals | menu, Delete |
| A volume key is the shutter; it starts and stops a video | `vibeos.Shell`, `TakeVolumeKeys` | button, T |
| Undo a deletion; then the trash | `AdwToast` | - |
| Swipe between photo, video and QR code | GTK, touch only | switcher, P and R |
| The camera is off when nobody can see the viewfinder | `org.gnome.ScreenSaver`, `GtkWindow:suspended` | - |
| Two pictures on each side stay in memory: 27 MB for the same 25 | - | - |
| Messages are above the buttons of narrow windows | libadwaita | - |
| Photos in the camera's largest size, videos in 1080p as before. Off, see below | GSettings key `large-pictures` | - |
| Several lenses at the back are one camera, chosen with the zoom. Only where a device describes them, see below | PipeWire properties | buttons 0.6x, 1x and close-up |

A wide window only gets the zoom button and the larger menu of a picture.

## Decisions

- **Zoom is a crop.** Photos are cropped and not scaled up, so nothing is made up; at 2x a photo has a quarter of the
  pixels. A video can't change its size, so it is scaled back to it. GTK enlarges the preview, not the CPU, which is
  what camerabin's own zoom would do.
- **No tap to focus.** libcamera's software ISP has no autofocus an app could give a place to, and the kernel focuses the
  rear cameras of the 6T by itself. A ring that does nothing would be a lie. The same goes for exposure.
- **Not Priel's media viewer.** `PrielMediaViewer` is a window of its own on top of the app with its own bars, for a
  picture in a chat. The gallery is a page already, has videos, and Priel has no Rust bindings. The zoom is about 300
  lines.
- **A picture that is zoomed in can't be swiped away.** Otherwise moving it would end in the next one by accident.
- **The file stays until the message is gone.** Undo doesn't have to get it back from the trash, and if the app is killed
  in between the picture is still there. Only the last deletion can be undone.
- **The volume keys are the shutter only in front of the viewfinder.** The shell has these keys. The app asks for them
  with `TakeVolumeKeys(s app_id, b take)` on `vibeos.Shell`, and the shell then calls the action `app.volume-key` for
  each press, once however long the key is held. In the gallery, in a dialog and for QR codes the keys change the
  volume, and the shell keeps them behind the lock screen and in calls. The self-timer runs as with the button. A shell
  without that method, such as GNOME's own, changes the volume as before.
- **No share dialog.** GNOME has none. Email and "Open With" are what the portals offer.
- **A recording goes on behind the lock screen**, as before; the camera stops when it ends.
- **Recordings are lighter on the CPU on ARM.** `openh264enc` takes longer than a frame lasts on a phone that also
  processes the camera's picture. `x264enc` as "ultrafast" is faster, but needs 1.5 times the bitrate to look about the
  same, so files are half as large again. The rule goes by the processor's architecture, so an ARM laptop gets it too.
- **The encoder of the phone's chip, when it can be trusted.** `v4l2h264enc` is used on ARM if the user may open its device
  and it has encoded 15 frames in a test of its own, else `x264enc` as before. The app doesn't ask for the phone or the
  kernel: the system closes the device where the encoder is not safe, with the udev rule of `atoll-phone`. **A phone
  whose encoder is not safe and whose system doesn't close it is at risk**, as the test opens it. The switch in the
  preferences shows what is used, and turned off it stays off. WebM is always recorded in software on a phone:
  `v4l2vp8enc` has no such test.
- **16 Mbit/s for 1080p from that encoder, 8 for 720p.** `x264enc` gets 9.1 and 4.1. A minute of 1080p is about 120 MB
  instead of 70. An encoder in hardware usually needs more bits for the same picture; the two are not compared yet. It
  needs a kernel with atoll-os/linux-fajita#32: there it gave 16.8 Mbit/s for 16 and 8.2 for 8, without it 127 for 16.
- **Every recording gets a freshly opened encoder.** `camerabin` leaves it open after a recording, only stopped, and Venus
  then gives no frame of the next one. The app opens it before and closes it after each recording, in a thread, so the
  preview goes on. A tap on the shutter while a recording still ends starts the next one after it, and another camera
  chosen then is used after it.
- **A recording doesn't wait for a broken encoder.** Without a frame after 2.5 s it starts again in software; the first
  seconds are lost, the recording goes on. If the encoder doesn't come back from the end of a recording, the file is
  finished after 3 s with what there is. If nothing can be saved the file is removed and the app says so.
- **An encoder that hangs doesn't take the camera with it.** The app leaves the whole pipeline behind, makes a new one and
  records in software until it is restarted or the switch is turned off and on. What is left behind may end when the
  kernel lets it.
- **Stopped before the first frame**, a recording ends too. In 51.0 the app then waits for its end forever.
- **Photos in the largest size are for each device to turn on.** 51.0 takes them from the video stream, so they have at
  most 1080 lines, 2 of the 20 million pixels of a front camera. With the key `large-pictures` the camera streams its
  largest size for photos and the size as before for videos and QR codes, and is restarted in between. The key is off and
  has no switch in the preferences: it costs power and light (measured below), and depends on the phone. A device turns
  it on with a `.gschema.override`. Not measured on the OnePlus 6T, so it stays off there.
- **The preview is drawn straight from the large frames.** GTK makes a row of smaller copies of a texture that is drawn at
  less than half its size, here of every frame and each time in new memory. `use-scaling-filter` of `gtk4paintablesink`
  avoids it. It is only set with `large-pictures`.
- **Several lenses are one camera, if the device says which is which.** libcamera lists each lens as a camera, all with the
  same name, and doesn't tell their angles. A device describes them with a WirePlumber rule: `atoll.camera.zoom` is `1.0`
  for the main lens and for example `0.6` for a wide one, `atoll.camera.macro` is `true` for one that only sees close.
  Then the button for the cameras only turns between back and front, the app starts with the main lens, and the zoom
  goes on below 1x. Without a main lens described nothing is hidden, so the OnePlus 6T and computers stay as they are.
- **The lens changes when the fingers are off.** That stops the preview for a moment, so while they move the wide lens is
  enlarged past 1x. Only below what the main lens can show it changes at once. During a recording the lens stays, and
  the better one comes after it; the same for a picture that is being taken.
- **No mixing of lenses.** Android's camera apps compute one picture from two lenses while the zoom goes from one to the
  other. That needs both cameras at once and their calibration.
- **In a Flatpak** the lock screen and the turn of the screen are not visible. The permissions for them would also allow
  to unlock and to rearrange the screens, so the manifest doesn't ask for them. The app then does what 51.0 does. It
  doesn't get the volume keys either.

## Recording on the OnePlus 6T, measured

`tests/phone/record-bench.py` on 2026-12-25, five seconds a run with the back camera, without preview and sound:

| | fps | gaps | one frame takes the encoder | queue |
| --- | --- | --- | --- | --- |
| camera alone, 1080p | 29.9 | none | | |
| `openh264enc`, as in 51.0-2+atoll1 | 16.4 | 8 of about 300 ms | 58 ms | 3.9 of 4 frames |
| the same, queue of 20 frames | 20.3 | 6 | | |
| `openh264enc` "low" | 19.0 | 8 | | |
| `x264enc` "ultrafast" | 29.9 | none | | 0.6, at most 2 |
| `x264enc` "ultrafast", 720p | 29.9 | none | | |

"ultrafast" takes 324 % CPU of the whole phone in 1080p, at 73 °C, and 204 % in 720p, at 62 °C. 1080p stays.

**Why a gap is nine frames long and not one.** Read in the source of PipeWire 1.6.12 and libcamera, not tried:

- libcamera's simple pipeline doesn't stop. Without a free buffer it drops the frame and goes on with the next.
- PipeWire's camera gets buffers back only while the graph runs, one each time (`impl_node_process_input()` in
  `stream.c`), and the camera itself starts each run, with a finished frame. When the app holds all buffers there is no
  frame, so no run, and buffers the app has given back wait in a list.
- PipeWire's `main` has a remedy, bf3951eb0daa (2026-09-07): `pipewiresrc` copies a frame before it hands out the last
  buffer. Its message describes the same standstill. 1.6.12 in Debian sid doesn't have it.
- Open: what ends the standstill after nine frames. The camera asks for eight buffers, which may be why.

The recording no longer gets there, so this app needs no patch of PipeWire. Another app that holds on to the frames of
`pipewiresrc` can still run into it until Debian has a release with the remedy.

## Photos in the largest size on the Xiaomi Mi 10T Pro, measured

With the app on Atoll with a mainline kernel, 2026-12-26, in a room with a lamp. The load is that of the whole phone,
800 % are all eight cores:

| | 1080 lines | `large-pictures` |
| --- | --- | --- |
| photo, front camera | 1920x1080, 3 MB | 5120x2880, 23 MB |
| photo, a back camera | | 3840x2400, 17 MB |
| load with the preview, front | 72 % | 105 to 115 % |
| the same with GTK's smaller copies | | 288 % |
| load with the preview in video mode | 74 % | 69 % |
| video | 1920x1080 | 1920x1080 |

- Changing between photo and video stops the preview for 0.5 to 0.9 s.
- **In the dark a large photo is darker and has more noise**, about half as bright: exposure and gain are at their limits,
  and the camera's small mode adds up neighbouring pixels. With enough light the limits are not reached.
- The size is the largest one PipeWire lists, which are common formats only. The sensor of that back camera has 4200x3120
  pixels, so a 4:3 photo with all of them needs a change in libcamera's or PipeWire's list.

## Left out

- **Camera over the lock screen.** The shell would have to show one app without unlocking, and the app a gallery with only
  the pictures of this visit.
- **A name for each of three cameras** that no device describes. The button goes to the next camera, or opens a list from
  three on, as before.

## Known limits

- In a phone held sideways share and delete are in the menu at the top, as in a wide window.
- After Ctrl+G the focus is on nothing, so the first arrow key only sets it (as in 51.0). A picture that is zoomed in
  can't be moved with keys.
- The list of 1,500 pictures takes one to four seconds to load, as in 51.0. The viewfinder doesn't wait for it.
- Videos in the gallery are not freed.
- The viewfinder always zooms to its centre, wherever the fingers are.

## To try on the OnePlus 6T

1. Photo and video in all four positions, back and front camera, with auto-rotation on and off: is the file upright in
   Files and on a computer, is the preview upright, is the front camera not upside down?
2. Twenty photos in a row: does the app stay open? (In the container GL crashes, see `PATCHES.md`.)
3. Zoom to 4x: is the preview smooth, does the photo show what the preview did? Does a video at 2x keep its frame rate?
4. Record ten seconds of something that moves: does it run smoothly? `tests/phone/record-bench.py` says where frames get
   lost. **On a normal kernel the chip's encoder has to stay closed**: `ls -l /dev/video*` has a line without any
   permissions, and the preferences have no switch for it. Without atoll-os/linux-fajita#26 it can stall the storage
   until the phone is switched off hard.
5. Lock the phone with the viewfinder open, then unlock: does the preview come back, and how fast? While it is locked,
   `pw-top` shows no camera and the phone stays cool.
6. The same with the overview, another app in front, and the gallery open.
7. Lock during a recording, unlock, stop: is the video whole?
8. Gallery with real pictures of the camera: is swiping smooth, is a picture there right away, how much memory after 30?
9. Pinch, double tap, move with one finger. Is there an accidental "back" from the edge of the screen?
10. Share by email with Geary, and "Open With": does the app get the picture?
11. Swipe between the modes: is it too easy or too hard to do by accident?
12. Volume up and volume down take a photo, and start and stop a video. Held, it is one photo. During a call, while an
    alarm rings and in the gallery they change the volume. Volume down with power is a screenshot and not a photo.
    After unlocking the phone with the viewfinder open they are the shutter again.
13. Open the gallery, go back and record a video: is it whole? With the test camera it is empty, in 51.0 too.
14. Time from the tap on the icon to the first picture.
15. Only on a test kernel with a repaired encoder: is the switch on by itself, does the log say `v4l2h264enc works`? A
    video of a minute, upright and sideways, with sound and zoom: whole, smooth, about 120 MB, how warm is the
    phone? Does it look at least as good as one with the switch off? How long does the preview take to appear, with the
    encoder's test at the start?
16. On that kernel, three recordings one after the other, the second right after the first: all whole, and the log has no
    `No frame from v4l2h264enc`? Does the preview go on in between? After an encoder that hangs: is the preview back within
    a few seconds, do photos, videos and the other camera work, and is there no empty file?
