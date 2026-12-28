use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_proto::WireError;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _};
use rustls::ServerConfig;
use rustls::crypto::ring as rustls_ring;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_PRIME256V1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const OID_COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
const OID_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
const OID_SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const OID_CRL_DIST_POINTS: &[u8] = &[0x55, 0x1d, 0x1f];
const OID_AUTHORITY_KEY_ID: &[u8] = &[0x55, 0x1d, 0x23];
const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
const OID_AIA: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x01, 0x01];
const OID_OCSP: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x01];
const OID_CA_ISSUERS: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x02];
const OID_SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

const NOTES_HOST: &str = "release-notes.hyprlayer.invalid";
const SKILLS_HOST: &str = "skills.hyprlayer.invalid";
const OTHER_CA_HOST: &str = "other-ca.hyprlayer.invalid";
const WITH_ROOT_HOST: &str = "with-root.hyprlayer.invalid";
const SLOW_VERIFY_HOST: &str = "slow-verify.hyprlayer.invalid";
const WRONG_HOST: &str = "wrong-host.hyprlayer.invalid";
const EXPIRED_HOST: &str = "expired.hyprlayer.invalid";
const LEAF_ORIGIN_HOST: &str = "leaf-only.hyprlayer.invalid";
const SIGNED_BY_LEAF_HOST: &str = "signed-by-leaf.hyprlayer.invalid";

const CHANGELOG_BODY: &str = r#"{"versions":[{"version":"9.9.9-ca","date":"2026-12-27","summary":"Loaded over private CA","notes":["Trusted via SSL_CERT_FILE"]}]}"#;
const SKILLS_BODY: &str = r#"{"skills":[{"name":"proxy-check","source":"example/proxy-skills","skillId":"proxy-check","installs":42}],"hasMore":false}"#;
const CORRUPT_DER_PEM: &str = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";

struct PrivateAuthority {
    cn: String,
    ca_der: Vec<u8>,
    ca_pem: String,
    ca_key: EcdsaKeyPair,
}

impl PrivateAuthority {
    fn generate(ca_cn: &str) -> Self {
        let rng = SystemRandom::new();
        let ca_pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .expect("generate CA key");
        let ca_key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, ca_pkcs8.as_ref(), &rng)
                .expect("parse CA key");
        let ca_extensions = der_seq(&[
            der_extension(OID_BASIC_CONSTRAINTS, true, &der_seq(&[der_bool(true)])),
            der_extension(OID_KEY_USAGE, true, &der_bit_string(2, &[0x04])),
        ]);
        let ca_der = sign_cert(
            &rng,
            &ca_key,
            1,
            (ca_cn, ca_cn),
            ca_key.public_key().as_ref(),
            (b"240101000000Z", b"400101000000Z"),
            &ca_extensions,
        );
        Self {
            cn: ca_cn.to_string(),
            ca_pem: pem_certificate(&ca_der),
            ca_der,
            ca_key,
        }
    }

    fn sign_leaf(&self, dns_name: &str, expired: bool) -> (Vec<u8>, Vec<u8>) {
        self.sign_leaf_with_extensions(dns_name, expired, &[])
    }

    fn sign_leaf_with_extensions(
        &self,
        dns_name: &str,
        expired: bool,
        extra_exts: &[Vec<u8>],
    ) -> (Vec<u8>, Vec<u8>) {
        let rng = SystemRandom::new();
        let leaf_pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .expect("generate leaf key");
        let leaf_key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, leaf_pkcs8.as_ref(), &rng)
                .expect("parse leaf key");
        let san = der_seq(&[der_tlv(0x82, dns_name.as_bytes())]);
        let mut exts = vec![
            der_extension(OID_BASIC_CONSTRAINTS, true, &der_seq(&[])),
            der_extension(OID_KEY_USAGE, true, &der_bit_string(7, &[0x80])),
            der_extension(
                OID_EXT_KEY_USAGE,
                false,
                &der_seq(&[der_oid(OID_SERVER_AUTH)]),
            ),
            der_extension(OID_SUBJECT_ALT_NAME, false, &san),
        ];
        exts.extend_from_slice(extra_exts);
        let leaf_extensions = der_seq(&exts);
        let (not_before, not_after) = if expired {
            (b"000101000000Z".to_vec(), b"010101000000Z".to_vec())
        } else {
            leaf_validity_window()
        };
        let leaf_der = sign_cert(
            &rng,
            &self.ca_key,
            2,
            (&self.cn, dns_name),
            leaf_key.public_key().as_ref(),
            (&not_before, &not_after),
            &leaf_extensions,
        );
        (leaf_der, leaf_pkcs8.as_ref().to_vec())
    }
}

