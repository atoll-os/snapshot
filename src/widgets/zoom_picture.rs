// SPDX-FileCopyrightText: 2026 The Atoll authors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A picture to zoom into, with two fingers, a double tap or click, and Ctrl and the mouse wheel.

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

const MAXIMUM_ZOOM: f64 = 8.0;
/// What a double tap zooms to
const DOUBLE_TAP_ZOOM: f64 = 2.5;
const DURATION: u32 = 200;
/// How far a drag has to go before it moves the picture
const DRAG_THRESHOLD: f64 = 8.0;

/// What is shown of a picture. Positions are relative to the centre of the widget.
#[derive(Debug, Clone, Copy, PartialEq)]
struct View {
    zoom: f64,
    x: f64,
    y: f64,
}

impl Default for View {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            x: 0.0,
            y: 0.0,
        }
    }
}

impl View {
    /// Changes the zoom and keeps in place what is shown at `focus`.
    fn zoomed(self, zoom: f64, focus: (f64, f64)) -> Self {
        let zoom = zoom.clamp(1.0, MAXIMUM_ZOOM);
        let factor = zoom / self.zoom;
        Self {
            zoom,
            x: focus.0 - (focus.0 - self.x) * factor,
            y: focus.1 - (focus.1 - self.y) * factor,
        }
    }

    fn moved(self, x: f64, y: f64) -> Self {
        Self {
            x: self.x + x,
            y: self.y + y,
            ..self
        }
    }

    /// Moves the picture so that there is no space next to it that it could fill.
    ///
    /// `picture` is the size without zoom.
    fn limited(self, widget: (f64, f64), picture: (f64, f64)) -> Self {
        let limit = |position: f64, widget: f64, picture: f64| {
            let most = ((picture * self.zoom - widget) / 2.0).max(0.0);
            position.clamp(-most, most)
        };
        Self {
            x: limit(self.x, widget.0, picture.0),
            y: limit(self.y, widget.1, picture.1),
            ..self
        }
    }

    fn between(self, other: Self, progress: f64) -> Self {
        let mix = |a: f64, b: f64| a + (b - a) * progress;
        Self {
            zoom: mix(self.zoom, other.zoom),
            x: mix(self.x, other.x),
            y: mix(self.y, other.y),
        }
    }
}

mod imp {
    use std::cell::{Cell, OnceCell};

    use glib::Properties;

    use super::*;

    #[derive(Debug, Default, Properties)]
    #[properties(wrapper_type = super::ZoomPicture)]
    pub struct ZoomPicture {
        pub(super) picture: gtk::Picture,
        pub(super) view: Cell<View>,
        /// The view when a gesture or an animation began
        pub(super) start: Cell<View>,
        /// The view an animation goes to
        pub(super) target: Cell<View>,
        /// Where a pinch began
        pub(super) focus: Cell<(f64, f64)>,
        /// Where the mouse is
        pub(super) pointer: Cell<(f64, f64)>,
        pub(super) animation: OnceCell<adw::TimedAnimation>,

        /// Whether only a part of the picture is shown
        #[property(get)]
        pub(super) zoomed: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ZoomPicture {
        const NAME: &'static str = "ZoomPicture";
        type Type = super::ZoomPicture;
        type ParentType = gtk::Widget;
    }

    #[glib::derived_properties]
    impl ObjectImpl for ZoomPicture {
        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();
            self.picture.set_parent(&*obj);

            let target = adw::CallbackAnimationTarget::new(glib::clone!(
                #[weak]
                obj,
                move |progress| {
                    let imp = obj.imp();
                    obj.set_view(imp.start.get().between(imp.target.get(), progress));
                }
            ));
            let animation = adw::TimedAnimation::new(&*obj, 0.0, 1.0, DURATION, target);
            self.animation.set(animation).unwrap();

            obj.setup_gestures();
        }

        fn dispose(&self) {
            self.picture.unparent();
        }
    }

    impl WidgetImpl for ZoomPicture {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            self.picture.request_mode()
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            self.picture.measure(orientation, for_size)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let view = self
                .view
                .get()
                .limited((width as f64, height as f64), self.obj().picture_size());
            self.view.set(view);

            let (x, y) = (width as f32 / 2.0, height as f32 / 2.0);
            let zoom = view.zoom as f32;
            let transform = gsk::Transform::new()
                .translate(&graphene::Point::new(x + view.x as f32, y + view.y as f32))
                .scale(zoom, zoom)
                .translate(&graphene::Point::new(-x, -y));
            self.picture.allocate(width, height, -1, Some(transform));
        }
    }
}

glib::wrapper! {
    pub struct ZoomPicture(ObjectSubclass<imp::ZoomPicture>)
        @extends gtk::Widget,
        @implements gtk::ConstraintTarget, gtk::Buildable, gtk::Accessible;
}

impl Default for ZoomPicture {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl ZoomPicture {
    pub fn set_paintable(&self, paintable: Option<&impl IsA<gdk::Paintable>>) {
        self.imp().picture.set_paintable(paintable);
    }

    pub fn set_label(&self, label: &str) {
        self.imp()
            .picture
            .update_property(&[gtk::accessible::Property::Label(label)]);
    }

    /// Multiplies the zoom, `None` goes back to the whole picture.
    pub fn change_zoom(&self, factor: Option<f64>) {
        // The keys can be faster than the animation.
        let target = if self.animation().state() == adw::AnimationState::Playing {
            self.imp().target.get()
        } else {
            self.imp().view.get()
        };
        let zoom = factor.map_or(1.0, |factor| target.zoom * factor);
        self.animate_to(target.zoomed(zoom, (0.0, 0.0)));
    }

