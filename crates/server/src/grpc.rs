//! gRPC (binary protobuf over HTTP/2): thin wrappers over `Api`, plus the three streams (Work.Stream,
//! Events.Subscribe, Monitor.Watch).
use std::pin::Pin;
use std::sync::Arc;

use futures_util::Stream;
use radiance_flow_core::pb::{self, server_message::Msg, worker_message};
use radiance_flow_core::{Error, Id};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status, Streaming};

use crate::api::Api;
use crate::auth::{Auth, Principal};

pub fn status(e: Error) -> Status {
    match e {
        Error::NotFound(m) => Status::not_found(m),
        Error::Invalid(m) => Status::invalid_argument(m),
        Error::Precondition(m) => Status::failed_precondition(m),
        Error::Denied(m) => {
            if crate::auth::is_unauthenticated(&m) { Status::unauthenticated(m) } else { Status::permission_denied(m) }
        }
        Error::AlreadyExists(m) => Status::already_exists(m),
        Error::Unavailable(m) => {
            if m.starts_with("rate") { Status::resource_exhausted(m) } else { Status::unavailable(m) }
        }
        Error::Store(m) | Error::Internal(m) => {
            tracing::error!("internal: {m}");
            Status::internal("internal error")
        }
    }
}

#[derive(Clone)]
pub struct Grpc {
    pub api: Arc<Api>,
    pub auth: Arc<Auth>,
}

impl Grpc {
    fn principal<T>(&self, r: &Request<T>) -> Result<Principal, Status> {
        let md = r.metadata();
        let bearer = md.get("authorization").and_then(|v| v.to_str().ok());
        let actor = md.get("x-flow-actor").and_then(|v| v.to_str().ok());
        let ip = r.remote_addr().map_or_else(|| "local".to_string(), |a| a.ip().to_string());
        self.auth.check(bearer, actor, &ip).map_err(status)
    }

    fn anonymous<T>(r: &Request<T>) -> Principal {
        Principal {
            app: String::new(),
            name: String::new(),
            scopes: Vec::new(),
            runner: None,
            actor: String::new(),
            ip: r.remote_addr().map_or_else(|| "local".to_string(), |a| a.ip().to_string()),
        }
    }
}

macro_rules! grpc_service {
    ($trait:path { $($name:ident($req:ty) -> $resp:ty => $api:ident;)* } $($extra:tt)*) => {
        #[tonic::async_trait]
        impl $trait for Grpc {
            $(
                async fn $name(&self, r: Request<$req>) -> Result<Response<$resp>, Status> {
                    let p = self.principal(&r)?;
                    self.api.$api(&p, r.into_inner()).await.map(Response::new).map_err(status)
                }
            )*
            $($extra)*
        }
    };
}

grpc_service!(pb::jobs_server::Jobs {
    dispatch(pb::DispatchRequest) -> pb::DispatchResponse => jobs_dispatch;
    create_batch(pb::CreateBatchRequest) -> pb::Batch => jobs_create_batch;
    get(pb::JobRef) -> pb::JobDetail => jobs_get;
    list(pb::ListJobsRequest) -> pb::ListJobsResponse => jobs_list;
    retry(pb::JobRef) -> pb::Job => jobs_retry;
    cancel(pb::JobRef) -> pb::Job => jobs_cancel;
    delete(pb::JobRef) -> pb::Empty => jobs_delete;
    get_batch(pb::BatchRef) -> pb::Batch => jobs_get_batch;
    list_batches(pb::ListBatchesRequest) -> pb::ListBatchesResponse => jobs_list_batches;
});

grpc_service!(pb::pipelines_server::Pipelines {
    put(pb::PutPipelineRequest) -> pb::Pipeline => pipelines_put;
    validate(pb::ValidateRequest) -> pb::ValidateResponse => pipelines_validate;
    get(pb::PipelineRef) -> pb::Pipeline => pipelines_get;
    list(pb::ListPipelinesRequest) -> pb::ListPipelinesResponse => pipelines_list;
    delete(pb::PipelineRef) -> pb::Empty => pipelines_delete;
    run(pb::RunPipelineRequest) -> pb::PipelineRun => pipelines_run;
    get_run(pb::RunRef) -> pb::PipelineRun => pipelines_get_run;
    list_runs(pb::ListRunsRequest) -> pb::ListRunsResponse => pipelines_list_runs;
    approve(pb::ApproveRequest) -> pb::PipelineRun => pipelines_approve;
    rerun_failed(pb::RunRef) -> pb::PipelineRun => pipelines_rerun_failed;
    cancel(pb::RunRef) -> pb::PipelineRun => pipelines_cancel;
});