struct StallListener {
    port: u16,
    hit: Arc<AtomicBool>,
    started: watch::Receiver<bool>,
    release: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl StallListener {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind AIA stall listener");
        let port = listener.local_addr().expect("stall addr").port();
        let hit = Arc::new(AtomicBool::new(false));
        let (started_tx, started) = watch::channel(false);
        let (release, release_rx) = watch::channel(false);
        let hit_bg = Arc::clone(&hit);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                hit_bg.store(true, Ordering::SeqCst);
                let _ = started_tx.send(true);
                let mut rel = release_rx.clone();
                tokio::spawn(async move {
                    let _keep = stream;
                    tokio::select! {
                        _ = rel.wait_for(|&done| done) => {}
                        () = tokio::time::sleep(Duration::from_secs(4)) => {}
                    }
                });
            }
        });
        Self {
            port,
            hit,
            started,
            release,
            task,
        }
    }

    fn aia_and_crl_extensions(&self, issuer_pub_key: &[u8]) -> Vec<Vec<u8>> {
        let ca_issuers_url = if cfg!(target_os = "macos") {
            // WHY: macOS trustd ignores loopback AIA URLs; RFC 5737 TEST-NET-1 drops packets locally.
            "http://192.0.2.1/ca.cer".to_string()
        } else {
            format!("http://127.0.0.1:{}/ca.cer", self.port)
        };
        let ocsp_url = format!("http://127.0.0.1:{}/ocsp", self.port);
        let crl_url = format!("http://127.0.0.1:{}/ca.crl", self.port);
        let key_id: Vec<u8> = issuer_pub_key.iter().copied().take(20).collect();
        let aki = der_seq(&[der_tlv(0x80, &key_id)]);
        let aia = der_seq(&[
            der_seq(&[
                der_oid(OID_CA_ISSUERS),
                der_tlv(0x86, ca_issuers_url.as_bytes()),
            ]),
            der_seq(&[der_oid(OID_OCSP), der_tlv(0x86, ocsp_url.as_bytes())]),
        ]);
        let full_name = der_tlv(0xa0, &der_tlv(0x86, crl_url.as_bytes()));
        let crl_dp = der_seq(&[der_seq(&[der_tlv(0xa0, &full_name)])]);
        vec![
            der_extension(OID_AUTHORITY_KEY_ID, false, &aki),
            der_extension(OID_AIA, false, &aia),
            der_extension(OID_CRL_DIST_POINTS, false, &crl_dp),
        ]
    }
}

impl Drop for StallListener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct NonCaLeaf {
    cn: String,
    cert_der: Vec<u8>,
    cert_pem: String,
    pkcs8: Vec<u8>,
    key: EcdsaKeyPair,
}

impl NonCaLeaf {
    fn generate(dns_name: &str) -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .expect("generate leaf key");
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .expect("parse leaf key");
        let san = der_seq(&[der_tlv(0x82, dns_name.as_bytes())]);
        let extensions = der_seq(&[
            der_extension(OID_BASIC_CONSTRAINTS, true, &der_seq(&[])),
            der_extension(OID_KEY_USAGE, true, &der_bit_string(7, &[0x80])),
            der_extension(
                OID_EXT_KEY_USAGE,
                false,
                &der_seq(&[der_oid(OID_SERVER_AUTH)]),
            ),
            der_extension(OID_SUBJECT_ALT_NAME, false, &san),
        ]);
        let (not_before, not_after) = leaf_validity_window();
        let cert_der = sign_cert(
            &rng,
            &key,
            10,
            (dns_name, dns_name),
            key.public_key().as_ref(),
            (&not_before, &not_after),
            &extensions,
        );
        Self {
            cn: dns_name.to_string(),
            cert_pem: pem_certificate(&cert_der),
            cert_der,
            pkcs8: pkcs8.as_ref().to_vec(),
            key,
        }
    }

    fn sign_other_host(&self, dns_name: &str) -> (Vec<u8>, Vec<u8>) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .expect("generate forged leaf key");
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .expect("parse forged leaf key");
        let san = der_seq(&[der_tlv(0x82, dns_name.as_bytes())]);
        let extensions = der_seq(&[
            der_extension(OID_BASIC_CONSTRAINTS, true, &der_seq(&[])),
            der_extension(OID_KEY_USAGE, true, &der_bit_string(7, &[0x80])),
            der_extension(
                OID_EXT_KEY_USAGE,
                false,
                &der_seq(&[der_oid(OID_SERVER_AUTH)]),
            ),
            der_extension(OID_SUBJECT_ALT_NAME, false, &san),
        ]);
        let (not_before, not_after) = leaf_validity_window();
        let cert_der = sign_cert(
            &rng,
            &self.key,
            11,
            (&self.cn, dns_name),
            key.public_key().as_ref(),
            (&not_before, &not_after),
            &extensions,
        );
        (cert_der, pkcs8.as_ref().to_vec())
    }
}

