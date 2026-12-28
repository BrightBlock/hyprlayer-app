use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, RootCertStore};

use crate::env::RuntimeEnvironment;

const CERT_FILE: &str = "SSL_CERT_FILE";
const CERT_DIR: &str = "SSL_CERT_DIR";
const LOAD_LIMIT: Duration = Duration::from_secs(2);
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];

#[derive(Clone)]
pub(crate) struct CertEnv {
    file: Option<PathBuf>,
    dirs: Vec<PathBuf>,
}

impl CertEnv {
    pub(crate) fn from_env(env: &RuntimeEnvironment) -> Self {
        let file = env
            .var(CERT_FILE)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let dirs = env
            .var(CERT_DIR)
            .map(|dirs| {
                std::env::split_paths(dirs)
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Self { file, dirs }
    }
}

pub(crate) struct LoadedTls {
    pub(crate) config: ClientConfig,
    pub(crate) unusable_file: Option<String>,
}

type Loaded = (Vec<CertificateDer<'static>>, Option<String>);

enum CertPart {
    File(Result<Vec<CertificateDer<'static>>, String>),
    Extra(String, Vec<CertificateDer<'static>>),
}

pub(crate) fn load(env: CertEnv) -> LoadedTls {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let (extra_roots, unusable_file) = load_certs_with_timeout(env);
    let mut config = build_client_config(provider, extra_roots);
    // WHY: reqwest's `use_preconfigured_tls` skips ALPN setup, and hyprlayer-core enables HTTP/1.1 only.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    LoadedTls {
        config,
        unusable_file,
    }
}

fn load_certs_with_timeout(env: CertEnv) -> Loaded {
    let mut unusable_file = env
        .file
        .as_deref()
        .map(|path| unusable(path, "reading it took too long"));
    let (send, recv) = mpsc::channel();
    let mut spawned = false;

    // WHY: read SSL_CERT_FILE, each SSL_CERT_DIR entry, and (on Linux) each system bundle/dir on
    // separate threads so one stalled folder never drops or blames certificates already loaded.
    if let Some(path) = env.file {
        spawned = true;
        let send = send.clone();
        std::thread::spawn(move || {
            let res = read_cert_file(&path).map_err(|e| unusable(&path, &e));
            let _ = send.send(CertPart::File(res));
        });
    }
    let mut pending_extra: Vec<String> = Vec::new();
    for dir in env.dirs {
        spawned = true;
        let label = dir.display().to_string();
        pending_extra.push(label.clone());
        let send = send.clone();
        std::thread::spawn(move || {
            let found = rustls_native_certs::load_certs_from_paths(None, Some(&dir)).certs;
            let _ = send.send(CertPart::Extra(label, filter_authorities(found)));
        });
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let linux_sources = spawn_linux_system_sources(&send);
        spawned |= !linux_sources.is_empty();
        pending_extra.extend(linux_sources);
    }
    drop(send);

    if !spawned {
        return (Vec::new(), None);
    }

    let mut certs = Vec::new();
    let deadline = Instant::now() + LOAD_LIMIT;
    while let Ok(part) = recv.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        match part {
            CertPart::File(Ok(found)) => {
                certs.extend(found);
                unusable_file = None;
            }
            CertPart::File(Err(why)) => {
                unusable_file = Some(why);
            }
            CertPart::Extra(label, found) => {
                if let Some(pos) = pending_extra.iter().position(|p| p == &label) {
                    pending_extra.swap_remove(pos);
                }
                certs.extend(found);
            }
        }
    }
    for source in pending_extra {
        tracing::warn!(
            "timed out after {}s reading certificate store {source}; continuing with certificates already loaded",
            LOAD_LIMIT.as_secs()
        );
    }
    certs.sort_unstable_by(|a, b| a.as_ref().cmp(b.as_ref()));
    certs.dedup();
    (certs, unusable_file)
}

#[cfg(any(target_os = "macos", windows))]
fn build_client_config(
    provider: Arc<rustls::crypto::CryptoProvider>,
    extra_roots: Vec<CertificateDer<'static>>,
) -> ClientConfig {
    let verifier = Arc::new(HybridVerifier::new(provider.clone(), extra_roots));
    ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
        .expect("ring supports TLS 1.2 and 1.3")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn build_client_config(
    provider: Arc<rustls::crypto::CryptoProvider>,
    extra_roots: Vec<CertificateDer<'static>>,
) -> ClientConfig {
    let mut roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    roots.add_parsable_certificates(extra_roots);
    let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .expect("webpki verifier with built-in roots");
    ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
        .expect("ring supports TLS 1.2 and 1.3")
        .with_webpki_verifier(verifier)
        .with_no_client_auth()
}

#[cfg(any(target_os = "macos", windows))]
#[derive(Debug)]
struct HybridVerifier {
    platform: Option<Arc<rustls_platform_verifier::Verifier>>,
    fallback: Arc<WebPkiServerVerifier>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

#[cfg(any(target_os = "macos", windows))]
impl HybridVerifier {
    fn new(
        provider: Arc<rustls::crypto::CryptoProvider>,
        extra_roots: Vec<CertificateDer<'static>>,
    ) -> Self {
        let platform = match if extra_roots.is_empty() {
            rustls_platform_verifier::Verifier::new(provider.clone())
        } else {
            rustls_platform_verifier::Verifier::new_with_extra_roots(
                extra_roots.clone(),
                provider.clone(),
            )
        } {
            Ok(verifier) => Some(Arc::new(verifier)),
            Err(err) => {
                tracing::warn!(
                    "could not initialize platform TLS verifier ({err}); falling back to built-in roots"
                );
                None
            }
        };
        let mut roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        if platform.is_none() {
            roots.add_parsable_certificates(extra_roots);
        }
        let fallback =
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .expect("webpki verifier with built-in roots");
        Self {
            platform,
            fallback,
            provider,
        }
    }
}

#[cfg(any(target_os = "macos", windows))]
impl rustls::client::danger::ServerCertVerifier for HybridVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let Some(platform) = &self.platform else {
            return self.fallback.verify_server_cert(
                end_entity,
                intermediates,
                server_name,
                ocsp_response,
                now,
            );
        };
        match run_platform_verify(|| {
            platform.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        }) {
            Ok(verified) => Ok(verified),
            // WHY: only fall back to built-in webpki roots when the platform store lacked the issuer,
            // never overriding explicit OS distrust, revocation, expiry, or hostname failures.
            Err(
                platform_err @ rustls::Error::InvalidCertificate(
                    rustls::CertificateError::UnknownIssuer,
                ),
            ) => self
                .fallback
                .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
                .map_err(|_| platform_err),
            Err(platform_err) => Err(platform_err),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(any(target_os = "macos", windows))]
// WHY: macOS SecTrust and Windows CryptoAPI can block for seconds on AIA/OCSP/CRL lookups;
// block_in_place hands off the Tokio worker core and I/O driver so other clients do not stall,
// while falling back to a direct call when not on a multi-thread Tokio runtime.
fn run_platform_verify<T>(f: impl FnOnce() -> T) -> T {
    let on_multi_thread = tokio::runtime::Handle::try_current()
        .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
    if on_multi_thread {
        tokio::task::block_in_place(f)
    } else {
        f()
    }
}

fn unusable(path: &Path, why: &str) -> String {
    format!(
        "{CERT_FILE} is set to {}, but it can't be used: {why}",
        path.display()
    )
}

fn read_cert_file(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    // WHY: reading a directory, FIFO, or character device can block forever.
    if !std::fs::metadata(path)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("it is not a file".into());
    }
    std::fs::File::open(path).map_err(|e| e.to_string())?;
    let certs = rustls_native_certs::load_certs_from_paths(Some(path), None).certs;
    let parsed: Vec<CertificateDer<'static>> = certs
        .into_iter()
        .filter(|cert| RootCertStore::empty().add(cert.clone()).is_ok())
        .collect();
    if parsed.is_empty() {
        return Err("it holds no certificate in PEM format".into());
    }
    let authorities: Vec<CertificateDer<'static>> = parsed
        .into_iter()
        .filter(|cert| is_certificate_authority(cert.as_ref()))
        .collect();
    if authorities.is_empty() {
        return Err("it holds no certificate marked as a certificate authority (CA)".into());
    }
    Ok(authorities)
}

fn filter_authorities(certs: Vec<CertificateDer<'static>>) -> Vec<CertificateDer<'static>> {
    certs
        .into_iter()
        .filter(|cert| {
            RootCertStore::empty().add(cert.clone()).is_ok()
                && is_certificate_authority(cert.as_ref())
        })
        .collect()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn spawn_linux_system_sources(send: &mpsc::Sender<CertPart>) -> Vec<String> {
    const BUNDLES: &[&str] = &[
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/ca-bundle.pem",
        "/etc/ssl/cert.pem",
    ];
    let mut sources = Vec::new();
    for bundle in BUNDLES.iter().map(Path::new).filter(|p| p.is_file()) {
        let label = bundle.display().to_string();
        sources.push(label.clone());
        let send = send.clone();
        std::thread::spawn(move || {
            let found = rustls_native_certs::load_certs_from_paths(Some(bundle), None).certs;
            let _ = send.send(CertPart::Extra(label, filter_authorities(found)));
        });
    }
    for dir in openssl_probe::candidate_cert_dirs() {
        let label = dir.display().to_string();
        sources.push(label.clone());
        let send = send.clone();
        std::thread::spawn(move || {
            let found = rustls_native_certs::load_certs_from_paths(None, Some(dir)).certs;
            let _ = send.send(CertPart::Extra(label, filter_authorities(found)));
        });
    }
    sources
}

fn is_certificate_authority(der: &[u8]) -> bool {
    let Some((0x30, cert_body, rest)) = read_tlv(der) else {
        return false;
    };
    if !rest.is_empty() {
        return false;
    }
    let Some((0x30, mut tbs, _)) = read_tlv(cert_body) else {
        return false;
    };
    let Some((0xa0, ver_inner, after_ver)) = read_tlv(tbs) else {
        return false;
    };
    let Some((0x02, [2], ver_rest)) = read_tlv(ver_inner) else {
        return false;
    };
    if !ver_rest.is_empty() {
        return false;
    }
    tbs = after_ver;
    for expected_tag in [0x02u8, 0x30, 0x30, 0x30, 0x30, 0x30] {
        let Some((tag, _, next)) = read_tlv(tbs) else {
            return false;
        };
        if tag != expected_tag {
            return false;
        }
        tbs = next;
    }
    while let Some((tag, val, next)) = read_tlv(tbs) {
        tbs = next;
        if tag == 0xa3 {
            return extensions_mark_ca(val);
        }
    }
    false
}

fn extensions_mark_ca(explicit_val: &[u8]) -> bool {
    let Some((0x30, mut seq, rest)) = read_tlv(explicit_val) else {
        return false;
    };
    if !rest.is_empty() {
        return false;
    }
    while let Some((0x30, ext, next)) = read_tlv(seq) {
        seq = next;
        let Some((0x06, oid, mut after_oid)) = read_tlv(ext) else {
            return false;
        };
        if oid != OID_BASIC_CONSTRAINTS {
            continue;
        }
        if let Some((0x01, _, next_field)) = read_tlv(after_oid) {
            after_oid = next_field;
        }
        let Some((0x04, octets, _)) = read_tlv(after_oid) else {
            return false;
        };
        let Some((0x30, bc_seq, _)) = read_tlv(octets) else {
            return false;
        };
        return matches!(read_tlv(bc_seq), Some((0x01, [flag], _)) if *flag != 0);
    }
    false
}

fn read_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first_len, rest) = rest.split_first()?;
    let (len, rest) = if first_len < 0x80 {
        (first_len as usize, rest)
    } else {
        let count = (first_len & 0x7f) as usize;
        if count == 0 || count > 4 || rest.len() < count {
            return None;
        }
        let (len_bytes, rest) = rest.split_at(count);
        let len = len_bytes
            .iter()
            .fold(0usize, |acc, &b| (acc << 8) | (b as usize));
        (len, rest)
    };
    if rest.len() < len {
        return None;
    }
    let (value, trailing) = rest.split_at(len);
    Some((tag, value, trailing))
}
