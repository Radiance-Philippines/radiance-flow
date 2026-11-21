//! Connect unary over HTTPS (`POST /radiance.flow.v1.<Service>/<Method>`, proto3 JSON or binary): the same contract
//! as gRPC, for PHP on Hostinger (POS v3 and the admin), which needs neither a protobuf library nor Composer with
//! JSON. tonic does not serve Connect, so this is a thin axum handler per method over `Api`.
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use radiance_flow_core::{Error, pb};

use crate::api::Api;
use crate::auth::{Auth, Principal};

/// The one place a request path becomes a Connect method name (`Secrets/GetSecretValue`): leading slashes and every
/// repeated `radiance.flow.v1.` prefix are dropped. The router's dispatch (`call`) and the listener guards
/// (`serve::is_secret_read`) both use it, so a guard sees exactly the method the handler would run.
pub fn method_name(path: &str) -> &str {
    path.trim_start_matches('/').trim_start_matches("radiance.flow.v1.")
}

pub const MAX_BODY: usize = 4 * 1024 * 1024;

pub struct ConnectError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl From<Error> for ConnectError {
    fn from(e: Error) -> Self {
        let (status, code, message) = match e {
            Error::NotFound(m) => (StatusCode::NOT_FOUND, "not_found", m),
            Error::Invalid(m) => (StatusCode::BAD_REQUEST, "invalid_argument", m),
            Error::Precondition(m) => (StatusCode::BAD_REQUEST, "failed_precondition", m),
            Error::Denied(m) if crate::auth::is_unauthenticated(&m) => (StatusCode::UNAUTHORIZED, "unauthenticated", m),
            Error::Denied(m) => (StatusCode::FORBIDDEN, "permission_denied", m),
            Error::AlreadyExists(m) => (StatusCode::CONFLICT, "already_exists", m),
            Error::Unavailable(m) if m.starts_with("rate") => (StatusCode::TOO_MANY_REQUESTS, "resource_exhausted", m),
            Error::Unavailable(m) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable", m),
            Error::Store(m) | Error::Internal(m) => {
                tracing::error!("internal: {m}");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal", "internal error".to_string())
            }
        };
        ConnectError { status, code, message }
    }
}

