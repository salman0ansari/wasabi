//! Transitions use elapsed time so dropped frames don't slow the interface.
use super::*;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(super) struct Timing {
    ms: f32,
    curve: [f32; 4],
}

pub(super) const BUTTON: Timing = Timing {
    ms: 150.,
    curve: [0.31, 0.94, 0.34, 1.],
};
pub(super) const QUICK: Timing = Timing {
    ms: 120.,
    curve: [0.2, 0., 0., 1.],
};

const PANEL: Timing = Timing {
    ms: 200.,
    curve: [0.25, 0.1, 0.25, 1.],
};

impl Timing {
    pub(super) fn animation(self) -> gpui::Animation {
        gpui::Animation::new(std::time::Duration::from_millis(self.ms as u64))
            .with_easing(move |t| self.ease(t))
    }

    // CSS cubic-bezier defines x as elapsed time. Solve for the parameter
    // first, then read y. All the curves here are monotonic in x.
    pub fn ease(self, time: f32) -> f32 {
        if time <= 0. || time >= 1. {
            return time.clamp(0., 1.);
        }
        let [x1, y1, x2, y2] = self.curve;
        let at = |t: f32, a: f32, b: f32| 3. * (1. - t) * t * ((1. - t) * a + t * b) + t * t * t;
        let (mut lo, mut hi) = (0., 1.);
        for _ in 0..16 {
            let t = (lo + hi) * 0.5;
            if at(t, x1, x2) < time {
                lo = t;
            } else {
                hi = t;
            }
        }
        at((lo + hi) * 0.5, y1, y2)
    }
}

#[derive(Default)]
pub(super) struct Transition {
    start: Option<Instant>,
    from: f32,
    pub value: f32,
    target: bool,
}

impl Transition {
    pub(super) fn panel(&mut self, open: bool, window: &Window, cx: &gpui::App) {
        if self.sample(open, Instant::now(), PANEL, cx.reduce_motion()) {
            window.request_animation_frame();
        }
    }

    pub(super) fn menu(&mut self, open: bool, window: &Window, cx: &gpui::App) {
        let timing = Timing {
            ms: if open { 300. } else { 150. },
            curve: [0.17, 0.17, 0., 1.],
        };
        if self.sample(open, Instant::now(), timing, cx.reduce_motion()) {
            window.request_animation_frame();
        }
    }

    /// Reverse an interrupted transition from its current position.
    fn sample(&mut self, target: bool, now: Instant, timing: Timing, reduced: bool) -> bool {
        if target != self.target {
            self.from = self.value;
            self.start = Some(now);
            self.target = target;
        }
        let Some(start) = self.start else {
            return false;
        };
        let end = if target { 1. } else { 0. };
        let elapsed = now.saturating_duration_since(start).as_secs_f32() * 1000.;
        if reduced || elapsed >= timing.ms || self.from == end {
            self.start = None;
            self.value = end;
            return false;
        }
        self.value = self.from + (end - self.from) * timing.ease(elapsed / timing.ms);
        true
    }
}

#[derive(Default)]
pub(super) struct Motion {
    pressed: Option<&'static str>,
    held: bool,
    pressure: Transition,
    pub info: Transition,
    pub filters: Transition,
    pub emoji: Transition,
    pub send: Transition,
    pub jump: Transition,
    pub scrolling: Option<(Instant, gpui::Pixels)>,
}

impl Wasabi {
    pub(super) fn advance_motion(&mut self, window: &Window, cx: &gpui::App) {
        let now = Instant::now();
        let reduced = cx.reduce_motion();
        let info = &mut self.motion.info;
        if info.sample(self.info.open, now, PANEL, reduced) {
            window.request_animation_frame();
        } else if !self.info.open {
            self.info.clear_details();
        }
        let extra = matches!(
            self.chat_filter,
            nav::Filter::Pinned | nav::Filter::Muted | nav::Filter::Direct
        );
        if self
            .motion
            .filters
            .sample(extra || self.more_filters, now, PANEL, reduced)
        {
            window.request_animation_frame();
        }
        if self.popup.as_mut().is_some_and(|p| !p.advance(window, cx)) {
            self.popup = None;
        }
        let emoji = matches!(self.picker.mode, Some(PickerMode::Emoji(_)));
        let send = !self.composer.read(cx).text().trim().is_empty();
        if self.motion.emoji.sample(emoji, now, PANEL, reduced) {
            window.request_animation_frame();
        }
        if self.motion.send.sample(send, now, QUICK, reduced) {
            window.request_animation_frame();
        }
        if let Some(thread) = &self.thread {
            let list = &thread.list;
            if let Some((start, distance)) = self.motion.scrolling {
                let elapsed = now.saturating_duration_since(start).as_secs_f32();
                let t = PANEL.ease(elapsed * 1000. / PANEL.ms);
                if reduced || t >= 1. {
                    list.set_follow_mode(FollowMode::Tail);
                    self.motion.scrolling = None;
                } else {
                    // Newly measured rows can change the distance mid-scroll.
                    let remaining = distance_to_end(list) - distance * (1. - t);
                    list.scroll_by(remaining.max(px(0.)));
                    window.request_animation_frame();
                }
            }
            let show = self.motion.scrolling.is_none() && !list.is_following_tail();
            if self.motion.jump.sample(show, now, BUTTON, reduced) {
                window.request_animation_frame();
            }
        }
        if let Some(viewer) = &mut self.viewer {
            viewer.advance(window, cx);
        }
        self.motion.frame(window, cx);
    }
}

