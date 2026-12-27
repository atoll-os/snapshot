// SPDX-License-Identifier: GPL-3.0-or-later
use std::collections::HashMap;

use gst::prelude::DeviceExt;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::utils;

mod imp {
    use std::cell::OnceCell;

    use glib::Properties;

    use super::*;

    #[derive(Debug, Default, Properties)]
    #[properties(wrapper_type = super::Camera)]
    pub struct Camera {
        #[property(get, set, construct_only)]
        device: OnceCell<gst::Device>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Camera {
        const NAME: &'static str = "ApertureCamera";
        const FINAL: bool = true;
        type Type = super::Camera;
    }

    #[glib::derived_properties]
    impl ObjectImpl for Camera {}
}

glib::wrapper! {
    /// A representation of a camera plugged into a device.
    ///
    /// It is used to query information about a camera or change its parameters. Camera objects
    /// should not be created by a user, and should only be created via a [`DeviceProvider`][crate::DeviceProvider].
    ///
    /// ## Properties
    ///
    ///
    /// #### `device`
    ///  The [`gst::Device`][gst::Device] to which this camera represents.
    ///
    /// Readable | Writeable
    ///
    /// # Implements
    ///
    /// [`glib::ObjectExt`][trait@gtk::glib::ObjectExt]
    pub struct Camera(ObjectSubclass<imp::Camera>);
}

impl Camera {
    /// Gets the display name of the camera represented by `self`.
    ///
    /// # Returns
    ///
    /// the display name.
    pub fn display_name(&self) -> glib::GString {
        self.device().display_name()
    }

    /// Gets the user-set nickname of the camera represented by `self`.
    ///
    /// # Returns
    ///
    /// the display name if set.
    pub fn nick(&self) -> Option<String> {
        self.device().properties().and_then(|properties| {
            properties
                .value("node.nick")
                .ok()
                .and_then(|value| value.get::<String>().ok())
        })
    }

    /// Gets all the available properties for the camera represented by `self`.
    ///
    /// # Returns
    ///
    /// a [`HashMap`][std::collections::HashMap], with the property name as the
    /// key and a [`GValue`][gtk::glib::Value] as the value.
    pub fn properties(&self) -> HashMap<String, glib::SendValue> {
        self.device()
            .properties()
            .map(|s| {
                s.iter()
                    .map(|(key, val)| (key.to_string(), val.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Gets the supported [`caps`](https://gstreamer.freedesktop.org/documentation/additional/design/caps.html)
    /// of the camera represented by `self`.
    ///
    /// # Returns
    ///
    /// the available caps if available.
    pub fn caps(&self) -> Option<gst::Caps> {
        self.device().caps().as_ref().map(utils::caps::limit_fps)
    }

    /// Gets the location of the camera represented by `self`.
    /// This function requires `libcamera` to be available.
    ///
    /// # Returns
    ///
    /// the [`CameraLocation`][crate::CameraLocation].
    pub fn location(&self) -> crate::CameraLocation {
        self.device()
            .properties()
            .and_then(|properties| {
                properties
                    .value("api.libcamera.location")
                    .ok()
                    .and_then(|value| value.get::<&str>().ok())
                    .map(|loc| loc.into())
            })
            .unwrap_or_default()
    }

    /// How much closer the lens of this camera gets than the main one at the same location, for
    /// example 0.6 for an ultra wide one, and 1 for the main lens itself.
    ///
    /// libcamera doesn't tell. A device describes its lenses with the property `atoll.camera.zoom`
    /// of the PipeWire nodes.
    ///
    /// # Returns
    ///
    /// the factor, or `None` if the device doesn't describe this lens.
    pub fn lens_zoom(&self) -> Option<f64> {
        self.text_property("atoll.camera.zoom")
            .as_deref()
            .and_then(parse_lens_zoom)
    }

    /// Whether this camera is only for what is right in front of it, from the property
    /// `atoll.camera.macro` of the PipeWire node.
    pub fn is_macro(&self) -> bool {
        self.text_property("atoll.camera.macro").as_deref() == Some("true")
    }

    /// Whether this is the main one of several lenses.
    pub fn is_main_lens(&self) -> bool {
        !self.is_macro() && self.lens_zoom() == Some(1.0)
    }

    /// Whether this is a lens next to a main one.
    pub fn is_extra_lens(&self) -> bool {
        self.is_macro() || self.lens_zoom().is_some_and(|zoom| zoom != 1.0)
    }

    fn text_property(&self, name: &str) -> Option<String> {
        self.device()
            .properties()
            .and_then(|properties| properties.get::<String>(name).ok())
    }

    /// Gets the `serial` of the device
    ///
    /// For newer pipewire versions this corresponds to the `target-object` of
    /// the element and for older versions this corresponds to the `path` of the
    /// device.
    pub(crate) fn target_object(&self) -> Option<u64> {
        let device = self.device();
        if device.has_property_with_type("serial", u64::static_type()) {
            Some(device.property::<u64>("serial"))
        } else {
            None
        }
    }

    pub(crate) fn new(device: &gst::Device) -> Self {
        glib::Object::builder().property("device", device).build()
    }

    pub(crate) fn reconfigure(&self, element: &gst::Element) -> Result<(), glib::BoolError> {
        self.device().reconfigure_element(element)
    }

    pub(crate) fn create_element(&self) -> Result<gst::Element, glib::BoolError> {
        let element = self.device().create_element(None)?;
        element.set_property("client-name", crate::APP_ID.get().unwrap());
        Ok(element)
    }

    pub(crate) fn best_caps(&self, frame_size: utils::FrameSize) -> gst::Caps {
        let caps = self
            .caps()
            .unwrap_or_else(|| gst::Caps::builder("video/x-raw").build());
        let highest_res_caps = utils::caps::filter_caps(caps, frame_size);
        log::debug!("Using caps: {highest_res_caps:#?}");

        highest_res_caps
    }
}

fn parse_lens_zoom(zoom: &str) -> Option<f64> {
    zoom.parse()
        .ok()
        .filter(|zoom: &f64| zoom.is_finite() && *zoom > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_lens_zoom() {
        assert_eq!(parse_lens_zoom("0.6"), Some(0.6));
        assert_eq!(parse_lens_zoom("1"), Some(1.0));
        assert_eq!(parse_lens_zoom("0"), None);
        assert_eq!(parse_lens_zoom("-1"), None);
        assert_eq!(parse_lens_zoom("NaN"), None);
        assert_eq!(parse_lens_zoom("wide"), None);
    }
}
