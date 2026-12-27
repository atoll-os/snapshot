// SPDX-License-Identifier: GPL-3.0-or-later
use std::cell::{OnceCell, RefCell};
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use gst::prelude::*;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, gio, glib, graphene};

use crate::VideoFormat;
use crate::ViewfinderState;
use crate::code_detector::QrCodeDetector;
use crate::hardware_encoder;
use crate::recording;
use crate::utils::FrameSize;
use crate::zoom::ZoomFilter;

/// Default bitrate
///
/// This is the Gstreamer 1.26 default value for x264enc, chosen as reasonable compromise between
/// quality and file size. Candidate for a preference. Recordings with larger frames get more, see
/// [`crate::utils::caps::recording_bitrate`].
const DEFAULT_BITRATE: u32 = 2048;
const PROVIDER_TIMEOUT: u64 = 2;
/// How long to wait for other cameras after the first one. They come one by one, in any order.
const CAMERAS_DELAY: std::time::Duration = std::time::Duration::from_millis(100);
/// The largest digital zoom of a [`Viewfinder`]
pub const MAXIMUM_ZOOM: f64 = 4.0;

/// How long a new pipeline waits for the camera of the one before.
const RELEASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// The GStreamer side of the viewfinder.
///
/// There is a new one when the encoder of the chip hangs: the old one can't be used or even stopped
/// then, see [`retire`].
#[derive(Debug)]
pub(crate) struct Pipeline {
    camerabin: gst::Element,
    tee: crate::PipelineTee,
    zoom_filters: [ZoomFilter; 2],
    camera_element: OnceCell<gst::Element>,
    capsfilter: OnceCell<gst::Element>,
    encoder: hardware_encoder::Encoder,
    /// Whether the current recording got a frame from the camera
    has_frame: Arc<AtomicBool>,
    bus_watch: RefCell<Option<gst::bus::BusWatchGuard>>,
}

#[derive(Debug)]
enum StateChangeState {
    Equal,
    Differ,
    Error,
    NotDone,
}

mod imp {
    use std::cell::Cell;
    use std::cell::OnceCell;
    use std::cell::RefCell;

    use glib::Properties;

    use super::*;

    #[derive(Debug, Default, Properties)]
    #[properties(wrapper_type = super::Viewfinder)]
    pub struct Viewfinder {
        #[property(get, explicit_notify, default)]
        state: Cell<ViewfinderState>,
        #[property(get = Self::detect_codes, set = Self::set_detect_codes, explicit_notify)]
        detect_codes: Cell<bool>,
        #[property(get, set = Self::set_camera, nullable, explicit_notify)]
        camera: RefCell<Option<crate::Camera>>,
        #[property(get = Self::is_recording, name = "is-recording", type = bool)]
        pub is_recording_video: RefCell<Option<PathBuf>>,
        #[property(get, set = Self::set_disable_audio_recording, explicit_notify)]
        disable_audio_recording: Cell<bool>,
        #[property(get, set = Self::set_video_format, explicit_notify, default)]
        video_format: Cell<VideoFormat>,
        #[property(get, set = Self::set_enable_hw_encoding, explicit_notify)]
        enable_hw_encoding: Cell<bool>,
        #[property(get = Self::zoom, set = Self::set_zoom, explicit_notify, minimum = 1.0, maximum = MAXIMUM_ZOOM, default = 1.0)]
        zoom: Cell<f64>,
        #[property(get, set = Self::set_large_pictures, explicit_notify)]
        large_pictures: Cell<bool>,
        /// Whether the application stopped the stream
        pub is_stopped: Cell<bool>,

        pub qrcode_branch: RefCell<Option<gst::Element>>,
        pub devices: OnceCell<crate::DeviceProvider>,
        pub camera_src: RefCell<Option<gst::Element>>,
        pub(crate) pipeline: RefCell<Option<Rc<Pipeline>>>,

        pub is_stopping_recording: Cell<bool>,
        pub is_taking_picture: Cell<bool>,
        /// Whether the first camera is there and others may follow
        pub waits_for_cameras: Cell<bool>,
        /// What is known about the encoder of the chip
        pub(crate) hardware_trust: Cell<hardware_encoder::Trust>,
        /// Whether recordings are set up for the encoder of the chip
        pub uses_hardware: Cell<bool>,
        /// Whether that encoder is being closed after a recording
        pub is_closing_encoder: Cell<bool>,
        /// Whether to stop the pipeline when the encoder is closed
        pub stops_when_closed: Cell<bool>,
        /// Whether camerabin was told to start the current recording
        pub is_capturing: Cell<bool>,
        /// The number of recordings, to tell a late timeout from one for the current recording
        pub recordings: Cell<u32>,
        /// The camera to use when the recording has ended
        pub next_camera: RefCell<Option<Option<crate::Camera>>>,
        pub is_front_camera: Cell<bool>,
        /// The camera's image-orientation tag, from its mounting
        pub camera_orientation: Arc<Mutex<Option<String>>>,
        /// iio-sensor-proxy, with the accelerometer claimed while the stream runs
        pub sensor_proxy: RefCell<Option<gio::DBusProxy>>,
        pub wants_accelerometer: Cell<bool>,
        pub claiming_accelerometer: Cell<bool>,
        /// The turn of the device that the screen is laid out for, in degrees
        pub display_rotation: Cell<u32>,
        pub display_rotation_watch: RefCell<Option<gio::SignalSubscription>>,

        pub timeout_handler: RefCell<Option<glib::SourceId>>,

        pub picture: gtk::Picture,
        pub offload: gtk::GraphicsOffload,
    }

    impl Viewfinder {
        pub(crate) fn pipeline(&self) -> Rc<Pipeline> {
            self.pipeline.borrow().clone().unwrap()
        }

        pub fn camerabin(&self) -> gst::Element {
            self.pipeline().camerabin.clone()
        }

        /// Whether the encoder of the chip is in use. The pipeline may not stop then.
        pub(crate) fn is_encoder_busy(&self) -> bool {
            self.uses_hardware.get()
                && (self.is_recording_video.borrow().is_some() || self.is_closing_encoder.get())
        }

        pub(crate) fn set_state(&self, state: ViewfinderState) {
            if state != self.state.replace(state) {
                self.obj().notify_state();
            }
        }

        fn is_recording(&self) -> bool {
            self.is_recording_video.borrow().is_some()
        }

        fn detect_codes(&self) -> bool {
            self.qrcode_branch.borrow().is_some()
        }

        fn set_detect_codes(&self, value: bool) {
            if value == self.detect_codes.replace(value) {
                return;
            }

            if value {
                self.add_qrcode_branch();
            } else if let Some(qrcode_branch) = self.qrcode_branch.take() {
                self.pipeline().tee.remove_branch(&qrcode_branch);
            }

            self.obj().notify_detect_codes();
        }

        pub(crate) fn add_qrcode_branch(&self) {
            match create_qrcode_bin() {
                Ok(qrcode_branch) => {
                    self.pipeline().tee.add_branch(&qrcode_branch);
                    self.qrcode_branch.replace(Some(qrcode_branch));
                }
                Err(err) => {
                    log::error!("Could not create qrcode element: {err}");
                }
            }
        }

        /// Sets the camera that the `ApertureViewfinder` will use.
        fn set_camera(&self, camera: Option<crate::Camera>) {
            let obj = self.obj();

            if self.is_stopping_recording.get() {
                log::debug!("Setting the camera when the recording has ended");
                self.next_camera.replace(Some(camera));
                return;
            }

            if !matches!(obj.state(), ViewfinderState::Ready | ViewfinderState::Error) {
                log::error!("Could not set camera, the viewfinder is not ready");
                return;
            }

            if self.is_taking_picture.get() {
                log::error!("Could not set camera, where are taking a picture");
                return;
            }

            if self.is_recording_video.borrow().is_some() {
                log::error!("Could not set camera, there is a recording in progress");
                return;
            }

            if camera == self.camera.replace(camera.clone()) {
                return;
            }

            // We reset to READY if we landed on the ERROR state on the previous
            // camera.
            if matches!(obj.state(), ViewfinderState::Error) {
                if self
                    .devices
                    .get()
                    .and_then(|devices| devices.camera(0))
                    .is_some()
                {
                    self.set_state(ViewfinderState::Ready);
                } else {
                    self.set_state(ViewfinderState::NoCameras);
                }
            }

            // The current state is PAUSED if there was an error on the previous camera.
            if obj.is_realized()
                && matches!(
                    self.camerabin().current_state(),
                    gst::State::Playing | gst::State::Paused
                )
            {
                obj.halt_stream();
            }

            if let Some(camera) = camera
                && let Err(err) = obj.setup_camera_element(&camera)
            {
                log::error!("Could not reconfigure camera element: {err}");
                self.set_state(ViewfinderState::Error);
            }

            obj.setup_recording();

            if obj.is_realized() && matches!(obj.state(), ViewfinderState::Ready) {
                obj.resume_stream();
            }

            obj.notify_camera();
        }

        fn set_disable_audio_recording(&self, value: bool) {
            let obj = self.obj();

            if value != self.disable_audio_recording.replace(value) {
                obj.reset_pipeline();
                obj.notify_disable_audio_recording();
            }
        }

