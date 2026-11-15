use std::path::PathBuf;
use std::time::Duration;

use hyper_util::rt::TokioIo;
use radiance_flow_proto::v1::{
    DispatchRequest, Event, Job, JobSpec, PublishRequest, admin_client::AdminClient, events_client::EventsClient,
    hooks_client::HooksClient, jobs_client::JobsClient, monitor_client::MonitorClient,
    pipelines_client::PipelinesClient, schedules_client::SchedulesClient, work_client::WorkClient,
};
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::Interceptor;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Request, Status};

use crate::{Error, Result};

/// A channel with the bearer token added to every call.
pub type Intercepted = InterceptedService<Channel, Auth>;

/// Adds `authorization: Bearer <token>` to every request.
#[derive(Clone, Default)]
pub struct Auth {
    header: Option<MetadataValue<Ascii>>,
}

impl Auth {
    fn new(token: Option<&str>) -> Result<Self> {
        let header = match token.map(str::trim).filter(|t| !t.is_empty()) {
            None => None,
            Some(t) => {
                let mut v = MetadataValue::try_from(format!("Bearer {t}")).map_err(|_| Error::InvalidToken)?;
                v.set_sensitive(true);
                Some(v)
            }
        };
        Ok(Self { header })
    }
}

impl Interceptor for Auth {
    fn call(&mut self, mut req: Request<()>) -> Result<Request<()>, Status> {
        if let Some(h) = &self.header {
            req.metadata_mut().insert("authorization", h.clone());
        }
        Ok(req)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Target {
    Http(String),
    Unix(PathBuf),
}

fn parse_url(url: &str) -> Result<Target> {
    let bad = || Error::InvalidUrl(url.to_string());
    if let Some(rest) = url.strip_prefix("unix://") {
        if !rest.starts_with('/') || rest.len() < 2 {
            return Err(bad());
        }
        return Ok(Target::Unix(PathBuf::from(rest)));
    }
    match url.split_once("://") {
        Some(("http" | "https", rest)) if !rest.trim_matches('/').is_empty() => {
            Ok(Target::Http(url.trim_end_matches('/').to_string()))
        }
        _ => Err(bad()),
    }
}

fn tune(e: Endpoint) -> Endpoint {
    e.connect_timeout(Duration::from_secs(10))
        .tcp_nodelay(true)
        .http2_keep_alive_interval(Duration::from_secs(30))
        .keep_alive_timeout(Duration::from_secs(10))
        .keep_alive_while_idle(true)
}

type UnixIo = TokioIo<tokio::net::UnixStream>;

fn unix_connector(
    path: PathBuf,
) -> impl tower::Service<
    Uri,
    Response = UnixIo,
    Error = std::io::Error,
    Future = impl Future<Output = std::io::Result<UnixIo>> + Send,
> + Send
+ 'static {
    tower::service_fn(move |_: Uri| {
        let path = path.clone();
        async move { Ok::<_, std::io::Error>(TokioIo::new(tokio::net::UnixStream::connect(path).await?)) }
    })
}

fn http_endpoint(url: &str) -> Result<Endpoint> {
    let ep = tune(Endpoint::from_shared(url.to_string()).map_err(|_| Error::InvalidUrl(url.to_string()))?);
    if url.starts_with("https://") {
        #[cfg(feature = "tls")]
        return Ok(ep.tls_config(tonic::transport::ClientTlsConfig::new().with_enabled_roots())?);
        #[cfg(not(feature = "tls"))]
        return Err(Error::TlsDisabled);
    }
    Ok(ep)
}

fn unix_endpoint() -> Result<Endpoint> {
    Ok(tune(Endpoint::try_from("http://flow.local")?))
}

/// One connection to Flow. Cheap to clone; every accessor hands out a fresh generated client on the same channel.
#[derive(Clone)]
pub struct Client {
    channel: Channel,
    auth: Auth,
}

impl Client {
    /// Connects now (fails if Flow is unreachable). `http://host:port` is plain HTTP/2, `https://…` is TLS,
    /// `unix:///run/radiance-flow/grpc.sock` is a unix socket.
    pub async fn connect(url: &str, token: Option<String>) -> Result<Self> {
        let auth = Auth::new(token.as_deref())?;
        let channel = match parse_url(url)? {
            Target::Unix(path) => unix_endpoint()?.connect_with_connector(unix_connector(path)).await?,
            Target::Http(u) => http_endpoint(&u)?.connect().await?,
        };
        Ok(Self { channel, auth })
    }

