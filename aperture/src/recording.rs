// SPDX-FileCopyrightText: 2026 The Atoll authors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The software encoders of recordings.

use gst::prelude::*;
use gst_pbutils::{ElementProperties, ElementPropertiesMapItem};

use crate::hardware_encoder;

/// Whether an encoder has to be light on the CPU rather than get the most out of the bitrate.
///
/// On a phone the camera's image processing, the preview and the encoder share the CPU. An encoder
/// that needs longer than a frame lasts holds the camera up: it runs out of buffers and drops frames.
/// Phones, tablets and boards are ARM.
pub(crate) fn is_economical() -> bool {
    cfg!(any(target_arch = "aarch64", target_arch = "arm"))
}

/// How many bytes of raw video may wait for the encoder: 21 frames of 1920x1080, 0.7 s.
///
/// encodebin's default is 10 MiB, three such frames. When the encoder stands still for longer than
/// that, the frames wait in the camera's few buffers, and it drops what comes next.
const QUEUE_BYTES: u32 = 64 * 1024 * 1024;

/// Gives the recordings of a camerabin a longer queue. To call before it leaves the NULL state.
pub(crate) fn lengthen_queue(camerabin: &gst::Element) {
    let Some(bin) = camerabin.downcast_ref::<gst::Bin>() else {
        return;
    };
    bin.connect_element_added(|_, element| {
        // Its queue is made with the profile, which camerabin sets later
        if element.factory().is_some_and(|f| f.name() == "encodebin") {
            element.set_property("queue-bytes-max", QUEUE_BYTES);
        }
    });
}

/// Ranks the software encoders for H.264, below the ones in hardware.
///
/// x264enc is the lightest with its fastest preset, and the heavier of the two with the one for
/// other devices.
pub(crate) fn rank_software_h264(economical: bool) {
    let registry = gst::Registry::get();
    let (openh264, x264) = if economical {
        (gst::Rank::PRIMARY - 1, gst::Rank::PRIMARY)
    } else {
        (gst::Rank::PRIMARY, gst::Rank::PRIMARY - 1)
    };
    if let Some(encoder) = registry.lookup_feature("openh264enc") {
        encoder.set_rank(openh264);
    }
    if let Some(encoder) = registry.lookup_feature("x264enc") {
        encoder.set_rank(x264);
    }
}

/// The software encoder for H.264 that is ranked first, by name.
///
/// encodebin lists the encoders once, when camerabin starts. Ranks that change later don't count, and
/// an encoder that had none is never used. So the encoder of the chip stays in that list, at the end,
/// and the profile names the one to use.
pub(crate) fn software_h264(economical: bool) -> &'static str {
    let (first, second) = if economical {
        ("x264enc", "openh264enc")
    } else {
        ("openh264enc", "x264enc")
    };
    if gst::ElementFactory::find(first).is_some() {
        first
    } else {
        second
    }
}

/// The profile of an H.264 stream from the chip's encoder, for frames of `size`.
pub(crate) fn v4l2_profile(size: (i32, i32)) -> gst_pbutils::EncodingVideoProfile {
    use gst_pbutils::encoding_profile::EncodingProfileBuilder;

    let properties = ElementProperties::builder_map()
        .item(
            ElementPropertiesMapItem::builder(hardware_encoder::NAME)
                .field("extra-controls", hardware_encoder::controls(size))
                .build(),
        )
        .build();

    gst_pbutils::EncodingVideoProfile::builder(&hardware_encoder::stream_caps(size))
        // Only this encoder, see software_h264()
        .preset_name(hardware_encoder::NAME)
        // With a videorate, that makes the constant rate
        .variable_framerate(false)
        .restriction(&hardware_encoder::frame_caps())
        .element_properties(properties)
        .build()
}

/// The profile of a recording's H.264 stream, from any encoder or only from the one given.
pub(crate) fn h264_profile(
    properties: ElementProperties,
    encoder: Option<&str>,
) -> gst_pbutils::EncodingVideoProfile {
    use gst_pbutils::encoding_profile::EncodingProfileBuilder;

    // Asking for a profile too fails to negotiate with openh264enc in encodebin
    let caps = gst::Caps::builder("video/x-h264")
        .field("level", "5.1")
        .build();
    let profile = gst_pbutils::EncodingVideoProfile::builder(&caps)
        .variable_framerate(true)
        .element_properties(properties);
    match encoder {
        Some(encoder) => profile.preset_name(encoder).build(),
        None => profile.build(),
    }
}

