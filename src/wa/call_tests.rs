//! The glue against the library's own fake server: real signalling, no
//! network, no media and no sound devices.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver as UiReceiver, unbounded};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use whatsapp_rust::NodeBuilder;
use whatsapp_rust::test_support::CallFixture;

use super::*;
use crate::calls::{Call, End, audio};

/// Devices never opened; counted to see that they are let go.
static OPEN: AtomicUsize = AtomicUsize::new(0);

fn no_sound(_: Report) -> audio::Endpoints {
    OPEN.fetch_add(1, Ordering::SeqCst);
    audio::silent()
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
