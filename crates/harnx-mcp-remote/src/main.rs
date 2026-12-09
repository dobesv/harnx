use std::time::Duration;

use clap::Parser;
use harnx_mcp_remote::cli;
use harnx_mcp_remote::native;
use harnx_mcp_remote::server::RemoteProxyServer;
use harnx_telemetry::TelemetryOptions;
use rmcp::ServiceExt;
use tokio_util::sync::CancellationToken;

/// Dependency payload targets that must never reach OTLP in client-credentials
/// mode, regardless of how broad the user's `RUST_LOG` is. rmcp logs MCP
/// payloads at INFO/WARN and reqwest/hyper carry request bodies, so severity
/// is not a secrecy boundary here. OTLP rejects spans and events from these
/// targets and their descendants independently of `RUST_LOG`.
const OTEL_EXCLUDED_TARGETS: &[&str] = &["rmcp", "reqwest", "hyper", "hyper_util"];

fn main() -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = rt.block_on(async_main());
    // Tokio stdio can leave a blocking read alive; bound runtime shutdown.
    rt.shutdown_timeout(Duration::from_secs(1));
    result
}

async fn async_main() -> anyhow::Result<()> {
    // Parse before logging/telemetry: client-credentials mode changes both
    // policies, and clap's own error output never touches the logger.
    let cli = cli::Cli::parse();

    // Mode selection. clap has already rejected the R6 combinations
    // (--mcp-stdio or --enable-tool with --credentials-key-file, and
    // --enable-tool with --mcp-stdio).
    //
    // Native NATS mode: per-user credentials, connect pages and per-user
    // registrations, selected only by --credentials-key-file. The shared
    // runner owns metrics, healthz, telemetry and SIGTERM handling in this
    // mode, so this branch must not initialize any of them first.
    if cli.credentials_key_file.is_some() {
        // Native mode's entry rejects the mixed native+OAuth invocation
        // before its own raw-URL startup log (B3).
        return native::run_native_mode(cli).await;
    }

    // The stdio proxy (--mcp-stdio) and shared NATS mode (the default)
    // share logging and telemetry init, so the client-credentials secrecy
    // rules hold in both.
    let telemetry = init_logging_and_telemetry(&cli)?;
    let result = if cli.mcp_stdio {
        run(&cli).await
    } else {
        harnx_mcp_remote::shared_nats::run(&cli, || log_startup(&cli)).await
    };
    telemetry.shutdown().await;
    result
}

fn init_logging_and_telemetry(cli: &cli::Cli) -> anyhow::Result<harnx_telemetry::TelemetryGuard> {
    let client_credentials = cli.oauth_token_url.is_some();
    if client_credentials {
        // Client-credentials mode owns the stderr boundary: dependency
        // payload logs are never allowed through, whatever the user set
        // HARNX_LOG_FILTER to. Only app-owned (harnx*) targets pass; their
        // messages are static and never contain the configured OAuth URLs.
        let mut settings = harnx_core::logging::settings(harnx_core::logging::LogSink::Stderr);
        settings.filter = "harnx".to_string();
        let _ = harnx_core::logging::init_with(settings)?;
    } else {
        let _ = harnx_core::logging::init(harnx_core::logging::LogSink::Stderr);
    }

    if client_credentials {
        harnx_telemetry::init_telemetry_with_options(
            "harnx-mcp-remote",
            &TelemetryOptions {
                exclude_targets: OTEL_EXCLUDED_TARGETS
                    .iter()
                    .map(|target| target.to_string())
                    .collect(),
            },
        )
    } else {
        harnx_telemetry::init_telemetry("harnx-mcp-remote")
    }
}

