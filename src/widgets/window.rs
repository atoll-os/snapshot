// SPDX-License-Identifier: GPL-3.0-or-later
use adw::prelude::*;
use gettextrs::gettext;
use gtk::subclass::prelude::*;
use gtk::{gio, glib};

use crate::Application;
use crate::CaptureMode;
use crate::config::{APP_ID, IS_DEVEL, VERSION};
use crate::utils;

/// The shell that lets the app in front have the volume keys
const VOLUME_KEYS_NAME: &str = "vibeos.Shell";
const VOLUME_KEYS_PATH: &str = "/vibeos/Shell";
/// How often to ask again, once a second, when the shell doesn't see the window in front yet
const VOLUME_KEYS_RETRIES: u32 = 3;

mod imp {
    use std::cell::{Cell, RefCell};

    use adw::subclass::prelude::*;
    use gtk::CompositeTemplate;

    use super::*;

    #[derive(Debug, CompositeTemplate)]
    #[template(resource = "/org/gnome/Snapshot/ui/window.ui")]
    pub struct Window {
        #[template_child]
        pub camera: TemplateChild<crate::Camera>,
        #[template_child]
        pub gallery: TemplateChild<crate::Gallery>,
        #[template_child]
        pub navigation_view: TemplateChild<adw::NavigationView>,
        #[template_child]
        pub camera_page: TemplateChild<adw::NavigationPage>,
        #[template_child]
        pub gallery_page: TemplateChild<adw::NavigationPage>,
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,

        pub settings: gio::Settings,
        pub countdown_timer_id: RefCell<Option<glib::SourceId>>,
        pub is_active_handle: RefCell<Option<glib::SignalHandlerId>>,

        pub inhibit_cookie: Cell<Option<u32>>,

        pub camera_page_hidden: Cell<bool>,
        pub screen_locked: Cell<bool>,
        pub screen_lock_watch: RefCell<Option<gio::SignalSubscription>>,

        pub volume_keys_taken: Cell<bool>,
    }

    impl Default for Window {
        fn default() -> Self {
            Self {
                camera: TemplateChild::default(),
                gallery: TemplateChild::default(),
                navigation_view: TemplateChild::default(),
                camera_page: TemplateChild::default(),
                gallery_page: TemplateChild::default(),
                toast_overlay: TemplateChild::default(),

                settings: gio::Settings::new(APP_ID),
                countdown_timer_id: Default::default(),
                is_active_handle: Default::default(),

                inhibit_cookie: Default::default(),

                camera_page_hidden: Default::default(),
                screen_locked: Default::default(),
                screen_lock_watch: Default::default(),

                volume_keys_taken: Default::default(),
            }
        }
    }

    #[gtk::template_callbacks]
    impl Window {
        #[template_callback]
        fn on_narrow(&self) {
            self.toast_overlay.add_css_class("narrow");
        }

        #[template_callback]
        fn on_wide(&self) {
            self.toast_overlay.remove_css_class("narrow");
        }

        #[template_callback]
        fn on_camera_page_hidden(&self) {
            let obj = self.obj();

            if self.camera.is_recording_active() {
                self.camera.stop_recording();
            }

            self.camera_page_hidden.set(true);
            obj.update_stream();
            obj.update_volume_keys();

            match obj.capture_mode() {
                CaptureMode::Picture => obj.set_shutter_mode(crate::ShutterMode::Picture),
                CaptureMode::Video => obj.set_shutter_mode(crate::ShutterMode::Video),
                CaptureMode::QrDetection => (),
            }

            obj.set_shutter_enabled(false);
        }

