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
    assert!(calls.timeout(seq, Wait::Connect, 110).is_empty());
    let out = calls.timeout(seq, Wait::Ring, 110);
    assert!(out.contains(&Effect::Terminate { seq }));
    assert_eq!(records(&out)[0].outcome, Outcome::NoAnswer);
    assert_eq!(phase(&calls), Phase::Ended(End::NoAnswer));

    // Ringing here: it just stops, and rings on elsewhere.
    let (mut calls, seq) = incoming();
    let out = calls.timeout(seq, Wait::Ring, 110);
    assert!(!out.iter().any(|e| matches!(e, Effect::Reject { .. })));
    assert_eq!(records(&out)[0].outcome, Outcome::Missed);

    // The ring timer of a call that was answered does nothing.
    let (mut calls, seq) = incoming();
    calls.accept(seq, false);
    assert!(calls.timeout(seq, Wait::Ring, 110).is_empty());
    let out = calls.timeout(seq, Wait::Connect, 110);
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
    assert!(calls.accept(seq, false).contains(&Effect::Answer { seq }));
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
    assert!(calls.timeout(old, Wait::Ring, 110).is_empty());
    assert!(calls.hang_up(old, 103).is_empty());
    assert!(calls.accept(old, false).is_empty());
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
    AcceptWithCamera,
    CameraOn,
    CameraOff,
    Refuse,
    Video(PeerVideo),
    CameraFailed,
    AskOut,
    Online,
    BackOut,
    Again,
}

const STEPS: [Step; 31] = [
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
    Step::AcceptWithCamera,
    Step::CameraOn,
    Step::CameraOff,
    Step::Refuse,
    Step::Video(PeerVideo::Asks),
    Step::Video(PeerVideo::Accepts),
    Step::Video(PeerVideo::Refuses),
    Step::Video(PeerVideo::On),
    Step::Video(PeerVideo::Off),
    Step::Video(PeerVideo::Ended),
    Step::CameraFailed,
    Step::AskOut,
    Step::Online,
    Step::BackOut,
    Step::Again,
];

fn apply(calls: &mut Calls, seq: u64, step: Step) -> Vec<Effect> {
    match step {
        Step::Placed => calls.placed(seq, "X".into(), 105),
        Step::Accept => calls.accept(seq, false),
        Step::Decline => calls.decline(seq),
        Step::HangUp => calls.hang_up(seq, 110),
        Step::Peer(signal) => calls.signal("X", signal, 110),
        Step::Connected => calls.connected(seq, 106),
        Step::Broke => calls.broke(seq, 110),
        Step::RingOut => calls.timeout(seq, Wait::Ring, 110),
        Step::ConnectOut => calls.timeout(seq, Wait::Connect, 110),
        Step::Lost => calls.lost(110),
        Step::Quit => calls.shut_down(110),
        Step::Online => calls.online(),
        Step::BackOut => calls.timeout(seq, Wait::Back, 110),
        Step::Again => calls.timeout(seq, Wait::Again, 112),
        Step::AcceptWithCamera => calls.accept(seq, true),
        Step::CameraOn => calls.camera(seq, true),
        Step::CameraOff => calls.camera(seq, false),
        Step::Refuse => {
            calls.refuse(seq);
            Vec::new()
        }
        Step::Video(what) => calls.peer_video(seq, what),
        Step::CameraFailed => calls.camera_failed(seq, Some("broken")),
        Step::AskOut => {
            let asks = calls.current().unwrap().asks;
            calls.timeout(seq, Wait::Ask(asks), 110)
        }
    }
}

