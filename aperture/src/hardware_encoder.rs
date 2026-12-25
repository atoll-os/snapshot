// SPDX-FileCopyrightText: 2026 The Atoll authors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The H.264 encoder of a phone's chip, through V4L2.
//!
//! Its firmware can fail in ways a software encoder doesn't: it gives no error and no frame, or
//! doesn't let go when it is closed. So it is only used when
//! - its device can be opened. Systems close it on kernels where it is not safe, see
//!   [`is_accessible`],
//! - it has encoded a few frames in this run of the app, see [`test`],
//! - and it gives a frame soon after a recording starts. If not, the viewfinder starts the recording
//!   again in software.
//!
//! Every recording gets a freshly opened device, see [`Encoder`].

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gst::prelude::*;
use gtk::gio::prelude::FileExt;
use gtk::{gio, glib};

pub(crate) const NAME: &str = "v4l2h264enc";

/// How long a recording may go without its first encoded frame.
pub(crate) const START_TIMEOUT: Duration = Duration::from_millis(2500);

/// How long a recording may take to end, with the frames that still wait for the encoder.
pub(crate) const END_TIMEOUT: Duration = Duration::from_secs(3);

/// How long the file may take to be finished once it no longer waits for the encoder.
pub(crate) const FILE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long [`test`] may take, and to open or close the encoder.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(3);

/// The frames per second of a recording.
///
/// Cameras of PipeWire have caps with a variable rate, 0/1. With them the encoder of the OnePlus 6T
/// (Venus) never gives a frame.
const RATE: gst::Fraction = gst::Fraction::new_raw(30, 1);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trust {
    #[default]
    Untested,
    Testing,
    Works,
    Broken,
}

/// Runs what may hang in a thread of its own. None if it takes longer than `timeout`.
pub(crate) async fn off_main<T: Send + 'static>(
    timeout: Duration,
    run: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = futures_channel::oneshot::channel();
    std::thread::spawn(move || {
        // Nobody listens after the timeout
        let _ = sender.send(run());
    });
    glib::future_with_timeout(timeout, receiver)
        .await
        .ok()?
        .ok()
}

/// The encoder of the chip in a camerabin.
///
/// camerabin keeps the element and only sets it to READY after a recording, which leaves its device
/// open. Venus gives no frame of the next recording then. So camerabin may not change its state: it
/// is opened right before a recording and closed after it. Both may hang.
#[derive(Debug, Default, Clone)]
pub(crate) struct Encoder(Arc<EncoderState>);

#[derive(Debug, Default)]
struct EncoderState {
    element: Mutex<glib::WeakRef<gst::Element>>,
    /// Whether its queue is set up, see [`Encoder::detach_camera`]
    is_detached: AtomicBool,
    has_queued: AtomicBool,
    has_input: AtomicBool,
    has_output: AtomicBool,
    /// Counts the times it was asked to open, so that a late close doesn't close the next recording
    opened: AtomicU32,
    /// Held while the state changes
    changing: Mutex<()>,
}

impl Encoder {
    /// Takes charge of the encoder that encodebin adds to `camerabin`.
    pub(crate) fn watch(&self, camerabin: &gst::Element) {
        let state = self.0.clone();
        camerabin.connect("deep-element-added", false, move |args| {
            let element = args[2].get::<gst::Element>().unwrap();
            if !is_hardware_encoder(element.upcast_ref()) {
                return None;
            }
            element.set_locked_state(true);
            for (name, is_input) in [("sink", true), ("src", false)] {
                let state = state.clone();
                element.static_pad(name).unwrap().add_probe(
                    gst::PadProbeType::BUFFER,
                    move |_, _| {
                        let seen = if is_input {
                            &state.has_input
                        } else {
                            &state.has_output
                        };
                        seen.store(true, Ordering::Relaxed);
                        gst::PadProbeReturn::Ok
                    },
                );
            }
            state.is_detached.store(false, Ordering::Relaxed);
            state.element.lock().unwrap().set(Some(&element));
            None
        });
    }

    fn element(&self) -> Option<gst::Element> {
        self.0.element.lock().unwrap().upgrade()
    }

    /// Whether it got a frame since it was opened.
    pub(crate) fn has_input(&self) -> bool {
        self.0.has_input.load(Ordering::Relaxed)
    }

    /// Whether it gave a frame since it was opened.
    pub(crate) fn has_output(&self) -> bool {
        self.0.has_output.load(Ordering::Relaxed)
    }