/// The properties of the video encoders, for a bitrate in kbit/s.
pub(crate) fn video_properties(bitrate: u32, economical: bool) -> ElementProperties {
    // speed-preset "ultrafast" and complexity "low", or
    // speed-preset "faster": Lower CPU usage compared to the default "medium" with
    //                        minimal reduction of quality, see
    //                        https://streaminglearningcenter.com/wp-content/uploads/2019/10/Choosing-an-x264-Preset_1.pdf
    // and complexity "medium", the default
    let (x264_preset, openh264_complexity) = if economical { (1, 0) } else { (4, 1) };
    // "ultrafast" needs about half as much again to look like openh264enc does
    let x264_bitrate = if economical { bitrate * 3 / 2 } else { bitrate };

    ElementProperties::builder_map()
        .item(
            ElementPropertiesMapItem::builder("x264enc")
                .field("bitrate", x264_bitrate)
                // tune "zerolatency": Suitable for live-sources like cameras. Crucial to avoid
                //                     draining the buffer pool.
                .field("tune", 4)
                .field("speed-preset", x264_preset)
                .build(),
        )
        .item(
            ElementPropertiesMapItem::builder("openh264enc")
                .field("bitrate", bitrate * 1024)
                .field("complexity", openh264_complexity)
                .build(),
        )
        .item(
            ElementPropertiesMapItem::builder("vah264lpenc")
                .field("bitrate", bitrate)
                .build(),
        )
        .item(
            ElementPropertiesMapItem::builder("vah264enc")
                .field("bitrate", bitrate)
                .build(),
        )
        .item(
            ElementPropertiesMapItem::builder("vulkanh264enc")
                .field("bitrate", bitrate)
                .build(),
        )
        .item(
            ElementPropertiesMapItem::builder("vp8enc")
                .field("target-bitrate", bitrate)
                .build(),
        )
        .item(
            ElementPropertiesMapItem::builder("vavp8lpenc")
                .field("bitrate", bitrate)
                .build(),
        )
        .item(
            ElementPropertiesMapItem::builder("vavp8enc")
                .field("bitrate", bitrate)
                .build(),
        )
        .build()
}

#[cfg(test)]
mod tests {
    use gtk::glib;

    use super::*;