/// Every run of up to four events, on a call either way round.
#[test]
fn no_order_of_events_breaks_the_rules() {
    let ways = [Direction::Outgoing, Direction::Incoming];
    for (start, video) in ways.into_iter().flat_map(|d| [(d, false), (d, true)]) {
        for code in 0..STEPS.len().pow(4) {
            let mut calls = Calls::default();
            let first = match start {
                Direction::Outgoing => calls.start(CHAT.into(), video, 100),
                Direction::Incoming => calls.offer("X".into(), CHAT.into(), video, 100),
            };
            // Ringing here never touches the camera.
            assert_eq!(
                first
                    .iter()
                    .any(|e| matches!(e, Effect::Camera { on: true, .. })),
                video && start == Direction::Outgoing
            );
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
                let out = apply(&mut calls, before.seq, step);
                let after = calls.current().unwrap();
                if out.iter().any(|e| matches!(e, Effect::Place { .. })) {
                    // Called again, which is a call of its own.
                    assert_eq!(before.phase, Phase::Reconnecting, "{run:?}");
                    assert!(matches!(step, Step::Again), "{run:?}");
                    lines = 0;
                }
                lines += records(&out).len();
                let waits = after.phase == Phase::Reconnecting;
                if waits && before.phase != after.phase {
                    assert!(matches!(step, Step::Lost), "{run:?}");
                    assert!(before.connected.is_some(), "{run:?}");
                } else if !before.active() {
                    assert_eq!(after, &before, "{run:?}: an ended call changed");
                    assert!(
                        out.iter().all(|e| matches!(e, Effect::Terminate { .. })),
                        "{run:?}: {out:?}"
                    );
                }
                assert_eq!(
                    lines,
                    usize::from(!after.active() || waits),
                    "{run:?}: {out:?}"
                );
                if out.iter().any(|e| matches!(e, Effect::Answer { .. })) {
                    assert_eq!(before.phase, Phase::Incoming, "{run:?}");
                }
                if after.phase == Phase::Connected {
                    assert!(after.connected.is_some(), "{run:?}");
                }
                if !after.active() || waits || after.phase == Phase::Incoming {
                    assert!(!after.camera && after.ask.is_none(), "{run:?}");
                }
                // The camera is opened by a press and nothing else.
                if out
                    .iter()
                    .any(|e| matches!(e, Effect::Camera { on: true, .. }))
                {
                    assert!(
                        matches!(step, Step::CameraOn | Step::AcceptWithCamera | Step::Again),
                        "{run:?}: {out:?}"
                    );
                    assert!(after.camera, "{run:?}");
                }
                // And whenever it goes off in a live call, that is said.
                if before.camera && !after.camera && after.active() && !waits {
                    assert!(
                        out.iter()
                            .any(|e| matches!(e, Effect::Camera { on: false, .. })),
                        "{run:?}: {out:?}"
                    );
                }
                if after.ask == Some(Ask::Ours) {
                    assert!(after.camera && !after.video_on, "{run:?}");
                }
            }
        }
    }
}

fn connected_voice_call() -> (Calls, u64) {
    let (mut calls, seq) = incoming();
    calls.accept(seq, false);
    calls.connected(seq, 100);
    (calls, seq)
}

const ON: Effect = Effect::Camera {
    seq: 1,
    on: true,
    ask: false,
};
const ASK: Effect = Effect::Camera {
    seq: 1,
    on: true,
    ask: true,
};
const OFF: Effect = Effect::Camera {
    seq: 1,
    on: false,
    ask: false,
};

#[test]
fn a_video_call_of_ours_opens_the_camera_before_the_offer() {
    let mut calls = Calls::default();
    let out = calls.start(CHAT.into(), true, 100);
    assert_eq!(out[0], ON);
    assert!(matches!(out[1], Effect::Place { video: true, .. }));
    // Turned off while it rings: said again once they can hear it.
    assert_eq!(calls.camera(1, false), [OFF]);
    assert_eq!(calls.placed(1, "X".into(), 101), [OFF]);
    calls.signal("X", Signal::Accepted, 102);
    assert_eq!(calls.connected(1, 103), [OFF]);
    assert_eq!(calls.camera(1, true), [ON]);
}