    /// Opens it for a recording. To run in a thread.
    pub(crate) fn open(&self) -> impl FnOnce() -> bool + Send + 'static {
        let encoder = self.clone();
        self.0.opened.fetch_add(1, Ordering::Relaxed);
        self.0.has_queued.store(false, Ordering::Relaxed);
        self.0.has_input.store(false, Ordering::Relaxed);
        self.0.has_output.store(false, Ordering::Relaxed);
        move || {
            let _changing = encoder.0.changing.lock().unwrap();
            let Some(element) = encoder.element() else {
                return false;
            };
            if !encoder.0.is_detached.swap(true, Ordering::Relaxed) {
                encoder.detach_camera(&element);
            }
            // From NULL, whatever it was left in
            element.set_state(gst::State::Null).is_ok()
                && element.set_state(gst::State::Playing).is_ok()
        }
    }

    /// Closes it, unless it was opened again meanwhile. To run in a thread.
    pub(crate) fn close(&self) -> impl FnOnce() -> bool + Send + 'static {
        let encoder = self.clone();
        let opened = self.0.opened.load(Ordering::Relaxed);
        move || {
            let _changing = encoder.0.changing.lock().unwrap();
            if encoder.0.opened.load(Ordering::Relaxed) != opened {
                return true;
            }
            encoder
                .element()
                .is_none_or(|element| element.set_state(gst::State::Null).is_ok())
        }
    }

    /// Keeps an encoder that takes no frames from holding up the camera, and the preview with it.
    fn detach_camera(&self, element: &gst::Element) {
        let Some(queue) = queue_before(element) else {
            log::warn!("No queue before {NAME}");
            return;
        };
        // Drops frames when it is full
        queue.set_property_from_str("leaky", "upstream");
        // A query waits in the queue for all frames before it. Only the ones before the first frame
        // are answered: elements on the camera's side then use buffers of their own
        let state = self.0.clone();
        queue.static_pad("sink").unwrap().add_probe(
            gst::PadProbeType::BUFFER | gst::PadProbeType::QUERY_DOWNSTREAM,
            move |_, info| match &info.data {
                Some(gst::PadProbeData::Query(query))
                    if query.is_serialized() && state.has_queued.load(Ordering::Relaxed) =>
                {
                    gst::PadProbeReturn::Drop
                }
                Some(gst::PadProbeData::Buffer(_)) => {
                    state.has_queued.store(true, Ordering::Relaxed);
                    gst::PadProbeReturn::Ok
                }
                _ => gst::PadProbeReturn::Ok,
            },
        );
    }

    /// Ends the stream behind it, so that the file is finished without the frames it still has.
    pub(crate) fn skip(&self) {
        if let Some(pad) = self.element().and_then(|element| element.static_pad("src")) {
            std::thread::spawn(move || pad.push_event(gst::event::Eos::new()));
        }
    }
}

pub(crate) fn is_hardware_encoder(object: &gst::Object) -> bool {
    object
        .downcast_ref::<gst::Element>()
        .and_then(|element| element.factory())
        .is_some_and(|factory| factory.name() == NAME)
}

/// The queue in encodebin before the encoder, a few elements up behind the converters.
fn queue_before(encoder: &gst::Element) -> Option<gst::Element> {
    let mut element = encoder.clone();
    for _ in 0..20 {
        element = element.static_pad("sink")?.peer()?.parent_element()?;
        if element.factory().is_some_and(|f| f.name() == "queue") {
            return Some(element);
        }
    }
    None
}

/// Whether there is an encoder and its device can be opened.
///
/// This asks for the permissions and doesn't open the device, as that alone starts a session in the
/// firmware. GStreamer doesn't list an encoder whose device it can't open, but its list may be older
/// than the permissions.
pub(crate) fn is_accessible() -> bool {
    let Some(factory) = gst::ElementFactory::find(NAME) else {
        return false;
    };
    let Ok(encoder) = factory.create().build() else {
        return false;
    };
    encoder
        .property::<Option<String>>("device")
        .is_some_and(|device| can_open(&device))
}

fn can_open(device: &str) -> bool {
    let (read, write) = (
        gio::FILE_ATTRIBUTE_ACCESS_CAN_READ,
        gio::FILE_ATTRIBUTE_ACCESS_CAN_WRITE,
    );
    gio::File::for_path(device)
        .query_info(
            &format!("{read},{write}"),
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        )
        .is_ok_and(|info| info.boolean(read) && info.boolean(write))
}

