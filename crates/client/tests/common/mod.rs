//! A fake Flow: implements `Work` (plus `Jobs.Dispatch` and `Events.Publish`) over a unix socket in a tempdir.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::VecDeque;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use radiance_flow_proto::v1::{
    Assignment, Batch, BatchRef, CheckpointRequest, CompleteRequest, CompleteResponse, CreateBatchRequest, DispatchRequest,
    DispatchResponse, Empty, Event, HeartbeatRequest, HeartbeatResponse, Job, JobDetail, JobRef, JobSpec,
    LeaseRequest, LeaseResponse, ListBatchesRequest, ListBatchesResponse, ListJobsRequest, ListJobsResponse,
    ListSubscriptionsRequest, ListSubscriptionsResponse, ListTopicsRequest, ListTopicsResponse, LogRequest,
    PublishBatchRequest, PublishBatchResponse, PublishRequest, PublishResponse, RegisterRequest, RegisterResponse,
    RunnerState, ServerMessage, Subscription, SubscriptionRef, SubscribeRequest, Topic, Welcome, WorkerMessage,
    events_server::{Events, EventsServer},
    jobs_server::{Jobs, JobsServer},
    server_message, work_server::{Work, WorkServer}, worker_message,
};
use tokio::net::UnixListener;
use tokio::sync::{Notify, mpsc};
use tokio_stream::Stream;
use tokio_stream::wrappers::{ReceiverStream, UnixListenerStream};
use tonic::{Request, Response, Status, Streaming};

type Out = mpsc::Sender<Result<ServerMessage, Status>>;

pub struct State {
    pub received: Mutex<Vec<WorkerMessage>>,
    pub tokens: Mutex<Vec<String>>,
    pub connections: AtomicUsize,
    pub assignments: Mutex<VecDeque<Assignment>>,
    /// Answer every result with `accepted:false, reason:"fenced"`.
    pub fenced: AtomicBool,
    pub heartbeat_ms: AtomicI32,
    pub registered: Mutex<Vec<RegisterRequest>>,
    pub dispatched: Mutex<Vec<(JobSpec, String)>>,
    pub published: Mutex<Vec<Event>>,
    current: Mutex<Option<Out>>,
    kill: Notify,
}

