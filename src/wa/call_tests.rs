//! The glue against the library's own fake server: real signalling, no
//! network, no media and no sound devices.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver as UiReceiver, unbounded};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use whatsapp_rust::NodeBuilder;
use whatsapp_rust::test_support::CallFixture;

use super::*;
use crate::calls::{Ask, Call, End, audio};

/// Devices never opened; counted to see that they are let go.
static OPEN: AtomicUsize = AtomicUsize::new(0);

fn no_sound(_: Report) -> audio::Endpoints {
    OPEN.fetch_add(1, Ordering::SeqCst);
    audio::silent()
}

/// What the fake cameras of one test have done. Tests run on their own
/// threads, and cameras are opened from the test's.
#[derive(Default)]
struct Cameras {
    /// Those on now.
    on: Arc<AtomicUsize>,
    asked: Vec<String>,
    /// The last one's way of saying what happens to it.
    report: Option<OnCamera>,
}

thread_local! {
    static CAMERAS: RefCell<Cameras> = RefCell::default();
}

struct FakeLens(Arc<AtomicUsize>);

impl Lens for FakeLens {
    fn keyframe(&self) {}
}

impl Drop for FakeLens {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn fake_eye(look: Look, report: OnCamera) -> (Box<dyn Lens>, camera::Source) {
    CAMERAS.with_borrow_mut(|c| {
        c.on.fetch_add(1, Ordering::SeqCst);
        c.asked.push(match look {
            Look::Camera(name) => name.to_owned(),
            Look::Screen(None) => "the screen".to_owned(),
            Look::Screen(Some(window)) => format!("window {window}"),
        });
        c.report = Some(report);
        let lens: Box<dyn Lens> = Box::new(FakeLens(c.on.clone()));
        (lens, camera::Source::silent())
    })
}

fn cameras_on() -> usize {
    CAMERAS.with_borrow(|c| c.on.load(Ordering::SeqCst))
}

fn cameras_opened() -> usize {
    CAMERAS.with_borrow(|c| c.asked.len())
}

struct Rig {
    fixture: CallFixture,
    calls: Calls,
    notes: UnboundedReceiver<Note>,
    events: UnboundedReceiver<Arc<Event>>,
    ui: UiReceiver<Update>,
    store: Store,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn new() -> Rig {
        let fixture = CallFixture::new().await.expect("fixture");
        let (event_tx, events) = unbounded_channel();
        fixture
            .client()
            .subscribe_handler(Arc::new(super::super::Forward(event_tx)))
            .detach();
        let (ui_tx, ui) = unbounded();
        let (mut calls, notes) = Calls::new(fixture.client().clone(), ui_tx);
        calls.sound = no_sound;
        calls.eye = fake_eye;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("a.db")).unwrap();
        Rig {
            fixture,
            calls,
            notes,
            events,
            ui,
            store,
            _dir: dir,
        }
    }

    fn peer(&self) -> String {
        self.fixture.peer().to_string()
    }

    fn command(&mut self, command: CallCommand) {
        self.calls.command(command, true, &mut self.store).unwrap();
    }

