use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use crate::error::Result;
use crate::hyprcli::{HyprCli, StorageInfo};
use crate::process::binaries::BinaryResolver;
use crate::runtime::script_registry::RunPhase;
use crate::scripts::ScriptKind;
use crate::store::Workstream;

/// Wraps the hyprlayer CLI's `storage info` probe (which forces its
/// load→migrate→save path) behind a seam so config-migration tests can inject
/// CLI absence or failure without a real binary.
pub trait ConfigCli: Send + Sync {
    fn storage_info<'a>(
        &'a self,
        repo_path: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<StorageInfo>> + Send + 'a>>;
}

pub struct CliConfigCli {
    binaries: Arc<BinaryResolver>,
}

impl CliConfigCli {
    pub fn new(binaries: Arc<BinaryResolver>) -> Self {
        Self { binaries }
    }
}

impl ConfigCli for CliConfigCli {
    fn storage_info<'a>(
        &'a self,
        repo_path: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<StorageInfo>> + Send + 'a>> {
        Box::pin(async move { HyprCli::new(&self.binaries).storage_info(repo_path).await })
    }
}

pub struct ProviderHttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub timeout: Option<std::time::Duration>,
    pub max_bytes: Option<usize>,
}

impl ProviderHttpRequest {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            headers: Vec::new(),
            timeout: None,
            max_bytes: None,
        }
    }

    pub fn header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((key.into(), value.into()));
        self
    }

    pub fn timeout(mut self, timeout: std::time::Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Refuse a body larger than `max`, so a caller reading an endpoint it does
    /// not control cannot be made to buffer an unbounded response.
    pub fn max_bytes(mut self, max: usize) -> Self {
        self.max_bytes = Some(max);
        self
    }
}

pub struct ProviderHttpResponse {
    pub status: u16,
    pub body: String,
}

pub struct ProviderHttpBytes {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub struct ProviderHttpError(pub String);

impl std::fmt::Display for ProviderHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProviderHttpError {}

/// A GET and form-POST network seam: every network call core makes is one of
/// these, so this stays narrow rather than wrapping the whole of `reqwest`.
pub trait ProviderHttp: Send + Sync {
    fn get<'a>(
        &'a self,
        request: ProviderHttpRequest,
    ) -> Pin<
        Box<
            dyn Future<Output = std::result::Result<ProviderHttpResponse, ProviderHttpError>>
                + Send
                + 'a,
        >,
    >;

    /// The same GET for a body that is not text, such as an avatar's image bytes.
    fn get_bytes<'a>(
        &'a self,
        request: ProviderHttpRequest,
    ) -> Pin<
        Box<
            dyn Future<Output = std::result::Result<ProviderHttpBytes, ProviderHttpError>>
                + Send
                + 'a,
        >,
    >;

    /// `application/x-www-form-urlencoded`; the form may carry secrets, so it is never logged.
    fn post_form<'a>(
        &'a self,
        request: ProviderHttpRequest,
        form: Vec<(String, String)>,
    ) -> Pin<
        Box<
            dyn Future<Output = std::result::Result<ProviderHttpResponse, ProviderHttpError>>
                + Send
                + 'a,
        >,
    >;
}

struct HttpClient {
    client: reqwest::Client,
    unusable_cert_file: Option<String>,
}

pub struct ReqwestProviderHttp {
    timeout: std::time::Duration,
    cert_env: crate::tls::CertEnv,
    client: tokio::sync::OnceCell<HttpClient>,
}

impl ReqwestProviderHttp {
    pub fn new(timeout: std::time::Duration, env: &crate::env::RuntimeEnvironment) -> Self {
        Self {
            timeout,
            cert_env: crate::tls::CertEnv::from_env(env),
            client: tokio::sync::OnceCell::new(),
        }
    }

    async fn client(&self) -> std::result::Result<&HttpClient, ProviderHttpError> {
        let timeout = self.timeout;
        let cert_env = self.cert_env.clone();
        self.client
            .get_or_try_init(|| async move {
                // WHY: reading SSL_CERT_FILE/SSL_CERT_DIR and Linux CA bundles performs blocking filesystem I/O.
                tokio::task::spawn_blocking(move || build_http_client(timeout, cert_env))
                    .await
                    .map_err(|e| ProviderHttpError(format!("http client init failed: {e}")))
            })
            .await
    }
}

fn build_http_client(timeout: std::time::Duration, cert_env: crate::tls::CertEnv) -> HttpClient {
    let loaded = crate::tls::load(cert_env);
    if let Some(why) = &loaded.unusable_file {
        tracing::warn!("{why}");
    }
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .user_agent("hyprlayer-app")
        .use_preconfigured_tls(loaded.config)
        .build()
        .expect("reqwest client with preconfigured rustls config");
    HttpClient {
        client,
        unusable_cert_file: loaded.unusable_file,
    }
}

// WHY: macOS SecTrust returns errSecNotTrusted (-67843) when an untrusted root or self-signed leaf
// is sent in the handshake; rustls-platform-verifier surfaces that as CertificateError::Other.
pub(crate) fn is_untrusted_certificate(detail: &str) -> bool {
    detail.contains("invalid peer certificate: UnknownIssuer")
        || (detail.contains("invalid peer certificate:") && detail.contains("-67843"))
}

