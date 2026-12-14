// SPDX-License-Identifier: MIT OR Apache-2.0

use super::config::AuthConfig;
use async_nats::ConnectOptions;
use harnx_nats_common::connect::NatsEndpoint;

pub(super) async fn connect(config: &mut AuthConfig) -> anyhow::Result<async_nats::Client> {
    let endpoint = NatsEndpoint {
        url: config.nats_url.clone(),
        tls: config.nats_tls,
        ignore_discovered_servers: config.nats_ignore_discovered_servers,
        tls_ca: config.nats_tls_ca.take(),
        tls_cert: config.nats_tls_cert.take(),
        tls_key: config.nats_tls_key.take(),
        ..Default::default()
    };
    let options = tokio::task::spawn_blocking(move || endpoint.connect_options())
        .await
        .map_err(|_| anyhow::anyhow!("configure review NATS TLS"))?
        .map_err(|_| anyhow::anyhow!("configure review NATS TLS"))?;
    let options = credentials(config, options).await?;
    options
        .connect(&config.nats_url)
        .await
        .map_err(|_| anyhow::anyhow!("connect review NATS"))
}
async fn credentials(
    config: &AuthConfig,
    options: ConnectOptions,
) -> anyhow::Result<ConnectOptions> {
    match &config.nats_credentials_file {
        Some(path) => options
            .credentials_file(path)
            .await
            .map_err(|_| anyhow::anyhow!("read review NATS credentials")),
        None => Ok(options),
    }
}
