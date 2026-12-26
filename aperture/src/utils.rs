#[derive(Debug, PartialEq)]
pub(crate) struct Size {
    pub width: i32,
    pub height: i32,
}

/// Which of its sizes a camera streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameSize {
    /// One that can be recorded, with at most 1080 lines
    Video,
    /// The one with the most pixels
    Largest,
}

pub(crate) mod caps {
    use std::sync::LazyLock;

    use super::{FrameSize, Size};

    pub static IR_CAPS: LazyLock<gst::Caps> = LazyLock::new(|| {
        crate::SUPPORTED_ENCODINGS
            .iter()
            .map(|enc| {
                gst::Caps::builder(*enc)
                    .field("format", gst_video::VideoFormat::Gray8.to_str())
                    .build()
            })
            .collect()
    });

    pub(crate) fn is_infrared(cap: &gst::Caps) -> bool {
        cap.is_subset(&IR_CAPS)
    }

    /// Limits FPS to `crate::MAXIMUM_RATE`.
    pub(crate) fn limit_fps(caps: &gst::Caps) -> gst::Caps {
        caps.intersect_with_mode(&crate::SUPPORTED_CAPS, gst::CapsIntersectMode::First)
    }

    pub(crate) fn best_mode(caps: &gst::Caps) -> Option<Size> {
        const MIN_WIDTH: i32 = 640;
        const MIN_HEIGHT: i32 = 480;
        const MAX_HEIGHT: i32 = 1080;
        const OPTIMAL_RATIO: f32 = 16.0 / 9.0;

        let mut best_size_optimal_ratio: Option<Size> = None;
        let mut best_size_any_ratio: Option<Size> = None;
        let mut best_size_fallback: Option<Size> = None;

        for cap in caps.iter() {
            let Ok(width) = cap.get::<i32>("width") else {
                continue;
            };
            let Ok(height) = cap.get::<i32>("height") else {
                continue;
            };

            if best_size_fallback.is_none() {
                best_size_fallback = Some(Size { width, height });
            }

            let max_width = (height as f32 * OPTIMAL_RATIO).ceil() as i32;
            if (MIN_WIDTH..=max_width).contains(&width)
                && (MIN_HEIGHT..=MAX_HEIGHT).contains(&height)
            {
                if width == (height as f32 * OPTIMAL_RATIO) as i32 {
                    if let Some(Size {
                        width: best_w,
                        height: best_h,
                    }) = best_size_optimal_ratio
                    {
                        if width >= best_w && height >= best_h {
                            best_size_optimal_ratio = Some(Size { width, height });
                        }
                    } else {
                        best_size_optimal_ratio = Some(Size { width, height });
                    }
                } else if let Some(Size {
                    width: best_w,
                    height: best_h,
                }) = best_size_any_ratio
                {
                    if width >= best_w && height >= best_h {
                        best_size_any_ratio = Some(Size { width, height });
                    }
                } else {
                    best_size_any_ratio = Some(Size { width, height });
                }
            }
        }

        best_size_optimal_ratio
            .or(best_size_any_ratio)
            .or(best_size_fallback)
    }

    /// The mode with the most pixels, for pictures.
    pub(crate) fn largest_mode(caps: &gst::Caps) -> Option<Size> {
        caps.iter()
            .filter_map(|cap| {
                Some(Size {
                    width: cap.get("width").ok()?,
                    height: cap.get("height").ok()?,
                })
            })
            .max_by_key(|size| i64::from(size.width) * i64::from(size.height))
    }

    fn best_resolution_for_fps(
        caps: &gst::Caps,
        framerate: gst::Fraction,
        frame_size: FrameSize,
    ) -> gst::Caps {
        let fixed_caps = crate::SUPPORTED_ENCODINGS
            .iter()
            .map(|encoding| {
                gst::Caps::builder(*encoding)
                    .field("framerate", framerate)
                    .build()
            })
            .collect::<gst::Caps>();
        let caps_with_format = caps.intersect_with_mode(&fixed_caps, gst::CapsIntersectMode::First);

        let mode = match frame_size {
            // We try to find the biggest height smaller than `MAX_HEIGHT`p.
            FrameSize::Video => best_mode(&caps_with_format),
            FrameSize::Largest => largest_mode(&caps_with_format),
        };
        if let Some(Size { height, width }) = mode {
            let fixed_res = crate::SUPPORTED_ENCODINGS
                .iter()
                .map(|encoding| {
                    gst::Caps::builder(*encoding)
                        .field("width", width)
                        .field("height", height)
                        .build()
                })
                .collect::<gst::Caps>();

            caps_with_format.intersect_with_mode(&fixed_res, gst::CapsIntersectMode::First)
        } else {
            caps_with_format
        }
    }