#[test]
fn a_video_offer_is_answered_with_or_without_the_camera() {
    for camera in [false, true] {
        let mut calls = Calls::default();
        calls.offer("X".into(), CHAT.into(), true, 100);
        assert!(calls.camera(1, true).is_empty(), "opened while ringing");
        let out = calls.accept(1, camera);
        assert_eq!(out.contains(&ON), camera);
        let call = calls.current().unwrap();
        assert!(call.video_on && call.their_camera);
        assert_eq!(call.camera, camera);
        assert_eq!(calls.connected(1, 101).contains(&OFF), !camera);
    }
    // A voice call can't be answered with a camera.
    let (mut calls, seq) = incoming();
    assert!(!calls.accept(seq, true).contains(&ON));
    assert!(!calls.current().unwrap().camera);
}

#[test]
fn turning_the_camera_on_in_a_voice_call_asks_them() {
    let (mut calls, seq) = connected_voice_call();
    let timer = |n| Effect::Timer {
        seq,
        wait: Wait::Ask(n),
    };
    assert_eq!(calls.camera(seq, true), [ASK, timer(1)]);
    assert_eq!(calls.current().unwrap().ask, Some(Ask::Ours));
    assert!(calls.peer_video(seq, PeerVideo::Accepts).is_empty());
    let call = calls.current().unwrap();
    assert!(call.video_on && call.camera && call.their_camera && call.ask.is_none());
    // Its timer is late now.
    assert!(calls.timeout(seq, Wait::Ask(1), 110).is_empty());

    // No answer, then a second asking that the first timer must not end.
    let (mut calls, seq) = connected_voice_call();
    calls.camera(seq, true);
    assert_eq!(calls.camera(seq, false), [OFF]);
    calls.camera(seq, true);
    assert!(calls.timeout(seq, Wait::Ask(1), 110).is_empty());
    assert_eq!(calls.timeout(seq, Wait::Ask(2), 110), [OFF]);
    let call = calls.current().unwrap();
    assert_eq!(call.problem, Some("They didn't switch to video"));
    assert!(call.ask.is_none() && !call.camera && !call.video_on);
}

#[test]
fn a_voice_call_that_switched_is_kept_as_a_video_call() {
    for (what, video) in [(PeerVideo::Accepts, true), (PeerVideo::Refuses, false)] {
        let (mut calls, seq) = connected_voice_call();
        calls.camera(seq, true);
        calls.peer_video(seq, what);
        assert_eq!(records(&calls.hang_up(seq, 160))[0].video, video);
    }
    // Video that ended again was still a video call.
    let (mut calls, seq) = connected_voice_call();
    calls.peer_video(seq, PeerVideo::On);
    calls.peer_video(seq, PeerVideo::Ended);
    assert!(records(&calls.hang_up(seq, 160))[0].video);
}

#[test]
fn their_asking_is_answered_by_a_press_or_not_at_all() {
    let (mut calls, seq) = connected_voice_call();
    calls.peer_video(seq, PeerVideo::Asks);
    assert_eq!(calls.current().unwrap().ask, Some(Ask::Theirs));
    assert!(!calls.current().unwrap().camera);
    calls.refuse(seq);
    assert_eq!(calls.current().unwrap().ask, None);
    calls.peer_video(seq, PeerVideo::Asks);
    assert_eq!(calls.camera(seq, true), [ON]);
    assert!(calls.current().unwrap().video_on);

    // They give up.
    let (mut calls, seq) = connected_voice_call();
    calls.peer_video(seq, PeerVideo::Asks);
    assert!(calls.peer_video(seq, PeerVideo::Ended).is_empty());
    assert_eq!(calls.current().unwrap().ask, None);
}