        fn set_video_format(&self, video_format: VideoFormat) {
            let obj = self.obj();

            if video_format != self.video_format.replace(video_format) {
                obj.reset_pipeline();
                obj.notify_video_format();
            }
        }

        fn zoom(&self) -> f64 {
            self.zoom.get().max(1.0)
        }

        fn set_zoom(&self, zoom: f64) {
            let zoom = zoom.clamp(1.0, MAXIMUM_ZOOM);
            if zoom == self.zoom() {
                return;
            }

            self.zoom.set(zoom);
            for filter in &self.pipeline().zoom_filters {
                filter.set_zoom(zoom);
            }
            self.obj().queue_draw();
            self.obj().notify_zoom();
        }

        fn set_large_pictures(&self, value: bool) {
            let obj = self.obj();

            if value != self.large_pictures.replace(value) {
                obj.update_preview_scaling();
                obj.update_frame_size();
                obj.notify_large_pictures();
            }
        }

        fn set_enable_hw_encoding(&self, value: bool) {
            let obj = self.obj();

            if value != self.enable_hw_encoding.replace(value) {
                // Another chance when it is switched on again
                if self.hardware_trust.get() == hardware_encoder::Trust::Broken {
                    self.hardware_trust.set(hardware_encoder::Trust::Untested);
                }
                match self.video_format.get() {
                    VideoFormat::Vp8Webm => (),
                    VideoFormat::H264Mp4 => obj.reset_pipeline(),
                }
                obj.notify_enable_hw_encoding();
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Viewfinder {
        const NAME: &'static str = "ApertureViewfinder";
        const FINAL: bool = true;
        type Type = super::Viewfinder;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for Viewfinder {
        fn constructed(&self) {
            self.parent_constructed();

            crate::ensure_init();

            let obj = self.obj();

            self.picture
                .set_accessible_role(gtk::AccessibleRole::Presentation);
            self.picture.set_hexpand(true);
            self.picture.set_vexpand(true);

            self.offload.set_child(Some(&self.picture));
            self.offload.set_parent(&*obj);
            self.offload.set_black_background(true);

            obj.create_pipeline();

            let devices = crate::DeviceProvider::instance();

            self.devices.set(devices.clone()).unwrap();

            if devices.started() {
                obj.init();
            } else {
                devices.connect_started_notify(glib::clone!(
                    #[weak]
                    obj,
                    move |_| {
                        obj.init();
                    }
                ));
            }

            devices.connect_camera_added(glib::clone!(
                #[weak]
                obj,
                move |_, camera| match obj.state() {
                    ViewfinderState::NoCameras | ViewfinderState::Loading => {
                        obj.start_with_first_camera();
                    }
                    ViewfinderState::Error => {
                        obj.imp().set_state(ViewfinderState::Ready);
                        obj.set_camera(Some(camera.clone()));
                    }
                    ViewfinderState::Ready => (),
                }
            ));

            devices.connect_camera_removed(glib::clone!(
                #[weak]
                obj,
                move |devices, camera| {
                    let imp = obj.imp();
                    if Some(camera) == imp.camera.borrow().as_ref() {
                        obj.cancel_current_operation();

                        let next_camera = devices.first_camera();
                        let is_none = next_camera.is_none();
                        obj.set_camera(next_camera);
                        if is_none {
                            obj.imp().set_state(ViewfinderState::NoCameras);
                        }
                    }
                }
            ));

            obj.setup_recording();
            obj.watch_display_rotation();
        }

        fn dispose(&self) {
            if self.is_recording_video.borrow().is_some()
                && let Err(err) = self.obj().stop_recording()
            {
                log::error!("Could not stop recording: {err}");
            }
            if self.is_encoder_busy() {
                drop(retire(self.pipeline()));
            } else if let Err(err) = self.camerabin().set_state(gst::State::Null) {
                log::error!("Could not stop camerabin: {err}");
            }
            self.obj().release_accelerometer();

            self.offload.unparent();
        }

        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: LazyLock<Vec<glib::subclass::Signal>> = LazyLock::new(|| {
                vec![
                    // These are emitted whenever the saving process finishes,
                    // successful or not.
                    glib::subclass::Signal::builder("picture-done")
                        .param_types([Option::<gio::File>::static_type()])
                        .build(),
                    glib::subclass::Signal::builder("recording-done")
                        .param_types([Option::<gio::File>::static_type()])
                        .build(),
                    glib::subclass::Signal::builder("code-detected")
                        .param_types([glib::Bytes::static_type()])
                        .build(),
                ]
            });
            SIGNALS.as_ref()
        }
    }

    impl WidgetImpl for Viewfinder {
        fn realize(&self) {
            self.parent_realize();

            if matches!(self.obj().state(), ViewfinderState::Ready) {
                log::debug!("Viewfinder realized: starting stream");
                self.obj().resume_stream();
            }
        }

        fn unrealize(&self) {
            log::debug!("Viewfinder unrealized: stopping stream");
            self.obj().halt_stream();

            self.parent_unrealize();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let zoom = self.zoom() as f32;
            let zooms = zoom > 1.0 && self.obj().aspect_ratio() > 0.0;
            if zooms {
                // Show what a capture will have: the frame stays as large as it is.
                let (width, height) = (self.obj().width() as f32, self.obj().height() as f32);
                let frame = fit(width, height, self.obj().aspect_ratio() as f32);
                let (x, y) = (width / 2.0, height / 2.0);

                snapshot.append_color(
                    &gtk::gdk::RGBA::BLACK,
                    &graphene::Rect::new(0.0, 0.0, width, height),
                );
                snapshot.push_clip(&frame);
                snapshot.save();
                snapshot.translate(&graphene::Point::new(x, y));
                snapshot.scale(zoom, zoom);
                snapshot.translate(&graphene::Point::new(-x, -y));
            }

            if self.is_front_camera.get() {
                let w = self.obj().width() as f32;
                snapshot.save();
                snapshot.translate(&graphene::Point::new(w, 0.0));
                snapshot.scale(-1.0, 1.0);
                self.parent_snapshot(snapshot);
                snapshot.restore();
            } else {
                self.parent_snapshot(snapshot);
            }

            if zooms {
                snapshot.restore();
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    /// A GTK widget for displaying a camera feed and taking pictures and videos from it.
    ///
    /// The viewfinder is the main widget in Aperture, and is responsible for displaying a camera
    /// feed in your UI; along with using that camera feed to do useful tasks, like take pictures,
    /// record video, and detect barcodes.
    ///
    /// The viewfinder does not contain any camera controls, these must be implemented yourself.
    ///
    ///
    /// ## Properties
    ///
    ///
    /// #### `state`
    ///  The current viewfinder state.
    /// The state indicates what the viewfinder is currently doing, or sometimes that an error has
    /// occurred. Many operations, such as taking a picture, require that the viewfinder be in the
    /// [`ViewfinderState::Ready`][crate::ViewfinderState::Ready] state.
    ///
    ///  Readable
    ///
    ///
    /// #### `detect-codes`
    ///  Whether the viewfinder should detect codes.
    /// When a code is detected, the [`code-detected`](#code-detected) signal will be emitted.
    ///
    ///  Readable | Writable
    ///
    /// ### `video-format`
    /// The video format for recordings. `[crate::is_h264_encoding_supported]`
    /// can be used to detect whether there is h264 support.
    ///
    ///  Readable | Writable
    ///
    /// ### `enable-hw-encoding`
    /// Whether to enable hardware video encoding.
    /// `[crate::is_hardware_encoding_supported]` can be used to detect whether
    /// the system supports hardware encoding for a given format.
    ///
    ///  Readable | Writable
    ///
    /// #### `zoom`
    /// The digital zoom of the preview, of pictures and of recordings, from 1 to 4. Pictures are
    /// cropped and not scaled up; recordings keep their size, also when the zoom changes meanwhile.
    ///
    ///  Readable | Writable
    ///
    /// #### `large-pictures`
    /// Whether the camera streams its largest size, for pictures with all pixels it has, and not one
    /// with at most 1080 lines. Changing it restarts the stream if the camera has a larger size. Turn
    /// it off before recording: the encoders are set up for the smaller size. If a picture is being
    /// taken or a recording ends, it changes afterwards.
    ///
    ///  Readable | Writable
    ///
    /// #### `camera`
    ///  The camera that is currently being used.
    /// The [`DeviceProvider`][crate::DeviceProvider] handles obtaining new cameras,
    /// do not create cameras yourself.
    ///
    /// To safely switch cameras, the current [`fn@Viewfinder::state`] must be in [`ViewfinderState::Ready`][crate::ViewfinderState::Ready].
    /// This is because switching camera sources would interrupt most active operations, if any are present.
    ///
    ///  Readable | Nullable
    ///
    ///
    /// ## Signals
    ///
    ///
    /// #### `picture-done`
    ///  This signal is emitted after a picture has been taken and saved.
    /// Note that this signal is emitted even if saving the picture failed, and should not be used
    /// to detect if the picture was successfully saved.
    ///
    ///
    /// #### `recording-done`
    ///  This signal is emitted after a recording has finished and been saved.
    /// Note that this signal is emitted even if saving the recording failed, and should not be used
    /// to detect if the recoding was successfully saved.
    ///
    ///
    /// #### `code-detected`
    ///  This signal is emitted when a barcode is detected in the camera feed.
    /// This will only be emitted if [`detect-codes`](#detect-codes) is `true`.
    ///
    /// Barcodes are only detected when they appear on the feed, not on every frame when they are visible.
    ///
    /// # Implements
    ///
    /// [`gtk::prelude::WidgetExt`][trait@gtk::prelude::WidgetExt], [`glib::ObjectExt`][trait@gtk::glib::ObjectExt]
    pub struct Viewfinder(ObjectSubclass<imp::Viewfinder>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for Viewfinder {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Viewfinder {
    /// Creates a new [`Viewfinder`][crate::Viewfinder]
    ///
    /// # Returns
    ///
    /// a new Viewfinder
    pub fn new() -> Self {
        Self::default()
    }

    /// Gets the aspect ratio of the camera output.
    ///
    /// # Returns
    ///
    /// an aspect ratio calculated with width/height, or 0 for no valid aspect
    /// ratio.
    pub fn aspect_ratio(&self) -> f64 {
        let imp = self.imp();
        if let Some(paintable) = imp.picture.paintable() {
            paintable.intrinsic_aspect_ratio()
        } else {
            0.0
        }
    }

    /// Takes a picture.
    ///
    /// The recording will be saved to `location`. This method throws an error
    /// if:
    ///  - we are already recording or taking a picture
    ///  - the [`fn@Viewfinder::state`] of the camera is not
    ///    [`ViewfinderState::Ready`][crate::ViewfinderState::Ready].
    ///
    /// This operation may take a while. The resolution might be changed
    /// temporarily, autofocusing might take place, etc. Basically
    /// everything you'd expect to happen when you click the photo button in
    /// a camera app.
    ///
    /// The [`picture-done`](#picture-done) signal will be emitted when this
    /// operation ends.
    pub fn take_picture<P: AsRef<Path>>(&self, location: P) -> Result<(), crate::CaptureError> {
        let imp = self.imp();

        if !matches!(self.state(), ViewfinderState::Ready) {
            return Err(crate::CaptureError::NotReady);
        }

        if imp.is_taking_picture.get() {
            return Err(crate::CaptureError::SnapshotInProgress);
        }

        if imp.is_recording_video.borrow().is_some() {
            return Err(crate::CaptureError::RecordingInProgress);
        }

        // Set after we cannot fail anymore.
        imp.is_taking_picture.set(true);

        if imp.camerabin().current_state() == gst::State::Playing {
            self.capture_picture(location.as_ref());
        } else {
            // The stream is still starting, with another camera or frame size
            let location = location.as_ref().to_owned();
            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to = obj)]
                self,
                async move { obj.capture_picture_when_playing(&location).await }
            ));
        }

        Ok(())
    }

    fn capture_picture(&self, location: &Path) {
        self.set_tags();

        let camerabin = self.imp().camerabin();
        camerabin.set_property_from_str("mode", "mode-image");
        camerabin.set_property("location", location.display().to_string());
        camerabin.emit_by_name::<()>("start-capture", &[]);
    }

    async fn capture_picture_when_playing(&self, location: &Path) {
        let imp = self.imp();
        let pipeline = imp.pipeline();

        for _ in 0..100 {
            glib::timeout_future(std::time::Duration::from_millis(50)).await;
            if !imp.is_taking_picture.get() {
                // Cancelled, and the application knows
                return;
            }
            if imp.is_stopped.get() || !self.is_current(&pipeline) {
                break;
            }
            if pipeline.camerabin.current_state() == gst::State::Playing {
                self.capture_picture(location);
                return;
            }
        }

        // Stopped meanwhile, or the camera doesn't come back
        imp.is_taking_picture.set(false);
        self.emit_picture_done(None);
        self.update_frame_size();
    }

    /// Whether a picture is being taken. The camera can't be changed meanwhile.
    pub fn is_taking_picture(&self) -> bool {
        self.imp().is_taking_picture.get()
    }

    /// Starts recording a video.
    ///
    /// The recording will be saved to `location`. This method throws an error
    /// if:
    ///  - we are already recording or taking a picture
    ///  - the [`fn@Viewfinder::state`] of the camera is not
    ///    [`ViewfinderState::Ready`][crate::ViewfinderState::Ready].
    pub fn start_recording<P: AsRef<Path>>(&self, location: P) -> Result<(), crate::CaptureError> {
        let imp = self.imp();

        if !matches!(self.state(), ViewfinderState::Ready) {
            return Err(crate::CaptureError::NotReady);
        }

        if imp.is_taking_picture.get() {
            return Err(crate::CaptureError::SnapshotInProgress);
        }

        if imp.is_recording_video.borrow().is_some() {
            return Err(crate::CaptureError::RecordingInProgress);
        }

        // Set after we cannot fail anymore.
        if imp
            .is_recording_video
            .replace(Some(location.as_ref().to_owned()))
            .is_none_or(|old| old != location.as_ref())
        {
            self.notify_is_recording();
        };

        self.start_video_capture(location.as_ref());

        Ok(())
    }

    fn start_video_capture(&self, location: &Path) {
        let imp = self.imp();

        imp.recordings.set(imp.recordings.get().wrapping_add(1));

        if imp.camerabin().current_state() != gst::State::Playing {
            // Another camera or a new pipeline is still starting
            let location = location.to_owned();
            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to = obj)]
                self,
                async move { obj.capture_when_playing(&location).await }
            ));
        } else if imp.uses_hardware.get() {
            let location = location.to_owned();
            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to = obj)]
                self,
                async move { obj.capture_with_hardware(&location).await }
            ));
        } else {
            self.capture_video(location);
        }
    }

    fn capture_video(&self, location: &Path) {
        let camerabin = self.imp().camerabin();
        camerabin.set_property_from_str("mode", "mode-video");
        camerabin.set_property("location", location.display().to_string());

        self.set_tags();

        let imp = self.imp();
        imp.pipeline().has_frame.store(false, Ordering::Relaxed);
        imp.is_capturing.set(true);
        camerabin.emit_by_name::<()>("start-capture", &[]);
    }

    async fn capture_with_hardware(&self, location: &Path) {
        let imp = self.imp();
        let pipeline = imp.pipeline();
        let recording = imp.recordings.get();
        let is_current = || {
            self.is_current(&pipeline)
                && imp.recordings.get() == recording
                && imp.is_recording_video.borrow().is_some()
        };

        // Waits for the end of the last recording too, if that one is still being closed
        let is_open =
            hardware_encoder::off_main(hardware_encoder::TIMEOUT, pipeline.encoder.open()).await;
        if !is_current() {
            return;
        }
        if is_open != Some(true) {
            log::warn!("{} doesn't open", hardware_encoder::NAME);
            self.give_up_hardware();
            return;
        }
        if imp.is_stopping_recording.get() {
            self.close_encoder();
            self.discard_recording();
            return;
        }

        self.capture_video(location);

        glib::timeout_future(hardware_encoder::START_TIMEOUT).await;
        let is_waiting = pipeline.encoder.has_input() || !imp.is_stopping_recording.get();
        if is_current() && is_waiting && !pipeline.encoder.has_output() {
            log::warn!("No frame from {}", hardware_encoder::NAME);
            self.give_up_hardware();
        }
    }

    /// Goes on without the encoder of the chip, and starts the current recording again in software
    /// if it has no frame yet.
    fn give_up_hardware(&self) {
        let imp = self.imp();

        imp.hardware_trust.set(hardware_encoder::Trust::Broken);
        let has_output = imp.pipeline().encoder.has_output();
        self.replace_pipeline();

        let location = imp.is_recording_video.borrow().clone();
        match location {
            Some(location) if !has_output && !imp.is_stopping_recording.get() => {
                // The old pipeline may still have the file open, so the new one gets its own
                remove_recording(&location);
                log::info!("Recording again in software");
                self.start_video_capture(&location);
            }
            Some(_) => self.discard_recording(),
            None => (),
        }
    }

    async fn capture_when_playing(&self, location: &Path) {
        let imp = self.imp();
        let pipeline = imp.pipeline();
        let recording = imp.recordings.get();

        for _ in 0..100 {
            glib::timeout_future(std::time::Duration::from_millis(50)).await;
            if !self.is_current(&pipeline)
                || imp.recordings.get() != recording
                || imp.is_recording_video.borrow().is_none()
            {
                // Someone else took care of it
                return;
            }
            if imp.is_stopped.get() || imp.is_stopping_recording.get() {
                break;
            }
            if pipeline.camerabin.current_state() == gst::State::Playing {
                self.start_video_capture(location);
                return;
            }
        }

        // Stopped meanwhile, or the camera doesn't come back
        self.discard_recording();
    }

    /// Closes the encoder of the chip after a recording. The preview goes on meanwhile.
    fn close_encoder(&self) {
        let imp = self.imp();
        let pipeline = imp.pipeline();

        imp.is_closing_encoder.set(true);
        let close = pipeline.encoder.close();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            async move {
                let is_closed = hardware_encoder::off_main(hardware_encoder::TIMEOUT, close).await;
                if !obj.is_current(&pipeline) {
                    return;
                }
                let imp = obj.imp();
                if is_closed != Some(true) {
                    log::warn!("{} doesn't close", hardware_encoder::NAME);
                    obj.give_up_hardware();
                    return;
                }
                imp.is_closing_encoder.set(false);
                if imp.stops_when_closed.take() {
                    obj.halt_stream();
                }
            }
        ));
    }

    /// Makes sure that a recording with the encoder of the chip ends.
    async fn watch_end(&self) {
        let imp = self.imp();
        let pipeline = imp.pipeline();
        let recording = imp.recordings.get();
        let is_ending = || {
            self.is_current(&pipeline)
                && imp.recordings.get() == recording
                && imp.is_stopping_recording.get()
        };

        if imp.hardware_trust.get() != hardware_encoder::Trust::Broken {
            glib::timeout_future(hardware_encoder::END_TIMEOUT).await;
            if !is_ending() {
                return;
            }
        }
        log::warn!("{} doesn't end the recording", hardware_encoder::NAME);
        imp.hardware_trust.set(hardware_encoder::Trust::Broken);
        if pipeline.encoder.has_output() {
            // Save what there is. on_video_done() changes the pipeline
            pipeline.encoder.skip();
            glib::timeout_future(hardware_encoder::FILE_TIMEOUT).await;
            if !is_ending() {
                return;
            }
        }
        self.give_up_hardware();
    }

    /// Ends the current recording without a file.
    fn discard_recording(&self) {
        let imp = self.imp();

        imp.is_stopping_recording.set(false);
        imp.is_capturing.set(false);
        if let Some(location) = imp.is_recording_video.take() {
            remove_recording(&location);
            self.notify_is_recording();
            self.emit_recording_done(None);
        }
        self.set_next_camera();
    }

    /// Sets the camera and the frame size that were chosen while a recording was ending.
    fn set_next_camera(&self) {
        if let Some(camera) = self.imp().next_camera.take() {
            self.set_camera(camera);
        }
        self.update_frame_size();
    }

    /// Stop recording video.
    ///
    /// This method throws an error if:
    /// - [`fn@Viewfinder::start_recording`] hasn't been called
    /// - There is another [`fn@Viewfinder::stop_recording`] operation in
    ///   progress.
    ///
    /// The [`recording-done`](#recording-done) signal will be emitted when this
    /// operation ends.
    pub fn stop_recording(&self) -> Result<(), crate::CaptureError> {
        let imp = self.imp();

        if !imp.is_recording_video.borrow().is_some() {
            return Err(crate::CaptureError::NoRecordingToStop);
        }

        if imp.is_stopping_recording.get() {
            return Err(crate::CaptureError::StopRecordingInProgress);
        }

        imp.is_stopping_recording.set(true);

        if !imp.is_capturing.get() {
            // What is about to start it sees that
            return Ok(());
        }

        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            async move { obj.end_capture().await }
        ));

        Ok(())
    }

    async fn end_capture(&self) {
        let imp = self.imp();
        let pipeline = imp.pipeline();
        let recording = imp.recordings.get();

        // camerabin never ends a recording that is stopped before its first frame
        let start = std::time::Instant::now();
        while !pipeline.has_frame.load(Ordering::Relaxed) {
            glib::timeout_future(std::time::Duration::from_millis(20)).await;
            if !self.is_current(&pipeline)
                || imp.recordings.get() != recording
                || !imp.is_stopping_recording.get()
            {
                return;
            }
            if start.elapsed() > hardware_encoder::END_TIMEOUT {
                log::warn!("No frame from the camera for the recording");
                self.replace_pipeline();
                self.discard_recording();
                return;
            }
        }

        pipeline.camerabin.emit_by_name::<()>("stop-capture", &[]);
        if imp.uses_hardware.get() {
            self.watch_end().await;
        }
    }

    /// Whether a recording was stopped and its file is not finished yet.
    pub fn is_stopping_recording(&self) -> bool {
        self.imp().is_stopping_recording.get()
    }

    pub fn connect_picture_done<F: Fn(&Self, Option<&gio::File>) + 'static>(&self, f: F) {
        self.connect_closure(
            "picture-done",
            false,
            glib::closure_local!(|obj, file| {
                f(obj, file);
            }),
        );
    }

    pub fn connect_recording_done<F: Fn(&Self, Option<&gio::File>) + 'static>(&self, f: F) {
        self.connect_closure(
            "recording-done",
            false,
            glib::closure_local!(|obj, file| {
                f(obj, file);
            }),
        );
    }

    pub fn connect_code_detected<F: Fn(&Self, glib::Bytes) + 'static>(&self, f: F) {
        self.connect_closure(
            "code-detected",
            false,
            glib::closure_local!(|obj, data| {
                f(obj, data);
            }),
        );
    }

    /// Starts the viewfinder.
    pub fn start_stream(&self) {
        self.imp().is_stopped.set(false);
        self.resume_stream();
    }

    /// Starts the stream, unless the application stopped it.
    fn resume_stream(&self) {
        if self.imp().is_stopped.get() {
            log::debug!("Not starting the stream, it was stopped");
            return;
        }

        self.imp().stops_when_closed.set(false);
        self.claim_accelerometer();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            async move {
                if obj.imp().is_stopped.get() {
                    return;
                }
                obj.change_state_inner(gst::State::Playing).await;
            }
        ));
    }

    // It is not needed to call this for gst::State::Null.
    async fn change_state_inner(&self, state: gst::State) {
        let (sender, receiver) = futures_channel::oneshot::channel();

        let camerabin = self.imp().camerabin();
        std::thread::spawn(glib::clone!(#[weak] camerabin, move || {
            let timeout = gst::format::ClockTime::from_seconds(2);
            let (res, current_state, pending_state) = camerabin.state(Some(timeout));
            let new_state_is = match res {
                Ok(change_done) => {
                    if change_done == gst::StateChangeSuccess::Async {
                        camerabin.set_locked_state(true);
                        log::debug!("Camerabin could not change its state from {current_state:?} to {pending_state:?}");
                        StateChangeState::NotDone
                    } else if current_state == state {
                        StateChangeState::Equal
                    } else {
                        StateChangeState::Differ
                    }
                }
                Err(err) => {
                    log::error!("Previous camerabin state changed failed: {err}");
                    StateChangeState::Error
                }
            };
            sender.send(new_state_is).unwrap();
        }))
            .join()
            .unwrap();

        let change_state = receiver.await.unwrap();
        match change_state {
            StateChangeState::Equal => {
                // Nothing to do, the new state matches the current one.
            }
            StateChangeState::NotDone => {
                log::debug!("Aborting camerabin state change {state:?}");
                camerabin.abort_state();
                camerabin.set_locked_state(false);
                self.set_camerabin_state(state);
            }
            // If the previous state change failed, we might as well try to set it now.
            StateChangeState::Error | StateChangeState::Differ => self.set_camerabin_state(state),
        }
    }

    fn set_camerabin_state(&self, state: gst::State) {
        match self.imp().camerabin().set_state(state) {
            Err(err) => {
                log::error!("Could not start camerabin: {err}");
                self.imp().set_state(ViewfinderState::Error);
            }
            Ok(gst::StateChangeSuccess::Async) => {
                log::debug!("Trying to set camerabin state to {state:?}");
            }
            Ok(_) => log::debug!("Camerabin successfully state set to {state:?}"),
        }
    }

    /// Stops the viewfinder.
    ///
    /// A black frame will be shown after this methods has been called. The camera stays off until
    /// [`start_stream`](Self::start_stream), also when another one is set.
    pub fn stop_stream(&self) {
        let imp = self.imp();
        imp.is_stopped.set(true);
        if imp.is_encoder_busy() && imp.is_recording_video.borrow().is_none() {
            self.release_accelerometer();
            imp.stops_when_closed.set(true);
        } else {
            self.halt_stream();
        }
    }

    fn halt_stream(&self) {
        self.release_accelerometer();
        if self.imp().is_encoder_busy() {
            // Not worth waiting for, it may hang
            self.replace_pipeline();
            if self.is_recording() {
                self.discard_recording();
            }
            return;
        }
        if let Err(err) = self.imp().camerabin().set_state(gst::State::Null) {
            log::error!("Could not pause camerabin: {err}");
            self.imp().set_state(ViewfinderState::Error);
        } else {
            log::debug!("Camerabin state successfully set to NULL");
        }
    }

    /// Claims iio-sensor-proxy's accelerometer while the stream runs, so captures can be
    /// rotated by how the device is held.
    fn claim_accelerometer(&self) {
        let imp = self.imp();
        imp.wants_accelerometer.set(true);
        // iio-sensor-proxy counts claims per client, so only ever hold one
        if imp.sensor_proxy.borrow().is_some() || imp.claiming_accelerometer.get() {
            return;
        }
        imp.claiming_accelerometer.set(true);

        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            async move {
                let claimed = async {
                    let proxy = gio::DBusProxy::for_bus_future(
                        gio::BusType::System,
                        gio::DBusProxyFlags::NONE,
                        None,
                        SENSOR_PROXY,
                        "/net/hadess/SensorProxy",
                        SENSOR_PROXY,
                    )
                    .await?;
                    proxy
                        .call_future("ClaimAccelerometer", None, gio::DBusCallFlags::NONE, -1)
                        .await?;
                    Ok::<_, glib::Error>(proxy)
                }
                .await;

                let imp = obj.imp();
                imp.claiming_accelerometer.set(false);
                match claimed {
                    // The stream may have stopped while claiming
                    Ok(proxy) if imp.wants_accelerometer.get() => {
                        imp.sensor_proxy.replace(Some(proxy));
                    }
                    Ok(proxy) => release_accelerometer(&proxy),
                    Err(err) => log::debug!("Could not claim the accelerometer: {err}"),
                }
            }
        ));
    }

    fn release_accelerometer(&self) {
        let imp = self.imp();
        imp.wants_accelerometer.set(false);
        if let Some(proxy) = imp.sensor_proxy.take() {
            release_accelerometer(&proxy);
        }
    }

    /// Whether the camera turns together with the device and its screen. A camera on a cable does
    /// not.
    fn is_built_in_camera(&self) -> bool {
        self.camera().is_some_and(|camera| {
            matches!(
                camera.location(),
                crate::CameraLocation::Front | crate::CameraLocation::Back
            )
        })
    }

    fn watch_display_rotation(&self) {
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            async move {
                let Ok(connection) = gio::bus_get_future(gio::BusType::Session).await else {
                    return;
                };
                let weak = obj.downgrade();
                let watch = crate::display_rotation::watch(&connection, move |rotation| {
                    if let Some(obj) = weak.upgrade()
                        && obj.imp().display_rotation.replace(rotation) != rotation
                    {
                        log::debug!("The screen is laid out for a turn of {rotation}°");
                        obj.update_preview_orientation();
                    }
                });
                obj.imp().display_rotation_watch.replace(Some(watch));
            }
        ));
    }

    /// Turns the preview against the screen, so that it stays upright when the screen turns with
    /// the device.
    fn update_preview_orientation(&self) {
        let imp = self.imp();
        let Some(paintable) = imp.picture.paintable() else {
            return;
        };

        let rotation = imp.display_rotation.get();
        let orientation = if rotation == 0 || !self.is_built_in_camera() {
            "auto".to_owned()
        } else {
            let camera_orientation = imp.camera_orientation.lock().unwrap().clone();
            // The tag has "flip-rotate-90" where the paintable has "flip-rotate90"
            with_device_rotation(
                camera_orientation.as_deref().unwrap_or("rotate-0"),
                rotation,
                imp.is_front_camera.get(),
            )
            .replace("rotate-", "rotate")
        };
        paintable.set_property_from_str("orientation", &orientation);
    }

    /// Draws large frames straight at the size of the preview.
    ///
    /// GTK otherwise first makes a row of smaller copies of every frame that is more than twice as
    /// large as its preview, each time in new memory. With 15 million pixels thirty times a second that
    /// is most of the work of the whole preview.
    fn update_preview_scaling(&self) {
        let Some(paintable) = self.imp().picture.paintable() else {
            return;
        };
        // Since gst-plugin-gtk4 0.12
        if paintable.has_property_with_type("use-scaling-filter", bool::static_type()) {
            paintable.set_property("use-scaling-filter", self.large_pictures());
        }
    }

    /// How far the device is turned clockwise from upright, in degrees.
    fn device_rotation(&self) -> u32 {
        if !self.is_built_in_camera() {
            return 0;
        }
        let orientation = self
            .imp()
            .sensor_proxy
            .borrow()
            .as_ref()
            .and_then(|proxy| proxy.cached_property("AccelerometerOrientation"))
            .and_then(|value| value.str().map(str::to_owned));
        match orientation.as_deref() {
            Some("left-up") => 90,
            Some("bottom-up") => 180,
            Some("right-up") => 270,
            _ => 0,
        }
    }

    /// Bus message handler for the pipeline
    fn on_bus_message(&self, msg: &gst::Message) {
        match msg.view() {
            gst::MessageView::Error(msg) => self.on_pipeline_error(msg),
            gst::MessageView::Element(msg) => match msg.structure() {
                Some(s) if s.has_name("image-done") => {
                    let path = s.get::<PathBuf>("filename").unwrap();
                    let file = gio::File::for_path(path);
                    self.on_image_done(&file);
                }
                Some(s) if s.has_name("video-done") => {
                    self.on_video_done();
                }
                Some(s) if s.has_name("qrcode") => {
                    let data = s.get::<glib::Bytes>("payload").unwrap();

                    self.emit_code_detected(data);
                }
                Some(s) if s.has_name(CAMERA_ORIENTATION_MESSAGE) => {
                    self.update_preview_orientation();
                }
                _ => (),
            },
            _ => (),
        }
    }

    fn on_image_done(&self, file: &gio::File) {
        self.imp().is_taking_picture.set(false);

        self.emit_picture_done(Some(file));
        self.update_frame_size();
    }

    fn on_video_done(&self) {
        let imp = self.imp();

        if imp.uses_hardware.get() && imp.is_capturing.get() {
            let encoder = &imp.pipeline().encoder;
            if !encoder.has_output() {
                if encoder.has_input() {
                    log::warn!("No frame from {}", hardware_encoder::NAME);
                    self.give_up_hardware();
                } else {
                    self.close_encoder();
                    self.discard_recording();
                }
                return;
            }
            if imp.hardware_trust.get() == hardware_encoder::Trust::Broken {
                self.replace_pipeline();
            } else {
                self.close_encoder();
            }
        }

        imp.is_stopping_recording.set(false);
        imp.is_capturing.set(false);

        if let Some(path) = imp.is_recording_video.take() {
            self.notify_is_recording();
            let file = gio::File::for_path(path);
            self.emit_recording_done(Some(&file));
        }
        self.set_next_camera();
        self.use_tested_hardware();
    }

    /// Sets recordings up for the encoder of the chip once it is known to work.
    fn use_tested_hardware(&self) {
        let imp = self.imp();
        if imp.hardware_trust.get() == hardware_encoder::Trust::Works
            && self.enable_hw_encoding()
            && !imp.uses_hardware.get()
            && !imp.is_taking_picture.get()
            && imp.is_recording_video.borrow().is_none()
            && !has_va_encoder()
        {
            self.reset_pipeline();
        }
    }

    fn test_hardware(&self) {
        self.imp()
            .hardware_trust
            .set(hardware_encoder::Trust::Testing);
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            async move {
                let trust = if hardware_encoder::test().await {
                    hardware_encoder::Trust::Works
                } else {
                    hardware_encoder::Trust::Broken
                };
                obj.imp().hardware_trust.set(trust);
                obj.use_tested_hardware();
            }
        ));
    }

    fn on_pipeline_error(&self, err: &gst::message::Error) {
        log::error!(
            "Bus Error from {:?}\n{}\n{:?}",
            err.src().map(|s| s.path_string()),
            err.error(),
            err.debug()
        );

        let imp = self.imp();
        if imp.uses_hardware.get() && imp.is_recording_video.borrow().is_some() {
            let has_output = imp.pipeline().encoder.has_output();
            let is_broken = imp.hardware_trust.get() == hardware_encoder::Trust::Broken;
            if is_broken && imp.is_stopping_recording.get() {
                // watch_end() is saving what there is, this is what comes with it
                return;
            }
            if !has_output {
                self.give_up_hardware();
                return;
            }
            if err.src().is_some_and(hardware_encoder::is_hardware_encoder) {
                imp.hardware_trust.set(hardware_encoder::Trust::Broken);
                if imp.is_stopping_recording.get() {
                    // watch_end() is already waiting
                    return;
                }
                if let Err(err) = self.stop_recording() {
                    log::error!("Could not stop recording: {err}");
                }
                return;
            }
            self.close_encoder();
        }

        self.cancel_current_operation();

        if self.imp().camerabin().current_state() != gst::State::Playing {
            self.imp().set_state(ViewfinderState::Error);
        }
    }

    fn cancel_current_operation(&self) {
        let imp = self.imp();

        if imp.is_taking_picture.replace(false) {
            self.emit_picture_done(None);
        }
        if imp.is_recording_video.replace(None).is_some() {
            self.notify_is_recording();
            self.emit_recording_done(None);
        }
        imp.is_stopping_recording.set(false);
        imp.is_capturing.set(false);
        self.set_next_camera();
    }

    fn emit_picture_done(&self, file: Option<&gio::File>) {
        self.emit_by_name::<()>("picture-done", &[&file]);
    }

    fn emit_recording_done(&self, file: Option<&gio::File>) {
        self.emit_by_name::<()>("recording-done", &[&file]);
    }

    fn emit_code_detected(&self, data: glib::Bytes) {
        log::info!("Code detected: {}", String::from_utf8_lossy(&data));
        self.emit_by_name::<()>("code-detected", &[&data]);
    }

    fn set_tags(&self) {
        let imp = self.imp();

        let camerabin = imp.camerabin();
        let tagsetter = camerabin.dynamic_cast_ref::<gst::TagSetter>().unwrap();
        tagsetter.add_tag::<gst::tags::ApplicationName>(
            crate::APP_ID.get().unwrap(),
            gst::TagMergeMode::Replace,
        );

        if let Some(datetime) = gst::DateTime::new_now_local_time() {
            tagsetter.add_tag::<gst::tags::DateTime>(&datetime, gst::TagMergeMode::Replace);
        }
        let device_rotation = self.device_rotation();
        if device_rotation != 0 {
            let camera_orientation = imp.camera_orientation.lock().unwrap().clone();
            let orientation = with_device_rotation(
                camera_orientation.as_deref().unwrap_or("rotate-0"),
                device_rotation,
                imp.is_front_camera.get(),
            );
            tagsetter.add_tag::<gst::tags::ImageOrientation>(
                &orientation.as_str(),
                gst::TagMergeMode::Replace,
            );
        }
        if let Some(camera) = self.camera() {
            let device_model = camera.display_name();
            tagsetter.add_tag::<gst::tags::DeviceModel>(
                &device_model.as_str(),
                gst::TagMergeMode::Replace,
            );
        }
    }

    /// Makes the pipeline, without a camera.
    fn create_pipeline(&self) {
        let imp = self.imp();

        let camerabin = gst::ElementFactory::make("camerabin")
            .property("location", None::<&str>)
            .build()
            .expect("Missing GStreamer Bad Plug-ins");
        recording::lengthen_queue(&camerabin);
        let encoder = hardware_encoder::Encoder::default();
        encoder.watch(&camerabin);

        let bus = camerabin.bus().unwrap();
        let watch = bus
            .add_watch_local(glib::clone!(
                #[weak(rename_to = obj)]
                self,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move |_, msg| {
                    obj.on_bus_message(msg);
                    glib::ControlFlow::Continue
                }
            ))
            .unwrap();

        let tee = crate::PipelineTee::new();

        let paintablesink = gst::ElementFactory::make("gtk4paintablesink")
            .build()
            .expect("Missing gst-plugin-gtk4");

        let paintable = paintablesink.property::<gdk::Paintable>("paintable");

        let is_yuv_natively_supported = {
            let yuv_caps = gst_video::video_make_raw_caps(&[gst_video::VideoFormat::Yuy2]).build();
            !paintablesink
                .pad_template("sink")
                .unwrap()
                .caps()
                .intersect(&yuv_caps)
                .is_empty()
        };
        let sink = if is_yuv_natively_supported {
            let bin = gst::Bin::default();

            bin.add(&paintablesink).unwrap();
            bin.add_pad(
                &gst::GhostPad::with_target(&paintablesink.static_pad("sink").unwrap()).unwrap(),
            )
            .unwrap();

            bin.upcast()
        } else {
            let is_gl_supported = paintable
                .property::<Option<gdk::GLContext>>("gl-context")
                .is_some();
            if is_gl_supported {
                gst::ElementFactory::make("glsinkbin")
                    .property("sink", &paintablesink)
                    .build()
                    .expect("Missing GStreamer Base Plug-ins")
            } else {
                let bin = gst::Bin::default();
                let convert = gst::ElementFactory::make("videoconvert")
                    .build()
                    .expect("Missing GStreamer Base Plug-ins");

                bin.add(&convert).unwrap();
                bin.add(&paintablesink).unwrap();
                convert.link(&paintablesink).unwrap();

                bin.add_pad(
                    &gst::GhostPad::with_target(&convert.static_pad("sink").unwrap()).unwrap(),
                )
                .unwrap();

                bin.upcast()
            }
        };

        tee.add_branch(&sink);
        camerabin.set_property("viewfinder-sink", &tee);

        let video_filter = ZoomFilter::scaling().expect("Missing GStreamer Plug-ins");
        camerabin.set_property("video-filter", video_filter.element());
        let has_frame = Arc::new(AtomicBool::new(false));
        video_filter
            .element()
            .static_pad("sink")
            .unwrap()
            .add_probe(
                gst::PadProbeType::BUFFER,
                glib::clone!(
                    #[strong]
                    has_frame,
                    move |_, _| {
                        has_frame.store(true, Ordering::Relaxed);
                        gst::PadProbeReturn::Ok
                    }
                ),
            );

        let caps_video = gst_video::video_make_raw_caps(&[
            gst_video::VideoFormat::I420,
            gst_video::VideoFormat::Nv12,
        ])
        .build();
        camerabin.set_property("video-capture-caps", caps_video);

        let image_filter = ZoomFilter::cropping().expect("Missing GStreamer Plug-ins");
        camerabin.set_property("image-filter", image_filter.element());
        let zoom_filters = [video_filter, image_filter];
        for filter in &zoom_filters {
            filter.set_zoom(self.zoom());
        }

        imp.picture.set_paintable(Some(&paintable));
        self.update_preview_scaling();

        imp.pipeline.replace(Some(Rc::new(Pipeline {
            camerabin,
            tee,
            zoom_filters,
            camera_element: OnceCell::new(),
            capsfilter: OnceCell::new(),
            encoder,
            has_frame,
            bus_watch: RefCell::new(Some(watch)),
        })));
    }

    /// Goes on with a new pipeline, whether or not the one there is can still be stopped.
    fn replace_pipeline(&self) {
        let imp = self.imp();

        let released = retire(imp.pipeline());
        imp.is_capturing.set(false);
        imp.is_closing_encoder.set(false);
        imp.stops_when_closed.set(false);

        if imp.is_taking_picture.take() {
            self.emit_picture_done(None);
        }

        self.create_pipeline();
        if imp.qrcode_branch.take().is_some() {
            imp.add_qrcode_branch();
        }
        if let Some(camera) = self.camera()
            && let Err(err) = self.setup_camera_element(&camera)
        {
            log::error!("Could not set up the camera again: {err}");
            imp.set_state(ViewfinderState::Error);
        }
        self.setup_recording();

        let pipeline = imp.pipeline();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            async move {
                let _ = glib::future_with_timeout(RELEASE_TIMEOUT, released).await;
                if obj.is_current(&pipeline)
                    && obj.is_realized()
                    && matches!(obj.state(), ViewfinderState::Ready)
                {
                    obj.resume_stream();
                }
            }
        ));
    }

    fn is_current(&self, pipeline: &Rc<Pipeline>) -> bool {
        Rc::ptr_eq(pipeline, &self.imp().pipeline())
    }

    fn setup_recording(&self) {
        use gst_pbutils::encoding_profile::EncodingProfileBuilder;
        use gst_pbutils::{ElementProperties, ElementPropertiesMapItem};

        let bitrate = self
            .camera()
            .and_then(|camera| {
                crate::utils::caps::recording_bitrate(&camera.best_caps(FrameSize::Video))
            })
            .map_or(DEFAULT_BITRATE, |bitrate| bitrate.max(DEFAULT_BITRATE));
        log::debug!("Recording at {bitrate} kbit/s");

        // Not used: it has no test and no way back to software, unlike the one for H.264. Before the
        // first start, when encodebin lists its encoders, whatever the format is then
        if let Some(encoder) = gst::Registry::get().lookup_feature("v4l2vp8enc") {
            encoder.set_rank(gst::Rank::NONE);
        }

        let economical = recording::is_economical();
        let video_properties_map = recording::video_properties(bitrate, economical);

        let image_properties_map = ElementProperties::builder_map()
            .item(
                ElementPropertiesMapItem::builder("jpegenc")
                    .field("quality", 95)
                    // idct-method "float": Slowest, most accurate method.
                    .field("idct-method", 2)
                    .build(),
            )
            .build();

        let video_profile = match self.video_format() {
            VideoFormat::H264Mp4 => {
                let mut hw_encoder_found = false;
                let registry = gst::Registry::get();
                if let Some(encoder) = registry.lookup_feature("vah264lpenc") {
                    if self.enable_hw_encoding() {
                        encoder.set_rank(gst::Rank::PRIMARY + 2);
                    } else {
                        encoder.set_rank(gst::Rank::NONE);
                    }
                    hw_encoder_found = true;
                }
                if let Some(encoder) = registry.lookup_feature("vah264enc") {
                    if self.enable_hw_encoding() {
                        encoder.set_rank(gst::Rank::PRIMARY + 1);
                    } else {
                        encoder.set_rank(gst::Rank::NONE);
                    }
                    hw_encoder_found = true;
                }
                let mut uses_v4l2 = false;
                let mut software_encoder = None;
                if let Some(encoder) = registry.lookup_feature(hardware_encoder::NAME) {
                    use hardware_encoder::Trust;

                    // The first setup starts the test, which sets up again if the encoder works
                    let trust = self.imp().hardware_trust.get();
                    if self.enable_hw_encoding()
                        && trust == Trust::Untested
                        && !has_va_encoder()
                        && hardware_encoder::is_accessible()
                    {
                        self.test_hardware();
                    }
                    uses_v4l2 =
                        self.enable_hw_encoding() && trust == Trust::Works && !has_va_encoder();
                    hw_encoder_found |= uses_v4l2;
                    // In encodebin's list, but only used when the profile names it
                    encoder.set_rank(gst::Rank::MARGINAL);
                    if !has_va_encoder() {
                        software_encoder = Some(recording::software_h264(economical));
                    }
                }
                self.imp().uses_hardware.set(uses_v4l2);
                recording::rank_software_h264(economical);
                log::debug!(
                    "Setting up recording with h264/mp4 profile {} hw acceleration",
                    if self.enable_hw_encoding() && hw_encoder_found {
                        "with"
                    } else {
                        "without"
                    }
                );

                let caps = gst::Caps::builder("video/quicktime").build();
                let mut container_profile = gst_pbutils::EncodingContainerProfile::builder(&caps)
                    .name("MP4 audio/video")
                    .description("Standard MP4/H264/MP3");

                let video_profile = if uses_v4l2 {
                    let caps = self
                        .camera()
                        .map(|camera| camera.best_caps(FrameSize::Video));
                    let size = caps
                        .as_ref()
                        .and_then(|caps| caps.structure(0))
                        .and_then(|s| Some((s.get("width").ok()?, s.get("height").ok()?)))
                        .unwrap_or((1920, 1080));
                    recording::v4l2_profile(size)
                } else {
                    recording::h264_profile(video_properties_map, software_encoder)
                };
                container_profile = container_profile.add_profile(video_profile);

                if !self.disable_audio_recording() {
                    let audio_profile = gst_pbutils::EncodingAudioProfile::builder(
                        &gst::Caps::builder("audio/mpeg").build(),
                    )
                    .build();
                    container_profile = container_profile.add_profile(audio_profile);
                }

                container_profile.build()
            }
            VideoFormat::Vp8Webm => {
                let mut hw_encoder_found = false;
                let registry = gst::Registry::get();
                if let Some(encoder) = registry.lookup_feature("vavp8lpenc") {
                    if self.enable_hw_encoding() {
                        encoder.set_rank(gst::Rank::PRIMARY + 2);
                    } else {
                        encoder.set_rank(gst::Rank::NONE);
                    }
                    hw_encoder_found = true;
                }
                if let Some(encoder) = registry.lookup_feature("vavp8enc") {
                    if self.enable_hw_encoding() {
                        encoder.set_rank(gst::Rank::PRIMARY + 1);
                    } else {
                        encoder.set_rank(gst::Rank::NONE);
                    }
                    hw_encoder_found = true;
                }
                log::debug!(
                    "Setting up recording with vp8/webm profile {} hw acceleration",
                    if self.enable_hw_encoding() && hw_encoder_found {
                        "with"
                    } else {
                        "without"
                    }
                );

                let caps = gst::Caps::builder("video/webm").build();
                let mut container_profile = gst_pbutils::EncodingContainerProfile::builder(&caps)
                    .name("WebM audio/video")
                    .description("Standard WebM/VP8/Vorbis");

                let video_profile = gst_pbutils::EncodingVideoProfile::builder(
                    &gst::Caps::builder("video/x-vp8").build(),
                )
                .preset("Profile Realtime")
                .variable_framerate(true)
                .element_properties(video_properties_map)
                .build();
                container_profile = container_profile.add_profile(video_profile);

                if !self.disable_audio_recording() {
                    let audio_profile = gst_pbutils::EncodingAudioProfile::builder(
                        &gst::Caps::builder("audio/x-vorbis").build(),
                    )
                    .build();
                    container_profile = container_profile.add_profile(audio_profile);
                }

                container_profile.build()
            }
        };

        let image_profile =
            gst_pbutils::EncodingVideoProfile::builder(&gst::Caps::builder("image/jpeg").build())
                .variable_framerate(true)
                .element_properties(image_properties_map)
                .build();

        let camerabin = self.imp().camerabin();
        camerabin.set_property("video-profile", video_profile);
        camerabin.set_property("image-profile", image_profile);
    }

    fn init(&self) {
        let imp = self.imp();
        let devices = imp.devices.get().unwrap();

        if let Some(camera) = devices.default_camera().or_else(|| devices.first_camera())
            && matches!(
                self.state(),
                ViewfinderState::NoCameras | ViewfinderState::Loading | ViewfinderState::Error
            )
        {
            imp.set_state(ViewfinderState::Ready);
            self.set_camera(Some(camera));
        }

        glib::timeout_add_local_once(
            std::time::Duration::from_secs(PROVIDER_TIMEOUT),
            glib::clone!(
                #[weak(rename_to = obj)]
                self,
                move || {
                    if matches!(obj.state(), ViewfinderState::Loading) {
                        obj.imp().set_state(ViewfinderState::NoCameras);
                    }
                }
            ),
        );
    }

    /// Starts with the main camera of those that show up at about the same time.
    fn start_with_first_camera(&self) {
        if self.imp().waits_for_cameras.replace(true) {
            return;
        }

        glib::timeout_add_local_once(
            CAMERAS_DELAY,
            glib::clone!(
                #[weak(rename_to = obj)]
                self,
                move || {
                    let imp = obj.imp();
                    imp.waits_for_cameras.set(false);
                    if matches!(
                        obj.state(),
                        ViewfinderState::NoCameras | ViewfinderState::Loading
                    ) && let Some(camera) = imp.devices.get().unwrap().first_camera()
                    {
                        imp.set_state(ViewfinderState::Ready);
                        obj.set_camera(Some(camera));
                    }
                }
            ),
        );
    }

    fn create_camera_element(
        &self,
        device_src: &gst::Element,
    ) -> Result<gst::Element, glib::BoolError> {
        use gst::prelude::*;

        let bin = gst::Bin::new();

        let capsfilter = gst::ElementFactory::make("capsfilter").build()?;
        let decodebin3 = gst::ElementFactory::make("decodebin3").build()?;
        let capsfilter_post_decode = gst::ElementFactory::make("capsfilter").build()?;
        let caps_post_decode = gst::Caps::builder("video/x-raw").build();
        capsfilter_post_decode.set_property("caps", &caps_post_decode);

        bin.add_many([
            device_src,
            &capsfilter,
            &decodebin3,
            &capsfilter_post_decode,
        ])?;
        gst::Element::link_many([device_src, &capsfilter, &decodebin3])?;
        track_camera_orientation(device_src, self.imp().camera_orientation.clone());

        let pipeline = self.imp().pipeline();
        pipeline.capsfilter.set(capsfilter).unwrap();

        let (sender, receiver) = futures_channel::oneshot::channel::<bool>();
        let sender = std::sync::Arc::new(std::sync::Mutex::new(Some(sender)));
        decodebin3.connect_pad_added(glib::clone!(#[weak] capsfilter_post_decode, move |_, pad| {
            if pad.stream().is_some_and(|stream| matches!(stream.stream_type(), gst::StreamType::VIDEO)) {
                let has_succeeded = pad.link(&capsfilter_post_decode.static_pad("sink").unwrap())
                                       .inspect_err(|err| {
                                           log::error!("Failed to link decodebin3:video_%u pad with capsfilter_post_decode:sink pad: {err}");
                                       })
                                       .is_ok();
                let mut guard = sender.lock().unwrap();
                if let Some(sender) = guard.take() {
                    let _ = sender.send(has_succeeded);
                }
            }
        }));

        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = viewfinder)]
            self,
            async move {
                let has_succeeded = receiver.await.unwrap_or_default();
                if !has_succeeded && viewfinder.is_current(&pipeline) {
                    viewfinder.imp().set_state(ViewfinderState::Error);
                }
            }
        ));

        let pad = capsfilter_post_decode.static_pad("src").unwrap();
        let ghost_pad = gst::GhostPad::with_target(&pad)?;
        ghost_pad.set_active(true)?;

        bin.add_pad(&ghost_pad)?;

        let wrappercamerabinsrc = gst::ElementFactory::make("wrappercamerabinsrc")
            .property("video-source", &bin)
            .build()
            .expect("Missing GStreamer Bad Plug-ins");

        Ok(wrappercamerabinsrc)
    }

    fn frame_size(&self) -> FrameSize {
        if self.large_pictures() {
            FrameSize::Largest
        } else {
            FrameSize::Video
        }
    }

    /// Restarts the camera if it should stream another size than it does. While a picture is being
    /// taken or a recording ends that waits until it is done.
    fn update_frame_size(&self) {
        let imp = self.imp();

        if imp.is_taking_picture.get() || imp.is_recording_video.borrow().is_some() {
            return;
        }
        let pipeline = imp.pipeline();
        let Some(camera) = self.camera() else {
            return;
        };
        let Some(capsfilter) = pipeline.capsfilter.get() else {
            return;
        };
        let caps = camera.best_caps(self.frame_size());
        // They differ in their order only: all sizes are in there, the wanted one is the first
        if capsfilter
            .property::<gst::Caps>("caps")
            .is_strictly_equal(&caps)
        {
            return;
        }

        let is_running = matches!(
            pipeline.camerabin.current_state(),
            gst::State::Playing | gst::State::Paused
        );
        if is_running {
            self.halt_stream();
        }
        capsfilter.set_property("caps", &caps);
        if is_running {
            self.resume_stream();
        }
    }

    fn setup_camera_element(&self, camera: &crate::Camera) -> Result<(), glib::BoolError> {
        let imp = self.imp();

        let pipeline = imp.pipeline();
        if let Some(element) = pipeline.camera_element.get() {
            camera.reconfigure(element)?;
        } else {
            let element = camera.create_element()?;

            let wrapper = self.create_camera_element(&element)?;
            pipeline.camerabin.set_property("camera-source", &wrapper);

            pipeline.camera_element.set(element).unwrap();
        }

        if let Some(capsfilter) = pipeline.capsfilter.get() {
            capsfilter.set_property("caps", camera.best_caps(self.frame_size()));
        }

        let is_front_camera = !matches!(camera.location(), crate::CameraLocation::Back);
        imp.is_front_camera.set(is_front_camera);
        // The next camera may be mounted another way, and sends no tag if it is upright.
        imp.camera_orientation.lock().unwrap().take();
        self.update_preview_orientation();

        Ok(())
    }

    fn reset_pipeline(&self) {
        if matches!(
            self.imp().camerabin().current_state(),
            gst::State::Playing | gst::State::Paused
        ) {
            self.halt_stream();
            self.setup_recording();
            self.resume_stream();
        } else {
            self.setup_recording();
        }
    }
}