    /// The H.264 encoder that encodebin takes for a recording
    fn encoder(economical: bool) -> gst::Element {
        rank_software_h264(economical);
        let pipeline = gst::Pipeline::new();
        let src = gst::ElementFactory::make("videotestsrc")
            .property("num-buffers", 3)
            .build()
            .unwrap();
        let encodebin = gst::ElementFactory::make("encodebin")
            .property(
                "profile",
                h264_profile(video_properties(6075, economical), None)
                    .upcast::<gst_pbutils::EncodingProfile>(),
            )
            .build()
            .unwrap();
        let sink = gst::ElementFactory::make("fakesink").build().unwrap();
        pipeline.add_many([&src, &encodebin, &sink]).unwrap();
        gst::Element::link_many([&src, &encodebin, &sink]).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let end = pipeline.bus().unwrap().timed_pop_filtered(
            gst::ClockTime::from_seconds(10),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        assert_eq!(
            end.expect("no end of stream").type_(),
            gst::MessageType::Eos
        );
        let encoder = encodebin
            .downcast_ref::<gst::Bin>()
            .unwrap()
            .iterate_recurse()
            .into_iter()
            .flatten()
            .find(|element| {
                element
                    .factory()
                    .is_some_and(|f| f.has_type(gst::ElementFactoryType::VIDEO_ENCODER))
            })
            .unwrap();
        pipeline.set_state(gst::State::Null).unwrap();
        encoder
    }

    #[test]
    fn test_software_h264() {
        gst::init().expect("Failed to initialize gst");
        let _lock = hardware_encoder::fake::lock_encoders();

        let registry = gst::Registry::get();
        let missing = ["openh264enc", "x264enc"]
            .iter()
            .any(|name| registry.lookup_feature(name).is_none());
        if missing {
            eprintln!("skipped: needs openh264enc and x264enc");
            return;
        }
        // Only the software encoders, whatever this computer has
        for name in [
            "vah264lpenc",
            "vah264enc",
            "vulkanh264enc",
            "v4l2h264enc",
            "nvh264enc",
        ] {
            if let Some(encoder) = registry.lookup_feature(name) {
                encoder.set_rank(gst::Rank::NONE);
            }
        }

        let value = |encoder: &gst::Element, name| {
            let value = encoder.property_value(name);
            glib::EnumValue::from_value(&value)
                .unwrap()
                .1
                .nick()
                .to_owned()
        };
        let light = encoder(true);
        assert_eq!(light.factory().unwrap().name(), "x264enc");
        assert_eq!(value(&light, "speed-preset"), "ultrafast");
        assert_eq!(light.property::<u32>("bitrate"), 9112);

        let other = encoder(false);
        assert_eq!(other.factory().unwrap().name(), "openh264enc");
        assert_eq!(value(&other, "complexity"), "medium");
    }

    #[test]
    fn test_queue() {
        gst::init().expect("Failed to initialize gst");
        let _lock = hardware_encoder::fake::lock_encoders();

        let Ok(camerabin) = gst::ElementFactory::make("camerabin").build() else {
            eprintln!("skipped: needs camerabin");
            return;
        };
        lengthen_queue(&camerabin);
        let source = gst::ElementFactory::make("wrappercamerabinsrc")
            .property(
                "video-source",
                gst::ElementFactory::make("videotestsrc").build().unwrap(),
            )
            .build()
            .unwrap();
        camerabin.set_property("camera-source", source);
        camerabin.set_property(
            "viewfinder-sink",
            gst::ElementFactory::make("fakesink").build().unwrap(),
        );
        camerabin.set_property(
            "video-profile",
            gst_pbutils::EncodingContainerProfile::builder(
                &gst::Caps::builder("video/quicktime").build(),
            )
            .add_profile(h264_profile(video_properties(6075, false), None))
            .build(),
        );
        camerabin.set_state(gst::State::Ready).unwrap();
        let queues = camerabin
            .downcast_ref::<gst::Bin>()
            .unwrap()
            .iterate_recurse()
            .into_iter()
            .flatten()
            .filter(|element| {
                element.factory().is_some_and(|f| f.name() == "queue")
                    && element.property::<u32>("max-size-bytes") == QUEUE_BYTES
            })
            .count();
        camerabin.set_state(gst::State::Null).unwrap();
        assert!(queues > 0);
    }

    /// The frames that the chip's encoder gives for a recording of a camera with a variable rate
    #[test]
    fn test_v4l2_profile() {
        use crate::hardware_encoder::fake;

        gst::init().expect("Failed to initialize gst");
        let Some(_fake) = fake::install(fake::Behaviour::Works) else {
            return;
        };
        let registry = gst::Registry::get();
        // As the viewfinder has it: in the list, after the others
        registry
            .lookup_feature(hardware_encoder::NAME)
            .unwrap()
            .set_rank(gst::Rank::MARGINAL);

        let frames = |profile: gst_pbutils::EncodingVideoProfile| {
            let pipeline = gst::parse::launch(
                "videotestsrc num-buffers=30 ! video/x-raw,width=1920,height=1080,framerate=30/1 ! \
                 capssetter name=camera caps=video/x-raw,framerate=0/1",
            )
            .unwrap()
            .downcast::<gst::Pipeline>()
            .unwrap();
            // The profile first: encodebin has its pads only then
            let encodebin = gst::ElementFactory::make("encodebin")
                .property("profile", profile.upcast::<gst_pbutils::EncodingProfile>())
                .build()
                .unwrap();
            let sink = gst::ElementFactory::make("fakesink").build().unwrap();
            pipeline.add_many([&encodebin, &sink]).unwrap();
            let camera = pipeline.by_name("camera").unwrap();
            gst::Element::link_many([&camera, &encodebin, &sink]).unwrap();
            pipeline.set_state(gst::State::Playing).unwrap();
            let end = pipeline.bus().unwrap().timed_pop_filtered(
                gst::ClockTime::from_seconds(10),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            );
            pipeline.set_state(gst::State::Null).unwrap();
            assert_eq!(end.expect("no end").type_(), gst::MessageType::Eos);
            fake::encoded()
        };

        assert!(frames(v4l2_profile((1920, 1080))) > 20);
        let controls = fake::last_controls().expect("no settings");
        assert_eq!(controls.get("video_bitrate"), Ok(16_000_000));
        assert_eq!(controls.n_fields(), 1);
        // What the fake is for: neither the variable rate nor a level that is too low passes
        let old = h264_profile(video_properties(6075, true), Some(hardware_encoder::NAME));
        assert_eq!(frames(old), 0);
        // And a recording in software doesn't touch it, however it is ranked
        registry
            .lookup_feature(hardware_encoder::NAME)
            .unwrap()
            .set_rank(gst::Rank::PRIMARY + 100);
        let software = h264_profile(video_properties(6075, true), Some(software_h264(true)));
        assert_eq!(frames(software), 0);
    }
}