grpc_service!(pb::github_server::Github {
    get_app(pb::Empty) -> pb::GithubApp => github_get_app;
    list_repos(pb::ListReposRequest) -> pb::ListReposResponse => github_list_repos;
    get_repo(pb::RepoRef) -> pb::RepoDetail => github_get_repo;
    refresh(pb::Empty) -> pb::RefreshResponse => github_refresh;
});

grpc_service!(pb::quality_server::Quality {
    get_repo(pb::QualityRepoRequest) -> pb::QualityRepo => quality_get_repo;
    list_findings(pb::ListFindingsRequest) -> pb::ListFindingsResponse => quality_list_findings;
    list_coverage(pb::ListCoverageRequest) -> pb::ListCoverageResponse => quality_list_coverage;
    get_pull(pb::QualityPullRequest) -> pb::QualityPull => quality_get_pull;
    put_settings(pb::QualitySettings) -> pb::QualitySettings => quality_put_settings;
});

grpc_service!(pb::schedules_server::Schedules {
    put(pb::Schedule) -> pb::Schedule => schedules_put;
    get(pb::ScheduleRef) -> pb::Schedule => schedules_get;
    list(pb::ListSchedulesRequest) -> pb::ListSchedulesResponse => schedules_list;
    delete(pb::ScheduleRef) -> pb::Empty => schedules_delete;
    set_enabled(pb::SetEnabledRequest) -> pb::Schedule => schedules_set_enabled;
    run_now(pb::ScheduleRef) -> pb::ScheduleFire => schedules_run_now;
    history(pb::HistoryRequest) -> pb::HistoryResponse => schedules_history;
});

grpc_service!(pb::hooks_server::Hooks {
    put(pb::Hook) -> pb::HookSecret => hooks_put;
    get(pb::HookRef) -> pb::Hook => hooks_get;
    list(pb::ListHooksRequest) -> pb::ListHooksResponse => hooks_list;
    delete(pb::HookRef) -> pb::Empty => hooks_delete;
    rotate_secret(pb::HookRef) -> pb::HookSecret => hooks_rotate_secret;
    deliveries(pb::DeliveriesRequest) -> pb::DeliveriesResponse => hooks_deliveries;
    put_outbound(pb::OutboundWebhook) -> pb::HookSecret => hooks_put_outbound;
    list_outbound(pb::ListHooksRequest) -> pb::ListOutboundResponse => hooks_list_outbound;
    delete_outbound(pb::HookRef) -> pb::Empty => hooks_delete_outbound;
});

grpc_service!(pb::admin_server::Admin {
    put_queue(pb::QueueSettings) -> pb::QueueSettings => admin_put_queue;
    create_registration(pb::CreateRegistrationRequest) -> pb::Registration => admin_create_registration;
    put_https_runner(pb::HttpsRunnerRequest) -> pb::RunnerSecret => admin_put_https_runner;
    runner_action(pb::RunnerActionRequest) -> pb::RunnerSecret => admin_runner_action;
    audit(pb::AuditRequest) -> pb::AuditResponse => admin_audit;
    close_alert(pb::AlertRef) -> pb::Empty => admin_close_alert;
    reopen_alert(pb::AlertRef) -> pb::Empty => admin_reopen_alert;
});

grpc_service!(pb::secrets_server::Secrets {
    list_secrets(pb::ListSecretsRequest) -> pb::ListSecretsResponse => secrets_list_secrets;
    put_secret(pb::PutSecretRequest) -> pb::SecretEntry => secrets_put_secret;
    delete_secret(pb::SecretRef) -> pb::Empty => secrets_delete_secret;
    list_variables(pb::ListVariablesRequest) -> pb::ListVariablesResponse => secrets_list_variables;
    put_variable(pb::PutVariableRequest) -> pb::Variable => secrets_put_variable;
    delete_variable(pb::VariableRef) -> pb::Empty => secrets_delete_variable;
    list_scopes(pb::ListScopesRequest) -> pb::ListScopesResponse => secrets_list_scopes;
    list_groups(pb::ListGroupsRequest) -> pb::ListGroupsResponse => secrets_list_groups;
    put_group(pb::PutGroupRequest) -> pb::VariableGroup => secrets_put_group;
    delete_group(pb::GroupRef) -> pb::Empty => secrets_delete_group;
    get_secret_value(pb::GetSecretValueRequest) -> pb::SecretValue => secrets_get_secret_value;
    list_secret_names(pb::ListSecretNamesRequest) -> pb::ListSecretNamesResponse => secrets_list_secret_names;
});

type BoxStream<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send + 'static>>;

