#!/bin/bash
# SPDX-FileCopyrightText: 2026 The Atoll authors
# SPDX-License-Identifier: GPL-3.0-or-later
# session.sh SIZE CMD...: a home, a bus, PipeWire with two cameras and a headless Mutter of its own; then CMD
export HERE=$(cd "$(dirname "$0")" && pwd) SIZE=$1; shift
export HOME=$(mktemp -d) XDG_RUNTIME_DIR=$(mktemp -d); chmod 700 "$XDG_RUNTIME_DIR"
export GSETTINGS_BACKEND=keyfile LIBGL_ALWAYS_SOFTWARE=1 GDK_BACKEND=wayland GSK_RENDERER=cairo
unset DISPLAY WAYLAND_DISPLAY
mkdir -p "$HOME"/{Pictures/Camera,Videos,.config}
printf 'XDG_PICTURES_DIR="$HOME/Pictures"\nXDG_VIDEOS_DIR="$HOME/Videos"\n' > "$HOME/.config/user-dirs.dirs"
dbus-run-session -- bash -c '
 cd "$XDG_RUNTIME_DIR"
 pipewire >pipewire.log 2>&1 &
 for i in $(seq 50); do [ -S pipewire-0 ] && break; sleep .1; done
 wireplumber >wireplumber.log 2>&1 &
 mutter --headless --wayland --no-x11 --virtual-monitor $SIZE >mutter.log 2>&1 &
 for i in $(seq 100); do ls wayland-? >/dev/null 2>&1 && break; sleep .1; done
 export WAYLAND_DISPLAY=$(ls -d wayland-? | head -1)
 # pipewiresink crashes now and then when a reader leaves
 cameras="back front"
 if [ -n "$LENSES" ]; then # the main one comes last
  cameras="back front wide macro"
  { LENS=macro:atoll.camera.macro=true "$HERE"/camera.py "Built-in Back Camera" back snow 640x480 >camera3.log 2>&1; touch camera-gone; } &
  { LENS=wide:atoll.camera.zoom=0.6 "$HERE"/camera.py "Built-in Back Camera" back circular 960x540 >camera4.log 2>&1; touch camera-gone; } &
  sleep 1; export LENS=back:atoll.camera.zoom=1
 fi
 { "$HERE"/camera.py "Built-in Back Camera" back smpte >camera.log 2>&1; touch camera-gone; } &
 unset LENS
 { "$HERE"/camera.py "Built-in Front Camera" front ball >camera2.log 2>&1; touch camera-gone; } &
 sleep 1.5
 # pipewiresink mostly does not come back after its last reader left, so there is another one
 for c in $cameras; do gst-launch-1.0 -q pipewiresrc target-object=test-$c ! fakesink sync=false >/dev/null 2>&1 & done
 "$@"; r=$?
 kill $(jobs -p) 2>/dev/null; exit $r' _ "$@" 2>"$XDG_RUNTIME_DIR/session.log"
r=$?
for p in $(grep -lz "^XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR$" /proc/[0-9]*/environ 2>/dev/null | cut -d/ -f3); do
 [ "$p" != $$ ] && kill "$p" 2>/dev/null
done
[ -n "$KEEP" ] && echo "kept $HOME $XDG_RUNTIME_DIR" || rm -rf "$HOME" "$XDG_RUNTIME_DIR"
exit $r
