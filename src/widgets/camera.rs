// SPDX-License-Identifier: GPL-3.0-or-later
use std::os::unix::io::OwnedFd;

use adw::prelude::*;
use adw::subclass::prelude::*;
use anyhow::Context;
use ashpd::desktop::camera;
use gettextrs::gettext;
use gtk::CompositeTemplate;
use gtk::{gio, glib};

use super::CameraControls;
use crate::enums::ControlsLayout;
use crate::{config, lenses, utils};

/// How far a finger moves before it is clear where it goes. The window moves after 8 pixels.
const MODE_SWIPE_THRESHOLD: f64 = 6.0;
/// How far a finger has to go to change the mode
const MODE_SWIPE_DISTANCE: f64 = 60.0;

mod imp {
    use std::cell::{Cell, OnceCell, RefCell};
    use std::rc::Rc;

    use gtk::{CallbackAction, Shortcut, ShortcutController, ShortcutTrigger};

    use crate::CaptureMode;

    use super::*;

    #[derive(Debug, Default, CompositeTemplate, glib::Properties)]
    #[template(resource = "/org/gnome/Snapshot/ui/camera.ui")]
    #[properties(wrapper_type = super::Camera)]
    pub struct Camera {
        pub selection: gtk::SingleSelection,
        /// Hides the lenses next to a main one: for people they are one camera
        pub main_lenses: gtk::CustomFilter,
        /// The zoom that was asked for, where 1 is the main lens
        pub wanted_zoom: Cell<f64>,
        /// Whether the macro lens was asked for
        pub wants_macro: Cell<bool>,
        pub provider: OnceCell<aperture::DeviceProvider>,
        pub players: RefCell<Option<gtk::MediaFile>>,
        settings: OnceCell<gio::Settings>,
        pub permission_denied: Cell<bool>,

        pub recording_duration: Cell<u32>,
        pub recording_source: RefCell<Option<glib::source::SourceId>>,

        /// Whether the camera is actually being looked at: the camera page is
        /// the visible page in the window's navigation view, *and* the window
        /// isn't suspended. Kept separate from `aperture::ViewfinderState`
        /// because `stop_stream()`/`start_stream()` only pause and resume the
        /// GStreamer pipeline -- they never change `ViewfinderState`.
        pub page_visible: Cell<bool>,

        #[property(get, set = Self::set_capture_mode, explicit_notify, default)]
        capture_mode: Cell<crate::CaptureMode>,

        #[template_child]
        pub single_landscape_bp: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub dual_landscape_bp: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub dual_portrait_bp: TemplateChild<adw::Breakpoint>,

        #[template_child]
        pub recording_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub recording_label: TemplateChild<gtk::Label>,

        #[template_child]
        pub viewfinder: TemplateChild<aperture::Viewfinder>,
        /// Whether to start another recording when the one that is ending has ended
        pub records_again: Cell<bool>,
        #[template_child]
        pub flash_bin: TemplateChild<crate::FlashBin>,
        #[template_child]
        pub qr_screen_bin: TemplateChild<crate::QrScreenBin>,
        #[template_child]
        pub stack: TemplateChild<gtk::Stack>,

        #[template_child]
        pub overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub zoom_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub zoom_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub wide_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub wide_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub macro_button: TemplateChild<gtk::Button>,

        #[template_child]
        pub guidelines: TemplateChild<crate::GuidelinesBin>,

        #[template_child]
        pub camera_controls: TemplateChild<crate::CameraControls>,