        #[template_callback]
        fn on_camera_page_showing(&self) {
            self.camera_page_hidden.set(false);
            self.obj().update_stream();
            self.obj().update_volume_keys();
            self.obj().set_shutter_enabled(true);
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Window {
        const NAME: &'static str = "Window";
        type Type = super::Window;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();

            klass.install_action_async("win.take-picture", None, async |window, _, _| {
                if let Err(err) = window.on_take_picture().await {
                    match window.capture_mode() {
                        CaptureMode::Picture => {
                            log::error!("Could not take picture: {err}");
                            window.send_toast(&gettext("Could not take picture"));
                        }
                        CaptureMode::Video => {
                            log::error!("Could not record video: {err}");
                            window.send_toast(&gettext("Could not record video"));
                        }
                        CaptureMode::QrDetection => (),
                    }
                };
            });
            klass.install_action("win.about", None, |window, _, _| {
                window.show_about_dialog();
            });
            klass.install_action("win.toggle-gallery", None, |window, _, _| {
                let imp = window.imp();

                if imp
                    .navigation_view
                    .visible_page()
                    .is_some_and(|page| page == *imp.camera_page)
                {
                    imp.navigation_view.push(&*imp.gallery_page);
                    window.imp().gallery.open();
                } else {
                    imp.navigation_view.pop();
                }
            });
            klass.install_action("win.toggle-guidelines", None, |window, _, _| {
                let imp = window.imp();

                imp.camera.toggle_guidelines();
            });
            for (action, factor) in [
                ("win.zoom-in", Some(1.25)),
                ("win.zoom-out", Some(1.0 / 1.25)),
                ("win.zoom-reset", None),
            ] {
                klass.install_action(action, None, move |window, _, _| {
                    let imp = window.imp();
                    if imp.navigation_view.visible_page().as_ref() == Some(&*imp.gallery_page) {
                        imp.gallery.change_zoom(factor);
                    } else {
                        imp.camera.change_zoom(factor);
                    }
                });
            }
            klass.install_action("win.preferences", None, |window, _, _| {
                window.show_preferences_window();
            });
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for Window {
        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();

            // Devel Profile
            if IS_DEVEL {
                obj.add_css_class("devel");
            }

            obj.action_set_enabled("win.toggle-gallery", false);
            self.gallery.connect_item_added(glib::clone!(
                #[weak]
                obj,
                move |_, _| {
                    obj.action_set_enabled("win.toggle-gallery", true);
                }
            ));
            self.gallery.connect_item_removed(glib::clone!(
                #[weak]
                obj,
                move |gallery, _| {
                    if gallery.items().is_empty() {
                        let imp = obj.imp();

                        obj.action_set_enabled("win.toggle-gallery", false);
                        imp.navigation_view.pop();
                    }
                }
            ));

            obj.connect_suspended_notify(|window| window.update_stream());
            self.camera.connect_recording_done(glib::clone!(
                #[weak]
                obj,
                move || obj.update_stream()
            ));
            glib::spawn_future_local(glib::clone!(
                #[weak]
                obj,
                async move { obj.watch_screen_lock().await }
            ));

            obj.connect_is_active_notify(|window| window.update_volume_keys());
            obj.connect_visible_dialog_notify(|window| window.update_volume_keys());

            // Load latest window state
            obj.load_window_size();
            obj.setup_gactions();

            // TODO Ensure the initial values are set. This should be done more
            // cleanly.
            self.camera.set_capture_mode(obj.capture_mode());
            let duration = obj.countdown();
            self.camera.set_countdown(duration as u32);

            self.camera.set_gallery(self.gallery.get());

            // We start the camera only after the window is active.
            let is_active_handle = obj.connect_is_active_notify(|obj| {
                if !obj.is_active() {
                    return;
                }
                if let Some(handle) = obj.imp().is_active_handle.take() {
                    obj.disconnect(handle);
                }
                glib::spawn_future_local(glib::clone!(
                    #[weak]
                    obj,
                    async move {
                        obj.imp().camera.start().await;
                    }
                ));
            });
            self.is_active_handle.replace(Some(is_active_handle));
        }
    }

    impl WidgetImpl for Window {}
    impl WindowImpl for Window {
        // Save window state on delete event
        fn close_request(&self) -> glib::Propagation {
            let window = self.obj();

            if let Err(err) = window.save_window_size() {
                log::warn!("Failed to save window state, {err:?}");
            }

            window.finish();

            // Pass close request on to the parent
            self.parent_close_request()
        }
    }

    impl ApplicationWindowImpl for Window {}
    impl AdwApplicationWindowImpl for Window {}
}

glib::wrapper! {
    pub struct Window(ObjectSubclass<imp::Window>)
        @extends gtk::Widget, gtk::Window, gtk::ApplicationWindow, adw::ApplicationWindow,
        @implements gio::ActionMap, gio::ActionGroup, gtk::ConstraintTarget, gtk::Accessible, gtk::Buildable, gtk::ShortcutManager, gtk::Native, gtk::Root;
}

impl Window {
    pub fn new(app: &Application) -> Self {
        let window: Self = glib::Object::builder().property("application", app).build();
        // This needs the application's connection to the bus.
        window.watch_volume_keys();
        window
    }

