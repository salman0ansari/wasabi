//! Transitions use elapsed time so dropped frames don't slow the interface.
use super::*;
use std::collections::HashMap;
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

/// WhatsApp's curve for the photo viewer: fast out, long settle.
pub(super) const SLIDE: Timing = Timing {
    ms: 300.,
    curve: [0.1, 0.82, 0.25, 1.],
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

    /// Grow from nothing, like WhatsApp's emoji panel and reaction bar.
    pub(super) fn slide(&mut self, open: bool, window: &Window, cx: &gpui::App) {
        if self.sample(open, Instant::now(), SLIDE, cx.reduce_motion()) {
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
    pub mute: Transition,
    background: Option<(Instant, u32)>,
    pub filters: Transition,
    pub emoji: Transition,
    pub send: Transition,
    pub jump: Transition,
    pub messages: MessageMotion,
    pub chats: ChatMoves,
    pub scrolling: Option<(Instant, gpui::Pixels)>,
}

/// Chats gliding to a new place in the list, as WhatsApp's do when a
/// message moves one up: each starts where it was and eases home.
#[derive(Default)]
pub(super) struct ChatMoves {
    start: Option<Instant>,
    /// How far each chat started from its new place, in pixels.
    from: HashMap<String, f32>,
}

const REORDER: Timing = Timing {
    ms: 200.,
    curve: [0.42, 0., 0.58, 1.],
};

impl ChatMoves {
    pub fn reorder(&mut self, old: &[ChatSummary], new: &[ChatSummary]) {
        let was: HashMap<&str, usize> = old
            .iter()
            .enumerate()
            .map(|(i, c)| (c.jid.as_str(), i))
            .collect();
        let now = Instant::now();
        // Rows still moving start from where they are now.
        let current: HashMap<String, f32> = self
            .from
            .keys()
            .map(|jid| (jid.clone(), self.offset_at(jid, now)))
            .collect();
        let mut from = HashMap::new();
        for (i, chat) in new.iter().enumerate() {
            if let Some(&j) = was.get(chat.jid.as_str()) {
                let offset = (j as f32 - i as f32) * super::CHAT_ROW
                    + current.get(&chat.jid).copied().unwrap_or(0.);
                if offset != 0. {
                    from.insert(chat.jid.clone(), offset);
                }
            }
        }
        if !from.is_empty() {
            self.from = from;
            self.start = Some(now);
        }
    }

    fn offset_at(&self, jid: &str, now: Instant) -> f32 {
        let (Some(start), Some(from)) = (self.start, self.from.get(jid)) else {
            return 0.;
        };
        let t = now.saturating_duration_since(start).as_secs_f32() * 1000. / REORDER.ms;
        from * (1. - REORDER.ease(t))
    }

    pub fn offset(&self, jid: &str) -> f32 {
        self.offset_at(jid, Instant::now())
    }

    fn advance(&mut self, now: Instant, reduced: bool) -> bool {
        let done = self.start.is_none_or(|start| {
            reduced || now.saturating_duration_since(start).as_secs_f32() * 1000. >= REORDER.ms
        });
        if done {
            *self = Self::default();
        }
        !done
    }
}

/// Track message IDs independently of virtual row lifetimes. Scrolling an
/// existing bubble back into view must not replay its entrance.
#[derive(Default, Clone, Copy)]
pub(super) struct MessageMotion {
    arrival: Option<(i64, Instant)>,
    highlight: Option<(i64, Instant)>,
}

impl MessageMotion {
    pub fn arrive(&mut self, row: i64) {
        self.arrival = Some((row, Instant::now()));
    }

    pub fn highlight(&mut self, row: i64) {
        self.highlight = Some((row, Instant::now()));
    }

    fn advance(&mut self, now: Instant, reduced: bool) -> bool {
        self.arrival = self
            .arrival
            .filter(|(_, t)| !reduced && now.saturating_duration_since(*t).as_millis() < 150);
        self.highlight = self
            .highlight
            .filter(|(_, t)| now.saturating_duration_since(*t).as_millis() < 1250);
        self.arrival.is_some() || self.highlight.is_some()
    }

    pub fn entrance(&self, row: i64) -> f32 {
        self.arrival
            .filter(|(id, _)| *id == row)
            .map_or(1., |(_, start)| {
                BUTTON.ease(start.elapsed().as_secs_f32() * 1000. / BUTTON.ms)
            })
    }

    pub fn emphasis(&self, row: i64, reduced: bool) -> f32 {
        self.highlight
            .filter(|(id, _)| *id == row)
            .map_or(0., |(_, start)| {
                if reduced {
                    1.
                } else {
                    1. - PANEL.ease((start.elapsed().as_secs_f32() - 0.85) / 0.4)
                }
            })
    }
}

impl Wasabi {
    pub(super) fn advance_motion(&mut self, window: &Window, cx: &gpui::App) {
        let now = Instant::now();
        let reduced = cx.reduce_motion();
        if self.motion.messages.advance(now, reduced) {
            window.request_animation_frame();
        }
        if self.motion.chats.advance(now, reduced) {
            window.request_animation_frame();
        }
        let info = &mut self.motion.info;
        let leaving = !self.info.open && (info.target || info.value > 0.);
        info.panel(self.info.open, window, cx);
        if leaving && info.value == 0. {
            self.info.clear_details();
        }
        let muted = self.selected_chat().is_some_and(|chat| chat.muted);
        if self
            .motion
            .mute
            .sample(muted, now, BUTTON, reduced || !self.info.open)
        {
            window.request_animation_frame();
        }
        let extra = matches!(
            self.chat_filter,
            nav::Filter::Pinned | nav::Filter::Muted | nav::Filter::Direct
        );
        self.motion
            .filters
            .panel(extra || self.more_filters, window, cx);
        if let Some((start, _)) = self.motion.background {
            if reduced || now.duration_since(start).as_millis() >= 400 {
                self.motion.background = None;
            } else {
                window.request_animation_frame();
            }
        }
        if self.popup.as_mut().is_some_and(|p| !p.advance(window, cx)) {
            self.popup = None;
        }
        let emoji = matches!(self.picker.mode, Some(PickerMode::Emoji(_)));
        let send = !self.composer.read(cx).text().trim().is_empty();
        self.motion.emoji.slide(emoji, window, cx);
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
        // A playing voice note moves its waveform.
        if self
            .active
            .as_ref()
            .and_then(|a| a.player.as_ref())
            .is_some_and(|p| !p.paused())
        {
            window.request_animation_frame();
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

    pub fn background_changed(&mut self, old: u32) {
        self.background = Some((Instant::now(), old));
    }

    pub fn wallpaper(&self, width: f32, height: f32) -> impl IntoElement {
        let mut background = div().absolute().inset_0();
        let mut opacity = 1.;
        if let Some((start, old)) = self.background {
            let ms = start.elapsed().as_secs_f32() * 1000.;
            let fade = Timing { ms: 300., ..PANEL };
            let pattern = Timing {
                ms: 300.,
                curve: [0., 0., 0.58, 1.],
            };
            background = background.bg(rgba(
                (old << 8) | ((1. - fade.ease(ms / fade.ms)) * 255.) as u32,
            ));
            opacity = pattern.ease((ms - 100.) / pattern.ms);
        }
        background.child(layout::wallpaper(width, height).opacity(opacity))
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

/// Brief entrance shared by dialogs and composer suggestions.
pub(super) fn rise<T: Styled>(element: T, progress: f32) -> T {
    element
        .relative()
        .top(px(8. * (1. - progress)))
        .opacity(progress)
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
    fn new_message_motion_expires_and_never_applies_to_history() {
        let mut m = MessageMotion::default();
        m.arrive(42);
        assert_eq!(m.entrance(41), 1.);
        let start = m.arrival.unwrap().1;
        assert!(m.advance(start, false));
        assert!(!m.advance(start + Duration::from_millis(150), false));
        assert_eq!(m.entrance(42), 1.);
        m.arrive(43);
        assert!(!m.advance(Instant::now(), true));
        m.highlight(40);
        assert_eq!(m.emphasis(40, true), 1.);
        assert_eq!(m.emphasis(42, true), 0.);
        assert!(!m.advance(Instant::now() + Duration::from_secs(2), false));
    }

    #[test]
    fn a_chat_moved_to_the_top_glides_from_its_old_row() {
        let chat = |jid: &str| ChatSummary {
            jid: jid.into(),
            ..Default::default()
        };
        let old = [chat("a"), chat("b"), chat("c")];
        let new = [chat("c"), chat("a"), chat("b")];
        let mut moves = ChatMoves::default();
        moves.reorder(&old, &new);
        let start = moves.start.unwrap();
        // c came up two rows; a and b went down one.
        assert_eq!(moves.offset_at("c", start), 2. * super::super::CHAT_ROW);
        assert_eq!(moves.offset_at("a", start), -super::super::CHAT_ROW);
        let end = start + Duration::from_millis(200);
        assert_eq!(moves.offset_at("c", end), 0.);
        assert!(!moves.advance(end, false));
        assert!(moves.from.is_empty());
        // Nothing moved: nothing animates.
        moves.reorder(&new, &new);
        assert!(moves.start.is_none());
    }

    #[test]
    fn curves_match_css_time_and_stop_at_endpoints() {
        for curve in [BUTTON, QUICK, PANEL, SLIDE] {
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