grpc_service!(pb::events_server::Events {
    publish(pb::PublishRequest) -> pb::PublishResponse => events_publish;
    publish_batch(pb::PublishBatchRequest) -> pb::PublishBatchResponse => events_publish_batch;
    list_topics(pb::ListTopicsRequest) -> pb::ListTopicsResponse => events_list_topics;
    put_topic(pb::Topic) -> pb::Topic => events_put_topic;
    put_subscription(pb::Subscription) -> pb::Subscription => events_put_subscription;
    list_subscriptions(pb::ListSubscriptionsRequest) -> pb::ListSubscriptionsResponse => events_list_subscriptions;
    delete_subscription(pb::SubscriptionRef) -> pb::Empty => events_delete_subscription;
}
    type SubscribeStream = BoxStream<pb::Event>;

    async fn subscribe(&self, r: Request<pb::SubscribeRequest>) -> Result<Response<Self::SubscribeStream>, Status> {
        let p = self.principal(&r)?;
        let req = r.into_inner();
        p.require("subscribe", &req.topic).map_err(status)?;
        let (tx, rx) = mpsc::channel::<Result<pb::Event, Status>>(256);
        if req.topic == self.api.live_topic || self.api.engine.topic_kind(&req.topic) == pb::TopicKind::Live {
            let ip = p.ip.parse().unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
            let audience = if req.audience.is_empty() { None } else { Some(req.audience.clone()) };
            let resume = if req.after == 0 { radiance_flow_events::Resume::New } else { radiance_flow_events::Resume::After(req.after) };
            let mut line = self
                .api
                .hub
                .subscribe_from(radiance_flow_events::Subscribe { topic: req.topic.clone(), key: req.key.clone(), audience, after: req.after, ip }, resume)
                .map_err(|_| Status::resource_exhausted("too many live lines"))?;
            let (topic, key) = (req.topic, req.key);
            tokio::spawn(async move {
                while let Some(ev) = line.recv().await {
                    let e = pb::Event {
                        topic: topic.clone(),
                        key: key.clone(),
                        offset: ev.offset,
                        r#type: ev.kind,
                        payload: ev.payload.to_vec(),
                        content_type: "application/json".into(),
                        at: ev.at_ms,
                        audience: ev.audience,
                        ..Default::default()
                    };
                    if tx.send(Ok(e)).await.is_err() {
                        return;
                    }
                }
            });
        } else {
            let engine = Arc::clone(&self.api.engine);
            tokio::spawn(async move { durable_feed(engine, req, tx).await });
        }
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }
);