fn distance_to_end(list: &ListState) -> gpui::Pixels {
    (list.max_offset_for_scrollbar().y + list.scroll_px_offset_for_scrollbar().y).max(px(0.))
}

impl Wasabi {
    pub(super) fn latest_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.motion.jump.value;
        button("latest", cx)
            .absolute()
            .right_1()
            .top(px(-54. + 10. * (1. - t)))
            .size(px(38.))
            .rounded_full()
            .shadow_md()
            .opacity(t)
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(theme::panel()))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(theme::raised())))
            .child(self.motion.icon("latest", Icon::ChevronDown, 21.))
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(thread) = &this.thread {
                    this.highlight = None;
                    this.motion.scrolling = Some((Instant::now(), distance_to_end(&thread.list)));
                    cx.notify();
                }
            }))
    }
}

impl Motion {
    pub fn release(&mut self, cx: &mut Context<Wasabi>) {
        if self.held {
            // Even a short tap between frames should register.
            self.pressure.value = self.pressure.value.max(0.35);
            self.held = false;
            cx.notify();
        }
    }

    fn frame(&mut self, window: &Window, cx: &gpui::App) {
        let now = Instant::now();
        let reduced = cx.reduce_motion();
        if !window.is_window_active() || reduced {
            self.held = false;
        }
        let timing = match self.pressed {
            Some("All" | "Unread" | "Pinned" | "Groups" | "Muted" | "Direct" | "send") => QUICK,
            _ => BUTTON,
        };
        if self.pressure.sample(self.held, now, timing, reduced) {
            window.request_animation_frame();
        } else if !self.held {
            self.pressed = None;
        }
    }

    pub fn pressure(&self, id: &str) -> f32 {
        if self.pressed == Some(id) {
            self.pressure.value
        } else {
            0.
        }
    }
    pub fn icon(&self, id: &str, name: Icon, diameter: f32) -> gpui::Svg {
        let scale = 1. - 0.13 * self.pressure(id);
        icon(name, diameter).with_transformation(gpui::Transformation::scale(size(scale, scale)))
    }
}

/// Scale the contents only. The hit area stays fixed during the press.
pub(super) fn button(id: &'static str, cx: &Context<Wasabi>) -> gpui::Stateful<gpui::Div> {
    div().id(id).on_mouse_down(
        gpui::MouseButton::Left,
        cx.listener(move |this, _, _, cx| {
            if !cx.reduce_motion() {
                if this.motion.pressed != Some(id) {
                    this.motion.pressure = Transition::default();
                }
                this.motion.pressed = Some(id);
                this.motion.held = true;
                this.motion
                    .pressure
                    .sample(true, Instant::now(), BUTTON, false);
                cx.notify();
            }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn curves_match_css_time_and_stop_at_endpoints() {
        for curve in [BUTTON, QUICK, PANEL] {
            assert_eq!(curve.ease(0.), 0.);
            assert_eq!(curve.ease(1.), 1.);
            let [x1, y1, x2, y2] = curve.curve;
            assert!(
                (curve.ease((3. * x1 + 3. * x2 + 1.) / 8.) - (3. * y1 + 3. * y2 + 1.) / 8.).abs()
                    < 0.0001
            );
        }
    }

    #[test]
    fn reverse_in_place_and_skip_animation_when_motion_is_reduced() {
        let mut t = Transition::default();
        let now = Instant::now();
        let mid = now + Duration::from_millis(55);
        assert!(t.sample(true, now, BUTTON, false));
        assert!(t.sample(true, mid, BUTTON, false));
        let at = t.value;
        assert!(at > 0. && at < 1.);
        assert!(t.sample(false, mid, BUTTON, false));
        assert_eq!(t.value, at);
        assert!(!t.sample(false, mid + Duration::from_millis(150), BUTTON, false));
        assert_eq!(t.value, 0.);
        assert!(!t.sample(true, mid, QUICK, true));
        assert_eq!(t.value, 1.);
    }
}