pub(crate) fn unusable_cert_file_note(detail: &str) -> Option<&str> {
    detail
        .lines()
        .find(|line| line.starts_with("SSL_CERT_FILE is set to "))
}

fn reqwest_error(error: reqwest::Error, unusable_cert_file: Option<&str>) -> ProviderHttpError {
    let mut message = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        let part = cause.to_string();
        if !part.is_empty() && !message.contains(&part) {
            message.push_str(": ");
            message.push_str(&part);
        }
        source = cause.source();
    }
    if is_untrusted_certificate(&message)
        && let Some(why) = unusable_cert_file
    {
        message.push('\n');
        message.push_str(why);
    }
    ProviderHttpError(message)
}

impl ProviderHttp for ReqwestProviderHttp {
    fn get<'a>(
        &'a self,
        request: ProviderHttpRequest,
    ) -> Pin<
        Box<
            dyn Future<Output = std::result::Result<ProviderHttpResponse, ProviderHttpError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let http = self.client().await?;
            send(
                http.client.get(&request.url),
                request,
                http.unusable_cert_file.as_deref(),
            )
            .await
        })
    }

    fn get_bytes<'a>(
        &'a self,
        request: ProviderHttpRequest,
    ) -> Pin<
        Box<
            dyn Future<Output = std::result::Result<ProviderHttpBytes, ProviderHttpError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let http = self.client().await?;
            send_bytes(
                http.client.get(&request.url),
                request,
                http.unusable_cert_file.as_deref(),
            )
            .await
        })
    }

    fn post_form<'a>(
        &'a self,
        request: ProviderHttpRequest,
        form: Vec<(String, String)>,
    ) -> Pin<
        Box<
            dyn Future<Output = std::result::Result<ProviderHttpResponse, ProviderHttpError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let http = self.client().await?;
            send(
                http.client.post(&request.url).form(&form),
                request,
                http.unusable_cert_file.as_deref(),
            )
            .await
        })
    }
}

async fn send(
    builder: reqwest::RequestBuilder,
    request: ProviderHttpRequest,
    unusable_cert_file: Option<&str>,
) -> std::result::Result<ProviderHttpResponse, ProviderHttpError> {
    let max_bytes = request.max_bytes;
    let response = send_request(builder, request, unusable_cert_file).await?;
    let status = response.status().as_u16();
    let body = match max_bytes {
        Some(max) => String::from_utf8_lossy(&read_capped(response, max).await?).into_owned(),
        None => response.text().await.map_err(|e| reqwest_error(e, None))?,
    };
    Ok(ProviderHttpResponse { status, body })
}

async fn send_bytes(
    builder: reqwest::RequestBuilder,
    request: ProviderHttpRequest,
    unusable_cert_file: Option<&str>,
) -> std::result::Result<ProviderHttpBytes, ProviderHttpError> {
    let max_bytes = request.max_bytes;
    let response = send_request(builder, request, unusable_cert_file).await?;
    let status = response.status().as_u16();
    let body = match max_bytes {
        Some(max) => read_capped(response, max).await?,
        None => response
            .bytes()
            .await
            .map_err(|e| reqwest_error(e, None))?
            .to_vec(),
    };
    Ok(ProviderHttpBytes { status, body })
}

async fn send_request(
    mut builder: reqwest::RequestBuilder,
    request: ProviderHttpRequest,
    unusable_cert_file: Option<&str>,
) -> std::result::Result<reqwest::Response, ProviderHttpError> {
    for (key, value) in &request.headers {
        let mut value = reqwest::header::HeaderValue::from_str(value)
            .map_err(|e| ProviderHttpError(format!("header {key}: {e}")))?;
        // Keeps a bearer token out of `Debug` output and HPACK tables.
        if key.eq_ignore_ascii_case("authorization") {
            value.set_sensitive(true);
        }
        builder = builder.header(key.as_str(), value);
    }
    if let Some(timeout) = request.timeout {
        builder = builder.timeout(timeout);
    }
    builder
        .send()
        .await
        .map_err(|e| reqwest_error(e, unusable_cert_file))
}

/// Runs a workstream's configured Setup/Archive command line and reports
/// pass/fail. Production always uses `ScriptService::run_lifecycle`; this is
/// a test-only replacement, injected through `RuntimeBuilder`, so a test can
/// drive the Archive gate without a real script on disk. `None` means no
/// script is configured for the requested kind — the same "skip" contract
/// `ScriptService::run_lifecycle` returns.
pub trait LifecycleRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        item: &'a Workstream,
        kind: ScriptKind,
    ) -> Pin<Box<dyn Future<Output = Option<RunPhase>> + Send + 'a>>;
}

/// Enforced chunk by chunk rather than on the finished body, so an oversized
/// response is abandoned mid-stream instead of buffered and then rejected.
async fn read_capped(
    mut response: reqwest::Response,
    max: usize,
) -> std::result::Result<Vec<u8>, ProviderHttpError> {
    let too_big = || ProviderHttpError(format!("response body exceeds {max} bytes"));
    if response.content_length().is_some_and(|n| n > max as u64) {
        return Err(too_big());
    }
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| reqwest_error(e, None))? {
        if body.len() + chunk.len() > max {
            return Err(too_big());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
