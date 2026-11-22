//! Every unary call, once: authorization, then the engine. gRPC (grpc.rs) and Connect (connect.rs) are thin wrappers
//! over these methods, so both speak the same contract with the same rules.
use std::collections::BTreeMap;
use std::sync::Arc;

use radiance_flow_core::pb::{self, TopicKind};
use radiance_flow_core::{Engine, Error, Id, Result};
use radiance_flow_events::{LiveEvent, LiveHub};

use crate::auth::Principal;
use crate::github::GitHub;

pub struct Api {
    pub engine: Arc<Engine>,
    pub hub: Arc<LiveHub>,
    pub live_topic: String,
    pub runner_url: String,
    pub github: Option<GitHub>,
    pub started: std::time::Instant,
    /// Reads by path (`secret.get`), a bucket per token (radiance-flow#41).
    pub secret_reads: crate::auth::Buckets,
}

fn spec_queue(s: Option<&pb::JobSpec>) -> String {
    s.map_or_else(|| "default".into(), |s| if s.queue.is_empty() { "default".to_string() } else { s.queue.clone() })
}

/// An app manages its own schedules with a `schedules:<glob>` scope (e.g. store-loco's `schedules:store.*`), and only ones
/// whose target it may start itself: `dispatch` on the job's queue, or `pipelines` for the pipeline. A schedule never lets
/// a token run what it couldn't dispatch. Admin may do anything.
fn may_schedule(p: &Principal, s: &pb::Schedule) -> Result<()> {
    p.require("schedules", &s.name)?;
    match &s.target {
        Some(pb::schedule::Target::Job(j)) => p.require("dispatch", &spec_queue(Some(j))),
        Some(pb::schedule::Target::Pipeline(name)) => p.require("pipelines", name),
        None => Ok(()), // put_schedule refuses a schedule without a target
    }
}

/// Reading a schedule: `monitor`, or the schedules scope for that name.
fn may_read_schedule(p: &Principal, name: &str) -> Result<()> {
    if p.require_monitor().is_ok() { Ok(()) } else { p.require("schedules", name) }
}

impl Api {
    // ---- Jobs ----------------------------------------------------------------------------------------------------

    pub async fn jobs_dispatch(&self, p: &Principal, r: pb::DispatchRequest) -> Result<pb::DispatchResponse> {
        p.require("dispatch", &spec_queue(r.spec.as_ref()))?;
        self.engine.dispatch(&p.app, r).await
    }

    pub async fn jobs_create_batch(&self, p: &Principal, r: pb::CreateBatchRequest) -> Result<pb::Batch> {
        for j in r.jobs.iter().chain(r.then.iter()).chain(r.catch.iter()).chain(r.finally.iter()) {
            p.require("dispatch", &spec_queue(Some(j)))?;
        }
        self.engine.create_batch(&p.app, r).await
    }

    async fn own_or_monitor(&self, p: &Principal, id: &str) -> Result<()> {
        if p.require_monitor().is_ok() {
            return Ok(());
        }
        let job = self.engine.get_job(id).await?;
        if job.job.is_some_and(|j| j.app == p.app) { Ok(()) } else { Err(Error::Denied("not your job".into())) }
    }

    pub async fn jobs_get(&self, p: &Principal, r: pb::JobRef) -> Result<pb::JobDetail> {
        self.own_or_monitor(p, &r.id).await?;
        self.engine.get_job(&r.id).await
    }

    pub async fn jobs_list(&self, p: &Principal, r: pb::ListJobsRequest) -> Result<pb::ListJobsResponse> {
        p.require_monitor()?;
        self.engine.list_jobs(r).await
    }

    pub async fn jobs_retry(&self, p: &Principal, r: pb::JobRef) -> Result<pb::Job> {
        self.own_or_admin(p, &r.id).await?;
        self.engine.retry_job(&r.id, &p.who()).await
    }

    pub async fn jobs_cancel(&self, p: &Principal, r: pb::JobRef) -> Result<pb::Job> {
        self.own_or_admin(p, &r.id).await?;
        self.engine.cancel_job(&r.id, &p.who()).await
    }

    pub async fn jobs_delete(&self, p: &Principal, r: pb::JobRef) -> Result<pb::Empty> {
        p.require_admin()?;
        self.engine.delete_job(&r.id, &p.who()).await.map(|()| pb::Empty {})
    }

