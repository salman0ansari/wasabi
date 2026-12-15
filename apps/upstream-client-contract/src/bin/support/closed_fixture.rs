//! Shared bounded public-Client fixture for the local smoke and host binaries.
//! No ambient I/O authority or persisted account state is created.
use std::{
    collections::VecDeque,
    future::{Future, pending},
    io,
    pin::Pin,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc::TryRecvError,
    },
    task::{Context, Poll, Waker},
    time::Duration,
};

use wasabi_upstream_client_contract::FixtureEventTap;
use whatsapp_rust::{
    Client, Runtime, async_channel, async_trait,
    store::persistence_manager::PersistenceManager,
    wacore::{
        net::{
            AsyncStreamingHttpResponse, HttpClient, HttpError, HttpRequest, HttpResponse,
            StreamingHttpResponse, Transport, TransportError, TransportEvent, TransportFactory,
            UploadBody,
        },
        runtime::{AbortHandle, BoxFuture},
        store::in_memory::InMemoryBackend,
    },
};

const TASK_BUDGET: usize = 8;
type Task = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
type DialResult =
    Result<(Arc<dyn Transport>, async_channel::Receiver<TransportEvent>), TransportError>;

#[derive(Default)]
struct Ports {
    dial: AtomicUsize,
    http: AtomicUsize,
}

struct ClosedTransport(Arc<Ports>);
struct ClosedHttp(Arc<Ports>);

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "inert fixture port")
}

#[async_trait]
impl TransportFactory for ClosedTransport {
    async fn create_transport(&self) -> DialResult {
        self.0.dial.fetch_add(1, Relaxed);
        Err(closed().into())
    }
}

impl ClosedHttp {
    fn reject(&self) -> HttpError {
        self.0.http.fetch_add(1, Relaxed);
        HttpError::adapter(closed())
    }
}

#[async_trait]
impl HttpClient for ClosedHttp {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Err(self.reject())
    }

    fn execute_streaming(&self, _: HttpRequest) -> Result<StreamingHttpResponse, HttpError> {
        Err(self.reject())
    }

    fn execute_async_streaming(
        &self,
        _: HttpRequest,
    ) -> Option<BoxFuture<'_, Result<AsyncStreamingHttpResponse, HttpError>>> {
        Some(Box::pin(std::future::ready(Err(self.reject()))))
    }

    fn execute_upload(
        &self,
        _: HttpRequest,
        _: UploadBody,
        _: u64,
    ) -> Result<HttpResponse, HttpError> {
        Err(self.reject())
    }
}

#[derive(Default)]
struct RuntimeState {
    queued: Mutex<VecDeque<(usize, Task)>>,
    total: AtomicUsize,
    timers: AtomicUsize,
    blocking: AtomicUsize,
    completed: AtomicUsize,
}

#[derive(Clone)]
struct FencedRuntime(Arc<RuntimeState>);

impl Runtime for FencedRuntime {
    fn spawn(&self, task: Task) -> AbortHandle {
        let ordinal = self.0.total.fetch_add(1, Relaxed);
        assert!(
            ordinal < TASK_BUDGET,
            "fixture runtime task budget exceeded"
        );
        self.0.queued.lock().unwrap().push_back((ordinal, task));
        let state = Arc::downgrade(&self.0);
        AbortHandle::new(move || {
            if let Some(state) = state.upgrade() {
                let removed = {
                    let mut jobs = state.queued.lock().unwrap();
                    jobs.iter()
                        .position(|(id, _)| *id == ordinal)
                        .and_then(|index| jobs.remove(index))
                };
                drop(removed);
            }
        })
    }

    fn sleep(&self, _: Duration) -> BoxFuture<'static, ()> {
        self.0.timers.fetch_add(1, Relaxed);
        Box::pin(pending())
    }

    fn spawn_blocking(&self, _: Box<dyn FnOnce() + Send + 'static>) -> BoxFuture<'static, ()> {
        self.0.blocking.fetch_add(1, Relaxed);
        Box::pin(pending())
    }

    fn yield_now(&self) -> Option<BoxFuture<'static, ()>> {
        None
    }
}

/// On any early return or panic, break cycles from a queued task capturing
/// the Client (which itself owns this runtime) before dropping the fence.
struct TaskFence(Arc<RuntimeState>);

impl TaskFence {
    fn finish_ready_tasks(&self) {
        loop {
            let task = self.0.queued.lock().unwrap().pop_front();
            let Some((_, task)) = task else {
                break;
            };
            zero_wait(task, "ordinary startup task attempted to wait");
            self.0.completed.fetch_add(1, Relaxed);
        }
    }
}

impl Drop for TaskFence {
    fn drop(&mut self) {
        let tasks = std::mem::take(&mut *self.0.queued.lock().unwrap());
        drop(tasks);
    }
}

fn zero_wait<F: Future>(future: F, message: &'static str) -> F::Output {
    let mut future = std::pin::pin!(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("{message}"),
    }
}

/// Strong ownership of an inert real Client, observer and all associated
/// fixture state. Startup work is bounded and drained before returning.
pub(super) struct ClosedFixture {
    client: Arc<Client>,
    tap: FixtureEventTap,
    memory_ref: Weak<InMemoryBackend>,
    ports: Arc<Ports>,
    tasks: Arc<RuntimeState>,
    fence: TaskFence,
}