/// Stops a pipeline that may hang, in a thread of its own. The result comes when its camera is free.
///
/// The camera goes first: it is what the next pipeline needs. The rest may take as long as it likes.
fn retire(pipeline: Rc<Pipeline>) -> futures_channel::oneshot::Receiver<()> {
    let (camera_sender, camera_receiver) = futures_channel::oneshot::channel();
    let (sender, receiver) = futures_channel::oneshot::channel();

    // Nothing it says counts any more
    pipeline.bus_watch.take();
    let camerabin = pipeline.camerabin.clone();
    let camera = camerabin
        .property::<Option<gst::Element>>("camera-source")
        .and_then(|source| source.property::<Option<gst::Element>>("video-source"));
    let preview = pipeline.tee.clone();
    let close = pipeline.encoder.close();
    log::debug!("Stopping the old pipeline");
    std::thread::spawn(move || {
        release_camera(preview.upcast_ref(), camera.as_ref());
        drop(preview);
        drop(camera);
        log::debug!("The camera of the old pipeline is free");
        let _ = camera_sender.send(());

        close();
        if let Err(err) = camerabin.set_state(gst::State::Null) {
            log::error!("Could not stop the old pipeline: {err}");
        }
        drop(camerabin);
        let _ = sender.send(());
    });
    // Its widgets' part has to be freed here, and only after it stopped
    glib::spawn_future_local(async move {
        if receiver.await.is_ok() {
            log::debug!("The old pipeline has stopped");
        }
        drop(pipeline);
    });

    camera_receiver
}