impl State {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            received: Mutex::new(Vec::new()),
            tokens: Mutex::new(Vec::new()),
            connections: AtomicUsize::new(0),
            assignments: Mutex::new(VecDeque::new()),
            fenced: AtomicBool::new(false),
            heartbeat_ms: AtomicI32::new(100),
            registered: Mutex::new(Vec::new()),
            dispatched: Mutex::new(Vec::new()),
            published: Mutex::new(Vec::new()),
            current: Mutex::new(None),
            kill: Notify::new(),
        })
    }

    /// Queues an assignment, pushed after the next Hello.
    pub fn assign(&self, a: Assignment) {
        self.assignments.lock().push_back(a);
    }

    /// Pushes an assignment to the connected runner now (`assign` only delivers after a Hello).
    pub async fn assign_now(&self, a: Assignment) {
        self.push(server_message::Msg::Assign(a)).await;
    }

    /// Pushes a message to the connected runner now.
    pub async fn push(&self, msg: server_message::Msg) {
        let tx = self.current.lock().clone().expect("no runner connected");
        tx.send(Ok(ServerMessage { msg: Some(msg) })).await.unwrap();
    }

    /// Drops the current stream (a network failure).
    pub fn disconnect(&self) {
        self.kill.notify_waiters();
    }

    pub fn msgs(&self) -> Vec<worker_message::Msg> {
        self.received.lock().iter().filter_map(|m| m.msg.clone()).collect()
    }

    pub fn hellos(&self) -> Vec<radiance_flow_proto::v1::Hello> {
        self.msgs()
            .into_iter()
            .filter_map(|m| match m {
                worker_message::Msg::Hello(h) => Some(h),
                _ => None,
            })
            .collect()
    }

    pub fn results(&self) -> Vec<CompleteRequest> {
        self.msgs()
            .into_iter()
            .filter_map(|m| match m {
                worker_message::Msg::Result(r) => Some(r),
                _ => None,
            })
            .collect()
    }

    pub fn logs(&self) -> Vec<u8> {
        self.msgs()
            .into_iter()
            .filter_map(|m| match m {
                worker_message::Msg::Log(l) => Some(l.data),
                _ => None,
            })
            .flatten()
            .collect()
    }

    pub fn checkpoints(&self) -> Vec<Vec<u8>> {
        self.msgs()
            .into_iter()
            .filter_map(|m| match m {
                worker_message::Msg::Checkpoint(c) => Some(c.data),
                _ => None,
            })
            .collect()
    }

    pub fn heartbeats(&self) -> usize {
        self.msgs().iter().filter(|m| matches!(m, worker_message::Msg::Heartbeat(_))).count()
    }

    /// Polls until `f` is true (10 s at most).
    pub async fn wait(&self, what: &str, f: impl Fn(&Self) -> bool) {
        for _ in 0..500 {
            if f(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let shown: Vec<_> = self.msgs().into_iter().filter(|m| !matches!(m, worker_message::Msg::Heartbeat(_))).collect();
        panic!("timed out waiting for {what}; received (heartbeats left out): {shown:?}");
    }
}

pub fn assignment(job_id: &str, name: &str, lease: &str, fence: u64) -> Assignment {
    Assignment {
        job: Some(Job {
            id: job_id.into(),
            spec: Some(JobSpec { name: name.into(), ..Default::default() }),
            ..Default::default()
        }),
        fence,
        lease: lease.into(),
        attempt: 1,
        deadline: 0,
        ..Default::default()
    }
}

#[derive(Clone)]
struct Fake(Arc<State>);

fn record_token<T>(state: &State, req: &Request<T>) {
    let t = req.metadata().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    state.tokens.lock().push(t);
}

#[tonic::async_trait]
impl Work for Fake {
    type StreamStream = Pin<Box<dyn Stream<Item = Result<ServerMessage, Status>> + Send>>;

    async fn stream(&self, req: Request<Streaming<WorkerMessage>>) -> Result<Response<Self::StreamStream>, Status> {
        let state = Arc::clone(&self.0);
        record_token(&state, &req);
        state.connections.fetch_add(1, Ordering::SeqCst);
        let mut inbound = req.into_inner();
        let (tx, rx) = mpsc::channel(64);
        *state.current.lock() = Some(tx.clone());
        tokio::spawn(async move {
            loop {
                let msg = tokio::select! {
                    m = inbound.message() => match m { Ok(Some(m)) => m, _ => break },
                    () = state.kill.notified() => break,
                };
                state.received.lock().push(msg.clone());
                match msg.msg {
                    Some(worker_message::Msg::Hello(_)) => {
                        let welcome = Welcome {
                            runner_id: "01HFAKE".into(),
                            name: "fake".into(),
                            state: RunnerState::Online as i32,
                            heartbeat_ms: state.heartbeat_ms.load(Ordering::SeqCst),
                            lease_ttl_ms: 5000,
                        };
                        let _ = tx.send(Ok(ServerMessage { msg: Some(server_message::Msg::Welcome(welcome)) })).await;
                        loop {
                            let next = state.assignments.lock().pop_front();
                            let Some(a) = next else { break };
                            let _ = tx.send(Ok(ServerMessage { msg: Some(server_message::Msg::Assign(a)) })).await;
                        }
                    }
                    Some(worker_message::Msg::Result(r)) => {
                        let fenced = state.fenced.load(Ordering::SeqCst);
                        let ack = CompleteResponse {
                            job_id: r.job_id,
                            accepted: !fenced,
                            reason: if fenced { "fenced".into() } else { String::new() },
                        };
                        let _ = tx.send(Ok(ServerMessage { msg: Some(server_message::Msg::Ack(ack)) })).await;
                    }
                    _ => {}
                }
            }
            *state.current.lock() = None;
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn lease(&self, _: Request<LeaseRequest>) -> Result<Response<LeaseResponse>, Status> {
        Err(Status::unimplemented("lease"))
    }
    async fn heartbeat(&self, _: Request<HeartbeatRequest>) -> Result<Response<HeartbeatResponse>, Status> {
        Err(Status::unimplemented("heartbeat"))
    }
    async fn log(&self, _: Request<LogRequest>) -> Result<Response<Empty>, Status> {
        Err(Status::unimplemented("log"))
    }
    async fn checkpoint(&self, _: Request<CheckpointRequest>) -> Result<Response<Empty>, Status> {
        Err(Status::unimplemented("checkpoint"))
    }
    async fn complete(&self, _: Request<CompleteRequest>) -> Result<Response<CompleteResponse>, Status> {
        Err(Status::unimplemented("complete"))
    }
    async fn register(&self, req: Request<RegisterRequest>) -> Result<Response<RegisterResponse>, Status> {
        let r = req.into_inner();
        if r.code != "good-code" {
            return Err(Status::permission_denied("bad code"));
        }
        self.0.registered.lock().push(r);
        Ok(Response::new(RegisterResponse {
            runner_id: "01HFAKE".into(),
            name: "fake".into(),
            token: "frt_secret_token".into(),
            state: RunnerState::Pending as i32,
        }))
    }
}

#[tonic::async_trait]
impl Jobs for Fake {
    async fn dispatch(&self, req: Request<DispatchRequest>) -> Result<Response<DispatchResponse>, Status> {
        record_token(&self.0, &req);
        let r = req.into_inner();
        let spec = r.spec.unwrap_or_default();
        self.0.dispatched.lock().push((spec.clone(), r.request_id));
        Ok(Response::new(DispatchResponse {
            job: Some(Job { id: "01HJOB".into(), spec: Some(spec), ..Default::default() }),
            deduplicated: false,
        }))
    }
    async fn create_batch(&self, _: Request<CreateBatchRequest>) -> Result<Response<Batch>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn get(&self, _: Request<JobRef>) -> Result<Response<JobDetail>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn list(&self, _: Request<ListJobsRequest>) -> Result<Response<ListJobsResponse>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn retry(&self, _: Request<JobRef>) -> Result<Response<Job>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn cancel(&self, _: Request<JobRef>) -> Result<Response<Job>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn delete(&self, _: Request<JobRef>) -> Result<Response<Empty>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn get_batch(&self, _: Request<BatchRef>) -> Result<Response<Batch>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn list_batches(&self, _: Request<ListBatchesRequest>) -> Result<Response<ListBatchesResponse>, Status> {
        Err(Status::unimplemented("x"))
    }
}

#[tonic::async_trait]
impl Events for Fake {
    type SubscribeStream = Pin<Box<dyn Stream<Item = Result<Event, Status>> + Send>>;

    async fn publish(&self, req: Request<PublishRequest>) -> Result<Response<PublishResponse>, Status> {
        let ev = req.into_inner().event.unwrap_or_default();
        let mut p = self.0.published.lock();
        p.push(ev);
        Ok(Response::new(PublishResponse { offset: p.len() as u64 + 41, duplicate: false }))
    }
    async fn publish_batch(&self, _: Request<PublishBatchRequest>) -> Result<Response<PublishBatchResponse>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn subscribe(&self, _: Request<SubscribeRequest>) -> Result<Response<Self::SubscribeStream>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn list_topics(&self, _: Request<ListTopicsRequest>) -> Result<Response<ListTopicsResponse>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn put_topic(&self, _: Request<Topic>) -> Result<Response<Topic>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn put_subscription(&self, _: Request<Subscription>) -> Result<Response<Subscription>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn list_subscriptions(
        &self,
        _: Request<ListSubscriptionsRequest>,
    ) -> Result<Response<ListSubscriptionsResponse>, Status> {
        Err(Status::unimplemented("x"))
    }
    async fn delete_subscription(&self, _: Request<SubscriptionRef>) -> Result<Response<Empty>, Status> {
        Err(Status::unimplemented("x"))
    }
}

/// Serves the fake on a unix socket; returns the `unix://` url.
pub fn serve(state: &Arc<State>, socket: &Path) -> String {
    let listener = UnixListener::bind(socket).unwrap();
    let fake = Fake(Arc::clone(state));
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(WorkServer::new(fake.clone()))
            .add_service(JobsServer::new(fake.clone()))
            .add_service(EventsServer::new(fake))
            .serve_with_incoming(UnixListenerStream::new(listener)),
    );
    format!("unix://{}", socket.display())
}
