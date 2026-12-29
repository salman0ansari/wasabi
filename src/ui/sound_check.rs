//! Trying the microphone and speaker, before joining a call or in Settings.
use super::rt::pill_button;
use super::*;
use crate::calls::audio::{self, Tone};
use crate::calls::check::{self, Step};

/// One round of the ring that tries the speaker.
const RING: Duration = Duration::from_millis(2900);

/// Dropping it closes the devices.
#[derive(Default)]
pub(super) struct Check {
    step: Option<Step>,
    listening: Option<Listening>,
    /// The speaker's sound, and the wait for its end.
    ring: Option<(audio::Sounding, Task)>,
}

struct Listening(tokio::task::AbortHandle);

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Wasabi {
    /// Let go of the microphone and speaker, and forget what came of it.
    pub(super) fn end_check(&mut self) {
        self.check = Check::default();
    }

    fn try_microphone(&mut self) {
        self.end_check();
        self.check.step = Some(Step::Listening {
            level: 0.,
            done: 0.,
        });
        let app = self.app.clone();
        let task = background().spawn(check::microphone(move |step| {
            app.update_if(move |s: &mut Wasabi, _| {
                // One that was ended may still have a word on its way.
                let wanted = s.check.listening.is_some();
                if wanted {
                    s.check.step = Some(step);
                    if matches!(
                        step,
                        Step::Over { .. } | Step::NoMicrophone | Step::NoSpeaker
                    ) {
                        s.check.listening = None;
                    }
                }
                wanted
            });
            true
        }));
        self.check.listening = Some(Listening(task.abort_handle()));
    }

    fn try_speaker(&mut self) {
        self.end_check();
        let over = self.after(RING, |s, _| s.check.ring = None);
        self.check.ring = Some((audio::sound(Tone::Ring), over));
    }

    /// The two buttons, and what comes of them.
    pub(super) fn sound_check(&self) -> El {
        let in_call = self.has_call();
        let busy = self.check.listening.is_some();
        let line = match self.check.step {
            _ if in_call => "Not while you’re in a call",
            _ if self.check.ring.is_some() => "You should hear ringing",
            None => "Hear yourself as others would. Nothing is sent or kept.",
            Some(Step::Listening { .. }) => "Say something…",
            Some(Step::Playing { .. }) => "Playing it back…",
            Some(Step::Over { heard: true }) => {
                "Heard yourself? Then both work. If not, check the speaker."
            }
            Some(Step::Over { heard: false }) => {
                "Nothing was heard. Check that the microphone isn’t muted."
            }
            Some(Step::NoMicrophone) => "No microphone can be used",
            Some(Step::NoSpeaker) => "No speaker can be used",
        };
        let bad = matches!(
            self.check.step,
            Some(Step::NoMicrophone | Step::NoSpeaker | Step::Over { heard: false })
        );
        let level = match self.check.step {
            Some(Step::Listening { level, .. } | Step::Playing { level }) => Some(level),
            _ => None,
        };
        let ring = self.check.ring.is_some();
        col()
            .key("sound-check")
            .gap(8.)
            .child(
                row()
                    .gap(8.)
                    .child(
                        pill_button(
                            "check-microphone",
                            if busy { "Stop" } else { "Test microphone" },
                            None,
                        )
                        .disabled(in_call)
                        .when(in_call, |d| d.opacity(0.4))
                        .on_press(move |s: &mut Wasabi| {
                            if busy {
                                s.end_check();
                            } else {
                                s.try_microphone();
                            }
                        }),
                    )
                    .child(
                        pill_button(
                            "check-speaker",
                            if ring { "Stop ringing" } else { "Test speaker" },
                            None,
                        )
                        .disabled(in_call)
                        .when(in_call, |d| d.opacity(0.4))
                        .on_press(move |s: &mut Wasabi| {
                            if ring {
                                s.end_check();
                            } else {
                                s.try_speaker();
                            }
                        }),
                    ),
            )
            // Always there, so that nothing below moves.
            .child(meter(level.unwrap_or(0.)).opacity(if level.is_some() { 1. } else { 0. }))
            .child(
                text(line)
                    .font(BODY)
                    .color(color(if bad { theme::danger() } else { theme::muted() }))
                    .wrap(),
            )
    }
}

fn meter(level: f32) -> El {
    const WIDTH: f32 = 240.;
    el().key("check-level")
        .size(WIDTH, 6.)
        .radius(3.)
        .fill(color(theme::raised()))
        .child(
            el().size(WIDTH * level.clamp(0., 1.), 6.)
                .radius(3.)
                .fill(color(theme::accent())),
        )
}