    /// Lets the camera run only while someone can see the viewfinder, or for a recording.
    fn update_stream(&self) {
        let imp = self.imp();

        let visible =
            !imp.camera_page_hidden.get() && !imp.screen_locked.get() && !self.is_suspended();
        if visible == imp.camera.page_visible() || (!visible && imp.camera.is_recording_active()) {
            return;
        }

        imp.camera.set_page_visible(visible);
        if visible {
            log::debug!("Viewfinder visible: starting stream");
            imp.camera.start_stream();
        } else {
            log::debug!("Viewfinder not visible: stopping stream");
            imp.camera.stop_stream();
        }
    }

    /// The compositor doesn't have to suspend the windows behind the lock screen, and it takes a
    /// while when it does.
    async fn watch_screen_lock(&self) {
        let connection = match gio::bus_get_future(gio::BusType::Session).await {
            Ok(connection) => connection,
            Err(err) => {
                log::warn!("Can't tell when the screen is locked: {err}");
                return;
            }
        };
        let watch = connection.subscribe_to_signal(
            None,
            Some("org.gnome.ScreenSaver"),
            Some("ActiveChanged"),
            Some("/org/gnome/ScreenSaver"),
            None,
            gio::DBusSignalFlags::NONE,
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |signal| {
                    if let Some((locked,)) = signal.parameters.get::<(bool,)>() {
                        window.imp().screen_locked.set(locked);
                        window.update_stream();
                        window.update_volume_keys();
                    }
                }
            ),
        );
        self.imp().screen_lock_watch.replace(Some(watch));

        let locked = connection
            .call_future(
                Some("org.gnome.ScreenSaver"),
                "/org/gnome/ScreenSaver",
                "org.gnome.ScreenSaver",
                "GetActive",
                None,
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                -1,
            )
            .await;
        match locked.map(|locked| locked.get::<(bool,)>()) {
            Ok(Some((true,))) => {
                self.imp().screen_locked.set(true);
                self.update_stream();
                self.update_volume_keys();
            }
            Ok(_) => (),
            Err(err) => log::warn!("Can't tell whether the screen is locked: {err}"),
        }
    }

    fn setup_gactions(&self) {
        let imp = self.imp();

        let countdown_action = imp.settings.create_action("countdown");
        self.imp().settings.connect_changed(
            Some("countdown"),
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |_, _| {
                    window.countdown_cancel();
                    let duration = window.countdown();
                    window.imp().camera.set_countdown(duration as u32);
                }
            ),
        );
        self.add_action(&countdown_action);