/// Stops the camera of a pipeline whose encoder may hang, and the preview before it.
///
/// The preview may be waiting for the time of its next frame while the camera's thread waits for the
/// preview. Stopping the camera first would then wait for both: its clock stops with it, so that time
/// never comes. The camera would keep its buffers, and the next pipeline soon get no more frames.
fn release_camera(preview: &gst::Element, camera: Option<&gst::Element>) {
    for element in std::iter::once(preview).chain(camera) {
        element.set_locked_state(true);
        if let Err(err) = element.set_state(gst::State::Null) {
            log::error!("Could not stop {}: {err}", element.name());
        }
    }
}

/// Removes the file of a recording without a frame, or without an end. No player opens it.
fn remove_recording(location: &Path) {
    match std::fs::remove_file(location) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            log::error!("Could not remove the failed recording: {err}");
        }
        _ => (),
    }
}

/// Whether there is an encoder of a computer's graphics, which goes before the one of a phone's chip.
fn has_va_encoder() -> bool {
    let registry = gst::Registry::get();
    ["vah264lpenc", "vah264enc"]
        .iter()
        .any(|name| registry.lookup_feature(name).is_some())
}

/// The centred rectangle of the given aspect ratio that fits into an area.
fn fit(width: f32, height: f32, aspect_ratio: f32) -> graphene::Rect {
    let fit_width = width.min(height * aspect_ratio);
    let fit_height = fit_width / aspect_ratio;
    graphene::Rect::new(
        (width - fit_width) / 2.0,
        (height - fit_height) / 2.0,
        fit_width,
        fit_height,
    )
}