/// The bitrate in bit/s for frames of a size, 30 per second: 16 Mbit/s for 1080p and 8 for 720p.
///
/// 2.25 times the pixels get twice the bits, as small frames need more for each pixel. This is about
/// twice what x264enc gets on a phone (9.1 and 4.1 Mbit/s), as an encoder in hardware tries less to
/// save bits. It is also below the 20 Mbit/s that level 4 allows in every profile.
///
/// Venus only keeps to it with atoll-os/linux-fajita#32. Without, it gave 127 Mbit/s for 16.
fn bitrate((width, height): (i32, i32)) -> i32 {
    let size = f64::from(width) * f64::from(height) / (1920.0 * 1080.0);
    let mbits = 16.0 * size.powf(2_f64.ln() / 2.25_f64.ln());
    (mbits * 10.0).round() as i32 * 100_000
}

/// The encoder's settings for frames of `size`.
pub(crate) fn controls(size: (i32, i32)) -> gst::Structure {
    gst::Structure::builder("controls")
        .field("video_bitrate", bitrate(size))
        .build()
}

/// The caps of a recording's stream.
///
/// The encoder picks the lowest level it offers if there is none, or a range.
pub(crate) fn stream_caps((width, height): (i32, i32)) -> gst::Caps {
    // Level 4 ends at 1920x1088 with 30 frames per second
    let level = if width * height <= 1920 * 1088 {
        "4"
    } else {
        "5.1"
    };
    gst::Caps::builder("video/x-h264")
        .field("level", level)
        .build()
}

/// The caps of the frames that go into the encoder.
pub(crate) fn frame_caps() -> gst::Caps {
    gst::Caps::builder("video/x-raw")
        .field("framerate", RATE)
        .build()
}

/// Encodes a few frames of 1080p, from start to end, to see whether the encoder works.
///
/// In a thread of its own: if the encoder doesn't let go, only that thread hangs.
pub(crate) async fn test() -> bool {
    match off_main(TIMEOUT, encode_test_frames).await {
        Some(Ok(())) => {
            log::info!("{NAME} works");
            true
        }
        Some(Err(err)) => {
            log::warn!("{NAME} doesn't work, recording in software: {err}");
            false
        }
        None => {
            log::warn!("{NAME} hangs, recording in software");
            false
        }
    }
}

fn encode_test_frames() -> Result<(), glib::Error> {
    let error = |text: &str| glib::Error::new(gst::CoreError::Failed, text);
    let size = (1920, 1080);

    let pipeline = gst::parse::launch(&format!(
        "videotestsrc num-buffers=15 ! capsfilter name=frames ! {NAME} name=encoder ! \
         capsfilter name=stream ! fakesink name=sink sync=false"
    ))?
    .downcast::<gst::Pipeline>()
    .unwrap();
    let mut frames = frame_caps();
    {
        let frames = frames.make_mut();
        frames.set("format", "NV12");
        frames.set("width", size.0);
        frames.set("height", size.1);
    }
    let element = |name| pipeline.by_name(name).unwrap();
    element("frames").set_property("caps", frames);
    element("stream").set_property("caps", stream_caps(size));
    element("encoder").set_property("extra-controls", controls(size));

    let result = pipeline
        .set_state(gst::State::Playing)
        .map_err(|err| error(&err.to_string()))
        .and_then(|_| {
            let message = pipeline.bus().unwrap().timed_pop_filtered(
                gst::ClockTime::from_mseconds(TIMEOUT.as_millis() as u64),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            );
            match message.as_ref().map(|message| message.view()) {
                Some(gst::MessageView::Error(err)) => Err(err.error()),
                Some(_)
                    if element("sink")
                        .property::<Option<gst::Sample>>("last-sample")
                        .is_none() =>
                {
                    Err(error("no frame"))
                }
                Some(_) => Ok(()),
                None => Err(error("no end")),
            }
        });
    // Before the answer: a recording may come right after it
    pipeline
        .set_state(gst::State::Null)
        .map_err(|err| error(&err.to_string()))?;
    result
}

