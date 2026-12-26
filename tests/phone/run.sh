#!/bin/bash
# SPDX-FileCopyrightText: 2026 The Atoll authors
# SPDX-License-Identifier: GPL-3.0-or-later
# run.sh [TEST...]: uses the installed app with fingers in a window of 360x780. APP=... tests another one.
# Each test has a session of its own and takes about 15 seconds.
HERE=$(cd "$(dirname "$0")" && pwd); ALL="zoom zooming lenses pinch film gallery memory delete share stream recording swipe rotation volume finger hardware silent short fails breaks hangs ends closes closed quick"
if [ -z "$INSIDE" ]; then
 r=0; for t in ${@:-$ALL}; do
  unset CAMERA_RATE LENSES; case "$t" in lenses|pinch|film) export LENSES=1;; esac; [ "$t" = quick ] && export CAMERA_RATE=1/2 # a frame every two seconds
  # again only if it was the test camera that crashed or stalled by itself, which says nothing about the app
  for i in 1 2 3; do echo "# $t"; INSIDE=1 "$HERE"/session.sh 360x780 "$HERE"/run.sh "$t"; e=$?; [ $e = 77 ] || break; done
  [ $e = 0 ] || r=1
 done; exit $r
fi

S=org.gnome.Snapshot SHUTTER="180 736" GALLERY="102 736" SWITCH="258 736" CONTROL=0xffe3 SUPER=0xffeb FAILED=0
LOG=$XDG_RUNTIME_DIR/app.log MOCK=$XDG_RUNTIME_DIR/mock.json CALLS=$XDG_RUNTIME_DIR/calls.log
drive() { gjs -m "$HERE"/drive.js "$@"; }
mock() { echo "$1" > "$MOCK"; sleep .5; }
is() { [ "$2" = "$3" ] && echo "ok   $1" || { echo "FAIL $1: $2, expected $3"; FAILED=1; }; }
start() {
 gsettings set $S is-maximized true; gsettings set $S enable-audio-recording false
 gsettings set $S last-camera-id "Built-in Back Camera"
 gsettings set org.gnome.desktop.wm.preferences button-layout 'appmenu:close'
 # Mutter has a touchscreen and focus only after there was input
 drive tap 5 5 key 0xffe1 wait 60000 & sleep .8
 mock "${1:-{\}}"
 export DBUS_SESSION_BUS_ADDRESS_APP=$(dbus-daemon --session --fork --print-address)
 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS_APP python3 "$HERE"/mocks.py "$MOCK" >"$CALLS" 2>&1 & sleep .5
 DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS_APP DBUS_SYSTEM_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS_APP \
  RUST_LOG=snapshot=debug,aperture=debug ${APP:-snapshot} >"$LOG" 2>&1 & PID=$!
 for i in $(seq 60); do grep -q 'camerabin state to Playing' "$LOG" && break; sleep .1; done; sleep 2.5
}
# pictures N: invented ones. The odd ones are red, the others blue, all are wide
pictures() { for i in $(seq "$1"); do c=blue; [ $((i % 2)) = 1 ] && c=red
 ffmpeg -v error -f lavfi -i color=$c:s=1600x1200:d=0.1 -frames:v 1 "$HOME/Pictures/Camera/$i.jpg"; sleep .02; done; }
# at X Y: the colour there
at() { drive shot "$XDG_RUNTIME_DIR/shot.png"; ffmpeg -v error -i "$XDG_RUNTIME_DIR/shot.png" -vf "crop=1:1:$1:$2,format=rgb24" -f rawvideo - |
 od -An -tu1 | awk '{print (($1>150&&$3<100) ? "red" : ($3>150&&$1<100) ? "blue" : ($1+$2+$3<150) ? "black" : "other")}'; }