impl ClosedFixture {
    pub(super) fn start() -> Self {
        let bus_ports = Arc::new(Ports::default());
        let memory = Arc::new(InMemoryBackend::new());
        let memory_ref = Arc::downgrade(&memory);
        let persistence = zero_wait(
            PersistenceManager::new(memory),
            "ephemeral in-memory initialization blocked",
        )
        .expect("ephemeral in-memory persistence");
        let tasks = Arc::new(RuntimeState::default());
        let fence = TaskFence(Arc::clone(&tasks));

        let public_build = zero_wait(
            Client::builder()
                .with_runtime(FencedRuntime(Arc::clone(&tasks)))
                .with_persistence_manager(Arc::new(persistence))
                .with_transport_factory(ClosedTransport(Arc::clone(&bus_ports)))
                .with_http_client(ClosedHttp(Arc::clone(&bus_ports)))
                .build(),
            "Client build tried to wait on a host task",
        )
        .expect("inert Client assembly through public API");
        // This prevents the standard major-sync worker. The ordinary tasks
        // already scheduled by build() are not hidden; finish each explicitly.
        let (client, major_worker_input) = public_build.into_parts();
        drop(major_worker_input);
        assert!(!client.is_logged_in());
        let tap = FixtureEventTap::attach(&client, 2).expect("register on the real Client");
        assert_eq!(tap.try_recv(), Err(TryRecvError::Empty));
        fence.finish_ready_tasks();
        assert_eq!(tap.try_recv(), Err(TryRecvError::Empty));
        assert!(!client.is_logged_in());

        let completed = tasks.completed.load(Relaxed);
        assert!((1..=TASK_BUDGET).contains(&completed));
        assert_eq!(tasks.total.load(Relaxed), completed);
        assert_eq!(tasks.timers.load(Relaxed), 0);
        assert_eq!(tasks.blocking.load(Relaxed), 0);
        assert_eq!(bus_ports.dial.load(Relaxed), 0);
        assert_eq!(bus_ports.http.load(Relaxed), 0);
        assert!(tasks.queued.lock().unwrap().is_empty());

        Self {
            client,
            tap,
            memory_ref,
            ports: bus_ports,
            tasks,
            fence,
        }
    }

    /// Check the same real, fenced Client before each preflight answer.
    /// Never turn an unexpected state or queued event into a readiness claim.
    #[cfg(all(feature = "closed-link-preflight-host", not(test)))]
    #[allow(dead_code)] // The shared bin module is also compiled by the STOP-only host.
    pub(super) fn may_report_closed_preflight(&self) -> bool {
        use wasabi_upstream_client_contract::link_intent::{ClientObservation, observe_client};

        observe_client(&self.client) == ClientObservation::NoSocketOrLoginObserved
            && self.tap.try_recv() == Err(TryRecvError::Empty)
            && self.ports.dial.load(Relaxed) == 0
            && self.ports.http.load(Relaxed) == 0
            && self.tasks.timers.load(Relaxed) == 0
            && self.tasks.blocking.load(Relaxed) == 0
            && self.tasks.queued.lock().unwrap().is_empty()
    }

    /// The parent may only see a positive stop after verified release.
    pub(super) fn stop(self) -> usize {
        let Self {
            client,
            tap,
            memory_ref,
            ports,
            tasks,
            fence,
        } = self;
        let weak_client = Arc::downgrade(&client);
        let task_ref = Arc::downgrade(&tasks);
        assert!(!client.is_logged_in());
        assert_eq!(tap.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(ports.dial.load(Relaxed), 0);
        assert_eq!(ports.http.load(Relaxed), 0);
        assert!(tasks.queued.lock().unwrap().is_empty());
        let completed = tasks.completed.load(Relaxed);
        drop(client);
        assert!(weak_client.upgrade().is_none());
        assert_eq!(tap.try_recv(), Err(TryRecvError::Disconnected));
        assert!(memory_ref.upgrade().is_none());
        drop(tap);
        drop(fence);
        drop(tasks);
        assert!(task_ref.upgrade().is_none());
        completed
    }
}

#[cfg(all(test, feature = "link-intent-contract"))]
#[test]
fn actual_unlinked_ephemeral_client_is_observed_but_link_requests_stay_refused() {
    use wasabi_upstream_client_contract::link_intent::{
        AttemptGeneration, ClientObservation, LinkDisposition, LinkIntent, LinkRefusal,
        observe_client, refuse_closed_intent,
    };

    let fixture = ClosedFixture::start();
    let attempt = AttemptGeneration::new(17).unwrap();
    assert_eq!(
        observe_client(&fixture.client),
        ClientObservation::NoSocketOrLoginObserved
    );
    assert_eq!(
        refuse_closed_intent(LinkIntent::Request(attempt)).disposition,
        LinkDisposition::Refused(LinkRefusal::ClosedFixture)
    );
    assert_eq!(
        refuse_closed_intent(LinkIntent::Revoke(attempt)).disposition,
        LinkDisposition::Refused(LinkRefusal::ClosedFixture)
    );
    assert_eq!(
        observe_client(&fixture.client),
        ClientObservation::NoSocketOrLoginObserved
    );
    assert!(fixture.stop() > 0);
}