    async fn own_or_admin(&self, p: &Principal, id: &str) -> Result<()> {
        if p.is_admin() {
            return Ok(());
        }
        let job = self.engine.get_job(id).await?;
        if job.job.is_some_and(|j| j.app == p.app) { Ok(()) } else { Err(Error::Denied("admin only".into())) }
    }

    pub async fn jobs_get_batch(&self, p: &Principal, r: pb::BatchRef) -> Result<pb::Batch> {
        p.require_monitor()?;
        self.engine.get_batch(&r.id).await
    }

    pub async fn jobs_list_batches(&self, p: &Principal, r: pb::ListBatchesRequest) -> Result<pb::ListBatchesResponse> {
        p.require_monitor()?;
        self.engine.list_batches(r).await
    }

    // ---- Work (unary) --------------------------------------------------------------------------------------------

    pub async fn work_lease(&self, p: &Principal, r: pb::LeaseRequest) -> Result<pb::LeaseResponse> {
        self.engine.lease_pull(p.runner()?, &r).await
    }

    pub async fn work_heartbeat(&self, p: &Principal, r: pb::HeartbeatRequest) -> Result<pb::HeartbeatResponse> {
        let lost = self.engine.heartbeat(p.runner()?, &r.held, None);
        Ok(pb::HeartbeatResponse { lost })
    }

    /// Log, Checkpoint and Complete prove themselves with the lease (a 128-bit secret only the attempt's runner was
    /// given): a Hostinger site whose /_flow/run request dropped reports with its app token and the lease.
    pub async fn work_log(&self, _p: &Principal, r: pb::LogRequest) -> Result<pb::Empty> {
        self.engine.log(&r.job_id, &r.lease, &r.data).map(|()| pb::Empty {})
    }

    pub async fn work_checkpoint(&self, _p: &Principal, r: pb::CheckpointRequest) -> Result<pb::Empty> {
        self.engine.checkpoint(&r.job_id, &r.lease, r.data).await.map(|()| pb::Empty {})
    }

    pub async fn work_complete(&self, _p: &Principal, r: pb::CompleteRequest) -> Result<pb::CompleteResponse> {
        self.engine.complete(&r).await
    }

    /// No token: the one-time registration code is the credential.
    pub async fn work_register(&self, p: &Principal, r: pb::RegisterRequest) -> Result<pb::RegisterResponse> {
        self.engine.register_runner(&r, &p.ip).await
    }

    // ---- Pipelines -----------------------------------------------------------------------------------------------

    pub async fn pipelines_put(&self, p: &Principal, mut r: pb::PutPipelineRequest) -> Result<pb::Pipeline> {
        p.require_admin()?;
        if r.commit && r.source == pb::PipelineSource::Repo as i32 {
            // the owner's online edit of a repo pipeline: committed to the repo first (owner, 2026-11-16:
            // "Mag-commit pabalik sa repo"), then saved at that commit
            let gh = self.github.as_ref().ok_or_else(|| Error::Unavailable("no GitHub token configured".into()))?;
            let v = self.engine.validate_pipeline(&r.yaml, true).await;
            if !v.ok {
                return Err(Error::Invalid(v.errors.join("; ")));
            }
            let branch = r.r#ref.trim_start_matches("refs/heads/").to_string();
            let msg = if r.message.is_empty() { format!("flow: update {} (online edit by {})", r.path, p.who()) } else { r.message.clone() };
            let sha = gh.commit_file(&r.repo, &r.path, &branch, r.yaml.as_bytes(), &msg).await?;
            r.sha = sha;
        }
        self.engine.put_pipeline(r, &p.who()).await
    }

    pub async fn pipelines_validate(&self, p: &Principal, r: pb::ValidateRequest) -> Result<pb::ValidateResponse> {
        p.require_monitor()?;
        // reading a template repository is something Flow does for someone who may save pipelines; a monitor's
        // validation uses only what is already loaded
        Ok(self.engine.validate_pipeline(&r.yaml, p.is_admin()).await)
    }

    pub async fn pipelines_get(&self, p: &Principal, r: pb::PipelineRef) -> Result<pb::Pipeline> {
        p.require_monitor()?;
        self.engine.get_pipeline(&r.name).await
    }

    pub async fn pipelines_list(&self, p: &Principal, r: pb::ListPipelinesRequest) -> Result<pb::ListPipelinesResponse> {
        p.require_monitor()?;
        self.engine.list_pipelines(r).await
    }

    pub async fn pipelines_delete(&self, p: &Principal, r: pb::PipelineRef) -> Result<pb::Empty> {
        p.require_admin()?;
        self.engine.delete_pipeline(&r.name, &p.who()).await.map(|()| pb::Empty {})
    }

