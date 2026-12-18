use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use rustls::RootCertStore;
use rustls_pki_types::ServerName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use uuid::Uuid;
use webrtc::peer_connection::configuration::RTCConfiguration;

use sky_bridge_protocol::{
    BootstrapAnswerEnvelope, BootstrapOfferEnvelope, BootstrapSessionOffer, ClientEvent,
    GatewayConfig, MAX_ACCEPTED_LEAF_VALIDITY_DAYS, PerAppSplitProxy, PerAppSplitProxyConfig,
    SessionHandle, SkyBridgeAgentBackend, SkyBridgeSessionHandler, Socks5LoopbackProxy, axum_router,
    ensure_local_tls_certs, lookup_local_tcp_owner, parse_cert_chain_pem,
    parse_x509_validity_unix,
};

struct NoopBackend;
struct NoopSession;

#[async_trait]
impl SkyBridgeAgentBackend for NoopBackend {
    async fn on_session_started(
        &self,
        _session_id: String,
        _offer: BootstrapSessionOffer,
        _handle: SessionHandle,
    ) -> Result<Arc<dyn SkyBridgeSessionHandler>> {
        Ok(Arc::new(NoopSession))
    }
}

#[async_trait]
impl SkyBridgeSessionHandler for NoopSession {
    async fn on_event(&self, _event: ClientEvent) -> Result<()> {
        Ok(())
    }
}

fn build_ca_trusting_tls_connector(ca_pem: &str) -> Result<TlsConnector> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    for cert in parse_cert_chain_pem(ca_pem)? {
        roots.add(cert)?;
    }
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(cfg)))
}

async fn create_real_webrtc_offer_json() -> Result<String> {
    let api = sky_bridge_protocol::webrtc_peer::build_webrtc_api()?;
    let pc = api
        .new_peer_connection(RTCConfiguration::default())
        .await?;
    let _dc = pc
        .create_data_channel(
            "skydive-events",
            Some(webrtc::data_channel::data_channel_init::RTCDataChannelInit {
                ordered: Some(true),
                negotiated: Some(0),
                ..Default::default()
            }),
        )
        .await?;
    let offer = pc.create_offer(None).await?;
    let mut gather = pc.gathering_complete_promise().await;
    pc.set_local_description(offer).await?;
    let _ = tokio::time::timeout(Duration::from_secs(3), gather.recv()).await;
    let sdp = pc
        .local_description()
        .await
        .ok_or_else(|| anyhow!("missing local offer SDP"))?
        .sdp;
    let _ = pc.close().await;

    let env = BootstrapOfferEnvelope {
        session: sky_bridge_protocol::events::BootstrapSessionWire {
            context: "<environment_context>test</environment_context>".to_string(),
            reasoning_effort: "medium".to_string(),
            ..Default::default()
        },
        transport: sky_bridge_protocol::events::BootstrapTransportOfferWire {
            transport_type: "webrtc".to_string(),
            dcid: 0,
            sdp,
            instant_connect: Some(true),
        },
    };
    Ok(serde_json::to_string(&env)?)
}

async fn send_http11_over_tls<S>(
    tls_connector: &TlsConnector,
    stream: S,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<(u16, String)>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let server_name = ServerName::try_from("chatgpt.com".to_string())?;
    let mut tls = tls_connector.connect(server_name, stream).await?;

    let req = if let Some(b) = body {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: chatgpt.com\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
            b.len()
        )
    } else {
        format!("{method} {path} HTTP/1.1\r\nHost: chatgpt.com\r\nConnection: close\r\n\r\n")
    };

    tls.write_all(req.as_bytes()).await?;
    tls.flush().await?;

    let mut raw = Vec::new();
    tls.read_to_end(&mut raw).await?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| anyhow!("invalid HTTP/1.1 response: {text}"))?;
    let status_line = head.lines().next().unwrap_or("");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow!("missing HTTP status code in `{status_line}`"))?
        .parse()?;
    Ok((status_code, resp_body.to_string()))
}