        #[template_child]
        pub bottom_sheet: TemplateChild<adw::BottomSheet>,
        #[template_child]
        pub qr_bottom_sheet: TemplateChild<crate::QrBottomSheet>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Camera {
        const NAME: &'static str = "Camera";
        type Type = super::Camera;
        type ParentType = adw::BreakpointBin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
            klass.set_css_name("camera");
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[gtk::template_callbacks]
    impl Camera {
        fn set_capture_mode(&self, capture_mode: crate::CaptureMode) {
            if capture_mode != self.capture_mode.replace(capture_mode) {
                match capture_mode {
                    CaptureMode::Picture => {
                        self.obj().set_shutter_mode(crate::ShutterMode::Picture);
                    }
                    CaptureMode::Video => {
                        self.obj().set_shutter_mode(crate::ShutterMode::Video);
                    }
                    CaptureMode::QrDetection => (),
                };
                self.obj()
                    .set_detect_codes(matches!(capture_mode, CaptureMode::QrDetection));
                self.update_large_pictures();

                self.obj().notify_capture_mode();
            }
        }

        /// Uses the camera's largest size for pictures only, and only where that is switched on.
        fn update_large_pictures(&self) {
            self.viewfinder.set_large_pictures(
                matches!(self.capture_mode.get(), CaptureMode::Picture)
                    && self.settings().boolean("large-pictures"),
            );
        }

        pub fn settings(&self) -> &gio::Settings {
            self.settings
                .get_or_init(|| gio::Settings::new(config::APP_ID))
        }

        #[template_callback]
        fn change_breakpoint(&self, breakpoint: adw::Breakpoint) {
            let obj = self.obj();

            if breakpoint.eq(&self.dual_landscape_bp.get())
                || breakpoint.eq(&self.dual_portrait_bp.get())
            {
                obj.add_css_class("mobile");
            } else {
                obj.remove_css_class("mobile");
            }
        }

        /// Toggles between the whole picture of the main lens and twofold zoom.
        #[template_callback]
        fn on_zoom_button_clicked(&self) {
            let was_whole = !self.wants_macro.replace(false) && self.wanted_zoom.get() == 1.0;
            self.obj().zoom_to(if was_whole { 2.0 } else { 1.0 }, true);
        }

        /// Shows as much as possible.
        #[template_callback]
        fn on_wide_button_clicked(&self) {
            self.wants_macro.set(false);
            self.obj().zoom_to(0.0, true);
        }

        /// Toggles between the macro lens and the main one.
        #[template_callback]
        fn on_macro_button_clicked(&self) {
            self.wants_macro.set(!self.wants_macro.get());
            self.obj().zoom_to(1.0, true);
        }

        /// Swiping sideways goes to the next mode, as if the modes were next to each other.
        fn setup_mode_swipe(&self) {
            let obj = self.obj();

            let gesture = gtk::GestureDrag::new();
            // With a mouse, dragging moves the window.
            gesture.set_touch_only(true);
            gesture.connect_drag_update(glib::clone!(
                #[weak]
                obj,
                move |gesture, x, y| {
                    if x.hypot(y) < MODE_SWIPE_THRESHOLD {
                        return;
                    }
                    let sideways = x.abs() > 2.0 * y.abs();
                    let claimed = gesture
                        .current_sequence()
                        .map(|sequence| gesture.sequence_state(&sequence))
                        == Some(gtk::EventSequenceState::Claimed);
                    if !claimed {
                        gesture.set_state(if sideways && !obj.is_recording_active() {
                            gtk::EventSequenceState::Claimed
                        } else {
                            gtk::EventSequenceState::Denied
                        });
                    }
                }
            ));
            gesture.connect_drag_end(glib::clone!(
                #[weak]
                obj,
                move |gesture, x, _| {
                    let claimed = gesture
                        .current_sequence()
                        .map(|sequence| gesture.sequence_state(&sequence))
                        == Some(gtk::EventSequenceState::Claimed);
                    if !claimed || x.abs() < MODE_SWIPE_DISTANCE {
                        return;
                    }
                    let forwards = (x < 0.0) != (obj.direction() == gtk::TextDirection::Rtl);
                    if let Some(mode) = obj.capture_mode().neighbor(if forwards { 1 } else { -1 }) {
                        obj.set_capture_mode(mode);
                    }
                }
            ));
            self.overlay.add_controller(gesture);
        }

        fn setup_zoom(&self) {
            let obj = self.obj();

            // The controls lie on top of the viewfinder, so the gesture is on what contains both.
            let start = Rc::new(Cell::new(1.0));
            let gesture = gtk::GestureZoom::new();
            gesture.connect_begin(glib::clone!(
                #[weak]
                obj,
                #[strong]
                start,
                move |gesture, _| {
                    start.set(obj.imp().wanted_zoom.get());
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                }
            ));
            gesture.connect_scale_changed(glib::clone!(
                #[weak]
                obj,
                move |_, scale| obj.zoom_to(start.get() * scale, false)
            ));
            gesture.connect_end(glib::clone!(
                #[weak]
                obj,
                move |_, _| obj.settle_zoom()
            ));
            self.overlay.add_controller(gesture);

            self.viewfinder.connect_zoom_notify(glib::clone!(
                #[weak]
                obj,
                move |_| obj.update_zoom_buttons()
            ));
            self.viewfinder.connect_camera_notify(glib::clone!(
                #[weak]
                obj,
                move |_| {
                    obj.apply_zoom();
                    obj.update_zoom_buttons();
                }
            ));
            // The lens can't change during a recording, nor while a picture is taken.
            self.viewfinder.connect_is_recording_notify(glib::clone!(
                #[weak]
                obj,
                move |_| obj.update_zoom_buttons()
            ));
            self.viewfinder.connect_picture_done(glib::clone!(
                #[weak]
                obj,
                move |_, _| obj.settle_zoom()
            ));
            obj.update_zoom_buttons();
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for Camera {
        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();

            // The camera page is the window's initial page, so it starts
            // out visible; `Window::on_camera_page_hidden()`/
            // `on_camera_page_showing()` keep this in sync afterwards.
            self.page_visible.set(true);

            self.wanted_zoom.set(1.0);

            let provider = aperture::DeviceProvider::instance();
            self.provider.set(provider.clone()).unwrap();
            self.main_lenses.set_filter_func(glib::clone!(
                #[weak]
                provider,
                #[upgrade_or]
                true,
                move |camera| {
                    let camera = camera.downcast_ref::<aperture::Camera>().unwrap();
                    provider.main_lens(camera) == *camera
                }
            ));

            let create_shortcut = |shortcut, value: CaptureMode| {
                Shortcut::new(
                    ShortcutTrigger::parse_string(shortcut),
                    Some(CallbackAction::new(glib::clone!(
                        #[weak]
                        obj,
                        #[upgrade_or]
                        glib::Propagation::Proceed,
                        move |_, _| {
                            obj.set_capture_mode(value);
                            glib::Propagation::Proceed
                        }
                    ))),
                )
            };

            let controller = ShortcutController::new();
            controller.set_scope(gtk::ShortcutScope::Managed);
            controller.add_shortcut(create_shortcut("p", CaptureMode::Picture));
            controller.add_shortcut(create_shortcut("r", CaptureMode::Video));

            obj.add_controller(controller);

            provider.connect_camera_added(glib::clone!(
                #[weak]
                obj,
                move |_, _| {
                    obj.update_cameras_button();
                }
            ));
            provider.connect_camera_removed(glib::clone!(
                #[weak]
                obj,
                move |_, _| {
                    obj.update_cameras_button();
                }
            ));
            obj.update_cameras_button();

            self.viewfinder.connect_state_notify(glib::clone!(
                #[weak]
                obj,
                move |_| {
                    obj.update_state();
                }
            ));

            self.viewfinder.connect_code_detected(glib::clone!(
                #[weak]
                obj,
                move |_, code| {
                    match std::str::from_utf8(&code) {
                        Ok(code) => {
                            log::debug!("Detected QR code: {code}");
                            obj.imp().bottom_sheet.set_open(true);
                            obj.imp().qr_bottom_sheet.set_contents(code);
                            obj.imp().bottom_sheet.grab_focus();
                        }
                        Err(err) => {
                            log::error!("Could not decode QR code into utf8: {err}");
                        }
                    }
                }
            ));

            self.setup_zoom();
            self.setup_mode_swipe();

            self.qr_screen_bin.set_viewfinder(self.viewfinder.clone());

            obj.update_state();

            self.viewfinder.connect_is_recording_notify(glib::clone!(
                #[weak]
                obj,
                move |viewfinder| {
                    if viewfinder.is_recording() {
                        obj.set_shutter_mode(crate::ShutterMode::Recording);
                        obj.show_recording_label();
                    } else {
                        obj.hide_recording_label();
                        if matches!(obj.shutter_mode(), crate::ShutterMode::Recording) {
                            obj.set_shutter_mode(crate::ShutterMode::Video);
                        }
                    }
                }
            ));

            // Inhibit idle while the camera page is visible and the viewfinder
            // is actively streaming, so the display does not turn off
            // mid-capture. See GNOME/snapshot#366.
            self.viewfinder.connect_state_notify(glib::clone!(
                #[weak]
                obj,
                move |_| {
                    obj.update_idle_inhibit();
                }
            ));

            self.selection.set_model(Some(&gtk::FilterListModel::new(
                Some(provider.clone()),
                Some(self.main_lenses.clone()),
            )));
            self.selection.connect_selected_item_notify(glib::clone!(
                #[weak]
                obj,
                move |selection| {
                    if let Some(selected_item) = selection.selected_item() {
                        let camera = selected_item.downcast::<aperture::Camera>().ok();

                        if matches!(
                            obj.imp().viewfinder.state(),
                            aperture::ViewfinderState::Ready | aperture::ViewfinderState::Error
                        ) {
                            obj.set_camera_inner(camera);
                        }
                    }
                }
            ));

            self.camera_controls.set_selection(self.selection.clone());
            self.camera_controls.connect_camera_switched(glib::clone!(
                #[weak]
                obj,
                move |_: &CameraControls| {
                    obj.camera_switched();
                }
            ));

            self.settings()
                .bind(
                    "show-composition-guidelines",
                    &*self.guidelines,
                    "draw-guidelines",
                )
                .build();

            self.settings()
                .bind(
                    "enable-audio-recording",
                    &*self.viewfinder,
                    "disable-audio-recording",
                )
                .invert_boolean()
                .build();

            self.settings()
                .bind("capture-mode", &*obj, "capture-mode")
                .build();

            self.settings().connect_changed(
                Some("large-pictures"),
                glib::clone!(
                    #[weak(rename_to = imp)]
                    self,
                    move |_, _| imp.update_large_pictures()
                ),
            );
            self.update_large_pictures();

            let format = if aperture::is_h264_encoding_supported() {
                log::debug!("Found openh264enc feature, using the h264/mp4 profile");
                aperture::VideoFormat::H264Mp4
            } else {
                log::debug!("Did not find openh264enc feature, using the vp8/webm profile");
                aperture::VideoFormat::Vp8Webm
            };
            self.viewfinder.set_video_format(format);

            // Until the user chose. This writes the setting, so the switch shows what is used
            if self
                .settings()
                .user_value("enable-hardware-encoding")
                .is_none()
                && aperture::prefers_hardware_encoding()
                && let Err(err) = self
                    .settings()
                    .set_boolean("enable-hardware-encoding", true)
            {
                log::warn!("Could not enable hardware encoding: {err}");
            }

            self.settings()
                .bind(
                    "enable-hardware-encoding",
                    &*self.viewfinder,
                    "enable-hw-encoding",
                )
                .get_only()
                .build();

            obj.connect_current_breakpoint_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self,
                move |imp| {
                    if imp.current_breakpoint().is_none()
                        || imp
                            .current_breakpoint()
                            .is_some_and(|breakpoint| breakpoint.eq(&obj.dual_portrait_bp.get()))
                    {
                        imp.add_css_class("portrait");
                    } else {
                        imp.remove_css_class("portrait");
                    }
                }
            ));
        }
    }

