#!/usr/bin/python3
# SPDX-FileCopyrightText: 2026 The Atoll authors
# SPDX-License-Identifier: GPL-3.0-or-later
"""mocks.py FILE: Mutter's DisplayConfig, iio-sensor-proxy, the screensaver, the shell's volume keys and the portals for
email and opening files. The JSON in FILE is polled: {"transform":1,"orientation":"left-up","locked":false,"key":1,
"shell":true,"refuse":false}. A new number in "key" is a press of a volume key, for the app if it took the keys."""
import gi, json, os, sys
from gi.repository import Gio, GLib
DEFAULT = {"transform": 0, "orientation": "normal", "locked": False, "key": 0, "shell": True, "refuse": False}
S = dict(DEFAULT)
XML = '''<node><interface name="org.gnome.Mutter.DisplayConfig"><method name="GetCurrentState"><arg direction="out" type="u"/><arg direction="out" type="a((ssss)a(siiddada{sv})a{sv})"/><arg direction="out" type="a(iiduba(ssss)a{sv})"/><arg direction="out" type="a{sv}"/></method><signal name="MonitorsChanged"/></interface>
<interface name="net.hadess.SensorProxy"><method name="ClaimAccelerometer"/><method name="ReleaseAccelerometer"/><property name="HasAccelerometer" type="b" access="read"/><property name="AccelerometerOrientation" type="s" access="read"/></interface>
<interface name="org.gnome.ScreenSaver"><method name="GetActive"><arg direction="out" type="b"/></method><signal name="ActiveChanged"><arg type="b"/></signal></interface></node>'''
info = Gio.DBusNodeInfo.new_for_xml(XML)
def method(c, sender, path, iface, name, params, inv):
    print(name, flush=True)
    if name == 'GetCurrentState':
        m = ('DSI-1', 'a', 'b', 'c')
        inv.return_value(GLib.Variant('(ua((ssss)a(siiddada{sv})a{sv})a(iiduba(ssss)a{sv})a{sv})',
            (1, [(m, [], {'is-builtin': GLib.Variant('b', True)})], [(0, 0, 1.0, S['transform'], True, [m], {})], {})))
    elif name == 'GetActive': inv.return_value(GLib.Variant('(b)', (S['locked'],)))
    else: inv.return_value(None)
def getp(c, sender, path, iface, name):
    return GLib.Variant('b', True) if name == 'HasAccelerometer' else GLib.Variant('s', S['orientation'])
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
P = {'org.gnome.Mutter.DisplayConfig': '/org/gnome/Mutter/DisplayConfig', 'net.hadess.SensorProxy': '/net/hadess/SensorProxy', 'org.gnome.ScreenSaver': '/org/gnome/ScreenSaver'}
for i in info.interfaces:
    bus.register_object(P[i.name], i, method, getp, None)
    Gio.bus_own_name_on_connection(bus, i.name, 0, None, None)
KEYS = Gio.DBusNodeInfo.new_for_xml('''<node><interface name="vibeos.Shell"><method name="TakeVolumeKeys"><arg type="s"/><arg type="b"/></method></interface></node>''')
taker = None
def keys(c, sender, path, iface, name, params, inv):
    global taker
    app, take = params.unpack()
    print(name, app, take, flush=True)
    if take and S['refuse']:
        inv.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied', 'not in front')
        return
    taker = (sender, '/' + app.replace('.', '/')) if take else None
    inv.return_value(None)
bus.register_object('/vibeos/Shell', KEYS.interfaces[0], keys, None, None)
own_shell = lambda: Gio.bus_own_name_on_connection(bus, 'vibeos.Shell', 0, None, None)
shell = own_shell()
def poll():
    global shell, taker
    try: n = {**DEFAULT, **json.load(open(sys.argv[1]))}
    except Exception: return True
    if n != S:
        old = dict(S); S.update(n)
        if n['transform'] != old['transform']: bus.emit_signal(None, P['org.gnome.Mutter.DisplayConfig'], 'org.gnome.Mutter.DisplayConfig', 'MonitorsChanged', None)
        if n['orientation'] != old['orientation']: bus.emit_signal(None, P['net.hadess.SensorProxy'], 'org.freedesktop.DBus.Properties', 'PropertiesChanged', GLib.Variant('(sa{sv}as)', ('net.hadess.SensorProxy', {'AccelerometerOrientation': GLib.Variant('s', n['orientation'])}, [])))
        if n['locked']: taker = None  # as the shell does, when the window loses the focus
        if n['key'] and n['key'] != old['key']:
            print('key', 'app' if taker else 'volume', flush=True)
            if taker: bus.call(taker[0], taker[1], 'org.freedesktop.Application', 'ActivateAction', GLib.Variant('(sava{sv})', ('volume-key', [GLib.Variant('i', 1)], {})), None, 0, -1, None, None)
        if n['shell'] != old['shell']:
            if n['shell']: shell = own_shell()
            else: Gio.bus_unown_name(shell); taker = None
        if n['locked'] != old['locked']: bus.emit_signal(None, P['org.gnome.ScreenSaver'], 'org.gnome.ScreenSaver', 'ActiveChanged', GLib.Variant('(b)', (n['locked'],)))
    return True
# A portal that says which file it was given
PORTAL = '''<node><interface name="org.freedesktop.portal.Email"><method name="ComposeEmail"><arg type="s"/><arg type="a{sv}"/><arg direction="out" type="o"/></method><property name="version" type="u" access="read"/></interface>
<interface name="org.freedesktop.portal.OpenURI"><method name="OpenFile"><arg type="s"/><arg type="h"/><arg type="a{sv}"/><arg direction="out" type="o"/></method><property name="version" type="u" access="read"/></interface></node>'''
def portal(c, sender, path, iface, name, params, inv):
    opts = params.unpack()[-1]; fds = inv.get_message().get_unix_fd_list()
    files = [os.path.basename(os.readlink('/proc/self/fd/%d' % fds.get(i))) for i in range(fds.get_length())]
    print(name, files, {k: v for k, v in opts.items() if k == 'ask'}, flush=True)
    req = '/org/freedesktop/portal/desktop/request/%s/%s' % (sender[1:].replace('.', '_'), opts.get('handle_token', 't'))
    inv.return_value(GLib.Variant('(o)', (req,)))
    GLib.timeout_add(50, lambda: bus.emit_signal(None, req, 'org.freedesktop.portal.Request', 'Response', GLib.Variant('(ua{sv})', (0, {}))) and False)
for i in Gio.DBusNodeInfo.new_for_xml(PORTAL).interfaces:
    bus.register_object('/org/freedesktop/portal/desktop', i, portal, lambda *a: GLib.Variant('u', 3), None)
Gio.bus_own_name_on_connection(bus, 'org.freedesktop.portal.Desktop', 0, None, None)
GLib.timeout_add(100, poll); GLib.MainLoop().run()