    fn sort_caps_for_preferred_formats(caps: gst::Caps) -> gst::Caps {
        let preferred_format_caps = crate::PREFERRED_FORMATS
            .iter()
            .map(|format| {
                gst::Caps::builder("video/x-raw")
                    .field("format", *format)
                    .build()
            })
            .collect::<gst::Caps>();

        let mut sorted_caps =
            preferred_format_caps.intersect_with_mode(&caps, gst::CapsIntersectMode::First);
        sorted_caps.merge(caps);
        sorted_caps
    }

    fn framerate_from_structure(structure: &gst::StructureRef) -> Option<gst::Fraction> {
        // TODO Handle gst::List and gst::Array
        if let Ok(framerate) = structure.get::<gst::Fraction>("framerate") {
            Some(framerate)
        } else if let Ok(range) = structure.get::<gst::FractionRange>("framerate") {
            Some(range.max())
        } else if let Ok(array) = structure.get::<gst::Array>("framerate") {
            array
                .iter()
                .filter_map(|s| s.get::<gst::Fraction>().ok())
                .filter(|frac| frac <= &gst::Fraction::new(crate::MAXIMUM_RATE, 1))
                .max()
        } else if let Ok(array) = structure.get::<gst::List>("framerate") {
            array
                .iter()
                .filter_map(|s| s.get::<gst::Fraction>().ok())
                .filter(|frac| frac <= &gst::Fraction::new(crate::MAXIMUM_RATE, 1))
                .max()
        } else {
            None
        }
    }

    /// Bitrate in kbit/s for recording the first structure of `caps`, scaled
    /// with its frame size and rate.
    pub(crate) fn recording_bitrate(caps: &gst::Caps) -> Option<u32> {
        const BITS_PER_PIXEL: f64 = 0.1;

        let structure = caps.structure(0)?;
        let width = structure.get::<i32>("width").ok()?;
        let height = structure.get::<i32>("height").ok()?;
        let (numerator, denominator): (i32, i32) = framerate_from_structure(structure)?.into();
        if numerator <= 0 || denominator <= 0 {
            return None;
        }

        let fps = f64::from(numerator) / f64::from(denominator);
        let bits = f64::from(width) * f64::from(height) * fps * BITS_PER_PIXEL;
        Some((bits / 1024.0).round() as u32)
    }

    // For each resolution and format we only keep the highest resolution.
    pub(crate) fn filter_caps(caps: gst::Caps, frame_size: FrameSize) -> gst::Caps {
        let mut best_caps = gst::Caps::new_empty();
        caps.iter().for_each(|s| {
            if let Some(framerate) = framerate_from_structure(s) {
                let best = best_resolution_for_fps(&caps, framerate, frame_size);
                let best_sorted = sort_caps_for_preferred_formats(best);
                best_caps.merge(best_sorted);
            }
        });

        best_caps.merge(caps);
        best_caps
    }
}

// Whether the system supports h264 video encoding.
pub fn is_h264_encoding_supported() -> bool {
    let registry = gst::Registry::get();
    registry.lookup_feature("openh264enc").is_some() || registry.lookup_feature("x264enc").is_some()
}

// Whether the system supports hardware video encoding for a given format.
pub fn is_hardware_encoding_supported(format: crate::VideoFormat) -> bool {
    let registry = gst::Registry::get();
    match format {
        crate::VideoFormat::H264Mp4 => {
            registry.lookup_feature("vah264lpenc").is_some()
                || registry.lookup_feature("vah264enc").is_some()
                || crate::hardware_encoder::is_accessible()
        }
        crate::VideoFormat::Vp8Webm => {
            registry.lookup_feature("vavp8lpenc").is_some()
                || registry.lookup_feature("vavp8enc").is_some()
        }
    }
}

