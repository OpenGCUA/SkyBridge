use anyhow::Result;
use clap::Parser;
use sky_bridge::route_watchdog::run_route_watchdog;
use sky_bridge::{init_bridge_certs, start_bridge_daemon, BridgeCli};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = BridgeCli::parse();
    init_tracing(cli.json_logs);

    if cli.route_watchdog {
        return run_route_watchdog(&cli.watchdog_socket, cli.split_tls_addr.port()).await;
    }

    if cli.init_certs {
        let bundle = init_bridge_certs(cli.cert_dir.as_deref())?;
        info!(
            cert_dir = %bundle.cert_dir.display(),
            ca_cert = %bundle.ca_cert_path.display(),
            leaf_cert = %bundle.leaf_cert_path.display(),
            leaf_key = %bundle.leaf_key_path.display(),
            newly_generated = bundle.newly_generated,
            "pure-Rust rcgen local TLS certificates ready"
        );
        return Ok(());
    }

    let daemon = start_bridge_daemon(cli).await?;
    wait_for_shutdown_signal().await;
    daemon.shutdown().await;
    info!("sky-bridge shutting down cleanly");
    Ok(())
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn init_tracing(json_logs: bool) {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,webrtc=warn,SCTP=warn"));

    if json_logs {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .json()
            .with_target(true)
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_target(true)
            .compact()
            .try_init();
    }
}