struct ConnectProxy {
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl ConnectProxy {
    async fn start(
        authority_a: Arc<PrivateAuthority>,
        authority_b: Arc<PrivateAuthority>,
        missing_intermediate: Arc<PrivateAuthority>,
        non_ca_leaf: Arc<NonCaLeaf>,
        slow_exts: Arc<Vec<Vec<u8>>>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local HTTPS proxy");
        let addr = listener.local_addr().expect("proxy addr");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let a = Arc::clone(&authority_a);
                let b = Arc::clone(&authority_b);
                let mid = Arc::clone(&missing_intermediate);
                let leaf = Arc::clone(&non_ca_leaf);
                let exts = Arc::clone(&slow_exts);
                let log = Arc::clone(&log);
                tokio::spawn(async move {
                    let _ = handle_connect(stream, &a, &b, &mid, &leaf, &exts, &log).await;
                });
            }
        });
        Self { addr, seen, task }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    fn seen_hosts(&self) -> Vec<String> {
        self.seen.lock().expect("proxy seen lock").clone()
    }
}

impl Drop for ConnectProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle_connect(
    stream: tokio::net::TcpStream,
    authority_a: &PrivateAuthority,
    authority_b: &PrivateAuthority,
    missing_intermediate: &PrivateAuthority,
    non_ca_leaf: &NonCaLeaf,
    slow_exts: &[Vec<u8>],
    seen: &Mutex<Vec<String>>,
) -> Option<()> {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).await.ok()?;
    let host = first
        .strip_prefix("CONNECT ")?
        .split_whitespace()
        .next()?
        .split(':')
        .next()?
        .to_string();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.ok()? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
    }
    seen.lock().expect("proxy seen lock").push(host.clone());
    let mut stream = reader.into_inner();
    stream
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await
        .ok()?;

    let (chain, leaf_pkcs8) = match host.as_str() {
        OTHER_CA_HOST => {
            let (leaf, key) = authority_b.sign_leaf(&host, false);
            (vec![CertificateDer::from(leaf)], key)
        }
        WITH_ROOT_HOST => {
            let (leaf, key) = authority_b.sign_leaf(&host, false);
            (
                vec![
                    CertificateDer::from(leaf),
                    CertificateDer::from(authority_b.ca_der.clone()),
                ],
                key,
            )
        }
        SLOW_VERIFY_HOST => {
            let (leaf, key) =
                missing_intermediate.sign_leaf_with_extensions(&host, false, slow_exts);
            (vec![CertificateDer::from(leaf)], key)
        }
        WRONG_HOST => {
            let (leaf, key) = authority_a.sign_leaf("other.hyprlayer.invalid", false);
            (vec![CertificateDer::from(leaf)], key)
        }
        EXPIRED_HOST => {
            let (leaf, key) = authority_a.sign_leaf(&host, true);
            (vec![CertificateDer::from(leaf)], key)
        }
        SIGNED_BY_LEAF_HOST => {
            let (leaf, key) = non_ca_leaf.sign_other_host(&host);
            (vec![CertificateDer::from(leaf)], key)
        }
        LEAF_ORIGIN_HOST => (
            vec![CertificateDer::from(non_ca_leaf.cert_der.clone())],
            non_ca_leaf.pkcs8.clone(),
        ),
        _ => {
            let (leaf, key) = authority_a.sign_leaf(&host, false);
            (vec![CertificateDer::from(leaf)], key)
        }
    };
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_pkcs8));
    let config = ServerConfig::builder_with_provider(Arc::new(rustls_ring::default_provider()))
        .with_safe_default_protocol_versions()
        .ok()?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .ok()?;
    let mut tls = TlsAcceptor::from(Arc::new(config))
        .accept(stream)
        .await
        .ok()?;

    let mut buf = [0u8; 4096];
    let n = tls.read(&mut buf).await.ok()?;
    let req = String::from_utf8_lossy(&buf[..n]);
    let path = req
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    let (status, body) = match path {
        p if p.starts_with("/changelog.json") => ("200 OK", CHANGELOG_BODY),
        p if p.starts_with("/api/search") => ("200 OK", SKILLS_BODY),
        _ => ("404 Not Found", "{}"),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    tls.write_all(response.as_bytes()).await.ok()?;
    let _ = tls.shutdown().await;
    Some(())
}

