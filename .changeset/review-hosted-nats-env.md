---
harnx: minor
---
Breaking change: hosted (`--auth-config`) harnx-review now connects to NATS through the `HARNX_NATS_*` environment variables, like local mode and every other harnx NATS client. The `nats_url`, `nats_credentials_file`, `nats_tls`, `nats_tls_ca`, `nats_tls_cert`, `nats_tls_key`, `nats_replicas` and `nats_ignore_discovered_servers` auth config keys are gone, and startup fails with a message naming the move if any of them remain. NATS `.creds` file authentication is no longer supported; use `HARNX_NATS_TOKEN` or TLS client certificates. Connection failures print a fixed message without the URL, token or underlying error.