impl IntoResponse for ConnectError {
    fn into_response(self) -> Response {
        let body = serde_json::json!({"code": self.code, "message": self.message}).to_string();
        (self.status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
    }
}

fn bad(code: &'static str, status: StatusCode, m: impl Into<String>) -> ConnectError {
    ConnectError { status, code, message: m.into() }
}

fn decode<T: prost::Message + Default + serde::de::DeserializeOwned>(body: &[u8], json: bool) -> Result<T, ConnectError> {
    if json {
        if body.is_empty() {
            return Ok(T::default());
        }
        serde_json::from_slice(body).map_err(|e| bad("invalid_argument", StatusCode::BAD_REQUEST, format!("JSON: {e}")))
    } else {
        T::decode(body).map_err(|e| bad("invalid_argument", StatusCode::BAD_REQUEST, format!("protobuf: {e}")))
    }
}

fn encode<T: prost::Message + serde::Serialize>(v: &T, json: bool) -> Result<Response, ConnectError> {
    if json {
        let b = serde_json::to_vec(v).map_err(|e| bad("internal", StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        Ok(([(header::CONTENT_TYPE, "application/json")], b).into_response())
    } else {
        Ok(([(header::CONTENT_TYPE, "application/proto")], v.encode_to_vec()).into_response())
    }
}

macro_rules! table {
    ($api:ident, $p:ident, $path:expr, $body:ident, $json:ident; $($name:literal => $f:ident($req:ty);)*) => {
        match $path {
            $($name => {
                let req: $req = decode(&$body, $json)?;
                let resp = $api.$f(&$p, req).await.map_err(ConnectError::from)?;
                encode(&resp, $json)
            })*
            _ => Err(bad("unimplemented", StatusCode::NOT_FOUND, format!("no method {}", $path))),
        }
    };
}

pub async fn handle(api: Arc<Api>, auth: Arc<Auth>, path: String, headers: HeaderMap, peer: Option<SocketAddr>, body: Bytes) -> Response {
    match handle_inner(&api, &auth, &path, &headers, peer, &body).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn handle_inner(
    api: &Arc<Api>,
    auth: &Arc<Auth>,
    path: &str,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    body: &Bytes,
) -> Result<Response, ConnectError> {
    let method = method_name(path);
    let ip = peer.map_or_else(|| "local".to_string(), |c| c.ip().to_string());
    let p: Principal = if method == "Work/Register" {
        Principal { app: String::new(), name: String::new(), scopes: Vec::new(), runner: None, actor: String::new(), ip }
    } else {
        let bearer = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
        let actor = headers.get("x-flow-actor").and_then(|v| v.to_str().ok());
        auth.check(bearer, actor, &ip).map_err(ConnectError::from)?
    };
    call(api, path, headers, p, body).await
}

/// A Connect call for a caller already known (the web app's session).
pub async fn handle_as(api: Arc<Api>, path: String, headers: HeaderMap, p: Principal, body: Bytes) -> Response {
    match call(&api, &path, &headers, p, &body).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn call(api: &Arc<Api>, path: &str, headers: &HeaderMap, p: Principal, body: &Bytes) -> Result<Response, ConnectError> {
    let ct = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("application/json");
    let json = !ct.starts_with("application/proto");
    if body.len() > MAX_BODY {
        return Err(bad("resource_exhausted", StatusCode::PAYLOAD_TOO_LARGE, "body over 4 MB"));
    }
    let method = method_name(path);
    let body = body.as_ref();
    let api = api.as_ref();
    table!(api, p, method, body, json;
        "Jobs/Dispatch" => jobs_dispatch(pb::DispatchRequest);
        "Jobs/CreateBatch" => jobs_create_batch(pb::CreateBatchRequest);
        "Jobs/Get" => jobs_get(pb::JobRef);
        "Jobs/List" => jobs_list(pb::ListJobsRequest);
        "Jobs/Retry" => jobs_retry(pb::JobRef);
        "Jobs/Cancel" => jobs_cancel(pb::JobRef);
        "Jobs/Delete" => jobs_delete(pb::JobRef);
        "Jobs/GetBatch" => jobs_get_batch(pb::BatchRef);
        "Jobs/ListBatches" => jobs_list_batches(pb::ListBatchesRequest);
        "Work/Lease" => work_lease(pb::LeaseRequest);
        "Work/Heartbeat" => work_heartbeat(pb::HeartbeatRequest);
        "Work/Log" => work_log(pb::LogRequest);
        "Work/Checkpoint" => work_checkpoint(pb::CheckpointRequest);
        "Work/Complete" => work_complete(pb::CompleteRequest);
        "Work/Register" => work_register(pb::RegisterRequest);
        "Pipelines/Put" => pipelines_put(pb::PutPipelineRequest);
        "Pipelines/Validate" => pipelines_validate(pb::ValidateRequest);
        "Pipelines/Get" => pipelines_get(pb::PipelineRef);
        "Pipelines/List" => pipelines_list(pb::ListPipelinesRequest);
        "Pipelines/Delete" => pipelines_delete(pb::PipelineRef);
        "Pipelines/Run" => pipelines_run(pb::RunPipelineRequest);
        "Pipelines/GetRun" => pipelines_get_run(pb::RunRef);
        "Pipelines/ListRuns" => pipelines_list_runs(pb::ListRunsRequest);
        "Pipelines/Approve" => pipelines_approve(pb::ApproveRequest);
        "Pipelines/RerunFailed" => pipelines_rerun_failed(pb::RunRef);
        "Pipelines/Cancel" => pipelines_cancel(pb::RunRef);
        "Schedules/Put" => schedules_put(pb::Schedule);
        "Schedules/Get" => schedules_get(pb::ScheduleRef);
        "Schedules/List" => schedules_list(pb::ListSchedulesRequest);
        "Schedules/Delete" => schedules_delete(pb::ScheduleRef);
        "Schedules/SetEnabled" => schedules_set_enabled(pb::SetEnabledRequest);
        "Schedules/RunNow" => schedules_run_now(pb::ScheduleRef);
        "Schedules/History" => schedules_history(pb::HistoryRequest);
        "Events/Publish" => events_publish(pb::PublishRequest);
        "Events/PublishBatch" => events_publish_batch(pb::PublishBatchRequest);
        "Events/ListTopics" => events_list_topics(pb::ListTopicsRequest);
        "Events/PutTopic" => events_put_topic(pb::Topic);
        "Events/PutSubscription" => events_put_subscription(pb::Subscription);
        "Events/ListSubscriptions" => events_list_subscriptions(pb::ListSubscriptionsRequest);
        "Events/DeleteSubscription" => events_delete_subscription(pb::SubscriptionRef);
        "Hooks/Put" => hooks_put(pb::Hook);
        "Hooks/Get" => hooks_get(pb::HookRef);
        "Hooks/List" => hooks_list(pb::ListHooksRequest);
        "Hooks/Delete" => hooks_delete(pb::HookRef);
        "Hooks/RotateSecret" => hooks_rotate_secret(pb::HookRef);
        "Hooks/Deliveries" => hooks_deliveries(pb::DeliveriesRequest);
        "Hooks/PutOutbound" => hooks_put_outbound(pb::OutboundWebhook);
        "Hooks/ListOutbound" => hooks_list_outbound(pb::ListHooksRequest);
        "Hooks/DeleteOutbound" => hooks_delete_outbound(pb::HookRef);
        "Monitor/Overview" => monitor_overview(pb::Empty);
        "Monitor/Metrics" => monitor_metrics(pb::MetricsRequest);
        "Monitor/Queues" => monitor_queues(pb::Empty);
        "Monitor/Runners" => monitor_runners(pb::ListRunnersRequest);
        "Monitor/Runner" => monitor_runner(pb::RunnerRef);
        "Monitor/LiveLines" => monitor_live_lines(pb::Empty);
        "Monitor/Alerts" => monitor_alerts(pb::AlertsRequest);
        "Secrets/ListSecrets" => secrets_list_secrets(pb::ListSecretsRequest);
        "Secrets/PutSecret" => secrets_put_secret(pb::PutSecretRequest);
        "Secrets/DeleteSecret" => secrets_delete_secret(pb::SecretRef);
        "Secrets/ListVariables" => secrets_list_variables(pb::ListVariablesRequest);
        "Secrets/PutVariable" => secrets_put_variable(pb::PutVariableRequest);
        "Secrets/DeleteVariable" => secrets_delete_variable(pb::VariableRef);
        "Secrets/ListScopes" => secrets_list_scopes(pb::ListScopesRequest);
        "Secrets/ListGroups" => secrets_list_groups(pb::ListGroupsRequest);
        "Secrets/PutGroup" => secrets_put_group(pb::PutGroupRequest);
        "Secrets/DeleteGroup" => secrets_delete_group(pb::GroupRef);
        "Secrets/GetSecretValue" => secrets_get_secret_value(pb::GetSecretValueRequest);
        "Secrets/ListSecretNames" => secrets_list_secret_names(pb::ListSecretNamesRequest);
        "Admin/PutQueue" => admin_put_queue(pb::QueueSettings);
        "Admin/CreateRegistration" => admin_create_registration(pb::CreateRegistrationRequest);
        "Admin/PutHttpsRunner" => admin_put_https_runner(pb::HttpsRunnerRequest);
        "Admin/RunnerAction" => admin_runner_action(pb::RunnerActionRequest);
        "Admin/Audit" => admin_audit(pb::AuditRequest);
        "Admin/CloseAlert" => admin_close_alert(pb::AlertRef);
        "Admin/ReopenAlert" => admin_reopen_alert(pb::AlertRef);
        "Github/GetApp" => github_get_app(pb::Empty);
        "Github/ListRepos" => github_list_repos(pb::ListReposRequest);
        "Github/GetRepo" => github_get_repo(pb::RepoRef);
        "Github/Refresh" => github_refresh(pb::Empty);
        "Quality/GetRepo" => quality_get_repo(pb::QualityRepoRequest);
        "Quality/ListFindings" => quality_list_findings(pb::ListFindingsRequest);
        "Quality/ListCoverage" => quality_list_coverage(pb::ListCoverageRequest);
        "Quality/GetPull" => quality_get_pull(pb::QualityPullRequest);
        "Quality/PutSettings" => quality_put_settings(pb::QualitySettings);
    )
}

/// A body we refuse before reading it all.
pub fn too_large() -> Response {
    (StatusCode::PAYLOAD_TOO_LARGE, Body::empty()).into_response()
}

/// Percent-decoding for the path of `GET /v1/secrets/<path>` (a pipeline name may hold a space).
pub fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `GET /v1/secrets/<path>` is `Secrets/GetSecretValue`, and `GET /v1/secrets/<prefix>/` (a trailing slash) is
/// `Secrets/ListSecretNames` (radiance-flow#41): the same rules, the answer as plain JSON with snake_case keys
/// (`path`, `value`, `version`, `updated_at`). The public listener never gets here (serve::public_guard answers 404).
pub async fn secret_rest(api: Arc<Api>, auth: Arc<Auth>, uri_path: &str, headers: HeaderMap, peer: Option<SocketAddr>) -> Response {
    let run = async {
        let rest = uri_path
            .strip_prefix("/v1/secrets/")
            .and_then(percent_decode)
            .ok_or_else(|| bad("invalid_argument", StatusCode::BAD_REQUEST, "malformed path"))?;
        let ip = peer.map_or_else(|| "local".to_string(), |c| c.ip().to_string());
        let bearer = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
        let p = auth.check(bearer, None, &ip).map_err(ConnectError::from)?;
        let body = if rest.ends_with('/') {
            let r = api.secrets_list_secret_names(&p, pb::ListSecretNamesRequest { prefix: rest }).await.map_err(ConnectError::from)?;
            serde_json::json!({"prefix": r.prefix, "names": r.names, "paths": r.paths})
        } else {
            let r = api.secrets_get_secret_value(&p, pb::GetSecretValueRequest { path: rest }).await.map_err(ConnectError::from)?;
            serde_json::json!({"path": r.path, "value": r.value, "version": r.version, "updated_at": r.updated_at})
        };
        Ok::<_, ConnectError>(body)
    };
    match run.await {
        Ok(b) => ([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], b.to_string()).into_response(),
        Err(e) => e.into_response(),
    }
}