        imp.camera.connect_capture_mode_notify(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                window.countdown_cancel();
                window.update_volume_keys();
            }
        ));
    }

    /// Asks for the volume keys again when the shell that has them was restarted.
    fn watch_volume_keys(&self) {
        let Some(connection) = self.application().and_then(|app| app.dbus_connection()) else {
            return;
        };
        // This lasts as long as the application, which has no other window.
        gio::bus_watch_name_on_connection(
            &connection,
            VOLUME_KEYS_NAME,
            gio::BusNameWatcherFlags::NONE,
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |_, _, _| {
                    window.imp().volume_keys_taken.set(false);
                    window.update_volume_keys();
                }
            ),
            |_, _| (),
        );
    }

    /// Takes the volume keys as the shutter while the viewfinder is in front. The shell calls the
    /// action `app.volume-key` then, and takes the keys back when the window loses the focus.
    fn update_volume_keys(&self) {
        let imp = self.imp();

        // In the gallery the keys are for the volume of a video.
        let take = self.is_active()
            && !imp.camera_page_hidden.get()
            && !imp.screen_locked.get()
            && self.visible_dialog().is_none()
            && !matches!(self.capture_mode(), CaptureMode::QrDetection);
        if take != imp.volume_keys_taken.replace(take) {
            self.ask_for_volume_keys(take, VOLUME_KEYS_RETRIES);
        }
    }

    fn ask_for_volume_keys(&self, take: bool, retries: u32) {
        let Some(connection) = self.application().and_then(|app| app.dbus_connection()) else {
            return;
        };
        connection.call(
            Some(VOLUME_KEYS_NAME),
            VOLUME_KEYS_PATH,
            VOLUME_KEYS_NAME,
            "TakeVolumeKeys",
            Some(&(APP_ID, take).to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            -1,
            gio::Cancellable::NONE,
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |result| {
                    let Err(err) = result else {
                        return;
                    };
                    log::debug!("The volume keys stay with the shell: {err}");
                    // After unlocking, the window is active before the shell gives it the focus.
                    if take && retries > 0 && err.matches(gio::DBusError::AccessDenied) {
                        glib::timeout_add_seconds_local_once(1, move || {
                            if window.imp().volume_keys_taken.get() {
                                window.ask_for_volume_keys(true, retries - 1);
                            }
                        });
                    }
                }
            ),
        );
    }

    pub fn on_volume_key(&self) {
        // The keys can have been given back while this was on its way.
        if self.imp().volume_keys_taken.get() {
            // It fails while the shutter is disabled.
            let _ = WidgetExt::activate_action(self, "win.take-picture", None);
        }
    }

    fn save_window_size(&self) -> Result<(), glib::BoolError> {
        let imp = self.imp();

        let (width, height) = self.default_size();

        imp.settings.set_int("window-width", width)?;
        imp.settings.set_int("window-height", height)?;

        imp.settings
            .set_boolean("is-maximized", self.is_maximized())?;

        Ok(())
    }

    fn load_window_size(&self) {
        let imp = self.imp();

        let width = imp.settings.int("window-width");
        let height = imp.settings.int("window-height");
        let is_maximized = imp.settings.boolean("is-maximized");

        self.set_default_size(width, height);

        if is_maximized {
            self.maximize();
        }
    }

    fn show_about_dialog(&self) {
        let dialog = adw::AboutDialog::from_appdata(
            &format!("/org/gnome/Snapshot/{APP_ID}.metainfo.xml"),
            VERSION.split('-').next(),
        );
        dialog.set_translator_credits(&gettext("translator-credits"));
        dialog.set_developers(&["Maximiliano Sandoval", "Jamie Murphy <jmurphy@gnome.org>"]);
        dialog.set_designers(&["Tobias Bernard"]);
        dialog.set_debug_info(&utils::debug_info());

        if IS_DEVEL {
            dialog.set_version(VERSION);
        }

        dialog.present(Some(self));
    }

    fn countdown_cancel(&self) {
        if let Some(source_id) = self.imp().countdown_timer_id.take() {
            source_id.remove();
        }
        self.countdown_cleanup();
    }

    fn countdown_cleanup(&self) {
        self.imp().camera.stop_countdown();
    }

    fn countdown_start(&self) {
        if self.is_countdown_active() {
            return;
        }

        let duration: i32 = self.countdown();

        self.imp().camera.set_countdown(duration as u32);
        self.imp().camera.start_countdown();

        let duration = std::time::Duration::from_secs(duration as u64);
        let countdown_timer_id = glib::timeout_add_local_once(
            duration,
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move || {
                    window.imp().countdown_timer_id.take();
                    glib::spawn_future_local(glib::clone!(
                        #[weak]
                        window,
                        async move {
                            if let Err(err) = window.shutter_action().await {
                                match window.capture_mode() {
                                    CaptureMode::Picture => {
                                        log::error!("Could not take picture: {err}");
                                        window.send_toast(&gettext("Could not take picture"));
                                    }
                                    CaptureMode::Video => {
                                        log::error!("Could not record video: {err}");
                                        window.send_toast(&gettext("Could not record video"));
                                    }
                                    CaptureMode::QrDetection => (),
                                }
                            };
                        }
                    ));
                    window.countdown_cleanup();
                }
            ),
        );
        if let Some(old_id) = self
            .imp()
            .countdown_timer_id
            .replace(Some(countdown_timer_id))
        {
            old_id.remove();
        }
    }

    async fn shutter_action(&self) -> anyhow::Result<()> {
        let imp = self.imp();

        if matches!(self.capture_mode(), CaptureMode::Video) {
            if imp.camera.is_stopping_recording() {
                imp.camera.record_again();
            } else if imp.camera.is_recording_active() {
                // disable the button while the video is ending
                //
                // TODO This is prone to errors, create start/stop_decoding functions
                // that do the correct thing.
                self.set_shutter_enabled(false);
                imp.camera.stop_recording();
                self.set_shutter_enabled(true);
            } else {
                imp.camera.start_recording().await?;
            }
        } else {
            let format = imp.settings.enum_("picture-format").into();
            imp.camera.take_picture(format).await?;
        }

        Ok(())
    }

    fn countdown(&self) -> i32 {
        self.imp().settings.int("countdown")
    }

    fn is_countdown_active(&self) -> bool {
        self.imp().countdown_timer_id.borrow().is_some()
    }

    async fn on_take_picture(&self) -> anyhow::Result<()> {
        let imp = self.imp();
        if imp.camera.is_recording_active() {
            self.shutter_action().await?;
        } else if self.countdown() > 0 {
            if self.is_countdown_active() {
                self.countdown_cancel();
            } else {
                self.countdown_start();
            }
        } else {
            self.shutter_action().await?;
        }
        Ok(())
    }

    fn capture_mode(&self) -> CaptureMode {
        self.imp().settings.enum_("capture-mode").into()
    }

    fn set_shutter_mode(&self, shutter_mode: crate::ShutterMode) {
        self.imp().camera.set_shutter_mode(shutter_mode);
    }

    fn show_preferences_window(&self) {
        if self.visible_dialog().is_some() {
            return;
        }
        let is_recording = self.imp().camera.is_recording_active();
        let preferences = crate::PreferencesWindow::new(is_recording);
        preferences.present(Some(self));
    }

    pub fn send_toast(&self, text: &str) {
        self.add_toast(adw::Toast::new(text));
    }

    pub fn add_toast(&self, toast: adw::Toast) {
        self.imp().toast_overlay.add_toast(toast);
    }

    /// Finishes what can't wait until after the window is gone.
    pub fn finish(&self) {
        self.imp().gallery.finish_deleting();
    }

    pub fn set_shutter_enabled(&self, enabled: bool) {
        self.action_set_enabled("win.take-picture", enabled);
    }

    pub fn inhibit(&self, reason: &str) {
        let imp = self.imp();
        let Some(app) = self.application() else {
            return;
        };

        // We make sure the app is not doubly inhibited.
        self.uninhibit();

        let cookie = app.inhibit(Some(self), gtk::ApplicationInhibitFlags::IDLE, Some(reason));
        if cookie > 0 {
            log::debug!("Inhibiting app with reason '{reason}' and cookie: {cookie}");
            imp.inhibit_cookie.set(Some(cookie));
        }
    }

    pub fn uninhibit(&self) {
        let imp = self.imp();
        let Some(app) = self.application() else {
            return;
        };
        if let Some(cookie) = imp.inhibit_cookie.take() {
            log::debug!("Uninhibiting app with cookie: {cookie}");
            app.uninhibit(cookie);
        }
    }
}