    impl WidgetImpl for Camera {}
    impl BreakpointBinImpl for Camera {}
}

glib::wrapper! {
    pub struct Camera(ObjectSubclass<imp::Camera>)
        @extends gtk::Widget, adw::BreakpointBin,
        @implements gtk::ConstraintTarget, gtk::Buildable, gtk::Accessible;
}

impl Default for Camera {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Camera {
    pub fn new() -> Self {
        Self::default()
    }

    fn on_portal_not_allowed(&self) {
        // We don't start the device provider if we are not
        // allowed to use cameras.
        self.imp().permission_denied.set(true);
        self.update_state();
    }

    pub async fn start(&self) {
        let provider = self.imp().provider.get().unwrap();

        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            #[strong]
            provider,
            async move {
                if let Err(err) = ashpd::register_host_app(config::APP_ID.try_into().unwrap()).await
                {
                    log::error!(
                        "Failed to run org.freedesktop.host.portal.Registry.Register: {err}"
                    );
                }
                match stream().await {
                    Ok(fd) => {
                        if let Err(err) = provider.set_fd(fd) {
                            log::error!("Could not use the camera portal: {err}");
                        };
                    }
                    Err(err) => match err.downcast_ref::<ashpd::Error>() {
                        Some(ashpd::Error::Portal(ashpd::PortalError::NotAllowed(err))) => {
                            log::warn!("Permission to use the camera portal denied: {err:#?}");
                            obj.on_portal_not_allowed();
                            return;
                        }
                        Some(ashpd::Error::Zbus(ashpd::zbus::Error::MethodError(
                            name,
                            _,
                            message,
                        ))) if *name == "org.freedesktop.portal.Error.NotAllowed" => {
                            log::warn!("Permission to use the camera portal denied: {message}");
                            obj.on_portal_not_allowed();
                            return;
                        }
                        _ => (),
                    },
                }

                if let Err(err) = provider.start_with_default(glib::clone!(
                    #[weak]
                    obj,
                    #[upgrade_or]
                    false,
                    move |camera| {
                        let stored_id = obj.imp().settings().string("last-camera-id");
                        !stored_id.is_empty() && id_from_pw(camera) == stored_id
                    }
                )) {
                    log::error!("Could not start the device provider: {err}");
                } else {
                    log::debug!("Device provider started");
                    obj.update_cameras_button();
                };
            }
        ));
    }

