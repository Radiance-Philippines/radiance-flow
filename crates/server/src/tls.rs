//! TLS for the public listener with a certificate that reloads itself when certbot renews it (checked at most once
//! a minute on new handshakes), so a renewal needs no restart.
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

pub struct Reloading {
    cert: PathBuf,
    key: PathBuf,
    state: Mutex<(Arc<CertifiedKey>, SystemTime, Instant)>,
}

impl fmt::Debug for Reloading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Reloading({})", self.cert.display())
    }
}

fn load(cert: &PathBuf, key: &PathBuf) -> Result<(Arc<CertifiedKey>, SystemTime), String> {
    let mtime = std::fs::metadata(cert).and_then(|m| m.modified()).map_err(|e| format!("{}: {e}", cert.display()))?;
    let mut r = std::io::BufReader::new(std::fs::File::open(cert).map_err(|e| format!("{}: {e}", cert.display()))?);
    let chain: Vec<_> = rustls_pemfile::certs(&mut r).collect::<Result<_, _>>().map_err(|e| format!("{}: {e}", cert.display()))?;
    let mut k = std::io::BufReader::new(std::fs::File::open(key).map_err(|e| format!("{}: {e}", key.display()))?);
    let key_der = rustls_pemfile::private_key(&mut k).map_err(|e| format!("{}: {e}", key.display()))?.ok_or("no private key")?;
    let signing = rustls::crypto::ring::sign::any_supported_type(&key_der).map_err(|e| format!("key: {e}"))?;
    Ok((Arc::new(CertifiedKey::new(chain, signing)), mtime))
}

impl Reloading {
    pub fn new(cert: PathBuf, key: PathBuf) -> Result<Arc<Self>, String> {
        let (ck, mtime) = load(&cert, &key)?;
        Ok(Arc::new(Reloading { cert, key, state: Mutex::new((ck, mtime, Instant::now())) }))
    }
}

impl ResolvesServerCert for Reloading {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let mut s = self.state.lock();
        if s.2.elapsed() > Duration::from_secs(60) {
            s.2 = Instant::now();
            let changed = std::fs::metadata(&self.cert).and_then(|m| m.modified()).is_ok_and(|m| m != s.1);
            if changed {
                match load(&self.cert, &self.key) {
                    Ok((ck, mtime)) => {
                        tracing::info!("certificate reloaded");
                        s.0 = ck;
                        s.1 = mtime;
                    }
                    Err(e) => tracing::warn!("certificate reload: {e}"),
                }
            }
        }
        Some(Arc::clone(&s.0))
    }
}

pub fn server_config(cert: PathBuf, key: PathBuf) -> Result<Arc<rustls::ServerConfig>, String> {
    let resolver = Reloading::new(cert, key)?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}
