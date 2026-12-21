// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{future::Future, path::PathBuf, process::ExitCode};

use sha2::{Digest, Sha256};

pub fn run_fixture<F, Fut>(name: &str, run: F) -> ExitCode
where
    F: FnOnce(PathBuf) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    // Fixture binaries are their own git supervisor and askpass helper, like `harnx-review`.
    #[cfg(unix)]
    if let Some(code) = harnx_review::git::supervise() {
        return code;
    }
    if let Some(code) = harnx_review::git::askpass() {
        return code;
    }
    if !std::env::args().any(|arg| arg == "--web-assets") {
        return ExitCode::SUCCESS;
    }

    let result = parse_web_assets_arg(name).and_then(|web_assets| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|rt| rt.block_on(run(web_assets)))
    });

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{name} error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn parse_web_assets_arg(name: &str) -> anyhow::Result<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--web-assets" {
            let value = args
                .next()
                .ok_or_else(|| anyhow::anyhow!("--web-assets requires a directory path"))?;
            let path = PathBuf::from(value);
            if !path.join("index.html").is_file() {
                anyhow::bail!("missing index.html in {}", path.display());
            }
            return Ok(path);
        }
    }
    anyhow::bail!("usage: {name} --web-assets <dir>")
}

pub fn private_fixture_root() -> std::io::Result<tempfile::TempDir> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        const OWNER_ONLY: u32 = 0o700;
        // Cache ancestors must be private even when the caller's umask allows group writes.
        tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(OWNER_ONLY))
            .tempdir()
    }
    #[cfg(not(unix))]
    tempfile::tempdir()
}

#[allow(dead_code)] // Each fixture binary includes this module; only some hash attachments.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Awaits SIGTERM alongside ctrl_c because Playwright's `startCargoFixture` stops fixtures with
/// SIGTERM, and dropping before shutdown leaves isolated NATS servers and tempdirs behind.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => (),
                _ = signal.recv() => (),
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