/// Whether hardware encoding is the better choice as long as the user made none.
///
/// It is on a phone, where a software encoder keeps the whole CPU busy, if the encoder of the chip
/// can be used.
pub fn prefers_hardware_encoding() -> bool {
    crate::recording::is_economical() && crate::hardware_encoder::is_accessible()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_infrared() {
        gst::init().expect("Failed to initialize gst");

        let infrared_caps = [
            gst_video::VideoCapsBuilder::for_encoding("image/jpeg")
                .format(gst_video::VideoFormat::Gray8)
                .build(),
            gst_video::VideoCapsBuilder::new()
                .format(gst_video::VideoFormat::Gray8)
                .build(),
            [
                gst_video::VideoCapsBuilder::for_encoding("image/jpeg")
                    .format(gst_video::VideoFormat::Gray8)
                    .build(),
                gst_video::VideoCapsBuilder::for_encoding("video/x-raw")
                    .format(gst_video::VideoFormat::Gray8)
                    .build(),
            ]
            .into_iter()
            .collect(),
        ];
        let not_infrared_caps = [
            gst_video::VideoCapsBuilder::new()
                .format(gst_video::VideoFormat::Gray8)
                .format(gst_video::VideoFormat::Yv12)
                .build(),
            gst_video::VideoCapsBuilder::new()
                .format(gst_video::VideoFormat::Yv12)
                .build(),
            gst_video::VideoCapsBuilder::new().build(),
            [
                gst_video::VideoCapsBuilder::for_encoding("image/jpeg")
                    .format(gst_video::VideoFormat::Gray8)
                    .build(),
                gst_video::VideoCapsBuilder::for_encoding("video/x-raw").build(),
            ]
            .into_iter()
            .collect(),
        ];

        for cap in infrared_caps {
            assert!(caps::is_infrared(&cap));
        }

        for cap in not_infrared_caps {
            assert!(!caps::is_infrared(&cap));
        }
    }

    #[test]
    fn test_recording_bitrate() {
        gst::init().expect("Failed to initialize gst");

        let caps = |width, height, framerate| {
            gst_video::VideoCapsBuilder::new()
                .width(width)
                .height(height)
                .framerate(framerate)
                .build()
        };

        assert_eq!(
            caps::recording_bitrate(&caps(1280, 720, gst::Fraction::new(30, 1))),
            Some(2700)
        );
        assert_eq!(
            caps::recording_bitrate(&caps(2320, 1748, gst::Fraction::new(30, 1))),
            Some(11881)
        );
        assert_eq!(
            caps::recording_bitrate(&caps(1920, 1080, gst::Fraction::new(0, 1))),
            None
        );
        assert_eq!(
            caps::recording_bitrate(&gst_video::VideoCapsBuilder::new().build()),
            None
        );
    }

    #[test]
    fn test_limit_fps() {
        gst::init().expect("Failed to initialize gst");

        let good_caps = [
            gst_video::VideoCapsBuilder::new()
                .framerate(gst::Fraction::new(0, 1))
                .build(),
            gst_video::VideoCapsBuilder::new()
                .framerate(gst::Fraction::new(crate::MAXIMUM_RATE, 1))
                .build(),
            gst_video::VideoCapsBuilder::new()
                .framerate_range(
                    gst::Fraction::new(0, 1)..=gst::Fraction::new(crate::MAXIMUM_RATE, 1),
                )
                .build(),
            gst_video::VideoCapsBuilder::new().build(),
        ];

        let bad_caps = [gst_video::VideoCapsBuilder::new()
            .framerate(gst::Fraction::new(crate::MAXIMUM_RATE + 1, 1))
            .build()];

        for cap in good_caps {
            assert!(!caps::limit_fps(&cap).is_empty());
        }

        for cap in bad_caps {
            assert!(caps::limit_fps(&cap).is_empty());
        }
    }

    #[test]
    fn test_best_height() {
        gst::init().expect("Failed to initialize gst");

        let caps_1080 = [
            gst_video::VideoCapsBuilder::new()
                .width(1920)
                .height(1080)
                .build(),
            [
                gst_video::VideoCapsBuilder::new()
                    .width(1920)
                    .height(1080)
                    .build(),
                gst_video::VideoCapsBuilder::new()
                    .width(1920)
                    .height(1081)
                    .build(),
            ]
            .into_iter()
            .collect(),
            [
                gst_video::VideoCapsBuilder::new()
                    .width(1920)
                    .height(1079)
                    .build(),
                gst_video::VideoCapsBuilder::new()
                    .width(1920)
                    .height(1080)
                    .build(),
            ]
            .into_iter()
            .collect(),
            [
                gst_video::VideoCapsBuilder::new()
                    .width(2160)
                    .height(1080)
                    .build(),
                gst_video::VideoCapsBuilder::new()
                    .width(1920)
                    .height(1080)
                    .build(),
            ]
            .into_iter()
            .collect(),
        ];

        let caps_720 = [
            gst_video::VideoCapsBuilder::new()
                .width(1280)
                .height(720)
                .build(),
            [
                gst_video::VideoCapsBuilder::new()
                    .width(1280)
                    .height(720)
                    .build(),
                gst_video::VideoCapsBuilder::new()
                    .width(1280)
                    .height(1081)
                    .build(),
            ]
            .into_iter()
            .collect(),
            [
                gst_video::VideoCapsBuilder::new()
                    .width(1280)
                    .height(720)
                    .build(),
                gst_video::VideoCapsBuilder::new()
                    .width(1280)
                    .height(1080)
                    .build(),
            ]
            .into_iter()
            .collect(),
        ];

        let caps_fallback_4k = [
            gst_video::VideoCapsBuilder::new()
                .width(3840)
                .height(2160)
                .build(),
            [
                gst_video::VideoCapsBuilder::new()
                    .width(3840)
                    .height(2160)
                    .build(),
                gst_video::VideoCapsBuilder::new()
                    .width(640)
                    .height(360)
                    .build(),
            ]
            .into_iter()
            .collect(),
        ];

        let caps_fallback_small = [
            gst_video::VideoCapsBuilder::new()
                .width(640)
                .height(360)
                .build(),
            [
                gst_video::VideoCapsBuilder::new()
                    .width(640)
                    .height(360)
                    .build(),
                gst_video::VideoCapsBuilder::new()
                    .width(3840)
                    .height(2160)
                    .build(),
            ]
            .into_iter()
            .collect(),
        ];

        for cap in caps_1080 {
            assert_eq!(
                caps::best_mode(&cap),
                Some(Size {
                    width: 1920,
                    height: 1080
                })
            );
        }

        for cap in caps_720 {
            assert_eq!(
                caps::best_mode(&cap),
                Some(Size {
                    width: 1280,
                    height: 720
                })
            );
        }

        for cap in caps_fallback_4k {
            assert_eq!(
                caps::best_mode(&cap),
                Some(Size {
                    width: 3840,
                    height: 2160
                })
            );
        }

        for cap in caps_fallback_small {
            assert_eq!(
                caps::best_mode(&cap),
                Some(Size {
                    width: 640,
                    height: 360
                })
            );
        }
    }

    #[test]
    fn test_filter_caps_frame_size() {
        gst::init().expect("Failed to initialize gst");

        let camera = |sizes: &[(i32, i32)]| {
            sizes
                .iter()
                .map(|(width, height)| {
                    gst_video::VideoCapsBuilder::new()
                        .width(*width)
                        .height(*height)
                        .framerate(gst::Fraction::new(30, 1))
                        .build()
                })
                .collect::<gst::Caps>()
        };
        let chosen = |sizes: &[(i32, i32)], frame_size| {
            let caps = caps::filter_caps(camera(sizes), frame_size);
            let first = caps.structure(0).unwrap();
            (first.get("width").unwrap(), first.get("height").unwrap())
        };

        let phone = [
            (640, 480),
            (1920, 1080),
            (5120, 2160),
            (5120, 2880),
            (3840, 2400),
        ];
        assert_eq!(chosen(&phone, FrameSize::Video), (1920, 1080));
        assert_eq!(chosen(&phone, FrameSize::Largest), (5120, 2880));

        // More pixels count, not more width
        let wide = [(2960, 1440), (2560, 2048), (1920, 1080)];
        assert_eq!(chosen(&wide, FrameSize::Largest), (2560, 2048));

        // Only the order differs: the other sizes stay, for a camera that can't do the first
        let caps = |frame_size| caps::filter_caps(camera(&phone), frame_size);
        assert_eq!(caps(FrameSize::Video), caps(FrameSize::Largest));
        assert!(!caps(FrameSize::Video).is_strictly_equal(&caps(FrameSize::Largest)));

        let webcam = [(640, 480), (1280, 720)];
        assert_eq!(chosen(&webcam, FrameSize::Video), (1280, 720));
        assert_eq!(chosen(&webcam, FrameSize::Largest), (1280, 720));
    }
}