    pub async fn start_recording(&self) -> anyhow::Result<()> {
        let imp = self.imp();
        let format = imp.viewfinder.video_format();
        let filename = utils::video_file_name(format);
        let path = utils::videos_dir()?.join(filename);

        imp.viewfinder.start_recording(path)?;

        Ok(())
    }

    /// Whether a recording was stopped and its file is not finished yet.
    pub fn is_stopping_recording(&self) -> bool {
        self.imp().viewfinder.is_stopping_recording()
    }

    /// Starts a recording as soon as the one that is ending has ended.
    pub fn record_again(&self) {
        self.imp().records_again.set(true);
    }

    pub fn stop_recording(&self) {
        let imp = self.imp();
        imp.records_again.set(false);
        if matches!(imp.viewfinder.state(), aperture::ViewfinderState::Ready)
            && imp.viewfinder.is_recording()
            && let Err(err) = imp.viewfinder.stop_recording()
        {
            log::error!("Could not stop camera: {err}");
        }
    }

    pub async fn take_picture(&self, format: crate::PictureFormat) -> anyhow::Result<()> {
        let imp = self.imp();
        let window = self.root().and_downcast::<crate::Window>().unwrap();

        // We enable the shutter whenever picture-stored is emitted.
        window.set_shutter_enabled(false);

        let filename = utils::picture_file_name(format);
        let path = utils::pictures_dir()?.join(filename);

        imp.viewfinder.take_picture(path)?;
        imp.flash_bin.flash();

        let settings = imp.settings();
        if settings.boolean("play-shutter-sound") {
            self.play_shutter_sound();
        }

        Ok(())
    }

