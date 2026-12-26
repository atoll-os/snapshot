// SPDX-FileCopyrightText: 2026 The Atoll authors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Digital zoom of captures.
//!
//! camerabin has a zoom of its own, but it scales every frame of the preview up on the CPU. The
//! viewfinder enlarges the preview while drawing instead, and only captures are cropped here.

use std::sync::{Arc, Mutex};

use gst::prelude::*;

/// A filter for camerabin that crops frames to their centre.
#[derive(Debug, Clone)]
pub(crate) struct ZoomFilter {
    bin: gst::Element,
    crop: gst::Element,
    /// Scales back to the size of the camera, for recordings: their size can't change
    capsfilter: Option<gst::Element>,
    zoom: Arc<Mutex<f64>>,
}

impl ZoomFilter {
    /// A filter whose output is as large as what is left of the frame.
    pub fn cropping() -> Result<Self, glib::BoolError> {
        Self::new(None)
    }

    /// A filter whose output is as large as its input.
    pub fn scaling() -> Result<Self, glib::BoolError> {
        Self::new(Some(gst::ElementFactory::make("capsfilter").build()?))
    }

    fn new(capsfilter: Option<gst::Element>) -> Result<Self, glib::BoolError> {
        let bin = gst::Bin::new();
        let convert = gst::ElementFactory::make("videoconvert").build()?;
        let crop = gst::ElementFactory::make("videocrop").build()?;
        bin.add_many([&convert, &crop])?;
        convert.link(&crop)?;

        let last = if let Some(capsfilter) = &capsfilter {
            // What is left is a pixel or two away from the shape of the frame. That is not worth borders.
            let scale = gst::ElementFactory::make("videoscale")
                .property("add-borders", false)
                .build()?;
            bin.add_many([&scale, capsfilter])?;
            gst::Element::link_many([&crop, &scale, capsfilter])?;
            capsfilter
        } else {
            &crop
        };

        let sink = convert.static_pad("sink").unwrap();
        bin.add_pad(&gst::GhostPad::with_target(&sink)?)?;
        bin.add_pad(&gst::GhostPad::with_target(
            &last.static_pad("src").unwrap(),
        )?)?;

        let filter = Self {
            bin: bin.upcast(),
            crop,
            capsfilter,
            zoom: Arc::new(Mutex::new(1.0)),
        };

        // The size is only known, and may only change, with the caps.
        let (crop, capsfilter, zoom) = (
            filter.crop.downgrade(),
            filter.capsfilter.as_ref().map(ObjectExt::downgrade),
            filter.zoom.clone(),
        );
        sink.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
            if let Some(gst::PadProbeData::Event(event)) = &info.data
                && let gst::EventView::Caps(caps) = event.view()
                && let Some(size) = size(caps.caps())
                && let Some(crop) = crop.upgrade()
            {
                if let Some(capsfilter) = capsfilter.as_ref().and_then(glib::WeakRef::upgrade) {
                    // Without it videoscale makes up for these pixels with another shape of the
                    // pixels, and no encoder goes on when that changes.
                    let pixel = caps
                        .caps()
                        .structure(0)
                        .and_then(|s| s.get::<gst::Fraction>("pixel-aspect-ratio").ok())
                        .unwrap_or_else(|| gst::Fraction::new(1, 1));
                    let caps = gst::Caps::builder("video/x-raw")
                        .field("width", size.0)
                        .field("height", size.1)
                        .field("pixel-aspect-ratio", pixel)
                        .build();
                    capsfilter.set_property("caps", &caps);
                }
                apply(&crop, size, *zoom.lock().unwrap());
            }
            gst::PadProbeReturn::Ok
        });

        Ok(filter)
    }

    pub fn element(&self) -> &gst::Element {
        &self.bin
    }

    pub fn set_zoom(&self, zoom: f64) {
        *self.zoom.lock().unwrap() = zoom;
        if let Some(size) = self
            .bin
            .static_pad("sink")
            .and_then(|pad| pad.current_caps())
            .and_then(|caps| size(&caps))
        {
            apply(&self.crop, size, zoom);
        }
    }
}

fn size(caps: &gst::CapsRef) -> Option<(i32, i32)> {
    let structure = caps.structure(0)?;
    Some((structure.get("width").ok()?, structure.get("height").ok()?))
}

fn apply(crop: &gst::Element, size: (i32, i32), zoom: f64) {
    let (x, y) = (margin(size.0, zoom), margin(size.1, zoom));
    crop.set_properties(&[("left", &x), ("right", &x), ("top", &y), ("bottom", &y)]);
}

/// How much to cut off at each end of `length`. Even, as chroma is stored for pairs of pixels.
fn margin(length: i32, zoom: f64) -> i32 {
    // A bit more, as 96 is 95.99999 for a zoom like 0.75 / 0.6
    let margin = (length as f64 * (1.0 - 1.0 / zoom.max(1.0)) / 2.0 + 0.001) as i32;
    margin & !1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_margin() {
        assert_eq!(margin(1920, 1.0), 0);
        assert_eq!(margin(1920, 0.5), 0);
        assert_eq!(margin(1920, 2.0), 480);
        assert_eq!(margin(1080, 4.0), 404);
        assert_eq!(margin(960, 0.75 / 0.6), 96);
    }

    /// The size of the frames that come out of `filter` for frames of 640x480
    fn output(filter: &ZoomFilter) -> (i32, i32) {
        size(&output_caps(filter)).unwrap()
    }

    fn output_caps(filter: &ZoomFilter) -> gst::Caps {
        let pipeline = gst::Pipeline::new();
        let src = gst::ElementFactory::make("videotestsrc")
            .property("num-buffers", 2)
            .build()
            .unwrap();
        let caps = gst::ElementFactory::make("capsfilter")
            .property(
                "caps",
                gst::Caps::builder("video/x-raw")
                    .field("format", "NV12")
                    .field("width", 640)
                    .field("height", 480)
                    .build(),
            )
            .build()
            .unwrap();
        let sink = gst::ElementFactory::make("fakesink").build().unwrap();
        pipeline
            .add_many([&src, &caps, filter.element(), &sink])
            .unwrap();
        gst::Element::link_many([&src, &caps, filter.element(), &sink]).unwrap();
        pipeline.set_state(gst::State::Paused).unwrap();
        let (result, ..) = pipeline.state(gst::ClockTime::from_seconds(10));
        result.unwrap();
        let caps = sink.static_pad("sink").unwrap().current_caps().unwrap();
        pipeline.set_state(gst::State::Null).unwrap();
        caps
    }

    #[test]
    fn test_zoom_filter() {
        gst::init().expect("Failed to initialize gst");

        let picture = ZoomFilter::cropping().unwrap();
        assert_eq!(output(&picture), (640, 480));
        let picture = ZoomFilter::cropping().unwrap();
        picture.set_zoom(2.0);
        assert_eq!(output(&picture), (320, 240));

        let video = ZoomFilter::scaling().unwrap();
        video.set_zoom(2.0);
        assert_eq!(output(&video), (640, 480));

        // An encoder must not see any change of the caps, whatever the zoom is
        let whole = output_caps(&ZoomFilter::scaling().unwrap());
        for zoom in [1.1, 1.3, 1.7, 3.3] {
            let video = ZoomFilter::scaling().unwrap();
            video.set_zoom(zoom);
            assert_eq!(output_caps(&video), whole, "{zoom}");
        }
    }
}