/// Startup log line, split by mode. Client-credentials mode never logs the
/// configured URLs (either can carry an embedded credential); its short-lived
/// span doubles as the OTLP positive control for that mode's exclusion
/// policy — app-owned, static and safe, so it must arrive at the collector.
fn log_startup(cli: &cli::Cli) {
    if cli.oauth_token_url.is_some() {
        log::info!(
            "harnx-mcp-remote v{}: starting in client-credentials mode",
            env!("CARGO_PKG_VERSION")
        );
        drop(tracing::info_span!(
            target: "harnx_mcp_remote",
            "client_credentials_proxy_started"
        ));
    } else if cli.mcp_stdio {
        log::info!(
            "harnx-mcp-remote v{}: starting, proxying to {}",
            env!("CARGO_PKG_VERSION"),
            log_origin(&cli.url)
        );
    } else {
        log::info!(
            "harnx-mcp-remote v{}: starting shared NATS mode for {}",
            env!("CARGO_PKG_VERSION"),
            log_origin(&cli.url)
        );
    }
}

/// The part of `--url` that is safe to log: scheme, host and port. Some
/// providers take the API key in the query string (`?access_token=`) or the
/// path, and userinfo carries a password, so none of those are logged.
/// Only `http`/`https` URLs are reduced to an origin; anything else (such as
/// `blob:https://host/...`, whose origin is the inner URL's) is not named.
fn log_origin(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .map(|url| url.origin().ascii_serialization())
        .filter(|origin| origin != "null")
        .unwrap_or_else(|| "the configured upstream".to_owned())
}

async fn run(cli: &cli::Cli) -> anyhow::Result<()> {
    // Compile the message patch flags first: a bad expression exits non-zero
    // before metrics, healthz or any upstream connection.
    let server = RemoteProxyServer::new(cli.clone())?;

    // Initialize metrics if configured via --metrics-addr or HARNX_METRICS_ADDR env.
    let flags = harnx_metrics::MetricsFlags {
        metrics_addr: cli.metrics_addr.clone(),
    };
    harnx_metrics::init(&flags)?;

    // Initialize healthz if configured via --healthz-addr or HARNX_HEALTHZ_ADDR env.
    let healthz_flags = harnx_healthz::HealthzFlags {
        healthz_addr: cli.healthz_addr.clone(),
    };
    let readiness = harnx_healthz::init(&healthz_flags).await?;

    log_startup(cli);
    log::info!(
        "tool result output policy: {} (stdio proxy: originals are not retained)",
        cli.output.policies().describe()
    );

    let transport = rmcp::transport::stdio();
    let serve_ct = CancellationToken::new();
    let shutdown = harnx_nats_common::shutdown::cancel_token_on_shutdown_signal();

    // Signal readiness when stdio transport starts serving.
    if let Some(ref r) = readiness {
        r.ready();
    }

    tokio::select! {
        service = server.serve_with_ct(transport, serve_ct.clone()) => {
            let service = service?;
            shutdown.cancelled().await;
            if let Some(ref r) = readiness {
                r.not_ready();
            }
            service.service().shutdown_remote().await?;
            service.cancel().await?;
        }
        _ = shutdown.cancelled() => {
            // SIGTERM/SIGINT before initialize completes: cancel the in-progress
            // rmcp initialize wait and exit cleanly.
            if let Some(ref r) = readiness {
                r.not_ready();
            }
            serve_ct.cancel();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::log_origin;

    #[test]
    fn log_origin_drops_userinfo_path_query_and_fragment() {
        harnx_core::require_nextest();
        assert_eq!(
            log_origin("https://user:pw@mcp.example.com:8443/v1/key-123/mcp?access_token=t#f"),
            "https://mcp.example.com:8443"
        );
        assert_eq!(log_origin("http://127.0.0.1:9/mcp"), "http://127.0.0.1:9");
    }

    #[test]
    fn log_origin_never_echoes_unparseable_or_non_http_urls() {
        harnx_core::require_nextest();
        assert_eq!(log_origin("not a url ?token=x"), "the configured upstream");
        assert_eq!(
            log_origin("data:text/plain,secret"),
            "the configured upstream"
        );
        assert_eq!(
            log_origin("blob:https://mcp.example.com/key-123"),
            "the configured upstream"
        );
    }
}