fn create_qrcode_bin() -> Result<gst::Element, glib::BoolError> {
    let bin = gst::Bin::new();

    let videorate = gst::ElementFactory::make("videorate").build()?;
    videorate.set_property("max-rate", 5);
    videorate.set_property("drop-only", true);
    let videoconvert = gst::ElementFactory::make("videoconvert").build()?;

    // Ensure a copy is made
    let capsfilter = gst::ElementFactory::make("capsfilter").build()?;
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", gst_video::VideoFormat::Gray8.to_str())
        .build();
    capsfilter.set_property("caps", &caps);

    let queue = gst::ElementFactory::make("queue").build()?;
    let qrcode = QrCodeDetector::new().upcast::<gst::Element>();
    let fakesink = gst::ElementFactory::make("fakesink").build()?;

    bin.add_many([
        &videorate,
        &videoconvert,
        &capsfilter,
        &queue,
        &qrcode,
        &fakesink,
    ])
    .unwrap();
    gst::Element::link_many([
        &videorate,
        &videoconvert,
        &capsfilter,
        &queue,
        &qrcode,
        &fakesink,
    ])
    .unwrap();

    let pad = videorate.static_pad("sink").unwrap();
    let ghost_pad = gst::GhostPad::with_target(&pad).unwrap();
    ghost_pad.set_active(true).unwrap();
    bin.add_pad(&ghost_pad).unwrap();

    Ok(bin.upcast())
}