    /// Shows the whole picture at once.
    pub fn reset(&self) {
        self.animation().pause();
        self.set_view(View::default());
    }

    fn animation(&self) -> &adw::TimedAnimation {
        self.imp().animation.get().unwrap()
    }

    /// The size of the picture without zoom.
    fn picture_size(&self) -> (f64, f64) {
        let (width, height) = (self.width() as f64, self.height() as f64);
        let ratio = self
            .imp()
            .picture
            .paintable()
            .map_or(0.0, |paintable| paintable.intrinsic_aspect_ratio());
        if ratio <= 0.0 {
            return (width, height);
        }
        let width = width.min(height * ratio);
        (width, width / ratio)
    }

    fn limited(&self, view: View) -> View {
        let widget = (self.width() as f64, self.height() as f64);
        view.limited(widget, self.picture_size())
    }

    fn set_view(&self, view: View) {
        let imp = self.imp();

        imp.view.set(self.limited(view));
        self.queue_allocate();

        let zoomed = view.zoom > 1.0;
        if imp.zoomed.replace(zoomed) != zoomed {
            self.notify_zoomed();
        }
    }

    fn animate_to(&self, view: View) {
        let imp = self.imp();
        let animation = self.animation();

        animation.pause();
        imp.start.set(imp.view.get());
        imp.target.set(self.limited(view));
        animation.play();
    }

    fn offset_from_centre(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (
            x - self.width() as f64 / 2.0,
            y - self.height() as f64 / 2.0,
        )
    }

    fn setup_gestures(&self) {
        let pinch = gtk::GestureZoom::new();
        pinch.connect_begin(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            move |gesture, _| {
                let imp = obj.imp();
                obj.animation().pause();
                imp.start.set(imp.view.get());
                let centre = gesture.bounding_box_center().unwrap_or_default();
                imp.focus.set(obj.offset_from_centre(centre));
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
        ));
        pinch.connect_scale_changed(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            move |gesture, scale| {
                let imp = obj.imp();
                let (start, focus) = (imp.start.get(), imp.focus.get());
                let centre = gesture
                    .bounding_box_center()
                    .map_or(focus, |centre| obj.offset_from_centre(centre));
                obj.set_view(
                    start
                        .zoomed(start.zoom * scale, focus)
                        .moved(centre.0 - focus.0, centre.1 - focus.1),
                );
            }
        ));
        self.add_controller(pinch);

        let drag = gtk::GestureDrag::new();
        drag.connect_drag_begin(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            move |gesture, _, _| {
                let imp = obj.imp();
                if !obj.zoomed() {
                    // The drag goes to the next picture.
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                obj.animation().pause();
                imp.start.set(imp.view.get());
            }
        ));
        drag.connect_drag_update(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            move |gesture, x, y| {
                let claimed = gesture
                    .current_sequence()
                    .map(|sequence| gesture.sequence_state(&sequence))
                    == Some(gtk::EventSequenceState::Claimed);
                if claimed || x.hypot(y) > DRAG_THRESHOLD {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    obj.set_view(obj.imp().start.get().moved(x, y));
                }
            }
        ));
        self.add_controller(drag);

        let click = gtk::GestureClick::new();
        click.connect_released(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            move |gesture, n_press, x, y| {
                if n_press != 2 {
                    return;
                }
                gesture.set_state(gtk::EventSequenceState::Claimed);
                let view = obj.imp().view.get();
                let zoom = if obj.zoomed() { 1.0 } else { DOUBLE_TAP_ZOOM };
                obj.animate_to(view.zoomed(zoom, obj.offset_from_centre((x, y))));
            }
        ));
        self.add_controller(click);

        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            move |_, x, y| obj.imp().pointer.set(obj.offset_from_centre((x, y)))
        ));
        self.add_controller(motion);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.connect_scroll(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |scroll, _, y| {
                if !scroll
                    .current_event_state()
                    .contains(gdk::ModifierType::CONTROL_MASK)
                {
                    return glib::Propagation::Proceed;
                }
                let y = match scroll.unit() {
                    gdk::ScrollUnit::Surface => y / 40.0,
                    _ => y,
                };
                let focus = obj.imp().pointer.get();
                let view = obj.imp().view.get();
                obj.animation().pause();
                obj.set_view(view.zoomed(view.zoom * 1.25_f64.powf(-y), focus));
                glib::Propagation::Stop
            }
        ));
        self.add_controller(scroll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDGET: (f64, f64) = (360.0, 780.0);
    const PICTURE: (f64, f64) = (360.0, 270.0);

    #[test]
    fn test_zoomed_keeps_focus() {
        let view = View::default().zoomed(2.0, (90.0, -30.0));
        assert_eq!((view.x, view.y), (-90.0, 30.0));
        // The same place again
        let back = view.zoomed(1.0, (90.0, -30.0));
        assert_eq!(back, View::default());
        assert_eq!(view.zoomed(100.0, (0.0, 0.0)).zoom, MAXIMUM_ZOOM);
        assert_eq!(view.zoomed(0.1, (0.0, 0.0)).zoom, 1.0);
    }

    #[test]
    fn test_limited() {
        let view = View::default().zoomed(2.0, (0.0, 0.0));
        // As high as 540 the picture still fits into the widget.
        assert_eq!(
            view.moved(1000.0, 1000.0).limited(WIDGET, PICTURE),
            view.moved(180.0, 0.0)
        );
        let view = View::default().zoomed(4.0, (0.0, 0.0));
        assert_eq!(
            view.moved(0.0, -1000.0).limited(WIDGET, PICTURE),
            view.moved(0.0, -150.0)
        );
        assert_eq!(
            View::default().moved(9.0, 9.0).limited(WIDGET, PICTURE),
            View::default()
        );
    }
}
