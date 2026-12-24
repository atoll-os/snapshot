// SPDX-FileCopyrightText: 2026 The Atoll authors
// SPDX-License-Identifier: GPL-3.0-or-later

//! How far the built-in screen is turned.
//!
//! GDK does not say it, so this asks the compositor. Mutter and Phosh have the interface; without
//! it the screen counts as upright.

use gtk::prelude::*;
use gtk::{gio, glib};

const DISPLAY_CONFIG: &str = "org.gnome.Mutter.DisplayConfig";
const DISPLAY_CONFIG_PATH: &str = "/org/gnome/Mutter/DisplayConfig";

type Connector = (String, String, String, String);
type Properties = glib::VariantDict;

/// Calls `callback` with the clockwise turn of the device that the built-in screen is laid out for,
/// in degrees: now, and whenever the monitors change. This ends when the result is dropped.
pub(crate) fn watch<F: Fn(u32) + Clone + 'static>(
    connection: &gio::DBusConnection,
    callback: F,
) -> gio::SignalSubscription {
    read(connection, callback.clone());

    let weak = connection.downgrade();
    connection.subscribe_to_signal(
        None,
        Some(DISPLAY_CONFIG),
        Some("MonitorsChanged"),
        Some(DISPLAY_CONFIG_PATH),
        None,
        gio::DBusSignalFlags::NONE,
        move |_| {
            if let Some(connection) = weak.upgrade() {
                read(&connection, callback.clone());
            }
        },
    )
}

fn read<F: Fn(u32) + 'static>(connection: &gio::DBusConnection, callback: F) {
    connection.call(
        Some(DISPLAY_CONFIG),
        DISPLAY_CONFIG_PATH,
        DISPLAY_CONFIG,
        "GetCurrentState",
        None,
        None,
        gio::DBusCallFlags::NO_AUTO_START,
        -1,
        gio::Cancellable::NONE,
        move |result| match result {
            Ok(state) => callback(rotation(&state).unwrap_or_default()),
            Err(err) => log::debug!("Could not read how the screen is turned: {err}"),
        },
    );
}

/// The turn of the built-in screen in the answer of `GetCurrentState`, `None` without such a
/// screen. A monitor on a cable says nothing about how the camera is held.
fn rotation(state: &glib::Variant) -> Option<u32> {
    let builtin = state.try_child_value(1)?.iter().find_map(|monitor| {
        let connector = monitor.try_child_value(0)?.get::<Connector>()?;
        let properties = Properties::new(Some(&monitor.try_child_value(2)?));
        properties
            .lookup::<bool>("is-builtin")
            .ok()
            .flatten()
            .unwrap_or_default()
            .then_some(connector)
    })?;

    state.try_child_value(2)?.iter().find_map(|logical| {
        let is_builtin = logical
            .try_child_value(5)?
            .iter()
            .any(|connector| connector.get::<Connector>().as_ref() == Some(&builtin));
        // The values of wl_output.transform: quarter turns, the ones from 4 on are mirrored.
        let transform = logical.try_child_value(3)?.get::<u32>()?;
        is_builtin.then_some(transform % 4 * 90)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(builtin: bool, transform: u32) -> glib::Variant {
        glib::Variant::parse(
            Some(
                glib::VariantTy::new("(ua((ssss)a(siiddada{sv})a{sv})a(iiduba(ssss)a{sv})a{sv})")
                    .unwrap(),
            ),
            &format!(
                "(1, [(('HDMI-1', 'a', 'b', 'c'), [], {{'is-builtin': <false>}}), \
                      (('DSI-1', 'a', 'b', 'c'), [], {{'is-builtin': <{builtin}>}})], \
                 [(0, 0, 1.0, 2, true, [('HDMI-1', 'a', 'b', 'c')], {{}}), \
                  (0, 0, 3.0, {transform}, false, [('DSI-1', 'a', 'b', 'c')], {{}})], {{}})"
            ),
        )
        .unwrap()
    }

    #[test]
    fn test_rotation() {
        assert_eq!(rotation(&state(true, 0)), Some(0));
        assert_eq!(rotation(&state(true, 1)), Some(90));
        assert_eq!(rotation(&state(true, 3)), Some(270));
        assert_eq!(rotation(&state(true, 5)), Some(90));
    }

    #[test]
    fn test_rotation_without_builtin_screen() {
        assert_eq!(rotation(&state(false, 1)), None);
        assert_eq!(rotation(&().to_variant()), None);
    }
}