const SENSOR_PROXY: &str = "net.hadess.SensorProxy";
const CAMERA_ORIENTATION_MESSAGE: &str = "camera-orientation";

fn release_accelerometer(proxy: &gio::DBusProxy) {
    proxy.call(
        "ReleaseAccelerometer",
        None,
        gio::DBusCallFlags::NONE,
        -1,
        None::<&gio::Cancellable>,
        |result| {
            if let Err(err) = result {
                log::debug!("Could not release the accelerometer: {err}");
            }
        },
    );
}

/// Records the camera's image-orientation tag, from its mounting, so how the device is held
/// can be added to it.
fn track_camera_orientation(device_src: &gst::Element, orientation: Arc<Mutex<Option<String>>>) {
    let Some(pad) = device_src.static_pad("src") else {
        return;
    };
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |pad, info| {
        if let Some(gst::PadProbeData::Event(event)) = &info.data
            && let gst::EventView::Tag(tag) = event.view()
            && let Some(value) = tag.tag().get::<gst::tags::ImageOrientation>()
        {
            *orientation.lock().unwrap() = Some(value.get().to_owned());
            if let Some(element) = pad.parent_element() {
                let message = gst::message::Element::builder(gst::Structure::new_empty(
                    CAMERA_ORIENTATION_MESSAGE,
                ))
                .src(&element)
                .build();
                let _ = element.post_message(message);
            }
        }
        gst::PadProbeReturn::Ok
    });
}

