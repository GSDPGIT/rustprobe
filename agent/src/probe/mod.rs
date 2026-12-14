//! Active service probing facade: TCP connect, ICMP Echo, HTTP/HTTPS status
//! & keyword verification, X.509 expiry scanning, and RFC 3550 jitter smoothing.

mod http;
mod icmp;
mod x509;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;

use crate::collect;

pub use http::parse_http_status;
pub use icmp::icmp_ping;

pub const MAX_PING_TASKS: usize = 64;
pub const HANDSHAKE_DEADLINE: Duration = Duration::from_millis(900);
pub const MAX_PING_ADDRS: usize = 3;

fn default_probe_kind() -> String {
    "tcp".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PingTask {
    pub id: i64,
    pub target: String,
    pub interval: u64,
    #[serde(default = "default_probe_kind")]
    pub kind: String,
    #[serde(default)]
    pub expect_code: i32,
    #[serde(default)]
    pub expect_keyword: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PingResult {
    pub task_id: i64,
    pub latency_ms: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jitter_ms: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cert_days: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain_ok: Option<bool>,
}

impl PingResult {
    fn failed(task_id: i64) -> Self {
        Self::simple(task_id, -1)
    }

    fn simple(task_id: i64, latency_ms: i32) -> Self {
        Self {
            task_id,
            latency_ms,
            jitter_ms: None,
            status_code: None,
            cert_days: None,
            chain_ok: None,
        }
    }
}

/// Smoothed interarrival jitter estimator (`J += (|D| - J) / 16`).
#[derive(Default, Clone, Debug)]
pub struct JitterEstimator {
    last_good_ms: Option<i32>,
    smoothed: f64,
}

impl JitterEstimator {
    pub fn update(&mut self, latency_ms: i32) -> Option<i32> {
        if latency_ms < 0 {
            return None;
        }
        let jitter = self.last_good_ms.map(|prev| {
            let delta = f64::from(latency_ms.abs_diff(prev));
            self.smoothed += (delta - self.smoothed) / 16.0;
            (self.smoothed.round() as i32).max(0)
        });
        self.last_good_ms = Some(latency_ms);
        jitter
    }
}

pub async fn execute_probe(
    task: &PingTask,
    allow_private: bool,
    tls_cfg: &Arc<rustls::ClientConfig>,
) -> Option<PingResult> {
    if task.kind.eq_ignore_ascii_case("http") || task.kind.eq_ignore_ascii_case("https") {
        http::run_http_probe(task, allow_private, tls_cfg).await
    } else if task.kind.eq_ignore_ascii_case("icmp") {
        let rtt = icmp_ping(&task.target, allow_private).await?;
        Some(PingResult::simple(task.id, rtt))
    } else {
        let rtt = tcp_ping(&task.target, allow_private).await?;
        Some(PingResult::simple(task.id, rtt))
    }
}

pub async fn tcp_ping(target: &str, allow_private: bool) -> Option<i32> {
    if let Ok(addr) = target.parse::<SocketAddr>() {
        if !allow_private && !collect::is_public(addr.ip()) {
            return Some(-1);
        }
        return Some(handshake(std::iter::once(addr)).await);
    }
    let Ok(lookup) = tokio::time::timeout(HANDSHAKE_DEADLINE, tokio::net::lookup_host(target)).await
    else {
        return None;
    };
    let Ok(addrs) = lookup else {
        return Some(-1);
    };
    let permitted = addrs.filter(|sa| allow_private || collect::is_public(sa.ip()));
    Some(handshake(permitted).await)
}

pub async fn handshake(addrs: impl Iterator<Item = SocketAddr>) -> i32 {
    for addr in addrs.take(MAX_PING_ADDRS) {
        let t0 = Instant::now();
        if let Ok(Ok(_)) = tokio::time::timeout(HANDSHAKE_DEADLINE, TcpStream::connect(addr)).await {
            return t0.elapsed().as_millis().min(i32::MAX as u128) as i32;
        }
    }
    -1
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::http::{body_contains_keyword, parse_target_url};
    use super::icmp::{
        build_icmp_echo_request, extract_icmp_host, icmp_checksum, parse_icmp_echo_reply,
        parse_ping_output, ICMP_ECHO_MAGIC,
    };
    use super::x509::{
        cert_days_at, cert_is_self_issued, cert_not_after_unix, parse_asn1_utc, peer_chain_complete,
    };
    use super::*;

    const UTC_CERT_PEM: &[u8] = b"\
-----BEGIN CERTIFICATE-----
MIIBZjCCAQygAwIBAgICEAAwCgYIKoZIzj0EAwIwFDESMBAGA1UEAwwJbG9jYWxo
b3N0MB4XDTIwMDEwMTAwMDAwMFoXDTM2MTEyODEzMDgyNFowFDESMBAGA1UEAwwJ
bG9jYWxob3N0MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEErExdzk9VRjo17wk
e8deCd6Qa57iivH9E1dWVAnrjoDuAHJ+0ayndVr0iBdOdVm6esRQYjfK8TCnpDVh
oeTSi6NOMEwwGgYDVR0RBBMwEYIJbG9jYWxob3N0hwR/AAABMA8GA1UdEwEB/wQF
MAMBAf8wHQYDVR0OBBYEFLPe+iRqpHoC0dkTtEsulhgf7YCJMAoGCCqGSM49BAMC
A0gAMEUCIQCK9pnEXWptF9G/qRe3nE2rcmYgIyoz6c0AmS+LkvlO5gIgD5yVHG9H
Fk9sS1L7C1aB+7gCp6LaXlvduDcPi+u+tdA=
-----END CERTIFICATE-----
";

    const GEN_CERT_PEM: &[u8] = b"\
-----BEGIN CERTIFICATE-----
MIIBaDCCAQ6gAwIBAgICEAEwCgYIKoZIzj0EAwIwFDESMBAGA1UEAwwJbG9jYWxo
b3N0MCAXDTIwMDEwMTAwMDAwMFoYDzIwNTcwMTEyMTMwODI0WjAUMRIwEAYDVQQD
DAlsb2NhbGhvc3QwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAQSsTF3OT1VGOjX
vCR7x14J3pBrnuKK8f0TV1ZUCeuOgO4Acn7RrKd1WvSIF051Wbp6xFBiN8rxMKek
NWGh5NKLo04wTDAaBgNVHREEEzARgglsb2NhbGhvc3SHBH8AAAEwDwYDVR0TAQH/
BAUwAwEB/zAdBgNVHQ4EFgQUs976JGqkegLR2RO0Sy6WGB/tgIkwCgYIKoZIzj0E
AwIDSAAwRQIgNwxy9iRr97pczShedEaQOv05GuStGwCZhk2WNAH09p4CIQDjSAQm
sfZaGAD+N7syXUIuw1/8yaZK1CdZjzzF+Krx4w==
-----END CERTIFICATE-----
";

    #[test]
    fn icmp_codec_and_localized_ping_parsing() {
        for (raw, want) in [
            ("203.0.113.1", Some("203.0.113.1")),
            ("203.0.113.1:443", Some("203.0.113.1")),
            ("example.com:8080", Some("example.com")),
            ("2001:4860:4860::8888", Some("2001:4860:4860::8888")),
            ("[2001:db8::1]:443", Some("2001:db8::1")),
            ("icmp://1.1.1.1/", Some("1.1.1.1")),
            ("user@example.com", None),
            ("", None),
        ] {
            assert_eq!(extract_icmp_host(raw), want, "input={raw}");
        }

        let req4 = build_icmp_echo_request(false, 0x1234, 7, &ICMP_ECHO_MAGIC);
        assert_eq!(req4[0], 8);
        assert_eq!(icmp_checksum(&req4), 0);

        let mut rep4 = req4;
        rep4[0] = 0;
        assert!(parse_icmp_echo_reply(false, &rep4, 7, &ICMP_ECHO_MAGIC));
        assert!(!parse_icmp_echo_reply(false, &rep4, 8, &ICMP_ECHO_MAGIC));

        let mut with_ip = vec![0x45u8; 20];
        with_ip.extend_from_slice(&rep4);
        assert!(parse_icmp_echo_reply(false, &with_ip, 7, &ICMP_ECHO_MAGIC));

        let mut rep6 = build_icmp_echo_request(true, 0, 42, &ICMP_ECHO_MAGIC);
        rep6[0] = 129;
        assert!(parse_icmp_echo_reply(true, &rep6, 42, &ICMP_ECHO_MAGIC));

        assert_eq!(parse_ping_output("64 bytes from 1.1.1.1: icmp_seq=1 ttl=57 time=14.6 ms\n"), Some(15));
        assert_eq!(parse_ping_output("Reply from 127.0.0.1: bytes=32 time<1ms TTL=128\r\n"), Some(0));
        assert_eq!(parse_ping_output("来自 223.5.5.5 的回复: 字节=32 时间=23ms TTL=116\r\n"), Some(23));
        assert_eq!(parse_ping_output("来自 ::1 的回复: 时间<1ms\r\n"), Some(0));
    }

    #[test]
    fn jitter_and_x509_and_http_parsers() {
        let mut jitter = JitterEstimator::default();
        assert_eq!(jitter.update(-1), None);
        assert_eq!(jitter.update(20), None);
        assert_eq!(jitter.update(52), Some(2));
        assert_eq!(jitter.update(-1), None);
        assert_eq!(jitter.update(52), Some(2));
        for _ in 0..60 {
            let _ = jitter.update(52);
        }
        assert_eq!(jitter.update(52), Some(0));

        let utc = CertificateDer::from_pem_slice(UTC_CERT_PEM).unwrap();
        let gen = CertificateDer::from_pem_slice(GEN_CERT_PEM).unwrap();
        assert_eq!(cert_not_after_unix(utc.as_ref()), Some(2_111_490_504));
        assert_eq!(cert_not_after_unix(gen.as_ref()), Some(2_746_530_504));
        assert_eq!(cert_days_at(utc.as_ref(), 2_111_490_504 - 68 * 86_400 - 3600), Some(68));
        assert_eq!(cert_days_at(utc.as_ref(), 2_111_490_504 + 1), Some(-1));
        assert_eq!(cert_days_at(utc.as_ref(), 2_111_490_504 + 2 * 86_400 + 10), Some(-3));
        assert_eq!(parse_asn1_utc(0x17, b"700101000000Z"), Some(0));
        assert_eq!(parse_asn1_utc(0x18, b"20240229120000Z"), Some(1_709_208_000));
        assert_eq!(parse_asn1_utc(0x18, b"20230229120000Z"), None);
        for cut in 0..utc.as_ref().len().min(64) {
            let _ = cert_not_after_unix(&utc.as_ref()[..cut]);
        }
        assert_eq!(cert_not_after_unix(&[0x30, 0x80, 0x00, 0x00]), None);

        let parsed = parse_target_url("https://example.com:8443/api/health?x=1#top").unwrap();
        assert!(parsed.tls && parsed.host == "example.com" && parsed.host_header == "example.com:8443");
        assert_eq!((parsed.port, parsed.path.as_str()), (8443, "/api/health?x=1"));
        let v6 = parse_target_url("http://[2001:db8::1]/").unwrap();
        assert!(!v6.tls && v6.host == "2001:db8::1" && v6.host_header == "[2001:db8::1]" && v6.port == 80);
        assert!(parse_target_url("http://user@example.com/").is_none());
        assert!(parse_target_url("http://example.com/\r\nX: 1").is_none());
        assert!(parse_target_url("ftp://example.com/").is_none());
        assert_eq!(parse_http_status(b"HTTP/1.1 204 No Content\r\n\r\n"), Some(204));
        assert_eq!(parse_http_status(b"HTTP/1.0 503 Unavailable\r\n\r\n"), Some(503));
        assert_eq!(parse_http_status(b"BAD 200 OK\r\n\r\n"), None);
        assert_eq!(parse_http_status(b"HTTP/1.1 999 Bad\r\n\r\n"), None);
        assert!(body_contains_keyword(b"3\r\nhel\r\n6\r\nlo-rp!\r\n0\r\n\r\n", b"hello-rp!", true));
    }

    #[tokio::test]
    async fn ssrf_policy_and_http_https_probes_end_to_end() {
        let _ = rustls::crypto::ring::default_provider().install_default();

        let tcp_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_addr = tcp_srv.local_addr().unwrap();
        tokio::spawn(async move { while tcp_srv.accept().await.is_ok() {} });
        assert_eq!(tcp_ping(&tcp_addr.to_string(), false).await, Some(-1));
        assert!(tcp_ping(&tcp_addr.to_string(), true).await.unwrap() >= 0);
        assert_eq!(tcp_ping("10.0.0.1:80", false).await, Some(-1));
        assert_eq!(icmp_ping("127.0.0.1", false).await, Some(-1));
        assert!(icmp_ping("127.0.0.1:443", true).await.unwrap() >= 0);

        let http_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_srv.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = http_srv.accept().await {
                let mut req = [0u8; 512];
                let n = s.read(&mut req).await.unwrap_or(0);
                let reply = if String::from_utf8_lossy(&req[..n]).starts_with("GET /500 ") {
                    &b"HTTP/1.1 500 Err\r\nContent-Length: 5\r\n\r\nfault"[..]
                } else {
                    &b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\nstatus=healthy"[..]
                };
                let _ = s.write_all(reply).await;
            }
        });

        let mut roots = rustls::RootCertStore::empty();
        let ca = CertificateDer::from_pem_slice(
            b"-----BEGIN CERTIFICATE-----\n\
MIIBhzCCAS2gAwIBAgIUWiFVBT4cWbTSfuG9rtgfqIPKHSYwCgYIKoZIzj0EAwIw\n\
ETEPMA0GA1UEAwwGVGVzdENBMB4XDTI2MTIwMTE0NDQ1MVoXDTQ2MTEyNjE0NDQ1\n\
MVowETEPMA0GA1UEAwwGVGVzdENBMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE\n\
g+I8yzfddeYsb0d+wGUU9UFF6pD4kzzM/df91SSSOPYSQXeOrK2U8vpCijMoa6c2\n\
o353s6xJf8z5N5XRs/75MKNjMGEwHQYDVR0OBBYEFIGZFS+9CUqKi6zYWvaJqZiJ\n\
HFYqMB8GA1UdIwQYMBaAFIGZFS+9CUqKi6zYWvaJqZiJHFYqMA8GA1UdEwEB/wQF\n\
MAMBAf8wDgYDVR0PAQH/BAQDAgEGMAoGCCqGSM49BAMCA0gAMEUCIFCCeMFDGqpx\n\
IanTT9v9izDA8ghw/++XCW+xXEzwEG6YAiEA+bJD4wiQgXdUE04ebjHd9wivtY43\n\
fmnA/nslrOwEVUw=\n\
-----END CERTIFICATE-----\n",
        )
        .unwrap();
        roots.add(ca).unwrap();
        let cfg = Arc::new(rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth());

        let task = PingTask {
            id: 7,
            target: format!("http://{http_addr}/ok"),
            interval: 60,
            kind: "http".into(),
            expect_code: 0,
            expect_keyword: "healthy".into(),
        };
        assert_eq!(execute_probe(&task, false, &cfg).await.unwrap().latency_ms, -1);
        let ok = execute_probe(&task, true, &cfg).await.unwrap();
        assert!(ok.latency_ms >= 0 && ok.status_code == Some(200) && ok.cert_days.is_none() && ok.chain_ok.is_none());
        let miss = execute_probe(&PingTask { expect_keyword: "nope".into(), ..task.clone() }, true, &cfg).await.unwrap();
        assert!(miss.latency_ms == -1 && miss.status_code == Some(200));
        let err_t = PingTask { target: format!("http://{http_addr}/500"), expect_keyword: String::new(), ..task };
        assert_eq!(execute_probe(&err_t, true, &cfg).await.unwrap().latency_ms, -1);
        assert!(execute_probe(&PingTask { expect_code: 500, ..err_t }, true, &cfg).await.unwrap().latency_ms >= 0);

        let leaf = CertificateDer::from_pem_slice(
            b"-----BEGIN CERTIFICATE-----\n\
MIIBujCCAWCgAwIBAgIUFneQ1KuZ6FGyh8Wo5NH7layBSwUwCgYIKoZIzj0EAwIw\n\
ETEPMA0GA1UEAwwGVGVzdENBMB4XDTI2MTIwMTE0NDQ1MVoXDTM2MTEyODE0NDQ1\n\
MVowFDESMBAGA1UEAwwJbG9jYWxob3N0MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcD\n\
QgAEj/A+bLdYCxFSt7H6V7xumuNZEtVmMnWgEx8+wg8mD0kq70dBJnUhGk5OqdCe\n\
6RZUwaVF3SSNfbVu8DWKYyyXd6OBkjCBjzAMBgNVHRMBAf8EAjAAMA4GA1UdDwEB\n\
/wQEAwIHgDATBgNVHSUEDDAKBggrBgEFBQcDATAaBgNVHREEEzARgglsb2NhbGhv\n\
c3SHBH8AAAEwHQYDVR0OBBYEFApJMWIKu17ikI83J8uuiw1J2eYJMB8GA1UdIwQY\n\
MBaAFIGZFS+9CUqKi6zYWvaJqZiJHFYqMAoGCCqGSM49BAMCA0gAMEUCICY9dQDI\n\
I9RBTwYi4LR5m/GHUPn1Bh11Sena8sAv+Z0IAiEA2Tcnw1v+yz7P+Sof6j+3E+VY\n\
HNXCIH3noDzEfjEeWQE=\n\
-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let key = PrivateKeyDer::from_pem_slice(
            b"-----BEGIN PRIVATE KEY-----\n\
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgScy8bIoUO7V/A2u6\n\
EmBz1n8qvcjqeH+GM9712AMRvOShRANCAASP8D5st1gLEVK3sfpXvG6a41kS1WYy\n\
daATHz7CDyYPSSrvR0EmdSEaTk6p0J7pFlTBpUXdJI19tW7wNYpjLJd3\n\
-----END PRIVATE KEY-----\n",
        )
        .unwrap();
        let srv_cfg = Arc::new(
            rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![leaf.clone()], key).unwrap(),
        );
        let acceptor = TlsAcceptor::from(srv_cfg);
        let tls_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_addr = tls_srv.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = tls_srv.accept().await {
                let acc = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls) = acc.accept(tcp).await {
                        let mut buf = [0u8; 512];
                        let _ = tls.read(&mut buf).await;
                        let _ = tls.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 9\r\n\r\ntls-ready").await;
                        let _ = tls.shutdown().await;
                    }
                });
            }
        });

        let https_t = PingTask {
            id: 42,
            target: format!("https://{tls_addr}/probe"),
            interval: 60,
            kind: "http".into(),
            expect_code: 201,
            expect_keyword: "tls-ready".into(),
        };
        let tls_out = execute_probe(&https_t, true, &cfg).await.unwrap();
        assert!(tls_out.latency_ms >= 0 && tls_out.status_code == Some(201) && tls_out.cert_days.is_some());
        assert_eq!(tls_out.chain_ok, Some(false));

        let empty_cfg = Arc::new(
            rustls::ClientConfig::builder().with_root_certificates(rustls::RootCertStore::empty()).with_no_client_auth(),
        );
        let untrusted = execute_probe(&https_t, true, &empty_cfg).await.unwrap();
        assert!(untrusted.latency_ms == -1 && untrusted.chain_ok == Some(false));

        let root_cert = CertificateDer::from_pem_slice(UTC_CERT_PEM).unwrap();
        assert!(cert_is_self_issued(root_cert.as_ref()));
        assert!(!cert_is_self_issued(leaf.as_ref()));
        assert!(peer_chain_complete(std::slice::from_ref(&root_cert)));
        assert!(!peer_chain_complete(std::slice::from_ref(&leaf)));
        assert!(peer_chain_complete(&[leaf, root_cert]));
    }
}