    fn camera_switched(&self) {
        let current = self.current_main_lens();
        let next = self
            .imp()
            .selection
            .iter::<glib::Object>()
            .filter_map(|camera| camera.ok().and_downcast::<aperture::Camera>())
            .find(|camera| Some(camera) != current.as_ref());
        if let Some(camera) = next {
            self.set_camera_inner(Some(camera));
        }
    }

    fn set_camera_inner(&self, camera: Option<aperture::Camera>) {
        let imp = self.imp();

        if let Some(ref camera) = camera {
            let id = id_from_pw(camera);
            imp.settings().set_string("last-camera-id", &id).unwrap();
        }

        if imp.viewfinder.is_recording() {
            self.stop_recording();
        }

        imp.wants_macro.set(false);
        imp.wanted_zoom.set(1.0);
        imp.viewfinder.set_zoom(1.0);
        imp.viewfinder.set_camera(camera);
    }

    fn play_shutter_sound(&self) {
        // If we don't hold a reference to it there is a condition race which
        // will cause the sound to play only sometimes.
        let resource = "/org/gnome/Snapshot/sounds/camera-shutter.wav";
        let player = gtk::MediaFile::for_resource(resource);
        player.play();

        self.imp().players.replace(Some(player));
    }

    pub fn set_countdown(&self, countdown: u32) {
        self.imp().camera_controls.set_countdown(countdown);
    }

    pub fn start_countdown(&self) {
        self.imp().camera_controls.start_countdown();
    }

    pub fn stop_countdown(&self) {
        self.imp().camera_controls.stop_countdown();
    }

    pub fn shutter_mode(&self) -> crate::ShutterMode {
        self.imp().camera_controls.shutter_mode()
    }

    pub fn set_shutter_mode(&self, shutter_mode: crate::ShutterMode) {
        if matches!(shutter_mode, crate::ShutterMode::Picture) {
            self.stop_recording();
        }
        self.imp().camera_controls.set_shutter_mode(shutter_mode);
    }