async fn socks5_connect_domain(
    socks_addr: SocketAddr,
    domain: &str,
    port: u16,
) -> Result<TcpStream> {
    let mut stream = TcpStream::connect(socks_addr).await?;
    // Greeting: SOCKS5, 1 method (NO AUTH = 0x00)
    stream.write_all(&[0x05, 0x01, 0x00]).await?;
    let mut greet_resp = [0u8; 2];
    stream.read_exact(&mut greet_resp).await?;
    assert_eq!(greet_resp, [0x05, 0x00]);

    // CONNECT domain:port (ATYP = 0x03)
    let mut req = Vec::with_capacity(7 + domain.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00, 0x03, domain.len() as u8]);
    req.extend_from_slice(domain.as_bytes());
    req.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&req).await?;

    let mut resp = [0u8; 10];
    stream.read_exact(&mut resp).await?;
    assert_eq!(resp[0], 0x05);
    assert_eq!(resp[1], 0x00, "SOCKS5 CONNECT failed with code {}", resp[1]);
    Ok(stream)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_per_app_libproc_split_proxy_socks5_and_external_curl_passthrough() -> Result<()> {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    // 1. Generate pure-Rust rcgen CA + 90-day chatgpt.com leaf cert in isolated temp folder
    let cert_dir = std::env::temp_dir().join(format!("skydive_cert_test_{}", Uuid::new_v4()));
    let bundle = ensure_local_tls_certs(&cert_dir)?;
    assert!(bundle.newly_generated);
    assert!(bundle.ca_cert_path.exists());
    assert!(bundle.leaf_cert_path.exists());
    assert!(bundle.leaf_key_path.exists());

    // Verify 90-day leaf validity (`<= 180` days) and OpenSSL chain verification!
    let leaf_der_chain = parse_cert_chain_pem(&bundle.leaf_cert_pem)?;
    let (nb, na) = parse_x509_validity_unix(leaf_der_chain[0].as_ref())?;
    let validity_days = (na - nb) / 86_400;
    assert!(
        (89..=91).contains(&validity_days) && validity_days <= MAX_ACCEPTED_LEAF_VALIDITY_DAYS,
        "expected ~90-day leaf cert validity, got {validity_days} days"
    );
    let verify_out = Command::new("/usr/bin/openssl")
        .args([
            "verify",
            "-CAfile",
            bundle.ca_cert_path.to_str().unwrap(),
            bundle.leaf_cert_path.to_str().unwrap(),
        ])
        .output()?;
    assert!(
        verify_out.status.success(),
        "openssl verify failed: {}",
        String::from_utf8_lossy(&verify_out.stderr)
    );

    // Idempotency check: second call reuses existing certs without regenerating
    let bundle_reused = ensure_local_tls_certs(&cert_dir)?;
    assert!(!bundle_reused.newly_generated);
    assert_eq!(bundle_reused.ca_cert_pem, bundle.ca_cert_pem);

    let tls_acceptor = bundle.build_tls_acceptor()?;
    let tls_connector = build_ca_trusting_tls_connector(&bundle.ca_cert_pem)?;

    let router = axum_router(Arc::new(NoopBackend), GatewayConfig::default());

    // 2. Start PerAppSplitProxy intercepting ONLY our current test process PID + "Skydive"
    let self_pid = std::process::id();
    let mut intercept_pids = HashSet::new();
    intercept_pids.insert(self_pid);

    let split_proxy = PerAppSplitProxy::spawn(
        PerAppSplitProxyConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            bind_ipv6_loopback: false,
            intercept_processes: vec!["Skydive".to_string()],
            intercept_pids,
            passthrough_upstream_host: "chatgpt.com".to_string(),
            passthrough_upstream_port: 443,
            passthrough_upstream_override: None,
            dns_servers: sky_bridge_protocol::proxy::default_public_dns_servers(),
        },
        tls_acceptor.clone(),
        router.clone(),
    )
    .await?;

    // 3. Start Socks5LoopbackProxy on ephemeral localhost port
    let socks_proxy = Socks5LoopbackProxy::spawn(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        tls_acceptor,
        router,
    )
    .await?;

    // Verify direct Darwin `libproc` lookup identifies our connected socket's PID!
    {
        let probe_sock = TcpStream::connect(split_proxy.primary_addr).await?;
        let local_port = probe_sock.local_addr()?.port();
        let owner = lookup_local_tcp_owner(local_port, split_proxy.primary_addr.port())
            .expect("Darwin libproc must identify local TCP socket owner");
        assert_eq!(owner.pid, self_pid);
        assert!(!owner.process_name.is_empty());
        drop(probe_sock);
    }

    let offer_json = create_real_webrtc_offer_json().await?;

    // 4a. In-process client (matching PID) via PerAppSplitProxy TLS (`SNI=chatgpt.com`)
    //     -> hits local Skydive router (`dot_local_01` & `HTTP 201 Created`)!
    {
        let tcp1 = TcpStream::connect(split_proxy.primary_addr).await?;
        let (status, body) = send_http11_over_tls(
            &tls_connector,
            tcp1,
            "GET",
            "/backend-api/tbo/primary",
            None,
        )
        .await?;
        assert_eq!(status, 200);
        let v: serde_json::Value = serde_json::from_str(body.trim())?;
        assert_eq!(v["selection"]["aeon_id"], "dot_local_01");

        let tcp2 = TcpStream::connect(split_proxy.primary_addr).await?;
        let (status2, body2) = send_http11_over_tls(
            &tls_connector,
            tcp2,
            "POST",
            "/realtime/sd?dcid=0",
            Some(&offer_json),
        )
        .await?;
        assert_eq!(status2, 201, "expected HTTP 201 Created, got {status2}: {body2}");
        let ans: BootstrapAnswerEnvelope = serde_json::from_str(body2.trim())?;
        assert!(ans.session.id.starts_with("sess_"));
        assert!(ans.transport.sdp.contains("\r\na=candidate:"));
    }

    // 4b. In-process client via Socks5LoopbackProxy (`CONNECT chatgpt.com:443`)
    //     -> hits local Skydive router in-memory (`dot_local_01` & `HTTP 201 Created`)!
    {
        let s1 = socks5_connect_domain(socks_proxy.listen_addr, "chatgpt.com", 443).await?;
        let (status, body) =
            send_http11_over_tls(&tls_connector, s1, "GET", "/backend-api/tbo/primary", None)
                .await?;
        assert_eq!(status, 200);
        let v: serde_json::Value = serde_json::from_str(body.trim())?;
        assert_eq!(v["selection"]["aeon_id"], "dot_local_01");

        let s2 = socks5_connect_domain(socks_proxy.listen_addr, "chatgpt.com", 443).await?;
        let (status2, body2) = send_http11_over_tls(
            &tls_connector,
            s2,
            "POST",
            "/realtime/sd?dcid=0",
            Some(&offer_json),
        )
        .await?;
        assert_eq!(status2, 201);
        let ans: BootstrapAnswerEnvelope = serde_json::from_str(body2.trim())?;
        assert!(ans.transport.sdp.contains("\r\na=candidate:"));
        assert!(socks_proxy.stats.local_routed_connections.load(Ordering::Relaxed) >= 2);
    }

    // 4c. External `/usr/bin/curl` (different PID `/usr/bin/curl`, WITHOUT `-k` and WITHOUT trusting our local CA!)
    //     -> `libproc` detects `/usr/bin/curl != Skydive`, resolves real `chatgpt.com:443` via UDP DNS,
    //        splices raw L4 TCP straight to Cloudflare/OpenAI, and `/usr/bin/curl` validates real `chatgpt.com`'s
    //        public TLS certificate with ZERO certificate errors!
    let split_port = split_proxy.primary_addr.port();
    let connect_to_arg = format!("chatgpt.com:443:127.0.0.1:{split_port}");

    let connect_to_1 = connect_to_arg.clone();
    let curl_out = tokio::task::spawn_blocking(move || {
        Command::new("/usr/bin/curl")
            .args([
                "-sS",
                "-o",
                "/dev/null",
                "-w",
                "%{http_code}",
                "--max-time",
                "15",
                "--connect-to",
                &connect_to_1,
                "https://chatgpt.com/robots.txt",
            ])
            .output()
    })
    .await?
    .context("failed spawning /usr/bin/curl")?;

    let stderr_str = String::from_utf8_lossy(&curl_out.stderr);
    let http_code_str = String::from_utf8_lossy(&curl_out.stdout).trim().to_string();
    assert!(
        curl_out.status.success(),
        "/usr/bin/curl exited with {:?} (http_code={http_code_str}, stderr={stderr_str})",
        curl_out.status
    );
    let code_num: u16 = http_code_str
        .parse()
        .with_context(|| format!("unexpected curl http_code `{http_code_str}`"))?;
    assert!(
        matches!(code_num, 200 | 301 | 302 | 307 | 308 | 403),
        "expected valid Cloudflare/OpenAI HTTP status from real chatgpt.com:443, got {code_num}"
    );
    assert!(
        split_proxy
            .stats
            .intercepted_connections
            .load(Ordering::Relaxed)
            >= 2
    );
    assert!(
        split_proxy
            .stats
            .passthrough_connections
            .load(Ordering::Relaxed)
            >= 1,
        "expected >= 1 raw L4 passthrough connection for /usr/bin/curl"
    );

    // Also verify `/backend-api/tbo/primary` via `/usr/bin/curl` does NOT return our local `dot_local_01`!
    let curl_body_out = tokio::task::spawn_blocking(move || {
        Command::new("/usr/bin/curl")
            .args([
                "-sS",
                "--max-time",
                "15",
                "--connect-to",
                &connect_to_arg,
                "https://chatgpt.com/backend-api/tbo/primary",
            ])
            .output()
    })
    .await??;
    assert!(curl_body_out.status.success());
    let upstream_body = String::from_utf8_lossy(&curl_body_out.stdout);
    assert!(
        !upstream_body.contains("dot_local_01"),
        "/usr/bin/curl must reach upstream chatgpt.com, not local dot_local_01!"
    );

    split_proxy.abort();
    socks_proxy.abort();
    let _ = std::fs::remove_dir_all(&cert_dir);
    Ok(())
}