    pub async fn pipelines_run(&self, p: &Principal, r: pb::RunPipelineRequest) -> Result<pb::PipelineRun> {
        p.require("pipelines", &r.pipeline)?;
        let trigger = if p.is_admin() && !p.actor.is_empty() { "manual" } else { "api" };
        self.engine.run_pipeline(r, &p.who(), trigger).await
    }

    pub async fn pipelines_get_run(&self, p: &Principal, r: pb::RunRef) -> Result<pb::PipelineRun> {
        p.require_monitor()?;
        self.engine.get_run(&r.id).await
    }

    pub async fn pipelines_list_runs(&self, p: &Principal, r: pb::ListRunsRequest) -> Result<pb::ListRunsResponse> {
        p.require_monitor()?;
        self.engine.list_runs(r).await
    }

    pub async fn pipelines_approve(&self, p: &Principal, r: pb::ApproveRequest) -> Result<pb::PipelineRun> {
        p.require_admin()?;
        self.engine.approve(r, &p.who()).await
    }

    pub async fn pipelines_rerun_failed(&self, p: &Principal, r: pb::RunRef) -> Result<pb::PipelineRun> {
        p.require_admin()?;
        self.engine.rerun_failed(&r.id, &p.who()).await
    }

    pub async fn pipelines_cancel(&self, p: &Principal, r: pb::RunRef) -> Result<pb::PipelineRun> {
        p.require_admin()?;
        self.engine.cancel_run(&r.id, &p.who()).await
    }

    // ---- Schedules -----------------------------------------------------------------------------------------------

    pub async fn schedules_put(&self, p: &Principal, r: pb::Schedule) -> Result<pb::Schedule> {
        may_schedule(p, &r)?;
        self.engine.put_schedule(r, &p.who()).await
    }

    pub async fn schedules_get(&self, p: &Principal, r: pb::ScheduleRef) -> Result<pb::Schedule> {
        may_read_schedule(p, &r.name)?;
        self.engine.get_schedule(&r.name)
    }

    /// `monitor` sees every schedule; a token with only a schedules scope sees the ones it names (for an app's boot-time
    /// sync: put what the code has, delete its own that the code no longer has).
    pub async fn schedules_list(&self, p: &Principal, r: pb::ListSchedulesRequest) -> Result<pb::ListSchedulesResponse> {
        if p.require_monitor().is_ok() {
            return Ok(self.engine.list_schedules(&r));
        }
        if !p.scopes.iter().any(|s| s == "schedules" || s.starts_with("schedules:")) {
            return Err(Error::Denied("monitor scope needed".into()));
        }
        let mut all = self.engine.list_schedules(&pb::ListSchedulesRequest { page: Some(pb::Page { size: 500, ..Default::default() }) });
        all.schedules.retain(|s| p.allows("schedules", &s.name));
        all.page = None;
        Ok(all)
    }

    pub async fn schedules_delete(&self, p: &Principal, r: pb::ScheduleRef) -> Result<pb::Empty> {
        p.require("schedules", &r.name)?;
        self.engine.delete_schedule(&r.name, &p.who()).await.map(|()| pb::Empty {})
    }

    /// Switching on or running a schedule fires its STORED target: the caller must be allowed to start that target.
    pub async fn schedules_set_enabled(&self, p: &Principal, r: pb::SetEnabledRequest) -> Result<pb::Schedule> {
        if !p.is_admin() {
            may_schedule(p, &self.engine.get_schedule(&r.name)?)?;
        }
        self.engine.set_schedule_enabled(&r.name, r.enabled, &p.who()).await
    }

    pub async fn schedules_run_now(&self, p: &Principal, r: pb::ScheduleRef) -> Result<pb::ScheduleFire> {
        if !p.is_admin() {
            may_schedule(p, &self.engine.get_schedule(&r.name)?)?;
        }
        self.engine.run_schedule_now(&r.name, &p.who()).await
    }

    pub async fn schedules_history(&self, p: &Principal, r: pb::HistoryRequest) -> Result<pb::HistoryResponse> {
        may_read_schedule(p, &r.name)?;
        self.engine.schedule_history(r).await
    }

    // ---- Events --------------------------------------------------------------------------------------------------

    fn is_live(&self, topic: &str) -> bool {
        topic == self.live_topic || self.engine.topic_kind(topic) == TopicKind::Live
    }