/// An encoder with the name of the chip's, and with its habits.
#[cfg(test)]
pub(crate) mod fake {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Mutex, MutexGuard, OnceLock};

    use gst::subclass::prelude::*;

    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Behaviour {
        /// Frames with a constant rate, else none
        Works,
        /// Takes frames and gives none
        Silent,
        Error,
        /// Never comes back from a frame, so the pipeline can't be stopped
        Hangs,
    }

    static LOCK: Mutex<()> = Mutex::new(());
    static BEHAVIOUR: Mutex<Behaviour> = Mutex::new(Behaviour::Works);
    static DEVICE: Mutex<String> = Mutex::new(String::new());
    static FACTORY: OnceLock<gst::PluginFeature> = OnceLock::new();
    static CONTROLS: Mutex<Option<gst::Structure>> = Mutex::new(None);
    static ENCODED: AtomicU32 = AtomicU32::new(0);

    mod imp {
        use std::sync::LazyLock;

        use super::*;

        #[derive(Default)]
        pub struct FakeEncoder;

        #[glib::object_subclass]
        impl ObjectSubclass for FakeEncoder {
            const NAME: &'static str = "ApertureFakeEncoder";
            type Type = super::FakeEncoder;
            type ParentType = gst::Bin;
        }

        impl ObjectImpl for FakeEncoder {
            fn properties() -> &'static [glib::ParamSpec] {
                static PROPERTIES: LazyLock<Vec<glib::ParamSpec>> = LazyLock::new(|| {
                    vec![
                        glib::ParamSpecString::builder("device").read_only().build(),
                        glib::ParamSpecBoxed::builder::<gst::Structure>("extra-controls").build(),
                    ]
                });
                &PROPERTIES
            }

            fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
                match pspec.name() {
                    "device" => DEVICE.lock().unwrap().to_value(),
                    _ => None::<gst::Structure>.to_value(),
                }
            }

            fn set_property(&self, _id: usize, value: &glib::Value, _pspec: &glib::ParamSpec) {
                *CONTROLS.lock().unwrap() = value.get().unwrap();
            }

            fn constructed(&self) {
                self.parent_constructed();

                ENCODED.store(0, Ordering::SeqCst);
                *CONTROLS.lock().unwrap() = None;
                let obj = self.obj();
                let encoder = gst::ElementFactory::make("x264enc")
                    .property_from_str("tune", "zerolatency")
                    .property_from_str("speed-preset", "ultrafast")
                    .build()
                    .unwrap();
                obj.add(&encoder).unwrap();
                for (name, template) in ["sink", "src"].iter().zip(["sink", "src"]) {
                    let pad = encoder.static_pad(name).unwrap();
                    let template = obj.pad_template(template).unwrap();
                    let ghost = gst::GhostPad::from_template_with_target(&template, &pad).unwrap();
                    obj.add_pad(&ghost).unwrap();
                }

                encoder.static_pad("sink").unwrap().add_probe(
                    gst::PadProbeType::BUFFER,
                    glib::clone!(
                        #[weak]
                        obj,
                        #[upgrade_or]
                        gst::PadProbeReturn::Drop,
                        move |pad, _| {
                            let behaviour = *BEHAVIOUR.lock().unwrap();
                            let caps = pad.current_caps().unwrap();
                            let rate = caps.structure(0).unwrap().get::<gst::Fraction>("framerate");
                            match behaviour {
                                Behaviour::Works if rate.is_ok_and(|rate| rate.numer() > 0) => {
                                    gst::PadProbeReturn::Ok
                                }
                                Behaviour::Works | Behaviour::Silent => gst::PadProbeReturn::Drop,
                                Behaviour::Error => {
                                    gst::element_error!(
                                        obj,
                                        gst::StreamError::Encode,
                                        ["Failed to process frame"]
                                    );
                                    gst::PadProbeReturn::Drop
                                }
                                Behaviour::Hangs => loop {
                                    std::thread::park();
                                },
                            }
                        }
                    ),
                );
                encoder
                    .static_pad("src")
                    .unwrap()
                    .add_probe(gst::PadProbeType::BUFFER, |_, _| {
                        ENCODED.fetch_add(1, Ordering::SeqCst);
                        gst::PadProbeReturn::Ok
                    });
            }
        }

        impl GstObjectImpl for FakeEncoder {}

        impl ElementImpl for FakeEncoder {
            fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
                static METADATA: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
                    gst::subclass::ElementMetadata::new(
                        "Fake V4L2 encoder",
                        "Codec/Encoder/Video/Hardware",
                        "x264enc with the habits of a chip's encoder",
                        "The Atoll authors",
                    )
                });
                Some(&METADATA)
            }

            fn pad_templates() -> &'static [gst::PadTemplate] {
                static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
                    let template = |name, direction, caps: &str| {
                        let caps = caps.parse::<gst::Caps>().unwrap();
                        gst::PadTemplate::new(name, direction, gst::PadPresence::Always, &caps)
                            .unwrap()
                    };
                    vec![
                        template("sink", gst::PadDirection::Sink, "video/x-raw,format=NV12"),
                        template(
                            "src",
                            gst::PadDirection::Src,
                            "video/x-h264,stream-format=byte-stream,alignment=au",
                        ),
                    ]
                });
                &TEMPLATES
            }
        }

        impl BinImpl for FakeEncoder {}
    }

    glib::wrapper! {
        pub struct FakeEncoder(ObjectSubclass<imp::FakeEncoder>)
            @extends gst::Bin, gst::Element, gst::Object;
    }

    /// The frames the last encoder gave
    pub(crate) fn encoded() -> u32 {
        ENCODED.load(Ordering::SeqCst)
    }

    pub(crate) struct Fake {
        _lock: MutexGuard<'static, ()>,
    }

    impl Fake {
        pub(crate) fn set_device(&self, device: &str) {
            *DEVICE.lock().unwrap() = device.to_owned();
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let registry = gst::Registry::get();
            if let Some(feature) = registry.lookup_feature(NAME) {
                registry.remove_feature(&feature);
            }
        }
    }

    /// The settings of the last encoder
    pub(crate) fn last_controls() -> Option<gst::Structure> {
        CONTROLS.lock().unwrap().clone()
    }

    /// For tests that depend on which encoders there are and how they are ranked: both are the same for
    /// all tests, which run at the same time.
    pub(crate) fn lock_encoders() -> MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// Puts the encoder into the registry, for one test at a time. None without x264enc.
    pub(crate) fn install(behaviour: Behaviour) -> Option<Fake> {
        let lock = lock_encoders();
        if gst::ElementFactory::find("x264enc").is_none() {
            eprintln!("skipped: needs x264enc");
            return None;
        }
        *BEHAVIOUR.lock().unwrap() = behaviour;
        // Always the same factory: the class keeps the first one, also when it is gone
        let factory = FACTORY.get_or_init(|| {
            gst::Element::register(None, NAME, gst::Rank::NONE, FakeEncoder::static_type())
                .unwrap();
            gst::Registry::get().lookup_feature(NAME).unwrap()
        });
        factory.set_rank(gst::Rank::NONE);
        gst::Registry::get().add_feature(factory).unwrap();
        let fake = Fake { _lock: lock };
        fake.set_device("/dev/null");
        Some(fake)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    use super::fake::Behaviour;
    use super::*;

    fn tested(behaviour: Behaviour) -> Option<bool> {
        gst::init().expect("Failed to initialize gst");
        let _fake = fake::install(behaviour)?;
        let start = Instant::now();
        let context = glib::MainContext::new();
        let works = context
            .with_thread_default(|| context.block_on(test()))
            .unwrap();
        assert!(start.elapsed() < TIMEOUT + Duration::from_secs(2));
        Some(works)
    }

    #[test]
    fn test_test() {
        assert!(tested(Behaviour::Works).unwrap_or(true));
        assert!(!tested(Behaviour::Error).unwrap_or(false));
        assert!(!tested(Behaviour::Silent).unwrap_or(false));
        assert!(!tested(Behaviour::Hangs).unwrap_or(false));
    }

    #[test]
    fn test_is_accessible() {
        gst::init().expect("Failed to initialize gst");
        let Some(fake) = fake::install(Behaviour::Works) else {
            return;
        };
        assert!(is_accessible());

        fake.set_device("/dev/a-node-that-is-not-there");
        assert!(!is_accessible());

        // As atoll-phone's udev rule closes it
        let node = std::env::temp_dir().join(format!("aperture-{}", std::process::id()));
        std::fs::write(&node, "").unwrap();
        fake.set_device(node.to_str().unwrap());
        assert!(is_accessible());
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root may open it nevertheless
        if std::fs::File::open(&node).is_err() {
            assert!(!is_accessible());
        } else {
            eprintln!("skipped: a closed node, as this is root");
        }
        std::fs::remove_file(&node).unwrap();

        // Nor is one that GStreamer doesn't list, as it can't open the device
        fake.set_device("/dev/null");
        let registry = gst::Registry::get();
        registry.remove_feature(&registry.lookup_feature(NAME).unwrap());
        assert!(!is_accessible());
    }

    #[test]
    fn test_bitrate() {
        assert_eq!(bitrate((1920, 1080)), 16_000_000);
        assert_eq!(bitrate((1080, 1920)), 16_000_000);
        assert_eq!(bitrate((1280, 720)), 8_000_000);
        assert_eq!(bitrate((640, 480)), 3_100_000);
    }

    #[test]
    fn test_stream_caps() {
        gst::init().expect("Failed to initialize gst");
        let level = |size| {
            let caps = stream_caps(size);
            caps.structure(0).unwrap().get::<String>("level").unwrap()
        };
        assert_eq!(level((1920, 1080)), "4");
        assert_eq!(level((1080, 1920)), "4");
        assert_eq!(level((3840, 2160)), "5.1");
    }
}
