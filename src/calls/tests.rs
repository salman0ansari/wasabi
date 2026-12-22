use super::*;

const CHAT: &str = "a@lid";

fn records(effects: &[Effect]) -> Vec<&Record> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Record(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn phase(calls: &Calls) -> Phase {
    calls.current().unwrap().phase
}

/// A call of ours that has its id.
fn outgoing() -> (Calls, u64) {
    let mut calls = Calls::default();
    calls.start(CHAT.into(), false, 100);
    let seq = calls.current().unwrap().seq;
    assert!(calls.placed(seq, "X".into(), 100).is_empty());
    (calls, seq)
}

fn incoming() -> (Calls, u64) {
    let mut calls = Calls::default();
    calls.offer("X".into(), CHAT.into(), false, 100);
    let seq = calls.current().unwrap().seq;
    (calls, seq)
}

#[test]
fn an_answered_call_of_ours_leaves_its_length() {
    let (mut calls, seq) = outgoing();
    calls.signal("X", Signal::Ringing, 101);
    assert_eq!(phase(&calls), Phase::Ringing);
    calls.signal("X", Signal::Accepted, 102);
    assert_eq!(phase(&calls), Phase::Connecting);
    calls.connected(seq, 103);
    let out = calls.hang_up(seq, 176);
    assert!(out.contains(&Effect::Terminate { seq }));
    assert_eq!(records(&out)[0].outcome, Outcome::Answered(73));
    assert_eq!(records(&out)[0].id, "call:X");
    assert!(records(&out)[0].from_me);
    assert_eq!(phase(&calls), Phase::Ended(End::Ended));
}

#[test]
fn an_answer_may_come_before_our_offer_has_an_id() {
    let mut calls = Calls::default();
    calls.start(CHAT.into(), false, 100);
    let seq = calls.current().unwrap().seq;
    assert!(calls.signal("other", Signal::Declined, 101).is_empty());
    assert!(calls.signal("X", Signal::Accepted, 101).is_empty());
    let out = calls.placed(seq, "X".into(), 101);
    assert_eq!(phase(&calls), Phase::Connecting);
    assert_eq!(
        out,
        [Effect::Timer {
            seq,
            wait: Wait::Connect
        }]
    );
}

#[test]
fn hanging_up_before_the_library_answers_still_ends_it_there() {
    let mut calls = Calls::default();
    calls.start(CHAT.into(), false, 100);
    let seq = calls.current().unwrap().seq;
    let out = calls.hang_up(seq, 101);
    assert_eq!(records(&out)[0].outcome, Outcome::NoAnswer);
    assert_eq!(
        calls.placed(seq, "X".into(), 102),
        [Effect::Terminate { seq }]
    );
    assert_eq!(phase(&calls), Phase::Ended(End::Ended));
}

#[test]
fn a_mute_chosen_while_ringing_is_said_again_once_connected() {
    let mut calls = Calls::default();
    calls.start(CHAT.into(), false, 100);
    let seq = calls.current().unwrap().seq;
    assert!(calls.mute(seq, true).is_empty());
    let on = Effect::Mute { seq, on: true };
    assert_eq!(
        calls.placed(seq, "X".into(), 101),
        std::slice::from_ref(&on)
    );
    assert_eq!(calls.connected(seq, 102), [on]);
    assert_eq!(calls.mute(seq, false), [Effect::Mute { seq, on: false }]);
    assert!(calls.mute(seq, false).is_empty());
}

#[test]
fn nobody_answering_ends_after_the_wait() {
    let (mut calls, seq) = outgoing();
    assert!(calls.timeout(seq, Wait::Connect).is_empty());
    let out = calls.timeout(seq, Wait::Ring);
    assert!(out.contains(&Effect::Terminate { seq }));
    assert_eq!(records(&out)[0].outcome, Outcome::NoAnswer);
    assert_eq!(phase(&calls), Phase::Ended(End::NoAnswer));

    // Ringing here: it just stops, and rings on elsewhere.
    let (mut calls, seq) = incoming();
    let out = calls.timeout(seq, Wait::Ring);
    assert!(!out.iter().any(|e| matches!(e, Effect::Reject { .. })));
    assert_eq!(records(&out)[0].outcome, Outcome::Missed);

    // The ring timer of a call that was answered does nothing.
    let (mut calls, seq) = incoming();
    calls.accept(seq);
    assert!(calls.timeout(seq, Wait::Ring).is_empty());
    let out = calls.timeout(seq, Wait::Connect);
    assert_eq!(records(&out)[0].outcome, Outcome::Failed);
}

#[test]
fn one_call_at_a_time() {
    let (mut calls, seq) = incoming();
    assert!(calls.start("b@lid".into(), false, 101).is_empty());
    let out = calls.offer("Y".into(), "b@lid".into(), true, 101);
    assert!(out.contains(&Effect::Reject { id: "Y".into() }));
    let missed = records(&out)[0];
    assert_eq!(
        (missed.chat.as_str(), missed.outcome),
        ("b@lid", Outcome::Missed)
    );
    assert_eq!(calls.current().unwrap().seq, seq);
    // The same offer twice is one call.
    assert!(calls.offer("X".into(), CHAT.into(), false, 102).is_empty());
    // Nor does a repeat of an ended one ring again.
    calls.decline(seq);
    assert!(calls.offer("X".into(), CHAT.into(), false, 103).is_empty());
    assert!(!calls.offer("Z".into(), CHAT.into(), false, 104).is_empty());
}

#[test]
fn answered_or_declined_on_another_device() {
    for (signal, end, outcome) in [
        (
            Signal::AnsweredElsewhere,
            End::Elsewhere,
            Outcome::Elsewhere,
        ),
        (
            Signal::DeclinedElsewhere,
            End::DeclinedElsewhere,
            Outcome::Declined,
        ),
    ] {
        let (mut calls, _) = incoming();
        let out = calls.signal("X", signal, 101);
        assert_eq!(phase(&calls), Phase::Ended(end));
        assert_eq!(records(&out)[0].outcome, outcome);
    }
}

#[test]
fn a_video_offer_is_answered_like_any_other() {
    let mut calls = Calls::default();
    calls.offer("X".into(), CHAT.into(), true, 100);
    let seq = calls.current().unwrap().seq;
    assert!(calls.current().unwrap().video);
    assert!(calls.accept(seq).contains(&Effect::Answer { seq }));
}

#[test]
fn late_events_from_an_earlier_call_change_nothing() {
    let (mut calls, old) = outgoing();
    calls.hang_up(old, 101);
    calls.offer("Y".into(), CHAT.into(), false, 102);
    let now = calls.current().unwrap().clone();
    assert!(calls.signal("X", Signal::Ended, 103).is_empty());
    assert!(calls.connected(old, 103).is_empty());
    assert!(calls.broke(old, 103).is_empty());
    assert!(calls.timeout(old, Wait::Ring).is_empty());
    assert!(calls.hang_up(old, 103).is_empty());
    assert!(calls.accept(old).is_empty());
    calls.devices(old, false, false);
    assert_eq!(calls.current(), Some(&now));
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Placed,
    Accept,
    Decline,
    HangUp,
    Peer(Signal),
    Connected,
    Broke,
    RingOut,
    ConnectOut,
    Lost,
    Quit,
}

const STEPS: [Step; 16] = [
    Step::Placed,
    Step::Accept,
    Step::Decline,
    Step::HangUp,
    Step::Peer(Signal::Ringing),
    Step::Peer(Signal::Accepted),
    Step::Peer(Signal::Declined),
    Step::Peer(Signal::Ended),
    Step::Peer(Signal::AnsweredElsewhere),
    Step::Peer(Signal::DeclinedElsewhere),
    Step::Connected,
    Step::Broke,
    Step::RingOut,
    Step::ConnectOut,
    Step::Lost,
    Step::Quit,
];

fn apply(calls: &mut Calls, seq: u64, step: Step) -> Vec<Effect> {
    match step {
        Step::Placed => calls.placed(seq, "X".into(), 105),
        Step::Accept => calls.accept(seq),
        Step::Decline => calls.decline(seq),
        Step::HangUp => calls.hang_up(seq, 110),
        Step::Peer(signal) => calls.signal("X", signal, 110),
        Step::Connected => calls.connected(seq, 106),
        Step::Broke => calls.broke(seq, 110),
        Step::RingOut => calls.timeout(seq, Wait::Ring),
        Step::ConnectOut => calls.timeout(seq, Wait::Connect),
        Step::Lost => calls.lost(110),
        Step::Quit => calls.shut_down(110),
    }
}

/// Every run of up to four events, on a call either way round.
#[test]
fn no_order_of_events_breaks_the_rules() {
    for start in [Direction::Outgoing, Direction::Incoming] {
        for code in 0..STEPS.len().pow(4) {
            let mut calls = Calls::default();
            match start {
                Direction::Outgoing => calls.start(CHAT.into(), false, 100),
                Direction::Incoming => calls.offer("X".into(), CHAT.into(), false, 100),
            };
            let seq = calls.current().unwrap().seq;
            let (mut lines, mut run) = (0, Vec::new());
            let mut rest = code;
            for _ in 0..4 {
                let step = STEPS[rest % STEPS.len()];
                rest /= STEPS.len();
                // The library only reports our own offers as placed.
                if start == Direction::Incoming && matches!(step, Step::Placed) {
                    continue;
                }
                run.push(step);
                let before = calls.current().unwrap().clone();
                let out = apply(&mut calls, seq, step);
                let after = calls.current().unwrap();
                lines += records(&out).len();
                if !before.active() {
                    assert_eq!(after, &before, "{run:?}: an ended call changed");
                    assert!(
                        out.iter().all(|e| matches!(e, Effect::Terminate { .. })),
                        "{run:?}: {out:?}"
                    );
                }
                assert_eq!(lines, usize::from(!after.active()), "{run:?}: {out:?}");
                if out.iter().any(|e| matches!(e, Effect::Answer { .. })) {
                    assert_eq!(before.phase, Phase::Incoming, "{run:?}");
                }
                if after.phase == Phase::Connected {
                    assert!(after.connected.is_some(), "{run:?}");
                }
            }
        }
    }
}

#[test]
fn lines_read_as_the_call_went() {
    assert_eq!(clock(5), "0:05");
    assert_eq!(clock(3723), "1:02:03");
    assert_eq!(describe(false, Outcome::Answered(133)), "Voice call · 2:13");
    assert_eq!(describe(true, Outcome::Missed), "Missed video call");
    assert_eq!(describe(false, Outcome::NoAnswer), "Voice call · No answer");
    assert_eq!(length("Voice call · 1:02:03"), 3723);
    assert_eq!(length("Voice call · No answer"), 0);
}

#[test]
fn our_line_and_whatsapps_are_matched_by_time_and_kind() {
    let ours = "Voice call · 10:00";
    assert!(same_record(1000, ours, 1005, "Voice call"));
    // Theirs stamped when it ended.
    assert!(same_record(1000, ours, 1600, ours));
    assert!(!same_record(1000, ours, 2000, ours));
    assert!(!same_record(1000, ours, 1005, "Missed video call"));
    assert!(!same_record(
        1000,
        "Missed voice call",
        1300,
        "Missed voice call"
    ));
}