camera() { pw-dump | python3 -c 'import json,sys
print("on" if any("Stream/Input/Video" == (o.get("info",{}).get("props") or {}).get("media.class") and "Snapshot" in str(o["info"]["props"]) and o["info"]["state"] == "running" for o in json.load(sys.stdin)) else "off")'; }
size() { ffprobe -v error -show_entries stream=width,height -of csv=p=0:s=x "$@" 2>&1; }
files() { ls "$HOME/$1" 2>/dev/null | tr '\n' ' '; }

zoom() {
 start; drive tap $SHUTTER wait 900; is "whole picture" "$(size "$HOME"/Pictures/Camera/*)" 1280x720; rm "$HOME"/Pictures/Camera/*
 drive pinch 180 390 40 80 300 wait 300 tap $SHUTTER wait 900; is "pinched to 2x" "$(size "$HOME"/Pictures/Camera/*)" 640x360; rm "$HOME"/Pictures/Camera/*
 drive tap 180 656 wait 200 tap $SHUTTER wait 900; is "back with the button" "$(size "$HOME"/Pictures/Camera/*)" 1280x720; rm "$HOME"/Pictures/Camera/*
 drive key2 $CONTROL 0x2b key2 $CONTROL 0x2b wait 200 tap $SHUTTER wait 900; is "Ctrl and + twice" "$(size "$HOME"/Pictures/Camera/*)" 820x464
}
# zooming while recording, by amounts that leave no exact 16:9
zooming() {
 start; drive key 0x72 wait 1500 tap $SHUTTER wait 1500 pinch 180 390 40 67 300 pinch 180 390 40 53 300 pinch 180 390 60 41 300 wait 500 tap $SHUTTER wait 2500
 is "one video" "$(size "$HOME"/Videos/Camera/* | paste -sd' ')" 1280x720; is "without an error" "$(grep -c "Bus Error" "$LOG")" 0
}
# with a main lens (1280x720), a wide one of 0.6x (960x540) and one for close-ups (640x480). A test camera mostly has no
# more frames when the app comes back to it, so then only the choice of the lens is looked at
photo() { drive tap $SHUTTER wait 900; size "$HOME"/Pictures/Camera/*; rm "$HOME"/Pictures/Camera/*; }
lens() { grep -o "Changing to the lens [a-z-]*" "$LOG" | tail -1 | cut -d- -f2; }
lenses() {
 local wide="120 656" main="180 656" macro="240 656"
 start; is "starts with the main lens" "$(photo)" 1280x720
 drive tap $main wait 300; is "2x of the main lens" "$(photo)" 640x360
 drive tap $wide wait 1500; is "the wide lens" "$(photo)" 960x540
 drive tap $macro wait 1500; is "the lens for close-ups" "$(photo)" 640x480
 drive tap $macro wait 500; is "back from it" "$(lens)" back
 drive tap $wide wait 500; is "wide again" "$(lens)" wide
 drive tap $main wait 500; is "and main again" "$(lens)" back
 drive tap $wide wait 500 tap $SWITCH wait 1500; is "one tap to the front camera" "$(photo) $(gsettings get $S last-camera-id)" "1280x720 'Built-in Front Camera'"
 drive tap $SWITCH wait 500; is "and one back" "$(gsettings get $S last-camera-id)" "'Built-in Back Camera'"
}
pinch() {
 start; drive tap $SHUTTER pinch 180 390 80 40 300 wait 2500; is "a picture, and pinched meanwhile" "$(size "$HOME"/Pictures/Camera/*)" 1280x720
 rm "$HOME"/Pictures/Camera/*; is "the wide lens after it" "$(photo)" 960x540
 drive key2 $CONTROL 0x2b wait 300; is "a part of it, for 0.75x" "$(photo)" 768x432
}
film() {
 start; drive key 0x72 wait 500 pinch 180 390 80 40 300 wait 1500 tap $SHUTTER wait 1500 pinch 180 390 40 100 300 wait 300
 is "a recording keeps its lens" "$(lens)" wide; drive tap $SHUTTER wait 2500
 is "the video" "$(size "$HOME"/Videos/Camera/* | head -1)" 960x540; is "the better lens after it" "$(lens)" back
}
gallery() {
 pictures 2; start; drive tap $GALLERY wait 900; is "above the picture" "$(at 180 120)" black
 drive pinch 180 390 30 90 300; is "pinched" "$(at 180 120)" blue
 drive swipe 300 390 60 390 150 wait 500; is "a finger moves it" "$(at 180 390)" blue
 drive tap 180 390 tap 180 390 wait 500; is "whole after a double tap" "$(at 180 120)" black
 drive swipe 300 390 60 390 150 wait 500; is "swiped to the next" "$(at 180 390)" red
}
memory() {
 rss() { awk '/^VmRSS/{print int($2/1024)}' /proc/$PID/status; }
 pictures 30; start; drive tap $GALLERY wait 900; local before=$(rss) keys=; for i in $(seq 25); do keys="$keys key 0xff53"; done
 drive $keys wait 1000; local more=$(($(rss) - before)); is "25 pictures take less than 80 MB ($more)" $((more < 80)) 1
}
delete() {
 local T=.local/share/Trash/files; pictures 3; start; drive tap $GALLERY wait 900 key 0xffff wait 500
 is "still there" "$(files Pictures/Camera)" "1.jpg 2.jpg 3.jpg "; is "not shown" "$(at 180 390)" blue
 drive tap 262 660 wait 600; is "undone" "$(at 180 390)" red
 drive tap 318 738 wait 5600; is "in the trash" "$(files $T)" "3.jpg "
 drive key 0xffff wait 300 key2 $CONTROL 0x71 wait 500; is "in the trash after quitting" "$(files $T)" "2.jpg 3.jpg "
}
share() {
 pictures 1; start; drive tap $GALLERY wait 900 tap 268 738 wait 500 tap 240 575 wait 700
 is "email" "$(grep ComposeEmail "$CALLS")" "ComposeEmail ['1.jpg'] {}"
 drive tap 268 738 wait 500 tap 240 623 wait 700; is "open with" "$(grep OpenFile "$CALLS")" "OpenFile ['1.jpg'] {'ask': True}"
}
stream() {
 pictures 1; gsettings set org.gnome.mutter dynamic-workspaces false; start '{"locked":true}'; is "started behind the lock screen" "$(camera)" off
 mock '{}'; sleep 1; is "unlocked" "$(camera)" on
 mock '{"locked":true}'; is "locked" "$(camera)" off; mock '{}'; sleep 1
 drive tap $GALLERY wait 900 key2 $SUPER 0xff56 wait 4500 key2 $SUPER 0xff55 wait 1200; is "back in the gallery" "$(camera)" off
 drive tap 23 23 wait 1200; is "back in the viewfinder" "$(camera)" on
}
recording() {
 pictures 1; start; drive key 0x72 wait 300 tap $SHUTTER wait 1200 tap 180 656 wait 800 tap $GALLERY wait 2500
 is "whole after opening the gallery and zooming" "$(size "$HOME"/Videos/Camera/*)" 1280x720; is "camera" "$(camera)" off
}
swipe() {
 mode() { gsettings get $S capture-mode; }; start
 drive swipe 300 390 100 400 150; is "to the left" "$(mode)" "'video'"
 drive tap $SHUTTER wait 1200 swipe 100 390 300 400 150; is "not while recording" "$(mode)" "'video'"
 drive tap $SHUTTER wait 1500 swipe 100 390 300 400 150; is "to the right" "$(mode)" "'picture'"
 drive swipe 100 390 300 400 150; is "at the end" "$(mode)" "'picture'"
}
rotation() {
 turn() { ffprobe -v error -show_entries frame_side_data=rotation -of csv=p=0 "$HOME"/Pictures/Camera/* | tr -d ,; rm "$HOME"/Pictures/Camera/*; }
 start; is "above the preview" "$(at 180 90)" black
 mock '{"transform":1,"orientation":"left-up"}'; sleep .5; is "the turned preview is higher" "$([ "$(at 180 90)" != black ] && echo yes)" yes
 drive tap $SHUTTER wait 900; is "turned to the left" "$(turn)" -90
 mock '{"orientation":"right-up"}'; drive tap $SHUTTER wait 900; is "turned to the right" "$(turn)" 90
}
volume() {
 press() { mock "{\"key\":$1}"; sleep 1; grep ^key "$CALLS" | tail -1; }; count() { ls "$HOME/$1" 2>/dev/null | wc -l; }
 start; is "for the app" "$(press 1)" "key app"; is "a picture" "$(count Pictures/Camera)" 1
 drive key2 $CONTROL 0x2c wait 500; is "for the volume in the preferences" "$(press 2)" "key volume"
 drive key 0xff1b wait 500; is "closed" "$(press 3)" "key app"; is "another picture" "$(count Pictures/Camera)" 2
 mock '{"shell":false}'; mock '{}'; is "after a restart of the shell" "$(press 4)" "key app"
 mock '{"locked":true,"refuse":true}'; mock '{"refuse":true}'; mock '{}'; sleep 1; is "unlocked, and refused at first" "$(press 10)" "key app"
 drive key 0x72 wait 500; press 6 >/dev/null; sleep 1; press 7 >/dev/null
 # the end of the file is written after the recording stopped
 local i video; for i in $(seq 100); do video=$(size "$HOME"/Videos/Camera/*); [ "$video" = 1280x720 ] && break; sleep .1; done
 [ "$video" = 1280x720 ] || video="not whole after 10 s, $(stat -c %s "$HOME"/Videos/Camera/* 2>&1) bytes: $video"
 is "a video" "$video" 1280x720; is "no more pictures" "$(count Pictures/Camera)" 4
 drive tap $GALLERY wait 900; is "for the volume in the gallery" "$(press 5)" "key volume"; drive tap 23 23 wait 1200
 # another window, which says when it is in front
 local log=$XDG_RUNTIME_DIR/other.log other
 gjs -c 'imports.gi.versions.Gtk = "4.0"; const Gtk = imports.gi.Gtk; Gtk.init(); const w = new Gtk.Window();
  w.connect("map", () => print("open")); w.connect("notify::is-active", () => w.is_active && print("in front")); w.present();
  imports.gi.GLib.MainLoop.new(null, false).run()' >"$log" 2>&1 & other=$!
 for i in $(seq 150); do grep -q "^in front" "$log" && break; kill -0 $other 2>/dev/null || break; sleep .1; done
 if ! grep -q "^in front" "$log"; then
  grep -q "^open" "$log" && echo "FAIL the other window did not come to the front:" || echo "FAIL the other window did not open:"
  sed 's/^/     /' "$log"; FAILED=1; kill $other 2>/dev/null; return
 fi
 sleep .5; is "for the volume behind another window" "$(press 8)" "key volume"
 kill $other; sleep 1; is "in front again" "$(press 9)" "key app"
}
finger() {
 # the header bar's button is painted up to y=40; a finger may be a little below
 pictures 1; start; drive tap $GALLERY wait 900 tap 23 44 wait 1200; is "back, tapped at its edge" "$(camera)" on
 is "no menu" "$(at 210 80)" black; drive tap 210 48 wait 600; is "the menu, tapped at its edge" "$(at 210 80)" other
 # the preferences are a sheet; the circle of its close button is around 335,442
 drive key 0xff1b wait 400 key2 $CONTROL 0x2c wait 700; is "the close circle of a sheet" "$(at 326 442)" other; is "it is small" "$(at 317 442)" black
}
# encoder BEHAVIOUR SECONDS: a recording with a made-up encoder of the phone's chip, see plugins/python
encoder() {
 export FAKE_ENCODER=$1 GST_PLUGIN_PATH=$HERE/plugins; gsettings set $S enable-hardware-encoding true
 gst-inspect-1.0 v4l2h264enc >/dev/null 2>&1 || { echo "FAIL no made-up encoder: gstreamer1.0-python3-plugin-loader, libpython3-dev?"; exit 1; }
 start; unset GST_PLUGIN_PATH; drive key 0x72 wait 500 tap $SHUTTER wait "$2"000
}
# recorded N: the encoders of the last N videos, once these are whole. The made-up one leaves "subme=7" in them
recorded() {
 local i f n=0
 for i in $(seq 120); do
  n=0; while read -r f; do [ "$(size "$f")" = 1280x720 ] && n=$((n + 1)); done < <(ls -d "$HOME"/Videos/Camera/* 2>/dev/null | tail -n "$1")
  [ $n = "$1" ] && break; sleep .1
 done
 [ $n = "$1" ] || { echo "only $n whole: $(stat -c %s "$HOME"/Videos/Camera/* 2>&1 | tr '\n' ' ')bytes"; return; }
 ls -d "$HOME"/Videos/Camera/* | tail -n "$1" | while read -r f; do grep -aq "subme=7" "$f" && echo hardware || echo software; done | paste -sd' '
}
# ended: the pipeline with the failed encoder let go of the camera. If not, a camera that stalls is no accident
ended() { local n=$(grep -c "old pipeline has stopped" "$LOG"); is "the old pipeline ended" "$n" 1; [ "$n" = 1 ] || HELD=1; }
videos() { ls "$HOME"/Videos/Camera 2>/dev/null | wc -l; }
# afterwards: the camera is on, takes a picture and can be changed, and the window answers. The test cameras can be
# changed only once: the first one doesn't come back, with or without this encoder
afterwards() {
 is "the camera" "$(camera)" on
 drive key 0x70 wait 500 tap $SHUTTER wait 1200; is "a picture" "$(size "$HOME"/Pictures/Camera/*)" 1280x720
 [ "$(gsettings get $S last-camera-id)" = "'Built-in Front Camera'" ] ||
  { drive tap $SWITCH wait 1500 tap $SHUTTER wait 1200
    is "a picture of the other camera" "$(for f in "$HOME"/Pictures/Camera/*; do size "$f"; done | paste -sd' ')" "1280x720 1280x720"; }
 drive key2 $CONTROL 0x2c wait 700; is "the window answers" "$(at 326 442)" other
}
hardware() {
 # the second recording starts 0.2 s after the end of the first
 encoder works 2; drive tap $SHUTTER wait 200 tap $SHUTTER wait 2000 tap $SHUTTER wait 1500 tap $SHUTTER wait 2000 tap $SHUTTER
 is "three recordings with" "$(recorded 3)" "hardware hardware hardware"; is "videos" "$(videos)" 3
 is "new pipelines" "$(grep -c "old pipeline" "$LOG")" 0; afterwards
}
silent() { encoder silent 6; drive tap $SHUTTER; is "no frame, recorded again with" "$(recorded 1)" software; ended; is "videos" "$(videos)" 1; afterwards; }
short() {
 # stopped before anything can start again: there is nothing to save
 encoder silent 1; local before=$(at 60 660); drive tap $SHUTTER wait 3000 shot "$XDG_RUNTIME_DIR/toast.png"
 is "a message" "$before $(at 60 660)" "black other"
 is "told" "$(grep -c "Didn't find any file" "$LOG")" 1; is "videos" "$(videos)" 0; afterwards
}
# started and stopped before the first frame, in software
quick() {
 start; drive key 0x72 wait 500 key 0x74 key 0x74 wait 5000 key 0x74 wait 7000 key 0x74
 is "the next one with" "$(recorded 1)" software; is "none is left without an end" "$(recorded "$(videos)" | grep -c only)" 0
}
fails() {
 encoder fails 4; drive tap $SHUTTER; is "an error, recorded again with" "$(recorded 1)" software; ended
 drive tap $SHUTTER wait 2000 tap $SHUTTER; is "the next one with" "$(recorded 2)" "software software"; afterwards
}
breaks() {
 encoder breaks 5; is "saved before the error, with" "$(recorded 1)" hardware; ended
 drive tap $SHUTTER wait 2000 tap $SHUTTER; is "the next one with" "$(recorded 2)" "hardware software"; afterwards
}
hangs() {
 encoder hangs 6; drive tap $SHUTTER; is "recorded again with" "$(recorded 1)" software
 drive tap $SHUTTER wait 2000 tap $SHUTTER; is "the next one with" "$(recorded 2)" "software software"; is "videos" "$(videos)" 2; afterwards
}
ends() {
 # the camera is changed while the end hangs, and a recording asked for
 encoder ends 2; drive tap $SHUTTER wait 500 tap $SWITCH wait 300 tap $SHUTTER wait 5000 tap $SHUTTER
 is "saved without its end, then" "$(recorded 2)" "hardware software"; is "videos" "$(videos)" 2
 is "changed" "$(gsettings get $S last-camera-id)" "'Built-in Front Camera'"; afterwards
}
closes() {
 encoder closes 2; drive tap $SHUTTER wait 500 tap $SHUTTER wait 6000 tap $SHUTTER
 is "the second one in software" "$(recorded 2)" "hardware software"; is "videos" "$(videos)" 2; afterwards
}
closed() {
 export FAKE_DEVICE=/dev/a-closed-node; encoder works 3; drive tap $SHUTTER; is "recorded with" "$(recorded 1)" software
 is "not tried" "$(grep -c "v4l2h264enc works" "$LOG")" 0; afterwards
}
"$1"; [ $FAILED = 1 ] && [ -e "$XDG_RUNTIME_DIR"/camera-gone ] && { echo "the test camera crashed"; exit 77; }
# a camera without frames may also be one whose buffers the app still holds. That is a fault of the app
[ $FAILED = 1 ] && [ -z "$HELD" ] && grep -qs stalled "$XDG_RUNTIME_DIR"/camera*.log &&
 [ "$(grep -c "Stopping the old pipeline" "$LOG")" = "$(grep -c "camera of the old pipeline is free" "$LOG")" ] && { echo "the test camera stalled"; exit 77; }
kill -0 $PID 2>/dev/null || [ "$1" = delete ] || is "the app" gone running
exit $FAILED