    pub async fn events_publish(&self, p: &Principal, r: pb::PublishRequest) -> Result<pb::PublishResponse> {
        let ev = r.event.ok_or_else(|| Error::Invalid("event missing".into()))?;
        let res = self.events_publish_batch(p, pb::PublishBatchRequest { events: vec![ev] }).await?;
        Ok(pb::PublishResponse { offset: res.offsets.first().copied().unwrap_or(0), duplicate: res.taken == 0 })
    }

    /// Durable topics go to the engine (on disk before the answer); live topics to the memory-only hub, where an
    /// offset at or below the key's last is dropped (as the Node hub did).
    pub async fn events_publish_batch(&self, p: &Principal, r: pb::PublishBatchRequest) -> Result<pb::PublishBatchResponse> {
        for e in &r.events {
            p.require("publish", &e.topic)?;
        }
        let (live, durable): (Vec<pb::Event>, Vec<pb::Event>) = r.events.into_iter().partition(|e| self.is_live(&e.topic));
        let mut out = pb::PublishBatchResponse::default();
        if !live.is_empty() {
            let now = radiance_flow_events::hub::now_ms();
            let mut groups: BTreeMap<(String, String), Vec<LiveEvent>> = BTreeMap::new();
            for e in live {
                if e.offset == 0 {
                    return Err(Error::Invalid("a live event needs its own rising offset".into()));
                }
                out.offsets.push(e.offset);
                groups.entry((e.topic.clone(), e.key.clone())).or_default().push(LiveEvent {
                    offset: e.offset,
                    audience: e.audience,
                    kind: e.r#type,
                    payload: LiveHub::normalize_payload(&e.payload),
                    at_ms: now,
                });
            }
            for ((topic, key), events) in groups {
                let n = events.len();
                let taken = self.hub.publish(&topic, &key, events);
                out.taken += i32::try_from(taken).unwrap_or(0);
                let _ = n;
            }
        }
        if !durable.is_empty() {
            let r = self.engine.publish_batch(&p.app, durable).await?;
            out.taken += r.taken;
            out.offsets.extend(r.offsets);
        }
        Ok(out)
    }

    pub async fn events_list_topics(&self, p: &Principal, r: pb::ListTopicsRequest) -> Result<pb::ListTopicsResponse> {
        p.require_monitor()?;
        let mut out = self.engine.list_topics(&r);
        for t in &mut out.topics {
            if self.is_live(&t.name) {
                let (lines, keys) = self.hub.topic_counts(&t.name);
                t.subscribers = i32::try_from(lines).unwrap_or(i32::MAX);
                t.last_offset = keys as u64;
            }
        }
        Ok(out)
    }

    pub async fn events_put_topic(&self, p: &Principal, r: pb::Topic) -> Result<pb::Topic> {
        p.require_admin()?;
        self.engine.put_topic(r, &p.who()).await
    }

    pub async fn events_put_subscription(&self, p: &Principal, r: pb::Subscription) -> Result<pb::Subscription> {
        p.require_admin()?;
        self.engine.put_subscription(&p.app, r, &p.who()).await
    }

    pub async fn events_list_subscriptions(&self, p: &Principal, r: pb::ListSubscriptionsRequest) -> Result<pb::ListSubscriptionsResponse> {
        p.require_monitor()?;
        Ok(self.engine.list_subscriptions(&r))
    }

    pub async fn events_delete_subscription(&self, p: &Principal, r: pb::SubscriptionRef) -> Result<pb::Empty> {
        p.require_admin()?;
        self.engine.delete_subscription(&r.id, &p.who()).await.map(|()| pb::Empty {})
    }

    // ---- Hooks ---------------------------------------------------------------------------------------------------

    pub async fn hooks_put(&self, p: &Principal, r: pb::Hook) -> Result<pb::HookSecret> {
        p.require_admin()?;
        self.engine.put_hook(r, &p.who()).await
    }

    pub async fn hooks_get(&self, p: &Principal, r: pb::HookRef) -> Result<pb::Hook> {
        p.require_monitor()?;
        self.engine.hook(&r.id).await
    }

    pub async fn hooks_list(&self, p: &Principal, r: pb::ListHooksRequest) -> Result<pb::ListHooksResponse> {
        p.require_monitor()?;
        self.engine.list_hooks(r).await
    }

    pub async fn hooks_delete(&self, p: &Principal, r: pb::HookRef) -> Result<pb::Empty> {
        p.require_admin()?;
        self.engine.delete_hook(&r.id, &p.who()).await.map(|()| pb::Empty {})
    }