    /// Feed the glue every event the client has raised.
    fn take_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.calls.event(&event, &mut self.store).unwrap();
        }
    }

    /// Inject a `<call>` from the peer and let the glue hear of it.
    async fn peer_says(&mut self, offline: bool, action: NodeBuilder) {
        let mut call = NodeBuilder::new("call")
            .attr("from", self.fixture.peer().clone())
            .attr("id", "SYNTHETIC")
            .attr("t", "1788840000");
        if offline {
            call = call.attr("offline", "1");
        }
        self.fixture
            .inject(call.children([action.build()]).build())
            .await
            .unwrap();
        self.take_events();
    }

    fn action(&self, tag: &'static str, id: &str) -> NodeBuilder {
        NodeBuilder::new(tag)
            .attr("call-id", id.to_owned())
            .attr("call-creator", self.fixture.client().lid().unwrap())
    }

    /// Start a call and let the library send its offer.
    async fn ring_them(&mut self) -> String {
        let chat = self.peer();
        self.command(CallCommand::Start { chat, video: false });
        let offer = self.fixture.next_offer().await.expect("an offer");
        offer.complete().unwrap();
        let note = self.notes.recv().await.unwrap();
        self.calls.note(note, &mut self.store).unwrap();
        self.call().id.clone().expect("an id")
    }

    fn call(&self) -> &Call {
        self.calls.rules.current().expect("a call")
    }

    fn lines(&self) -> Vec<String> {
        self.store
            .messages(&self.peer(), None, 20)
            .unwrap()
            .into_iter()
            .filter_map(|m| m.body)
            .collect()
    }

    /// Whether a stanza with this child went to the server.
    async fn sent(&self, tag: &str) -> bool {
        for _ in 0..200 {
            let nodes = self.fixture.outgoing_stanzas().unwrap();
            if nodes
                .iter()
                .any(|n| n.tag == "call" && n.get_optional_child(tag).is_some())
            {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }

    async fn missed_call_told(&mut self) -> bool {
        while let Ok(Some(update)) =
            tokio::time::timeout(std::time::Duration::from_millis(50), self.ui.next()).await
        {
            if matches!(update, Update::MissedCall { .. }) {
                return true;
            }
        }
        false
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn our_call_is_placed_answered_and_hung_up() {
    let mut rig = Rig::new().await;
    let id = rig.ring_them().await;
    assert_eq!(rig.call().phase, Phase::Calling);

    let audio_codec = NodeBuilder::new("audio")
        .attr("enc", "opus")
        .attr("rate", "16000")
        .build();
    let ringing = rig.action("preaccept", &id).children([audio_codec.clone()]);
    rig.peer_says(false, ringing).await;
    assert_eq!(rig.call().phase, Phase::Ringing);
    let accept = rig.action("accept", &id).children([audio_codec]);
    rig.peer_says(false, accept).await;
    assert_eq!(rig.call().phase, Phase::Connecting);

    let seq = rig.call().seq;
    rig.command(CallCommand::HangUp(seq));
    assert_eq!(rig.call().phase, Phase::Ended(End::Ended));
    assert!(rig.calls.audio.is_none());
    assert!(rig.sent("terminate").await);
    assert_eq!(rig.lines(), ["Voice call · Couldn't connect"]);
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declined_call_of_ours_says_so_and_a_busy_device_does_not() {
    let mut rig = Rig::new().await;
    let id = rig.ring_them().await;
    let busy = rig.action("reject", &id).attr("reason", "busy");
    rig.peer_says(false, busy).await;
    assert_eq!(rig.call().phase, Phase::Calling);
    let no = rig.action("reject", &id);
    rig.peer_says(false, no).await;
    assert_eq!(rig.call().phase, Phase::Ended(End::Declined));
    assert_eq!(rig.lines(), ["Voice call · Declined"]);
    rig.fixture.shutdown().await.unwrap();
}

fn offer(rig: &Rig, id: &str) -> NodeBuilder {
    NodeBuilder::new("offer")
        .attr("call-id", id.to_owned())
        .attr("call-creator", rig.fixture.peer().clone())
        .children([NodeBuilder::new("audio")
            .attr("enc", "opus")
            .attr("rate", "16000")
            .build()])
}

#[tokio::test(flavor = "multi_thread")]
async fn their_call_rings_and_can_be_declined() {
    let mut rig = Rig::new().await;
    let node = offer(&rig, "IN1");
    rig.peer_says(false, node).await;
    assert_eq!(rig.call().phase, Phase::Incoming);
    assert_eq!(rig.call().chat, rig.peer());
    // Ringing opens no device.
    assert!(rig.calls.audio.is_none());

    // A second caller is turned away without disturbing the first.
    let second = offer(&rig, "IN2");
    rig.peer_says(false, second).await;
    assert!(rig.sent("reject").await);
    assert_eq!(rig.call().id.as_deref(), Some("IN1"));

    let seq = rig.call().seq;
    rig.command(CallCommand::Decline(seq));
    assert_eq!(rig.call().phase, Phase::Ended(End::Declined));
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn their_giving_up_is_a_missed_call_and_an_old_offer_never_rings() {
    let mut rig = Rig::new().await;
    let old = offer(&rig, "OLD");
    rig.peer_says(true, old).await;
    assert!(rig.calls.rules.current().is_none());
    assert_eq!(rig.lines(), ["Missed voice call"]);
    assert!(rig.missed_call_told().await);

    let node = offer(&rig, "IN1");
    rig.peer_says(false, node).await;
    let gone = NodeBuilder::new("terminate")
        .attr("call-id", "IN1")
        .attr("call-creator", rig.fixture.peer().clone());
    rig.peer_says(false, gone).await;
    assert_eq!(rig.call().phase, Phase::Ended(End::Missed));
    assert_eq!(rig.lines().len(), 2);
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_caller_never_rings() {
    let mut rig = Rig::new().await;
    let peer = rig.peer();
    rig.store
        .write(|w| w.set_blocked(std::slice::from_ref(&peer), true))
        .unwrap();
    let node = offer(&rig, "IN1");
    rig.peer_says(false, node).await;
    assert!(rig.calls.rules.current().is_none());
    assert!(rig.lines().is_empty());
    rig.fixture.shutdown().await.unwrap();
}

#[test]
fn numbers_are_kept_out_of_the_log() {
    assert_eq!(
        redact("no 911234500001@lid at 16000 Hz"),
        "no …@lid at … Hz"
    );
    assert_eq!(redact("status 463"), "status 463");
}

fn video_offer(rig: &Rig, id: &str) -> NodeBuilder {
    let codec = |tag: &'static str, attr: &'static str, value: &'static str| {
        NodeBuilder::new(tag)
            .attr("enc", attr)
            .attr("rate", value)
            .build()
    };
    NodeBuilder::new("offer")
        .attr("call-id", id.to_owned())
        .attr("call-creator", rig.fixture.peer().clone())
        .children([
            codec("audio", "opus", "16000"),
            NodeBuilder::new("video")
                .attr("enc", "H264")
                .attr("dec", "H264")
                .build(),
        ])
}

/// What must hold nothing once a call is over, taken while it is on.
fn held(rig: &Rig) -> async_channel::Sender<VideoFrame> {
    rig.calls.picture.as_ref().expect("a decoder").sink()
}

fn released(rig: &Rig, decoder: &async_channel::Sender<VideoFrame>) {
    assert_eq!(cameras_on(), 0, "camera left on");
    assert!(rig.calls.camera.is_none() && rig.calls.source.is_none());
    assert!(rig.calls.picture.is_none() && decoder.is_closed());
    assert!(rig.calls.audio.is_none());
}

impl Rig {
    async fn video_call(&mut self) -> String {
        let chat = self.peer();
        self.command(CallCommand::Start { chat, video: true });
        let offer = self.fixture.next_offer().await.expect("an offer");
        assert!(
            offer
                .stanza()
                .get_optional_child("offer")
                .is_some_and(|o| o.get_optional_child("video").is_some())
        );
        offer.complete().unwrap();
        let note = self.notes.recv().await.unwrap();
        self.calls.note(note, &mut self.store).unwrap();
        self.call().id.clone().expect("an id")
    }

    /// Whether a `<video>` with this state has gone to the server.
    async fn sent_video(&self, state: u8) -> bool {
        for _ in 0..200 {
            let nodes = self.fixture.outgoing_stanzas().unwrap();
            let found = nodes.iter().filter(|n| n.tag == "call").any(|n| {
                n.get_optional_child("video").is_some_and(|v| {
                    v.attrs()
                        .optional_string("state")
                        .is_some_and(|s| *s == state.to_string())
                })
            });
            if found {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }

    /// Let the glue hear its own notes until this holds.
    async fn until(&mut self, what: impl Fn(&Call) -> bool) {
        while !what(self.call()) {
            let note = tokio::time::timeout(Duration::from_secs(5), self.notes.recv())
                .await
                .unwrap_or_else(|_| panic!("never: {:?}", self.calls.rules.current()))
                .unwrap();
            self.calls.note(note, &mut self.store).unwrap();
        }
    }

    async fn their_video(&mut self, id: &str, state: u8) {
        let action = self
            .action("video", id)
            .attr("state", state.to_string())
            .attr("dec", "H264");
        self.peer_says(false, action).await;
    }

    fn media(&mut self, event: Option<CallEvent>) {
        let seq = self.call().seq;
        self.calls
            .note(Note::Media { seq, event }, &mut self.store)
            .unwrap();
    }
}

#[derive(Clone, Copy, Debug)]
enum Way {
    HangUp,
    Quit,
    Dropped,
    Unlinked,
    Declined,
    TheyHungUp,
    NoAnswer,
    MediaGone,
}

#[tokio::test(flavor = "multi_thread")]
async fn every_way_a_video_call_ends_releases_the_camera_and_decoder() {
    for way in [
        Way::HangUp,
        Way::Quit,
        Way::Dropped,
        Way::Unlinked,
        Way::Declined,
        Way::TheyHungUp,
        Way::NoAnswer,
        Way::MediaGone,
    ] {
        let mut rig = Rig::new().await;
        let id = rig.video_call().await;
        assert_eq!(cameras_on(), 1, "{way:?}");
        assert!(rig.call().camera && rig.call().video);
        let decoder = held(&rig);
        let seq = rig.call().seq;
        match way {
            Way::HangUp => rig.command(CallCommand::HangUp(seq)),
            Way::Quit => {
                let (done, _ended) = std::sync::mpsc::channel();
                rig.command(CallCommand::ShutDown(done));
            }
            Way::Dropped => rig.calls.lost(&mut rig.store).unwrap(),
            Way::Unlinked => rig.calls.clear(),
            Way::Declined => {
                let no = rig.action("reject", &id);
                rig.peer_says(false, no).await;
            }
            Way::TheyHungUp => {
                let gone = rig.action("terminate", &id);
                rig.peer_says(false, gone).await;
            }
            Way::NoAnswer => {
                let note = Note::Timer {
                    seq,
                    wait: Wait::Ring,
                };
                rig.calls.note(note, &mut rig.store).unwrap();
            }
            Way::MediaGone => rig.media(None),
        }
        released(&rig, &decoder);
        rig.fixture.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_video_offer_opens_no_camera_until_answered_with_it() {
    let mut rig = Rig::new().await;
    let node = video_offer(&rig, "IN1");
    rig.peer_says(false, node).await;
    let seq = rig.call().seq;
    assert!(rig.call().video && rig.call().phase == Phase::Incoming);
    rig.command(CallCommand::Camera { seq, on: true });
    assert_eq!((cameras_opened(), rig.calls.picture.is_none()), (0, true));
    // Answered elsewhere while ringing.
    let gone = NodeBuilder::new("terminate")
        .attr("call-id", "IN1")
        .attr("call-creator", rig.fixture.peer().clone())
        .attr("reason", "accepted_elsewhere");
    rig.peer_says(false, gone).await;
    assert_eq!(rig.call().phase, Phase::Ended(End::Elsewhere));
    assert_eq!(cameras_opened(), 0);

    // Without the camera: their picture still has somewhere to go.
    let node = video_offer(&rig, "IN2");
    rig.peer_says(false, node).await;
    let seq = rig.call().seq;
    rig.command(CallCommand::Accept { seq, camera: false });
    assert_eq!(cameras_opened(), 0);
    let decoder = held(&rig);
    rig.command(CallCommand::HangUp(seq));
    released(&rig, &decoder);

    // With it, by name. The library can't set this offer up (it has no
    // key), which is one more way for a call to end.
    let node = video_offer(&rig, "IN3");
    rig.peer_says(false, node).await;
    let seq = rig.call().seq;
    rig.command(CallCommand::ChooseCamera("Desk".into()));
    rig.command(CallCommand::Accept { seq, camera: true });
    assert_eq!((cameras_on(), cameras_opened()), (1, 1));
    CAMERAS.with_borrow(|c| assert_eq!(c.asked, ["Desk"]));
    let decoder = held(&rig);
    rig.until(|c| !c.active()).await;
    released(&rig, &decoder);
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_camera_goes_off_and_on_in_a_video_call() {
    let mut rig = Rig::new().await;
    let id = rig.video_call().await;
    let seq = rig.call().seq;
    rig.command(CallCommand::Camera { seq, on: false });
    assert_eq!(cameras_on(), 0);
    assert!(rig.sent_video(6).await, "not told it is off");
    rig.command(CallCommand::Camera { seq, on: true });
    assert_eq!(cameras_on(), 1);
    assert!(rig.sent_video(1).await, "not told it is on");

    // A camera that stops leaves the call on, and says why. One already
    // turned off says nothing.
    let stale = Note::CameraStopped {
        seq,
        camera: 1,
        why: Some("old"),
    };
    rig.calls.note(stale, &mut rig.store).unwrap();
    assert!(rig.call().camera && rig.call().problem.is_none());
    CAMERAS.with_borrow(|c| {
        c.report.as_ref().unwrap()(camera::Event::Stopped(Some("No camera found")));
    });
    rig.until(|c| !c.camera).await;
    assert_eq!(cameras_on(), 0);
    assert!(rig.call().active());
    assert_eq!(rig.call().problem, Some("No camera found"));

    rig.their_video(&id, 6).await;
    rig.until(|c| !c.their_camera).await;
    rig.their_video(&id, 1).await;
    rig.until(|c| c.their_camera).await;
    rig.command(CallCommand::HangUp(seq));
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_voice_call_turns_to_video_only_when_both_agree() {
    let mut rig = Rig::new().await;
    let id = rig.ring_them().await;
    let seq = rig.call().seq;
    rig.media(Some(CallEvent::MediaConnected));
    assert_eq!((rig.call().phase, cameras_opened()), (Phase::Connected, 0));

    // We ask, they agree.
    rig.command(CallCommand::Camera { seq, on: true });
    assert_eq!(rig.call().ask, Some(Ask::Ours));
    assert!(rig.sent_video(11).await, "not asked");
    rig.their_video(&id, 4).await;
    rig.until(|c| c.video_on).await;
    assert!(rig.call().camera && rig.call().ask.is_none());
    let decoder = held(&rig);
    rig.command(CallCommand::HangUp(seq));
    released(&rig, &decoder);

    // They ask: nothing opens until we say yes.
    rig.fixture.shutdown().await.unwrap();
    let mut rig = Rig::new().await;
    let id = rig.ring_them().await;
    let seq = rig.call().seq;
    rig.media(Some(CallEvent::MediaConnected));
    let opened = cameras_opened();
    rig.their_video(&id, 11).await;
    rig.until(|c| c.ask == Some(Ask::Theirs)).await;
    assert_eq!(cameras_opened(), opened);
    rig.command(CallCommand::Camera { seq, on: true });
    assert!(rig.sent_video(4).await, "not accepted");
    assert!(rig.call().video_on && rig.call().camera);
    let decoder = held(&rig);
    rig.command(CallCommand::HangUp(seq));
    released(&rig, &decoder);
    rig.fixture.shutdown().await.unwrap();
}

const GROUP: &str = "120363000000000001@g.us";

/// The peer rings us into a group's call with one more person.
fn group_offer(rig: &Rig, id: &str, media: &'static str) -> NodeBuilder {
    let user = |jid: Jid, state: &'static str| {
        NodeBuilder::new("user")
            .attr("jid", jid.clone())
            .attr("state", state)
            .children([NodeBuilder::new("device").attr("jid", jid).build()])
            .build()
    };
    let other: Jid = "444444444444444@lid".parse().unwrap();
    let info = NodeBuilder::new("group_info")
        .attr("transaction-id", "1")
        .attr("connected-limit", "32")
        .attr("media", media)
        .attr("joinable", "1")
        .attr("group-jid", GROUP.parse::<Jid>().unwrap())
        .children([
            user(rig.fixture.peer().clone(), "connected"),
            user(rig.fixture.client().lid().unwrap().to_non_ad(), "invited"),
            user(other, "invited"),
        ])
        .build();
    let codec = |tag: &'static str, encoding: &'static str| {
        NodeBuilder::new(tag)
            .attr("enc", encoding)
            .attr("dec", encoding)
            .attr("rate", "16000")
            .build()
    };
    let mut children = vec![codec("audio", "opus")];
    if media == "video" {
        children.push(codec("video", "H264"));
    }
    children.push(info);
    NodeBuilder::new("offer")
        .attr("call-id", id.to_owned())
        .attr("call-creator", rig.fixture.peer().clone())
        .attr("group-jid", GROUP.parse::<Jid>().unwrap())
        .children(children)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_groups_call_rings_in_the_group_and_is_missed_by_who_rang() {
    let mut rig = Rig::new().await;
    let node = group_offer(&rig, "G1", "audio");
    rig.peer_says(false, node).await;
    let call = rig.call();
    assert_eq!(call.phase, Phase::Incoming);
    assert_eq!(call.chat, GROUP);
    let caller = call.group.as_ref().unwrap().caller.clone();
    assert_eq!(caller, Some(rig.peer()));

    let gone = rig.action("terminate", "G1");
    let gone = gone.attr("call-creator", rig.fixture.peer().clone());
    rig.peer_says(false, gone).await;
    assert_eq!(rig.call().phase, Phase::Ended(End::Missed));
    let lines = rig.store.messages(GROUP, None, 5).unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].body.as_deref(), Some("Missed voice call"));
    assert_eq!(lines[0].sender_jid, rig.peer());
    assert!(rig.missed_call_told().await);
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_video_call_is_known_as_one() {
    let mut rig = Rig::new().await;
    let node = group_offer(&rig, "G2", "video");
    rig.peer_says(false, node).await;
    assert!(rig.call().video);
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_while_waiting_to_be_let_in_lets_go_of_everything() {
    let mut rig = Rig::new().await;
    let link = "https://call.whatsapp.com/video/TESTTOKEN".to_owned();
    rig.command(CallCommand::Join { link });
    let call = rig.call();
    assert_eq!(call.phase, Phase::Connecting);
    assert!(call.group.as_ref().unwrap().link);
    // Joining a video call doesn't show us.
    assert_eq!(cameras_opened(), 0);
    let seq = call.seq;
    let joining = rig.calls.joining.as_ref().expect("a join").1.clone();
    rig.command(CallCommand::HangUp(seq));
    assert!(rig.calls.audio.is_none() && rig.calls.wall.is_none());
    assert!(rig.calls.joining.is_none());
    for _ in 0..200 {
        if joining.is_finished() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(joining.is_finished());
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_no_call_link_is_refused_in_words() {
    let mut rig = Rig::new().await;
    let link = "https://chat.whatsapp.com/ABC".to_owned();
    rig.command(CallCommand::Join { link });
    assert!(rig.calls.rules.current().is_none());
    assert!(matches!(rig.ui.next().await, Some(Update::Problem(_))));
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn sharing_the_screen_in_a_video_call_lets_go_of_the_camera() {
    let mut rig = Rig::new().await;
    let node = video_offer(&rig, "V1");
    rig.peer_says(false, node).await;
    let seq = rig.call().seq;
    rig.command(CallCommand::Accept { seq, camera: true });
    assert_eq!(cameras_on(), 1);
    rig.calls.rules.connected(seq, now());
    rig.command(CallCommand::Share {
        seq,
        on: true,
        window: None,
    });
    assert_eq!(cameras_on(), 1);
    CAMERAS.with_borrow(|c| assert_eq!(c.asked.last().unwrap(), "the screen"));
    assert!(rig.call().sharing);
    rig.command(CallCommand::Share {
        seq,
        on: false,
        window: None,
    });
    assert_eq!(cameras_on(), 0);
    assert!(!rig.call().camera);
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn one_persons_camera_does_not_ask_a_group_to_switch() {
    let mut rig = Rig::new().await;
    let node = group_offer(&rig, "G3", "audio");
    rig.peer_says(false, node).await;
    let seq = rig.call().seq;
    rig.calls.rules.accept(seq, false);
    rig.calls.rules.reachable(seq, now());
    for state in [VideoState::Enabled, VideoState::Stopped] {
        let peer = rig.fixture.peer().clone();
        let event = Some(CallEvent::PeerVideoStateChanged {
            source: peer.clone(),
            call_creator: peer,
            state,
            orientation: None,
            upgrade_token: None,
        });
        rig.calls
            .note(Note::Media { seq, event }, &mut rig.store)
            .unwrap();
        assert!(!rig.call().video_on && rig.call().ask.is_none());
    }
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pictures_go_elsewhere_once_someone_is_added_to_a_video_call() {
    let mut rig = Rig::new().await;
    let node = video_offer(&rig, "V2");
    rig.peer_says(false, node).await;
    let seq = rig.call().seq;
    rig.command(CallCommand::Accept { seq, camera: false });
    rig.calls.rules.connected(seq, now());
    let decoder = held(&rig);
    let route = rig.calls.route.clone().expect("a route");
    rig.calls.regroup(seq);
    assert!(rig.call().group.is_some());
    assert!(rig.calls.picture.is_none() && rig.calls.wall.is_some());
    assert!(decoder.is_closed());
    let wall = route.lock().unwrap().clone();
    assert!(!wall.is_closed());
    rig.command(CallCommand::HangUp(seq));
    assert!(rig.calls.wall.is_none() && wall.is_closed());
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn who_speaks_is_told_only_when_it_changes_and_ends_with_the_call() {
    let mut rig = Rig::new().await;
    let voices = Arc::<audio::Voices>::default();
    let ears = rig.calls.ears.clone();
    ears.listen_to("C", [("a@lid".into(), "a@lid".into())]);
    rig.calls.listening = Some(rig.calls.listen(9, voices));
    tokio::time::sleep(LISTEN * 3).await;
    assert!(rig.ui.try_recv().is_err());
    rig.calls.release();
    assert!(rig.calls.listening.is_none());
    rig.fixture.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_change_of_network_they_are_called_again() {
    let mut rig = Rig::new().await;
    let first = rig.ring_them().await;
    rig.media(Some(CallEvent::MediaConnected));
    assert_eq!(rig.call().phase, Phase::Connected);

    rig.calls.lost(&mut rig.store).unwrap();
    assert_eq!(rig.call().phase, Phase::Reconnecting);
    assert!(rig.calls.audio.is_none(), "the microphone is let go of");
    assert_eq!(rig.lines().len(), 1);

    let effects = rig.calls.rules.online();
    rig.calls.run(effects, None, &mut rig.store).unwrap();
    rig.until(|c| c.phase == Phase::Calling).await;
    let offer = rig.fixture.next_offer().await.expect("a second offer");
    offer.complete().unwrap();
    rig.until(|c| c.id.is_some()).await;
    assert_ne!(rig.call().id.as_deref(), Some(first.as_str()));
    let seq = rig.call().seq;
    rig.command(CallCommand::HangUp(seq));
    rig.fixture.shutdown().await.unwrap();
}