/// A durable topic: the stored backlog after `after`, then new events as they are published; a subscriber that
/// falls behind reads the gap back from the database.
pub async fn durable_feed(engine: Arc<radiance_flow_core::Engine>, req: pb::SubscribeRequest, tx: mpsc::Sender<Result<pb::Event, Status>>) {
    let mut live = engine.topic_receiver(&req.topic);
    let mut last = req.after;
    loop {
        let page = match engine.read_events(&req.topic, &req.key, last, 500).await {
            Ok(p) => p,
            Err(e) => {
                let _ = tx.send(Err(status(e))).await;
                return;
            }
        };
        let full = page.len() == 500;
        for e in page {
            last = e.offset;
            if tx.send(Ok(e)).await.is_err() {
                return;
            }
        }
        if !full {
            break;
        }
    }
    loop {
        match live.recv().await {
            Ok(e) => {
                if e.offset <= last || (!req.key.is_empty() && e.key != req.key) {
                    continue;
                }
                last = e.offset;
                if tx.send(Ok((*e).clone())).await.is_err() {
                    return;
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                let Ok(gap) = engine.read_events(&req.topic, &req.key, last, 5000).await else { return };
                for e in gap {
                    last = e.offset;
                    if tx.send(Ok(e)).await.is_err() {
                        return;
                    }
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        }
    }
}

grpc_service!(pb::monitor_server::Monitor {
    overview(pb::Empty) -> pb::OverviewResponse => monitor_overview;
    metrics(pb::MetricsRequest) -> pb::MetricsResponse => monitor_metrics;
    queues(pb::Empty) -> pb::QueuesResponse => monitor_queues;
    runners(pb::ListRunnersRequest) -> pb::ListRunnersResponse => monitor_runners;
    runner(pb::RunnerRef) -> pb::RunnerDetail => monitor_runner;
    live_lines(pb::Empty) -> pb::LiveLinesResponse => monitor_live_lines;
    alerts(pb::AlertsRequest) -> pb::AlertsResponse => monitor_alerts;
}
    type WatchStream = BoxStream<pb::WatchEvent>;

    async fn watch(&self, r: Request<pb::WatchRequest>) -> Result<Response<Self::WatchStream>, Status> {
        let p = self.principal(&r)?;
        p.require_monitor().map_err(status)?;
        let topics = r.into_inner().topics;
        let mut rx = self.api.engine.subscribe_watch();
        let (tx, out) = mpsc::channel::<Result<pb::WatchEvent, Status>>(256);
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(w) => {
                        if !topics.is_empty() && !topics.iter().any(|t| crate::auth::glob(t, &w.topic)) {
                            continue;
                        }
                        let e = pb::WatchEvent { topic: w.topic, r#type: w.kind, payload: serde_json::to_vec(&*w.payload).unwrap_or_default(), at: w.at };
                        if tx.send(Ok(e)).await.is_err() {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(out))))
    }
);

grpc_service!(pb::work_server::Work {
    lease(pb::LeaseRequest) -> pb::LeaseResponse => work_lease;
    heartbeat(pb::HeartbeatRequest) -> pb::HeartbeatResponse => work_heartbeat;
    log(pb::LogRequest) -> pb::Empty => work_log;
    checkpoint(pb::CheckpointRequest) -> pb::Empty => work_checkpoint;
    complete(pb::CompleteRequest) -> pb::CompleteResponse => work_complete;
}
    async fn register(&self, r: Request<pb::RegisterRequest>) -> Result<Response<pb::RegisterResponse>, Status> {
        let p = Self::anonymous(&r);
        self.api.work_register(&p, r.into_inner()).await.map(Response::new).map_err(status)
    }

    type StreamStream = BoxStream<pb::ServerMessage>;

    /// A runner's line: Hello first, then heartbeats, logs, checkpoints, outputs and results; Flow pushes jobs.
    async fn stream(&self, r: Request<Streaming<pb::WorkerMessage>>) -> Result<Response<Self::StreamStream>, Status> {
        let p = self.principal(&r)?;
        let runner = p.runner().map_err(status)?;
        let mut incoming = r.into_inner();
        let first = incoming.message().await?.ok_or_else(|| Status::invalid_argument("Hello first"))?;
        let Some(worker_message::Msg::Hello(hello)) = first.msg else {
            return Err(Status::invalid_argument("Hello first"));
        };
        let (tx, rx) = mpsc::channel::<pb::ServerMessage>(256);
        let engine = Arc::clone(&self.api.engine);
        let (conn, welcome) = engine.connect_runner(runner, &hello, tx.clone(), &p.ip).map_err(status)?;
        let _ = tx.send(pb::ServerMessage { msg: Some(Msg::Welcome(welcome)) }).await;
        tokio::spawn(work_loop(engine, runner, conn, incoming, tx));
        let out = ReceiverStream::new(rx);
        let mapped = futures_util::StreamExt::map(out, Ok::<_, Status>);
        Ok(Response::new(Box::pin(mapped)))
    }
);

async fn work_loop(
    engine: Arc<radiance_flow_core::Engine>,
    runner: Id,
    conn: u64,
    mut incoming: Streaming<pb::WorkerMessage>,
    tx: mpsc::Sender<pb::ServerMessage>,
) {
    loop {
        let m = match incoming.message().await {
            Ok(Some(m)) => m,
            Ok(None) | Err(_) => break,
        };
        let Some(msg) = m.msg else { continue };
        match msg {
            worker_message::Msg::Hello(_) => {}
            worker_message::Msg::Heartbeat(h) => {
                let lost = engine.heartbeat(runner, &h.held, h.stats);
                for l in lost {
                    let _ = tx.try_send(pb::ServerMessage {
                        msg: Some(Msg::Cancel(pb::CancelJob { job_id: l.job_id, lease: l.lease, reason: "lease lost".into() })),
                    });
                }
            }
            worker_message::Msg::Log(l) => {
                let _ = engine.log(&l.job_id, &l.lease, &l.data);
            }
            worker_message::Msg::Checkpoint(c) => {
                if let Err(e) = engine.checkpoint(&c.job_id, &c.lease, c.data).await {
                    tracing::debug!("checkpoint: {e}");
                }
            }
            worker_message::Msg::Output(o) => {
                let _ = engine.output(&o.job_id, &o.lease, &o.outputs);
            }
            worker_message::Msg::Result(c) => {
                let ack = match engine.complete(&c).await {
                    Ok(a) => a,
                    Err(e) => pb::CompleteResponse { job_id: c.job_id.clone(), accepted: false, reason: e.to_string() },
                };
                let _ = tx.send(pb::ServerMessage { msg: Some(Msg::Ack(ack)) }).await;
            }
        }
    }
    engine.disconnect_runner(runner, conn);
}