    pub async fn hooks_rotate_secret(&self, p: &Principal, r: pb::HookRef) -> Result<pb::HookSecret> {
        p.require_admin()?;
        self.engine.rotate_hook_secret(&r.id, &p.who()).await
    }

    pub async fn hooks_deliveries(&self, p: &Principal, r: pb::DeliveriesRequest) -> Result<pb::DeliveriesResponse> {
        p.require_monitor()?;
        self.engine.deliveries(r).await
    }

    pub async fn hooks_put_outbound(&self, p: &Principal, r: pb::OutboundWebhook) -> Result<pb::HookSecret> {
        p.require_admin()?;
        self.engine.put_outbound(r, &p.who()).await
    }

    pub async fn hooks_list_outbound(&self, p: &Principal, _r: pb::ListHooksRequest) -> Result<pb::ListOutboundResponse> {
        p.require_monitor()?;
        Ok(self.engine.list_outbound())
    }

    pub async fn hooks_delete_outbound(&self, p: &Principal, r: pb::HookRef) -> Result<pb::Empty> {
        p.require_admin()?;
        self.engine.delete_outbound(&r.id, &p.who()).await.map(|()| pb::Empty {})
    }

    // ---- Monitor -------------------------------------------------------------------------------------------------

    pub async fn monitor_overview(&self, p: &Principal, _r: pb::Empty) -> Result<pb::OverviewResponse> {
        p.require_monitor()?;
        let mut o = self.engine.overview().await?;
        let s = self.hub.stats();
        o.live_lines = i32::try_from(s.lines).unwrap_or(i32::MAX);
        let (rss, cpu) = crate::proc::self_usage();
        o.rss = rss;
        o.cpu_pct = cpu;
        Ok(o)
    }

    pub async fn monitor_metrics(&self, p: &Principal, r: pb::MetricsRequest) -> Result<pb::MetricsResponse> {
        p.require_monitor()?;
        let now = self.engine.now();
        let to = if r.to > 0 { r.to } else { now };
        let from = if r.from > 0 { r.from } else { to - 3_600_000 };
        if to - from > 8 * 86_400_000 {
            return Err(Error::Invalid("at most 8 days at a time".into()));
        }
        let kind = if r.kind.is_empty() { "queue".to_string() } else { r.kind };
        Ok(pb::MetricsResponse { points: self.engine.metrics_points(&kind, &r.name, from, to).await? })
    }

    pub async fn monitor_queues(&self, p: &Principal, _r: pb::Empty) -> Result<pb::QueuesResponse> {
        p.require_monitor()?;
        Ok(pb::QueuesResponse { queues: self.engine.queue_stats() })
    }

    pub async fn monitor_runners(&self, p: &Principal, r: pb::ListRunnersRequest) -> Result<pb::ListRunnersResponse> {
        p.require_monitor()?;
        Ok(self.engine.list_runners(&r))
    }

    pub async fn monitor_runner(&self, p: &Principal, r: pb::RunnerRef) -> Result<pb::RunnerDetail> {
        p.require_monitor()?;
        self.engine.runner_detail(&r.id).await
    }

    pub async fn monitor_live_lines(&self, p: &Principal, _r: pb::Empty) -> Result<pb::LiveLinesResponse> {
        p.require_monitor()?;
        let s = self.hub.stats();
        let lines = s
            .keys
            .iter()
            .map(|k| pb::LiveLine {
                app: if k.topic == self.live_topic { "posv3".into() } else { String::new() },
                topic: k.topic.clone(),
                key: k.key.clone(),
                lines: i32::try_from(k.lines).unwrap_or(i32::MAX),
                people: i32::try_from(k.audiences).unwrap_or(i32::MAX),
                buffered: i32::try_from(k.buffered).unwrap_or(i32::MAX),
                last_offset: k.last_offset,
                last_at: k.last_at_ms,
            })
            .collect();
        Ok(pb::LiveLinesResponse {
            lines,
            total: i32::try_from(s.lines).unwrap_or(i32::MAX),
            cap: i32::try_from(self.hub.config().max_lines).unwrap_or(i32::MAX),
        })
    }

    pub async fn monitor_alerts(&self, p: &Principal, r: pb::AlertsRequest) -> Result<pb::AlertsResponse> {
        p.require_monitor()?;
        self.engine.alerts(r).await
    }

    // ---- Admin ---------------------------------------------------------------------------------------------------