fn sign_cert(
    rng: &SystemRandom,
    issuer_key: &EcdsaKeyPair,
    serial: u8,
    (issuer_cn, subject_cn): (&str, &str),
    public_key: &[u8],
    (not_before, not_after): (&[u8], &[u8]),
    extensions: &[u8],
) -> Vec<u8> {
    let sig_alg = der_seq(&[der_oid(OID_ECDSA_SHA256)]);
    let spki = der_seq(&[
        der_seq(&[der_oid(OID_EC_PUBLIC_KEY), der_oid(OID_PRIME256V1)]),
        der_bit_string(0, public_key),
    ]);
    let validity = der_seq(&[der_tlv(0x17, not_before), der_tlv(0x17, not_after)]);
    let tbs = der_seq(&[
        der_tlv(0xa0, &der_uint(&[2])),
        der_uint(&[serial]),
        sig_alg.clone(),
        der_name(issuer_cn),
        validity,
        der_name(subject_cn),
        spki,
        der_tlv(0xa3, extensions),
    ]);
    let signature = issuer_key.sign(rng, &tbs).expect("sign certificate");
    der_seq(&[tbs, sig_alg, der_bit_string(0, signature.as_ref())])
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 5);
    out.push(tag);
    match content.len() {
        n if n < 0x80 => out.push(n as u8),
        n if n <= 0xff => {
            out.push(0x81);
            out.push(n as u8);
        }
        n => {
            out.push(0x82);
            out.push((n >> 8) as u8);
            out.push((n & 0xff) as u8);
        }
    }
    out.extend_from_slice(content);
    out
}

fn der_seq(items: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = items.iter().flatten().copied().collect();
    der_tlv(0x30, &body)
}

fn der_uint(bytes: &[u8]) -> Vec<u8> {
    der_tlv(0x02, bytes)
}

fn der_bool(val: bool) -> Vec<u8> {
    der_tlv(0x01, &[if val { 0xff } else { 0x00 }])
}

fn der_oid(oid: &[u8]) -> Vec<u8> {
    der_tlv(0x06, oid)
}

fn der_bit_string(unused_bits: u8, bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 1);
    body.push(unused_bits);
    body.extend_from_slice(bytes);
    der_tlv(0x03, &body)
}

fn der_name(cn: &str) -> Vec<u8> {
    let attr = der_seq(&[der_oid(OID_COMMON_NAME), der_tlv(0x0c, cn.as_bytes())]);
    der_seq(&[der_tlv(0x31, &attr)])
}

fn der_extension(oid: &[u8], critical: bool, value: &[u8]) -> Vec<u8> {
    let mut parts = vec![der_oid(oid)];
    if critical {
        parts.push(der_bool(true));
    }
    parts.push(der_tlv(0x04, value));
    der_seq(&parts)
}