/// Adds the device's rotation to an image-orientation tag value, the other way round for a
/// front camera, which faces the user. Mirrored values are kept as they are.
fn with_device_rotation(orientation: &str, device: u32, front: bool) -> String {
    let Some(camera) = orientation
        .strip_prefix("rotate-")
        .and_then(|degrees| degrees.parse::<u32>().ok())
    else {
        return orientation.to_owned();
    };
    let degrees = if front {
        camera + 360 - device
    } else {
        camera + device
    } % 360;
    format!("rotate-{degrees}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fit() {
        assert_eq!(
            fit(360.0, 780.0, 2.0),
            graphene::Rect::new(0.0, 300.0, 360.0, 180.0)
        );
        assert_eq!(
            fit(780.0, 360.0, 0.5),
            graphene::Rect::new(300.0, 0.0, 180.0, 360.0)
        );
    }

    /// The preview waits for a time that doesn't come, and the camera for room in front of it.
    #[test]
    fn test_release_camera() {
        gst::init().unwrap();
        let pipeline = gst::parse::launch(
            "videotestsrc name=camera ! queue max-size-buffers=1 ! fakesink name=preview sync=true ts-offset=3600000000000",
        )
        .unwrap()
        .downcast::<gst::Bin>()
        .unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        pipeline.state(gst::ClockTime::from_seconds(5)).0.unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));

        let (sender, receiver) = std::sync::mpsc::channel();
        let preview = pipeline.by_name("preview").unwrap();
        let camera = pipeline.by_name("camera").unwrap();
        std::thread::spawn(move || {
            release_camera(&preview, Some(&camera));
            sender.send(()).unwrap();
        });
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .is_ok()
        );
        pipeline.set_state(gst::State::Null).unwrap();
    }

    #[test]
    fn test_with_device_rotation() {
        // A back camera turns with the device, a front camera against it.
        assert_eq!(with_device_rotation("rotate-90", 90, false), "rotate-180");
        assert_eq!(with_device_rotation("rotate-270", 90, false), "rotate-0");
        assert_eq!(with_device_rotation("rotate-270", 90, true), "rotate-180");
        assert_eq!(with_device_rotation("rotate-0", 270, true), "rotate-90");
        assert_eq!(
            with_device_rotation("flip-rotate-0", 90, false),
            "flip-rotate-0"
        );
    }
}