    /// Queue settings: admin, or an app's `queues:<glob>` scope for its own queues (store-loco sets its caps at boot).
    pub async fn admin_put_queue(&self, p: &Principal, r: pb::QueueSettings) -> Result<pb::QueueSettings> {
        p.require("queues", &r.name)?;
        self.engine.put_queue(r, &p.who()).await
    }

    pub async fn admin_create_registration(&self, p: &Principal, r: pb::CreateRegistrationRequest) -> Result<pb::Registration> {
        p.require_admin()?;
        self.engine.create_registration(r, &self.runner_url, &p.who()).await
    }

    pub async fn admin_put_https_runner(&self, p: &Principal, r: pb::HttpsRunnerRequest) -> Result<pb::RunnerSecret> {
        p.require_admin()?;
        self.engine.put_https_runner(r, &p.who()).await
    }

    pub async fn admin_runner_action(&self, p: &Principal, r: pb::RunnerActionRequest) -> Result<pb::RunnerSecret> {
        p.require_admin()?;
        let action = pb::RunnerActionKind::try_from(r.action).map_err(|_| Error::Invalid("action".into()))?;
        self.engine.runner_action(&r.id, action, &p.who()).await
    }

    pub async fn admin_audit(&self, p: &Principal, r: pb::AuditRequest) -> Result<pb::AuditResponse> {
        p.require_admin()?;
        self.engine.audit_list(r).await
    }

    pub async fn admin_close_alert(&self, p: &Principal, r: pb::AlertRef) -> Result<pb::Empty> {
        p.require_admin()?;
        self.engine.close_alert(&r.id, &p.who()).await.map(|()| pb::Empty {})
    }

    pub async fn admin_reopen_alert(&self, p: &Principal, r: pb::AlertRef) -> Result<pb::Empty> {
        p.require_admin()?;
        self.engine.reopen_alert(&r.id, &p.who()).await.map(|()| pb::Empty {})
    }

    #[allow(dead_code)]
    pub fn parse_id(s: &str) -> Result<Id> {
        Id::parse(s).ok_or_else(|| Error::Invalid("id".into()))
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    fn p(scopes: &[&str]) -> Principal {
        Principal {
            app: "store".into(),
            name: String::new(),
            scopes: scopes.iter().map(|s| (*s).to_string()).collect(),
            runner: None,
            actor: String::new(),
            ip: String::new(),
        }
    }

    fn job(name: &str, queue: &str, target: &str) -> pb::Schedule {
        pb::Schedule {
            name: name.into(),
            target: Some(pb::schedule::Target::Job(pb::JobSpec { name: target.into(), queue: queue.into(), ..Default::default() })),
            ..Default::default()
        }
    }

    #[test]
    fn an_app_schedules_only_its_own_names_and_what_it_may_dispatch() {
        let store = p(&["dispatch:store*", "schedules:store.*", "queues:store*"]);
        assert!(may_schedule(&store, &job("store.mail-sweep", "store-messages", "store.mail.sweep")).is_ok());
        // someone else's schedule name
        assert!(may_schedule(&store, &job("posv3.hourly-sweep", "store", "store.mail.sweep")).is_err());
        // its own name, but a target it may not dispatch (a ribs02 deploy, a POS queue)
        assert!(may_schedule(&store, &job("store.x", "default", "site.deploy")).is_err());
        assert!(may_schedule(&store, &job("store.x", "posv3", "posv3.backup.snapshot")).is_err());
        // a pipeline needs the pipelines scope
        let pipe = pb::Schedule { name: "store.p".into(), target: Some(pb::schedule::Target::Pipeline("radianceph-site".into())), ..Default::default() };
        assert!(may_schedule(&store, &pipe).is_err());
        assert!(may_schedule(&p(&["admin"]), &pipe).is_ok());
        // reading: its own names without monitor; others need monitor
        assert!(may_read_schedule(&store, "store.mail-sweep").is_ok());
        assert!(may_read_schedule(&store, "posv3.hourly-sweep").is_err());
        assert!(may_read_schedule(&p(&["monitor"]), "posv3.hourly-sweep").is_ok());
        // queues
        assert!(store.require("queues", "store-imports").is_ok());
        assert!(store.require("queues", "posv3").is_err());
        // the old tokens keep working as before: posv3's token gets no schedules or queues
        let posv3 = p(&["dispatch:posv3*", "publish:pos.*", "pipelines:posv3-*"]);
        assert!(may_schedule(&posv3, &job("posv3.x", "posv3", "posv3.shop.list")).is_err());
        assert!(posv3.require("queues", "posv3").is_err());
    }
}