    fn set_detect_codes(&self, detect_codes: bool) {
        let imp = self.imp();

        imp.viewfinder.set_detect_codes(detect_codes);
        imp.qr_screen_bin.set_enabled(detect_codes);

        let layout = if detect_codes {
            ControlsLayout::DetectingCodes
        } else {
            ControlsLayout::Default
        };
        imp.camera_controls.set_layout(layout);
    }

    pub fn set_gallery(&self, gallery: crate::Gallery) {
        let imp = self.imp();

        imp.viewfinder.connect_picture_done(glib::clone!(
            #[weak]
            gallery,
            #[weak(rename_to = obj)]
            self,
            move |_, file| {
                let window = obj.root().and_downcast::<crate::Window>().unwrap();
                window.set_shutter_enabled(true);
                // TODO Maybe report error via toast on None
                if let Some(file) = file {
                    gallery.add_image(file);
                }
            }
        ));
        imp.viewfinder.connect_recording_done(glib::clone!(
            #[weak]
            gallery,
            #[weak(rename_to = obj)]
            self,
            move |_, file| {
                let window = obj.root().and_downcast::<crate::Window>();
                if let Some(file) = file {
                    gallery.add_video(file);
                } else {
                    log::error!("Didn't find any file when recording finished!");
                    if let Some(window) = &window {
                        window.send_toast(&gettext("Could not record video"));
                    }
                }

                if !obj.imp().records_again.get() {
                    // The lens stayed the same during the recording
                    obj.settle_zoom();
                }
                if obj.imp().records_again.take() {
                    glib::spawn_future_local(async move {
                        if let Err(err) = obj.start_recording().await {
                            log::error!("Could not record video: {err}");
                            if let Some(window) = &window {
                                window.send_toast(&gettext("Could not record video"));
                            }
                        }
                    });
                }
            }
        ));
        imp.camera_controls.set_gallery(&gallery);
    }

    pub fn stop_stream(&self) {
        self.imp().viewfinder.stop_stream();
    }

    pub fn start_stream(&self) {
        self.imp().viewfinder.start_stream();
    }

    pub fn page_visible(&self) -> bool {
        self.imp().page_visible.get()
    }