#[test]
fn a_failed_camera_leaves_the_call_and_their_picture() {
    let mut calls = Calls::default();
    calls.offer("X".into(), CHAT.into(), true, 100);
    calls.accept(1, true);
    calls.connected(1, 101);
    assert_eq!(calls.camera_failed(1, Some("No camera found")), [OFF]);
    let call = calls.current().unwrap();
    assert!(call.active() && call.video_on && call.their_camera);
    assert_eq!(call.problem, Some("No camera found"));
    // Theirs goes off and on.
    calls.peer_video(1, PeerVideo::Off);
    assert!(!calls.current().unwrap().their_camera);
    calls.peer_video(1, PeerVideo::On);
    assert!(calls.current().unwrap().their_camera);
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

const GROUP: &str = "1-2@g.us";

fn person(id: &str, here: bool) -> Person {
    Person {
        id: id.into(),
        here,
        ..Person::default()
    }
}

/// A group call of ours that someone has joined.
fn group_call(video: bool) -> (Calls, u64) {
    let mut calls = Calls::default();
    calls.start(GROUP.into(), video, 100);
    let seq = calls.current().unwrap().seq;
    calls.placed(seq, "G".into(), 100);
    calls.roster(
        seq,
        vec![person("a", true), person("b", false)],
        vec![],
        105,
    );
    (calls, seq)
}

#[test]
fn a_group_call_is_on_once_someone_joins_and_one_no_does_not_end_it() {
    let mut calls = Calls::default();
    calls.start(GROUP.into(), false, 100);
    let seq = calls.current().unwrap().seq;
    calls.placed(seq, "G".into(), 100);
    assert!(calls.reachable(seq, 101).is_empty());
    assert!(calls.signal("G", Signal::Declined, 102).is_empty());
    calls.signal("G", Signal::Accepted, 102);
    calls.roster(seq, vec![person("a", false)], vec![], 103);
    assert_eq!(phase(&calls), Phase::Calling);
    calls.roster(seq, vec![person("a", true)], vec![], 105);
    assert_eq!(phase(&calls), Phase::Connected);
    assert_eq!(calls.current().unwrap().connected, Some(105));
    // Everyone else leaving doesn't end it either.
    calls.roster(seq, vec![person("a", false)], vec![], 110);
    assert_eq!(phase(&calls), Phase::Connected);
    let out = calls.signal("G", Signal::Ended, 115);
    assert_eq!(records(&out)[0].outcome, Outcome::Answered(10));
}

#[test]
fn a_group_nobody_joins_is_not_answered() {
    let mut calls = Calls::default();
    calls.start(GROUP.into(), false, 100);
    let seq = calls.current().unwrap().seq;
    calls.placed(seq, "G".into(), 100);
    let out = calls.timeout(seq, Wait::Ring, 110);
    assert_eq!(records(&out)[0].outcome, Outcome::NoAnswer);
}

#[test]
fn a_group_ringing_us_keeps_who_called() {
    let mut calls = Calls::default();
    calls.offer_group("G".into(), GROUP.into(), CHAT.into(), true, 100);
    let seq = calls.current().unwrap().seq;
    calls.accept(seq, false);
    assert_eq!(phase(&calls), Phase::Connecting);
    calls.reachable(seq, 102);
    assert_eq!(phase(&calls), Phase::Connected);
    let out = calls.hang_up(seq, 104);
    assert_eq!(records(&out)[0].chat, GROUP);
    assert_eq!(records(&out)[0].caller.as_deref(), Some(CHAT));
}

#[test]
fn a_call_by_link_starts_with_the_camera_off_and_leaves_no_line() {
    let mut calls = Calls::default();
    let out = calls.join("T".into(), true, 100);
    let seq = calls.current().unwrap().seq;
    // Nothing gives up on it: someone may have to let us in.
    assert_eq!(
        out,
        [Effect::Join {
            seq,
            link: "T".into(),
            video: true
        }]
    );
    assert!(!calls.current().unwrap().camera);
    calls.placed(seq, "L".into(), 101);
    calls.reachable(seq, 102);
    assert_eq!(phase(&calls), Phase::Connected);
    assert_eq!(calls.hang_up(seq, 110), [Effect::Terminate { seq }]);
}

#[test]
fn hands_and_reactions_are_for_groups_and_reactions_go_by_themselves() {
    let (mut calls, seq) = group_call(false);
    assert_eq!(calls.hand(seq, true), [Effect::Hand { seq, on: true }]);
    assert!(calls.hand(seq, true).is_empty());
    calls.hand_failed(seq, true);
    assert!(!calls.current().unwrap().hand);

    let shown = |calls: &Calls| {
        let group = calls.current().unwrap().group.as_ref().unwrap();
        group.people[0].reaction.as_ref().map(|r| r.emoji.clone())
    };
    calls.reacted(seq, "a", Some("👍".into()));
    let second = calls.reacted(seq, "a", Some("🎉".into()));
    // The first one's time is up, not the second's; news of who is there
    // keeps it.
    calls.timeout(seq, Wait::Reaction(1), 110);
    calls.roster(seq, vec![person("a", true)], vec![], 106);
    assert_eq!(shown(&calls).as_deref(), Some("🎉"));
    let [Effect::Timer { wait, .. }] = second[..] else {
        panic!("a timer")
    };
    calls.timeout(seq, wait, 110);
    assert_eq!(shown(&calls), None);

    let mut alone = Calls::default();
    alone.start(CHAT.into(), false, 100);
    let seq = alone.current().unwrap().seq;
    alone.connected(seq, 101);
    assert!(alone.hand(seq, true).is_empty());
    assert!(alone.react(seq, "👍".into()).is_empty());
}

#[test]
fn a_screen_takes_the_cameras_place_and_stopping_leaves_both_off() {
    let (mut calls, seq) = group_call(true);
    assert!(calls.current().unwrap().camera);
    assert_eq!(
        calls.share(seq, true, None),
        [Effect::Screen {
            seq,
            ask: false,
            window: None
        }]
    );
    assert!(calls.share(seq, true, None).is_empty());
    // Straight back to the camera.
    assert_eq!(
        calls.camera(seq, true),
        [Effect::Camera {
            seq,
            on: true,
            ask: false
        }]
    );
    assert!(!calls.current().unwrap().sharing);
    calls.share(seq, true, None);
    assert_eq!(
        calls.share(seq, false, None),
        [Effect::Camera {
            seq,
            on: false,
            ask: false
        }]
    );
    let call = calls.current().unwrap();
    assert!(!call.camera && !call.sharing);
}

#[test]
fn a_screen_in_a_voice_call_asks_first_and_a_groups_voice_call_has_none() {
    let mut calls = Calls::default();
    calls.start(CHAT.into(), false, 100);
    let seq = calls.current().unwrap().seq;
    assert!(calls.share(seq, true, None).is_empty());
    calls.connected(seq, 101);
    assert_eq!(
        calls.share(seq, true, None)[0],
        Effect::Screen {
            seq,
            ask: true,
            window: None
        }
    );
    calls.peer_video(seq, PeerVideo::Refuses);
    let call = calls.current().unwrap();
    assert!(!call.sharing && !call.camera);

    let (mut calls, seq) = group_call(false);
    assert!(calls.share(seq, true, None).is_empty());
    assert!(calls.camera(seq, true).is_empty());
}

#[test]
fn call_links_are_read_however_they_are_written() {
    assert_eq!(
        read_link(" https://call.whatsapp.com/video/Ab-1_x?s=1 "),
        Some((true, "Ab-1_x"))
    );
    assert_eq!(read_link("call.whatsapp.com/voice/T/"), Some((false, "T")));
    assert_eq!(
        read_link("https://call.whatsapp.com/audio/T"),
        Some((false, "T"))
    );
    for bad in [
        "https://call.whatsapp.com/video/",
        "https://call.whatsapp.com/other/T",
        "https://call.whatsapp.com/video/T/more",
        "https://chat.whatsapp.com/video/T",
        "https://example.com/call.whatsapp.com/video/T",
    ] {
        assert_eq!(read_link(bad), None, "{bad}");
    }
    assert_eq!(read_link(&write_link(false, "T")), Some((false, "T")));
}

fn connected() -> (Calls, u64) {
    let mut calls = Calls::default();
    calls.start("a@s.whatsapp.net".into(), false, 100);
    let seq = calls.current().unwrap().seq;
    calls.placed(seq, "X".into(), 100);
    calls.connected(seq, 101);
    (calls, seq)
}

#[test]
fn adding_someone_makes_a_call_for_two_one_with_several() {
    let (mut calls, seq) = connected();
    let person = |id: &str, here| Person {
        chat: format!("{id}@s.whatsapp.net"),
        ..person(id, here)
    };
    let theirs = person("b", true).chat;
    let out = calls.invite(seq, theirs.clone(), "B".into());
    assert_eq!(
        out[0],
        Effect::Invite {
            seq,
            chat: theirs.clone(),
            again: false,
            number: 1
        }
    );
    assert_eq!(
        calls.current().unwrap().inviting.as_ref().unwrap().name,
        "B"
    );
    calls.becomes_group(seq);
    calls.roster(
        seq,
        vec![person("a", true), person("b", false)],
        vec![],
        110,
    );
    let call = calls.current().unwrap();
    assert!(call.inviting.is_some() && call.phase == Phase::Connected);
    calls.roster(seq, vec![person("a", true), person("b", true)], vec![], 111);
    assert!(calls.current().unwrap().inviting.is_none());
    // The wait that ran along ends nothing any more.
    calls.timeout(seq, Wait::Invite(1), 110);
    assert!(calls.current().unwrap().problem.is_none());
    // Left since: rung again rather than added.
    calls.roster(
        seq,
        vec![person("a", true), person("b", false)],
        vec![],
        112,
    );
    let out = calls.invite(seq, theirs, "B".into());
    assert!(matches!(out[0], Effect::Invite { again: true, .. }));
    // The call goes on until it is hung up, and is written down once.
    let out = calls.hang_up(seq, 160);
    let records = out.iter().filter(|e| matches!(e, Effect::Record(_)));
    assert_eq!(records.count(), 1);
}

#[test]
fn adding_someone_can_fail_in_words() {
    let (mut calls, seq) = connected();
    assert!(
        calls
            .invite(seq, "a@s.whatsapp.net".into(), "A".into())
            .is_empty()
    );
    assert!(calls.current().unwrap().problem.is_some());
    calls.invite(seq, "b".into(), "B".into());
    assert!(calls.current().unwrap().problem.is_none());
    calls.invite_failed(seq, 7);
    assert!(calls.current().unwrap().inviting.is_some());
    calls.invite_failed(seq, 1);
    let call = calls.current().unwrap();
    assert!(call.inviting.is_none() && call.problem.is_some());
    calls.invite(seq, "c".into(), "C".into());
    calls.timeout(seq, Wait::Invite(2), 110);
    assert_eq!(
        calls.current().unwrap().problem,
        Some("They didn\u{2019}t answer")
    );
    calls.hang_up(seq, 120);
    assert!(calls.invite(seq, "b".into(), "B".into()).is_empty());
}

#[test]
fn one_window_is_asked_for_by_its_number() {
    let mut calls = Calls::default();
    calls.start("a".into(), true, 100);
    let seq = calls.current().unwrap().seq;
    calls.placed(seq, "X".into(), 100);
    calls.connected(seq, 101);
    assert_eq!(
        calls.share(seq, true, Some("42".into())),
        [Effect::Screen {
            seq,
            ask: false,
            window: Some("42".into())
        }]
    );
}

/// The timers among these.
fn waits(effects: &[Effect]) -> Vec<Wait> {
    let wait = |e: &Effect| match e {
        Effect::Timer { wait, .. } => Some(*wait),
        _ => None,
    };
    effects.iter().filter_map(wait).collect()
}

#[test]
fn a_call_that_lost_the_network_is_taken_up_again() {
    let (mut calls, seq) = connected_voice_call();
    calls.mute(seq, true);
    let out = calls.lost(160);
    assert!(
        out.contains(&Effect::Release { seq }),
        "the microphone goes"
    );
    assert_eq!(records(&out)[0].outcome, Outcome::Answered(60));
    assert_eq!(waits(&out), [Wait::Back]);
    assert_eq!(phase(&calls), Phase::Reconnecting);
    let waiting = calls.current().unwrap().seq;
    assert_ne!(waiting, seq, "nothing said of the old call reaches it");
    assert!(calls.timeout(waiting, Wait::Again, 161).is_empty());

    assert_eq!(waits(&calls.online()), [Wait::Again]);
    // Gone once more before they were rung.
    calls.lost(163);
    assert!(calls.timeout(waiting, Wait::Again, 164).is_empty());
    calls.online();
    let out = calls.timeout(waiting, Wait::Again, 170);
    let now = calls.current().unwrap();
    assert_eq!((now.phase, now.muted), (Phase::Calling, true));
    assert!(out.contains(&Effect::Place {
        seq: now.seq,
        chat: CHAT.into(),
        video: false
    }));
    let seq = now.seq;
    let out = calls.placed(seq, "Y".into(), 171);
    assert!(out.contains(&Effect::Mute { seq, on: true }));
}

#[test]
fn a_camera_that_was_off_stays_off_when_called_again() {
    for camera in [true, false] {
        let mut calls = Calls::default();
        calls.offer("X".into(), CHAT.into(), true, 100);
        calls.accept(1, camera);
        calls.connected(1, 101);
        calls.lost(110);
        let waiting = calls.current().unwrap();
        assert!(!waiting.camera && !waiting.can_send_video());
        let seq = waiting.seq;
        assert!(calls.camera(seq, true).is_empty());
        calls.online();
        let out = calls.timeout(seq, Wait::Again, 115);
        let opened = |e: &Effect| matches!(e, Effect::Camera { on: true, .. });
        assert_eq!(out.iter().any(opened), camera);
    }
}

#[test]
fn a_call_they_ended_is_not_taken_up_again() {
    // The sound stops first, then the connection.
    let (mut calls, seq) = connected_voice_call();
    calls.broke(seq, 160);
    assert_eq!(phase(&calls), Phase::Ended(End::Ended));
    calls.lost(165);
    assert_eq!(phase(&calls), Phase::Reconnecting);

    // They hung up, and the connection drops for its own reasons.
    let (mut calls, seq) = connected_voice_call();
    calls.broke(seq, 160);
    calls.signal("X", Signal::Ended, 161);
    assert!(calls.lost(165).is_empty());
    // Long after, it is another matter.
    let (mut calls, seq) = connected_voice_call();
    calls.broke(seq, 160);
    assert!(calls.lost(400).is_empty());

    // Word of it comes with the connection.
    let (mut calls, _) = connected_voice_call();
    calls.lost(160);
    let seq = calls.current().unwrap().seq;
    calls.online();
    assert!(records(&calls.signal("X", Signal::Ended, 162)).is_empty());
    assert_eq!(phase(&calls), Phase::Ended(End::Ended));
    assert!(calls.timeout(seq, Wait::Again, 163).is_empty());

    // So does our hanging up while it waits.
    let (mut calls, _) = connected_voice_call();
    calls.lost(160);
    let seq = calls.current().unwrap().seq;
    assert!(records(&calls.hang_up(seq, 162)).is_empty());
    assert!(calls.online().is_empty());
}

#[test]
fn waiting_for_the_network_ends_and_gives_way_to_a_caller() {
    let (mut calls, _) = connected_voice_call();
    calls.lost(160);
    let seq = calls.current().unwrap().seq;
    assert!(records(&calls.timeout(seq, Wait::Back, 220)).is_empty());
    assert_eq!(phase(&calls), Phase::Ended(End::Lost));

    let (mut calls, _) = connected_voice_call();
    calls.lost(160);
    let out = calls.offer("Z".into(), CHAT.into(), false, 162);
    assert!(!out.iter().any(|e| matches!(e, Effect::Reject { .. })));
    assert_eq!(phase(&calls), Phase::Incoming);
}

#[test]
fn a_link_is_joined_again_but_a_group_is_not_rung_again() {
    let mut calls = Calls::default();
    calls.join("token".into(), false, 100);
    calls.placed(1, "X".into(), 101);
    calls.connected(1, 102);
    calls.lost(110);
    let seq = calls.current().unwrap().seq;
    calls.online();
    let out = calls.timeout(seq, Wait::Again, 112);
    assert!(matches!(&out[0], Effect::Join { link, .. } if link == "token"));

    let mut calls = Calls::default();
    calls.start("1-2@g.us".into(), false, 100);
    calls.placed(1, "X".into(), 101);
    calls.connected(1, 102);
    calls.lost(110);
    assert_eq!(phase(&calls), Phase::Ended(End::Lost));
}
