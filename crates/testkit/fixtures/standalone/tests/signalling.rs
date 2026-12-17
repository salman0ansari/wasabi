use std::time::Duration;
use whatsapp_rust::test_support::CallFixture;
type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

// Real SDK call builder, local transport. No network, capture or hardware.
async fn offer_flow(accept_send: bool) -> TestResult {
    let fixture = CallFixture::new().await?;
    let client = fixture.client().clone();
    let peer = fixture.peer().clone();
    let (_source, rx) = async_channel::bounded::<Vec<i16>>(1);
    let (tx, _sink) = async_channel::bounded::<Vec<i16>>(1);
    let pending =
        tokio::spawn(async move { client.voip().call(&peer).audio(rx, tx).start().await });
    let offer = fixture.next_offer().await?;
    let id = offer
        .stanza()
        .as_node_ref()
        .get_optional_child("offer")
        .unwrap()
        .attrs()
        .optional_string("call-id")
        .unwrap()
        .into_owned();
    assert!(!id.is_empty());
    assert!(!pending.is_finished());
    if accept_send {
        offer.complete()?;
        let handle = pending.await??;
        assert_eq!(handle.peer_jid(), *fixture.peer());
        assert_eq!(handle.call_id(), id);
        assert!(fixture.call_snapshot(&id).is_some());
        drop(handle);
    } else {
        offer.fail()?;
        assert!(pending.await?.is_err());
        assert!(fixture.call_snapshot(&id).is_none());
    }
    fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn offer_requires_transport_completion() -> TestResult {
    tokio::time::timeout(Duration::from_secs(30), offer_flow(true)).await?
}
#[tokio::test]
async fn refused_transport_cleans_up_call() -> TestResult {
    tokio::time::timeout(Duration::from_secs(30), offer_flow(false)).await?
}