fn pem_certificate(der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    let lines = b64
        .as_bytes()
        .chunks(64)
        .map(|chunk| std::str::from_utf8(chunk).expect("base64 is ASCII"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("-----BEGIN CERTIFICATE-----\n{lines}\n-----END CERTIFICATE-----\n")
}

// WHY: Apple SecTrust rejects leaf certs valid past 398 days (-67901), so derive a 31-day window around today.
fn leaf_validity_window() -> (Vec<u8>, Vec<u8>) {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_secs() as i64
        / 86_400;
    (utc_time(days - 1), utc_time(days + 30))
}

fn utc_time(days_since_epoch: i64) -> Vec<u8> {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{:02}{:02}{:02}000000Z", year.rem_euclid(100), m, d).into_bytes()
}

fn first_version(notes: &Value) -> Option<String> {
    notes
        .as_array()
        .and_then(|arr| arr.first())
        .map(|entry| text(entry, "/version"))
}

fn first_skill(results: &Value) -> Option<String> {
    results
        .as_array()
        .and_then(|arr| arr.first())
        .map(|entry| text(entry, "/name"))
}

fn error_summary(err: Option<WireError>) -> Value {
    json!({
        "code": err.as_ref().map(|e| e.code.clone()),
        "message": err.as_ref().map(|e| e.message.clone()),
        "remedy": err.and_then(|e| e.remedy),
    })
}

async fn probe_endpoints(
    j: &mut Journey,
    sandbox: &Sandbox,
) -> (Value, Result<Value, WireError>, bool) {
    let server = Server::start(sandbox).await;
    let client = server.client();
    let notes = j
        .call(&client, Request::GetReleaseNotes {})
        .await
        .expect("get_release_notes");
    let skills = j
        .call(
            &client,
            Request::SearchSkillSource {
                query: "proxy".into(),
            },
        )
        .await;
    let alive = client.get_app_settings().await.is_ok();
    let _ = server.shutdown(&client).await;
    (notes, skills, alive)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_private_ca() {
    let authority_a = Arc::new(PrivateAuthority::generate("Hyprlayer Test CA A"));
    let authority_b = Arc::new(PrivateAuthority::generate("Hyprlayer Test CA B"));
    let missing_intermediate = Arc::new(PrivateAuthority::generate("Hyprlayer Missing Mid CA"));
    let non_ca_leaf = Arc::new(NonCaLeaf::generate(LEAF_ORIGIN_HOST));
    let stall = StallListener::start().await;
    let slow_exts =
        Arc::new(stall.aia_and_crl_extensions(missing_intermediate.ca_key.public_key().as_ref()));
    let proxy = ConnectProxy::start(
        Arc::clone(&authority_a),
        Arc::clone(&authority_b),
        Arc::clone(&missing_intermediate),
        Arc::clone(&non_ca_leaf),
        Arc::clone(&slow_exts),
    )
    .await;

    let mut sandbox = Sandbox::new();
    let ca_a_path = sandbox.root.join("ca-a.pem");
    std::fs::write(&ca_a_path, &authority_a.ca_pem).expect("write CA A cert");
    let non_ca_path = sandbox.root.join("non-ca-leaf.pem");
    std::fs::write(&non_ca_path, &non_ca_leaf.cert_pem).expect("write non-CA leaf cert");
    let non_ca_dir = sandbox.root.join("non-ca-dir");
    std::fs::create_dir_all(&non_ca_dir).expect("create non-CA dir");
    std::fs::write(non_ca_dir.join("non-ca-leaf.pem"), &non_ca_leaf.cert_pem)
        .expect("write non-CA leaf into dir");
    let ca_dir = sandbox.root.join("ca-dir");
    std::fs::create_dir_all(&ca_dir).expect("create CA dir");
    std::fs::write(ca_dir.join("ca-a.pem"), &authority_a.ca_pem).expect("write CA A into dir");
    std::fs::write(ca_dir.join("notes.txt"), "not a certificate").expect("write non-cert file");
    let mixed_path = sandbox.root.join("mixed-ca.pem");
    std::fs::write(
        &mixed_path,
        format!(
            "junk\n-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n{CORRUPT_DER_PEM}{}",
            authority_a.ca_pem
        ),
    )
    .expect("write mixed PEM");
    let corrupt_path = sandbox.root.join("corrupt-ca.pem");
    std::fs::write(&corrupt_path, CORRUPT_DER_PEM).expect("write corrupt PEM");
    let missing_path = sandbox.root.join("no-such-ca.pem");
    let slow_dir = sandbox.root.join("slow-ca-dir");
    std::fs::create_dir_all(&slow_dir).expect("create slow CA dir");
    populate_slow_cert_dir(&slow_dir);

    sandbox.set_env("HTTPS_PROXY", proxy.url());
    sandbox.set_env(
        "HYPRLAYER_RELEASE_NOTES_URL",
        format!("https://{NOTES_HOST}/changelog.json"),
    );
    sandbox.set_env("HYPRLAYER_SKILLS_API_URL", format!("https://{SKILLS_HOST}"));
    let mut j = Journey::new("tls_private_ca", &sandbox);

    j.step("without SSL_CERT_FILE, HTTPS through the proxy signed by authority A is rejected");
    let (notes, skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let skill_err = skills.err();
    let notes_empty = notes.as_array().is_some_and(Vec::is_empty);
    let untrusted_msg = skill_err.as_ref().is_some_and(|e| {
        e.code == "skill_fetch_failed"
            && e.message.contains("certificate")
            && e.remedy
                .as_deref()
                .is_some_and(|r| !r.contains("SSL_CERT_FILE is set to"))
    });
    j.guard(
        "release notes return empty and skills search reports an untrusted certificate",
        notes_empty && untrusted_msg,
        json!({
            "notesEmpty": notes_empty,
            "skillError": error_summary(skill_err),
        }),
    );

    j.step("with SSL_CERT_FILE set to authority A, HTTPS through HTTPS_PROXY succeeds");
    sandbox.set_env("SSL_CERT_FILE", &ca_a_path);
    let (notes, skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let version = first_version(&notes);
    let skill = skills.ok().as_ref().and_then(first_skill);
    let seen = proxy.seen_hosts();
    let tunneled = seen.iter().any(|h| h == NOTES_HOST) && seen.iter().any(|h| h == SKILLS_HOST);
    j.guard(
        "release notes and skills search both succeed through HTTPS_PROXY over authority A",
        version.as_deref() == Some("9.9.9-ca")
            && skill.as_deref() == Some("proxy-check")
            && tunneled,
        json!({
            "version": version,
            "skill": skill,
            "tunneled": tunneled,
        }),
    );

    j.step("with SSL_CERT_DIR holding authority A beside non-cert files, HTTPS succeeds");
    sandbox.set_env("SSL_CERT_FILE", "");
    sandbox.set_env("SSL_CERT_DIR", &ca_dir);
    let (notes, skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let version = first_version(&notes);
    let skill = skills.ok().as_ref().and_then(first_skill);
    j.guard(
        "SSL_CERT_DIR trusts authority A",
        version.as_deref() == Some("9.9.9-ca") && skill.as_deref() == Some("proxy-check"),
        json!({
            "version": version,
            "skill": skill,
        }),
    );

    j.step("with SSL_CERT_FILE holding bad blocks beside authority A, valid certs still load");
    sandbox.set_env("SSL_CERT_DIR", "");
    sandbox.set_env("SSL_CERT_FILE", &mixed_path);
    let (notes, skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let version = first_version(&notes);
    let skill = skills.ok().as_ref().and_then(first_skill);
    j.guard(
        "malformed and corrupt PEM blocks next to authority A are skipped",
        version.as_deref() == Some("9.9.9-ca") && skill.as_deref() == Some("proxy-check"),
        json!({
            "version": version,
            "skill": skill,
        }),
    );

    j.step(
        "with a slow SSL_CERT_DIR beside a valid SSL_CERT_FILE, the file still works and is not blamed",
    );
    sandbox.set_env("SSL_CERT_FILE", &ca_a_path);
    sandbox.set_env("SSL_CERT_DIR", &slow_dir);
    sandbox.set_env(
        "HYPRLAYER_SKILLS_API_URL",
        format!("https://{OTHER_CA_HOST}"),
    );
    let (notes, other_skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let version = first_version(&notes);
    let file_not_blamed = other_skills.err().is_some_and(|e| {
        e.code == "skill_fetch_failed"
            && e.message.contains("certificate")
            && e.remedy
                .as_deref()
                .is_some_and(|r| !r.contains("SSL_CERT_FILE is set to"))
    });
    sandbox.set_env("SSL_CERT_DIR", "");
    sandbox.set_env("HYPRLAYER_SKILLS_API_URL", format!("https://{SKILLS_HOST}"));
    j.guard(
        "a slow SSL_CERT_DIR does not drop SSL_CERT_FILE or blame it",
        version.as_deref() == Some("9.9.9-ca") && file_not_blamed,
        json!({
            "version": version,
            "fileNotBlamed": file_not_blamed,
        }),
    );

    j.step("with SSL_CERT_FILE set to authority A, authority B is still rejected");
    sandbox.set_env("SSL_CERT_FILE", &ca_a_path);
    sandbox.set_env(
        "HYPRLAYER_RELEASE_NOTES_URL",
        format!("https://{OTHER_CA_HOST}/changelog.json"),
    );
    sandbox.set_env(
        "HYPRLAYER_SKILLS_API_URL",
        format!("https://{OTHER_CA_HOST}"),
    );
    let (notes, skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let skill_err = skills.err();
    let notes_empty = notes.as_array().is_some_and(Vec::is_empty);
    let untrusted_msg = skill_err.as_ref().is_some_and(|e| {
        e.code == "skill_fetch_failed"
            && e.message.contains("certificate")
            && e.remedy
                .as_deref()
                .is_some_and(|r| !r.contains("SSL_CERT_FILE is set to"))
    });
    j.guard(
        "authority B is rejected even while authority A is trusted",
        notes_empty && untrusted_msg,
        json!({
            "notesEmpty": notes_empty,
            "skillError": error_summary(skill_err),
        }),
    );

    j.step("when the proxy sends its untrusted root alongside the leaf, the error still gives certificate advice");
    sandbox.set_env(
        "HYPRLAYER_RELEASE_NOTES_URL",
        format!("https://{WITH_ROOT_HOST}/changelog.json"),
    );
    sandbox.set_env(
        "HYPRLAYER_SKILLS_API_URL",
        format!("https://{WITH_ROOT_HOST}"),
    );
    let (with_root_notes, with_root_skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let with_root_err = with_root_skills.err();
    let with_root_empty = with_root_notes.as_array().is_some_and(Vec::is_empty);
    let with_root_advice = with_root_err.as_ref().is_some_and(|e| {
        e.code == "skill_fetch_failed"
            && e.message.contains("certificate")
            && e.remedy.as_deref().is_some_and(|r| {
                r.contains("system trust store") && !r.contains("SSL_CERT_FILE is set to")
            })
    });
    j.guard(
        "untrusted proxy root sent in the handshake is rejected with certificate advice",
        with_root_empty && with_root_advice,
        json!({
            "notesEmpty": with_root_empty,
            "skillError": error_summary(with_root_err),
        }),
    );

    j.step("a stalling certificate check does not hold up another client's request");
    sandbox.set_env(
        "HYPRLAYER_RELEASE_NOTES_URL",
        format!("https://{NOTES_HOST}/changelog.json"),
    );
    sandbox.set_env(
        "HYPRLAYER_SKILLS_API_URL",
        format!("https://{SLOW_VERIFY_HOST}"),
    );
    let server = Server::start(&sandbox).await;
    let client_a = server.client();
    let warmed = j
        .call(&client_a, Request::GetReleaseNotes {})
        .await
        .ok()
        .and_then(|v| first_version(&v))
        .as_deref()
        == Some("9.9.9-ca");
    let mut stall_rx = stall.started.clone();
    let slow_start = Instant::now();
    let slow_task = tokio::spawn({
        let client = server.client();
        async move {
            client
                .call(Request::SearchSkillSource {
                    query: "slow".into(),
                })
                .await
        }
    });
    let stall_ready = if cfg!(target_os = "macos") {
        tokio::time::sleep(Duration::from_millis(300)).await;
        !slow_task.is_finished()
    } else if cfg!(windows) {
        tokio::time::timeout(Duration::from_secs(4), stall_rx.wait_for(|&seen| seen))
            .await
            .is_ok()
            && stall.hit.load(Ordering::SeqCst)
    } else {
        true
    };
    let probe_start = Instant::now();
    let client_b = server.client();
    let other_ok = client_b.get_app_settings().await.is_ok();
    let other_wait_ms = probe_start.elapsed().as_millis();
    let still_blocked = !cfg!(any(target_os = "macos", windows)) || !slow_task.is_finished();
    let _ = stall.release.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(12), slow_task).await;
    let slow_total_ms = slow_start.elapsed().as_millis();
    eprintln!(
        "tls_private_ca slow-verify probe: warmed={warmed} stall_ready={stall_ready} still_blocked={still_blocked} other_ok={other_ok} other_wait_ms={other_wait_ms} slow_total_ms={slow_total_ms}"
    );
    let _ = server.shutdown(&client_a).await;
    let really_stalled = !cfg!(target_os = "macos") || slow_total_ms >= 1500;
    let other_client_fast =
        warmed && stall_ready && still_blocked && really_stalled && other_ok && other_wait_ms < 500;
    j.guard(
        "another client's call finishes quickly while a certificate check waits on the network",
        other_client_fast,
        json!({
            "otherClientFast": other_client_fast,
        }),
    );

    j.step("hostname and expiry checks stay strict even when signed by trusted authority A");
    sandbox.set_env(
        "HYPRLAYER_RELEASE_NOTES_URL",
        format!("https://{WRONG_HOST}/changelog.json"),
    );
    sandbox.set_env("HYPRLAYER_SKILLS_API_URL", format!("https://{WRONG_HOST}"));
    let (wrong_notes, wrong_skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let wrong_err = wrong_skills.err();
    let wrong_strict = wrong_notes.as_array().is_some_and(Vec::is_empty)
        && wrong_err.as_ref().is_some_and(|e| {
            e.code == "skill_fetch_failed"
                && !e.message.contains("certificate")
                && e.remedy
                    .as_deref()
                    .is_some_and(|r| !r.contains("SSL_CERT_FILE"))
        });

    sandbox.set_env(
        "HYPRLAYER_RELEASE_NOTES_URL",
        format!("https://{EXPIRED_HOST}/changelog.json"),
    );
    sandbox.set_env(
        "HYPRLAYER_SKILLS_API_URL",
        format!("https://{EXPIRED_HOST}"),
    );
    let (expired_notes, expired_skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let expired_err = expired_skills.err();
    let expired_strict = expired_notes.as_array().is_some_and(Vec::is_empty)
        && expired_err.as_ref().is_some_and(|e| {
            e.code == "skill_fetch_failed"
                && !e.message.contains("certificate")
                && e.remedy
                    .as_deref()
                    .is_some_and(|r| !r.contains("SSL_CERT_FILE"))
        });
    j.guard(
        "wrong hostname and expired certificates are rejected without blaming an untrusted CA",
        wrong_strict && expired_strict,
        json!({
            "wrongHostError": error_summary(wrong_err),
            "expiredError": error_summary(expired_err),
        }),
    );

    j.step("a self-signed server certificate that is not a CA in SSL_CERT_FILE or SSL_CERT_DIR cannot vouch for any host");
    sandbox.set_env("SSL_CERT_FILE", &non_ca_path);
    sandbox.set_env(
        "HYPRLAYER_RELEASE_NOTES_URL",
        format!("https://{SIGNED_BY_LEAF_HOST}/changelog.json"),
    );
    sandbox.set_env(
        "HYPRLAYER_SKILLS_API_URL",
        format!("https://{SIGNED_BY_LEAF_HOST}"),
    );
    let (signed_notes, signed_skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let signed_err = signed_skills.err();
    let signed_rejected = signed_notes.as_array().is_some_and(Vec::is_empty)
        && signed_err.as_ref().is_some_and(|e| {
            e.code == "skill_fetch_failed"
                && e.message.contains("certificate")
                && e.remedy
                    .as_deref()
                    .is_some_and(|r| r.contains("marked as a certificate authority"))
        });

    sandbox.set_env(
        "HYPRLAYER_RELEASE_NOTES_URL",
        format!("https://{LEAF_ORIGIN_HOST}/changelog.json"),
    );
    sandbox.set_env(
        "HYPRLAYER_SKILLS_API_URL",
        format!("https://{LEAF_ORIGIN_HOST}"),
    );
    let (presented_notes, presented_skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let presented_err = presented_skills.err();
    let presented_rejected = presented_notes.as_array().is_some_and(Vec::is_empty)
        && presented_err.as_ref().is_some_and(|e| {
            e.code == "skill_fetch_failed"
                && e.message.contains("certificate")
                && e.remedy
                    .as_deref()
                    .is_some_and(|r| r.contains("marked as a certificate authority"))
        });

    sandbox.set_env("SSL_CERT_FILE", "");
    sandbox.set_env("SSL_CERT_DIR", &non_ca_dir);
    let (dir_presented_notes, dir_presented_skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let dir_presented_rejected = dir_presented_notes.as_array().is_some_and(Vec::is_empty)
        && dir_presented_skills
            .err()
            .as_ref()
            .is_some_and(|e| e.code == "skill_fetch_failed" && e.message.contains("certificate"));
    sandbox.set_env(
        "HYPRLAYER_RELEASE_NOTES_URL",
        format!("https://{SIGNED_BY_LEAF_HOST}/changelog.json"),
    );
    sandbox.set_env(
        "HYPRLAYER_SKILLS_API_URL",
        format!("https://{SIGNED_BY_LEAF_HOST}"),
    );
    let (dir_signed_notes, dir_signed_skills, _) = probe_endpoints(&mut j, &sandbox).await;
    let dir_signed_rejected = dir_signed_notes.as_array().is_some_and(Vec::is_empty)
        && dir_signed_skills
            .err()
            .as_ref()
            .is_some_and(|e| e.code == "skill_fetch_failed" && e.message.contains("certificate"));
    sandbox.set_env("SSL_CERT_DIR", "");
    j.guard(
        "a non-CA server certificate in SSL_CERT_FILE or SSL_CERT_DIR is rejected both when signing and when presented for its own host",
        signed_rejected && presented_rejected && dir_presented_rejected && dir_signed_rejected,
        json!({
            "signedByLeafRejected": signed_rejected,
            "presentedLeafRejected": presented_rejected,
            "dirPresentedLeafRejected": dir_presented_rejected,
            "dirSignedByLeafRejected": dir_signed_rejected,
        }),
    );

    j.step(
        "with SSL_CERT_FILE missing, corrupt, or a directory, the server stays up and notes why",
    );
    sandbox.set_env(
        "HYPRLAYER_RELEASE_NOTES_URL",
        format!("https://{NOTES_HOST}/changelog.json"),
    );
    sandbox.set_env("HYPRLAYER_SKILLS_API_URL", format!("https://{SKILLS_HOST}"));
    let mut bad_cases = serde_json::Map::new();
    let mut all_ok = true;
    for (label, path, expected_reason) in [
        ("missing", &missing_path, "SSL_CERT_FILE is set to"),
        ("corruptDer", &corrupt_path, "holds no certificate in PEM"),
        ("directory", &ca_dir, "it is not a file"),
    ] {
        sandbox.set_env("SSL_CERT_FILE", path);
        let (notes, skills, alive) = probe_endpoints(&mut j, &sandbox).await;
        let err = skills.err();
        let reports_unusable = err.as_ref().is_some_and(|e| {
            e.code == "skill_fetch_failed"
                && e.message.contains("certificate")
                && e.remedy
                    .as_deref()
                    .is_some_and(|r| r.contains(expected_reason))
        });
        let ok = notes.as_array().is_some_and(Vec::is_empty) && alive && reports_unusable;
        all_ok &= ok;
        bad_cases.insert(
            label.into(),
            json!({
                "alive": alive,
                "reportsUnusable": reports_unusable,
            }),
        );
    }
    j.guard(
        "missing, corrupt-DER, and directory SSL_CERT_FILE fall back cleanly and note the problem",
        all_ok,
        Value::Object(bad_cases),
    );

    j.finish();
}

fn populate_slow_cert_dir(dir: &std::path::Path) {
    use std::io::{BufWriter, Write as _};
    let first = dir.join("chunk-00.pem");
    let mut writer = BufWriter::new(std::fs::File::create(&first).expect("create slow PEM file"));
    let mut bytes = [0u8; 48];
    for i in 0..50_000u32 {
        bytes[..4].copy_from_slice(&i.to_le_bytes());
        let b64 = STANDARD.encode(bytes);
        writeln!(
            writer,
            "-----BEGIN CERTIFICATE-----\n{b64}\n-----END CERTIFICATE-----"
        )
        .expect("write slow PEM block");
    }
    writer.flush().expect("flush slow PEM file");
    for n in 1..24u32 {
        std::fs::copy(&first, dir.join(format!("chunk-{n:02}.pem"))).expect("copy slow PEM file");
    }
}