    /// Like [`Client::connect`] but connects on first use and reconnects by itself: for runners that must outlive a
    /// restart of Flow.
    #[allow(clippy::needless_pass_by_value)] // the same signature as `connect`
    pub fn connect_lazy(url: &str, token: Option<String>) -> Result<Self> {
        let auth = Auth::new(token.as_deref())?;
        let channel = match parse_url(url)? {
            Target::Unix(path) => unix_endpoint()?.connect_with_connector_lazy(unix_connector(path)),
            Target::Http(u) => http_endpoint(&u)?.connect_lazy(),
        };
        Ok(Self { channel, auth })
    }

    fn svc(&self) -> Intercepted {
        InterceptedService::new(self.channel.clone(), self.auth.clone())
    }

    pub fn jobs(&self) -> JobsClient<Intercepted> {
        JobsClient::new(self.svc())
    }
    pub fn work(&self) -> WorkClient<Intercepted> {
        WorkClient::new(self.svc())
    }
    pub fn events(&self) -> EventsClient<Intercepted> {
        EventsClient::new(self.svc())
    }
    pub fn pipelines(&self) -> PipelinesClient<Intercepted> {
        PipelinesClient::new(self.svc())
    }
    pub fn schedules(&self) -> SchedulesClient<Intercepted> {
        SchedulesClient::new(self.svc())
    }
    pub fn hooks(&self) -> HooksClient<Intercepted> {
        HooksClient::new(self.svc())
    }
    pub fn monitor(&self) -> MonitorClient<Intercepted> {
        MonitorClient::new(self.svc())
    }
    pub fn admin(&self) -> AdminClient<Intercepted> {
        AdminClient::new(self.svc())
    }

    /// Queues a job. Answered after Flow has it on disk.
    pub async fn dispatch(&self, spec: JobSpec) -> Result<Job> {
        self.dispatch_with_id(spec, "").await
    }

    /// Like [`Client::dispatch`] with a `request_id`, so a repeat after a timeout returns the first job.
    pub async fn dispatch_with_id(&self, spec: JobSpec, request_id: &str) -> Result<Job> {
        let resp = self
            .jobs()
            .dispatch(DispatchRequest { spec: Some(spec), request_id: request_id.to_string() })
            .await?
            .into_inner();
        resp.job.ok_or_else(|| Error::Status(Status::internal("Dispatch answered without a job")))
    }

    /// Publishes one event (`payload` is usually JSON) and returns its offset.
    pub async fn publish(&self, topic: &str, key: &str, event_type: &str, payload: impl Into<Vec<u8>>) -> Result<u64> {
        let event = Event {
            topic: topic.to_string(),
            key: key.to_string(),
            r#type: event_type.to_string(),
            payload: payload.into(),
            content_type: "application/json".to_string(),
            ..Default::default()
        };
        let resp = self.events().publish(PublishRequest { event: Some(event) }).await?.into_inner();
        Ok(resp.offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse_url("http://100.115.18.3:50052").unwrap(), Target::Http("http://100.115.18.3:50052".into()));
        assert_eq!(parse_url("https://flow.radianceph.com/").unwrap(), Target::Http("https://flow.radianceph.com".into()));
        assert_eq!(
            parse_url("unix:///run/radiance-flow/grpc.sock").unwrap(),
            Target::Unix(PathBuf::from("/run/radiance-flow/grpc.sock"))
        );
        for bad in ["", "ftp://x", "unix://relative", "unix:///", "http://", "host:1"] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn interceptor_adds_bearer() {
        let mut a = Auth::new(Some(" abc ")).unwrap();
        let r = a.call(Request::new(())).unwrap();
        assert_eq!(r.metadata().get("authorization").unwrap().as_bytes(), b"Bearer abc");
        let mut none = Auth::new(None).unwrap();
        assert!(none.call(Request::new(())).unwrap().metadata().get("authorization").is_none());
    }

    #[test]
    fn bad_token_refused() {
        assert!(matches!(Auth::new(Some("a\nb")), Err(Error::InvalidToken)));
    }
}