    pub fn connect_recording_done<F: Fn() + 'static>(&self, f: F) {
        self.imp()
            .viewfinder
            .connect_recording_done(move |_, _| f());
    }

    pub fn set_page_visible(&self, visible: bool) {
        self.imp().page_visible.set(visible);
        self.update_idle_inhibit();
    }

    fn update_idle_inhibit(&self) {
        let Some(window) = self.root().and_downcast::<crate::Window>() else {
            return;
        };

        if self.imp().page_visible.get()
            && matches!(
                self.imp().viewfinder.state(),
                aperture::ViewfinderState::Ready
            )
        {
            window.inhibit("Camera viewfinder is active");
        } else {
            window.uninhibit();
        }
    }

    /// Multiplies the zoom, `None` goes back to the whole picture.
    pub fn change_zoom(&self, factor: Option<f64>) {
        let zoom = factor.map_or(1.0, |factor| self.imp().wanted_zoom.get() * factor);
        self.zoom_to(zoom, true);
    }

    /// The camera that stands for the lens in use in the list of cameras.
    fn current_main_lens(&self) -> Option<aperture::Camera> {
        let imp = self.imp();
        let camera = imp.viewfinder.camera()?;
        Some(imp.provider.get().unwrap().main_lens(&camera))
    }

    /// The lenses next to the one in use, and it, without the macro lens, by their zoom factors.
    fn zoom_lenses(&self) -> Vec<(f64, aperture::Camera)> {
        let imp = self.imp();
        let Some(camera) = imp.viewfinder.camera() else {
            return Vec::new();
        };
        let mut lenses = imp
            .provider
            .get()
            .unwrap()
            .lenses(&camera)
            .into_iter()
            .filter(|lens| !lens.is_macro())
            .map(|lens| (lens.lens_zoom().unwrap_or(1.0), lens))
            .collect::<Vec<_>>();
        lenses.sort_by(|a, b| a.0.total_cmp(&b.0));
        lenses
    }

    fn macro_lens(&self) -> Option<aperture::Camera> {
        let imp = self.imp();
        let camera = imp.viewfinder.camera()?;
        imp.provider
            .get()
            .unwrap()
            .lenses(&camera)
            .into_iter()
            .find(aperture::Camera::is_macro)
    }

    /// Zooms, with another lens if that is a better one. `settled` is whether the zoom stays: then
    /// the lens is the best one, otherwise it only changes if it has to.
    fn zoom_to(&self, zoom: f64, settled: bool) {
        let imp = self.imp();
        let camera = imp.viewfinder.camera();

        let (zoom, lens) = if imp.wants_macro.get() {
            (zoom.max(1.0), self.macro_lens())
        } else {
            let lenses = self.zoom_lenses();
            let factors = lenses.iter().map(|(factor, _)| *factor).collect::<Vec<_>>();
            let Some(least) = factors.first() else {
                return;
            };
            let zoom = zoom.max(*least);
            let zoom = if settled {
                lenses::snap(&factors, zoom)
            } else {
                zoom
            };
            let lens = match lenses
                .iter()
                .position(|(_, lens)| Some(lens) == camera.as_ref())
            {
                Some(current) => lenses::choose(&factors, current, zoom, settled),
                None => lenses::choose(&factors, 0, zoom, true),
            };
            (zoom, Some(lenses[lens].1.clone()))
        };
        imp.wanted_zoom.set(zoom.min(aperture::MAXIMUM_ZOOM));

        if lens.is_some()
            && lens != camera
            && !imp.viewfinder.is_recording()
            && !imp.viewfinder.is_stopping_recording()
            && !imp.viewfinder.is_taking_picture()
        {
            log::debug!(
                "Changing to the lens {}",
                lens.as_ref()
                    .and_then(|lens| lens.nick())
                    .unwrap_or_default()
            );
            // This applies the zoom, too
            imp.viewfinder.set_camera(lens);
        } else {
            self.apply_zoom();
        }
        self.update_zoom_buttons();
    }

    /// Changes to the best lens for the zoom, which had to wait until now.
    fn settle_zoom(&self) {
        self.zoom_to(self.imp().wanted_zoom.get(), true);
    }

    /// Has the viewfinder add what the lens in use doesn't do of the zoom.
    fn apply_zoom(&self) {
        let imp = self.imp();
        let lens = imp
            .viewfinder
            .camera()
            .filter(|camera| !camera.is_macro())
            .and_then(|camera| camera.lens_zoom())
            .unwrap_or(1.0);
        let zoom = imp.wanted_zoom.get() / lens;
        imp.viewfinder
            .set_zoom(zoom.clamp(1.0, aperture::MAXIMUM_ZOOM));
    }

    fn update_zoom_buttons(&self) {
        let imp = self.imp();

        let zoom = imp.wanted_zoom.get();
        let is_macro = imp.wants_macro.get();
        let recorded = imp
            .viewfinder
            .camera()
            .filter(|_| imp.viewfinder.is_recording());
        let lenses = self.zoom_lenses();
        let wide = lenses.first().filter(|(factor, _)| *factor < 1.0);
        let macro_lens = self.macro_lens();
        let has_lenses = wide.is_some() || macro_lens.is_some();
        let is_wide = wide.is_some() && !is_macro && zoom < 1.0;

        let update = |button: &gtk::Button, label: &gtk::Label, zoom, is_current: bool| {
            let zoom = utils::format_zoom(zoom);
            label.set_label(&zoom);
            // TRANSLATORS the name of a button for screen readers, {zoom} is for example 2×
            let name = gettext("Zoom {zoom}").replace("{zoom}", &zoom);
            button.update_property(&[gtk::accessible::Property::Label(&name)]);
            mark(button, has_lenses && is_current);
        };

        let is_main = !is_wide && !is_macro;
        let main_zoom = if is_main || !has_lenses { zoom } else { 1.0 };
        update(&imp.zoom_button, &imp.zoom_label, main_zoom, is_main);
        // Without the macro lens every other one can do this
        imp.zoom_button
            .set_sensitive(recorded.as_ref().is_none_or(|camera| !camera.is_macro()));

        imp.wide_button.set_visible(wide.is_some());
        if let Some((factor, lens)) = wide {
            let wide_zoom = if is_wide { zoom } else { *factor };
            update(&imp.wide_button, &imp.wide_label, wide_zoom, is_wide);
            imp.wide_button
                .set_sensitive(recorded.as_ref().is_none_or(|camera| camera == lens));
        }

        imp.macro_button.set_visible(macro_lens.is_some());
        imp.macro_button.set_sensitive(recorded.is_none());
        mark(&imp.macro_button, is_macro);
    }

    pub fn toggle_guidelines(&self) {
        let imp = self.imp();

        imp.guidelines
            .set_draw_guidelines(!imp.guidelines.draw_guidelines());
    }

    pub fn is_recording_active(&self) -> bool {
        self.imp().viewfinder.is_recording()
    }

    fn update_cameras_button(&self) {
        let imp = self.imp();

        // Whether a lens is one next to a main one depends on the other cameras
        imp.main_lenses.changed(gtk::FilterChange::Different);
        self.update_zoom_buttons();

        imp.camera_controls
            .update_visible_camera_button(imp.selection.n_items());

        // We need to set the correct selected item at least when loading. The
        // default camera might not be the first one. A similar thing happens
        // when a camera is removed.
        let camera = self.current_main_lens();
        if let Some(pos) = imp
            .selection
            // gtk::SingleSelection will Always returns glib::Object as its
            // gio::ListModel::item_type().
            .iter::<glib::Object>()
            .enumerate()
            .find(|(_pos, cam)| {
                cam.as_ref()
                    .is_ok_and(|c| c.downcast_ref::<aperture::Camera>() == camera.as_ref())
            })
            .map(|(pos, _cam)| pos)
        {
            imp.selection.set_selected(pos as u32);
        }
    }

    fn update_state(&self) {
        let imp = self.imp();

        if imp.permission_denied.get() {
            imp.stack.set_visible_child_name("permission-denied");
            return;
        }

        match imp.viewfinder.state() {
            aperture::ViewfinderState::Loading => {
                imp.stack.set_visible_child_name("loading");
            }
            aperture::ViewfinderState::Ready => {
                imp.stack.set_visible_child_name("camera");
            }
            aperture::ViewfinderState::NoCameras => imp.stack.set_visible_child_name("not-found"),
            aperture::ViewfinderState::Error => {
                imp.stack.set_visible_child_name("camera");

                let window = self.root().and_downcast::<crate::Window>().unwrap();
                window.send_toast(&gettext("Could not play camera stream"));
            }
        }
    }

    fn show_recording_label(&self) {
        let imp = self.imp();

        let source = glib::timeout_add_seconds_local(
            1,
            glib::clone!(
                #[weak(rename_to = obj)]
                self,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || {
                    let imp = obj.imp();

                    imp.recording_duration.update(|d| d + 1);
                    let duration = imp.recording_duration.get();

                    let minutes = duration.div_euclid(60);
                    let seconds = duration.rem_euclid(60);
                    imp.recording_label
                        .set_label(&format!("{minutes}∶{seconds:02}"));

                    glib::ControlFlow::Continue
                }
            ),
        );
        if let Some(old) = imp.recording_source.replace(Some(source)) {
            old.remove();
        }
        imp.recording_duration.set(0);
        imp.recording_revealer.set_reveal_child(true);
        imp.recording_label.set_label("0∶00");
    }

    fn hide_recording_label(&self) {
        let imp = self.imp();

        if let Some(source) = imp.recording_source.take() {
            source.remove();
            imp.recording_duration.set(0);
            imp.recording_label.set_label("0∶00");
            imp.recording_revealer.set_reveal_child(false);
        }
    }
}

async fn stream() -> anyhow::Result<OwnedFd> {
    let proxy = camera::Camera::new().await?;
    proxy
        .request_access(camera::CameraAccessOptions::default())
        .await
        .context("org.freedesktop.portal.Camera.AccessCamera failed")?;
    let is_present = proxy
        .is_present()
        .await
        .context("org.freedesktop.portal.Camera.IsCameraPresent failed")?;
    log::debug!("org.freedesktop.portal.Camera:IsCameraPresent: {is_present}");

    proxy
        .open_pipe_wire_remote(camera::OpenPipeWireRemoteOptions::default())
        .await
        .context("org.freedesktop.portal.Camera.OpenPipeWireRemote")
}

/// Shows people, also those with a screen reader, which one of the lenses is in use.
fn mark(button: &gtk::Button, is_current: bool) {
    if is_current {
        button.add_css_class("current");
    } else {
        button.remove_css_class("current");
    }
    button.update_state(&[gtk::accessible::State::Pressed(if is_current {
        gtk::AccessibleTristate::True
    } else {
        gtk::AccessibleTristate::False
    })]);
}

// Id used to identify the last-used camera.
fn id_from_pw(camera: &aperture::Camera) -> glib::GString {
    camera.display_name()
}
