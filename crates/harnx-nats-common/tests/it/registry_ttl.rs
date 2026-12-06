use anyhow::{Context, Result};
use async_nats::jetstream::{self, kv, stream};
use futures_util::StreamExt;
use harnx_nats_common::markers::{
    self, allow_expiring_markers, DELETION_MARKER_TTL, EXPIRY_MARKER_TTL,
};
use harnx_nats_common::registry::{
    ensure_bucket_with_ttl, reconcile_bucket, reconcile_bucket_replicas, REGISTRATION_TTL,
};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const TOKEN: &str = "nats-common-test-token";

#[path = "registry_ttl/recovery.rs"]
mod recovery;

pub(crate) struct NatsServerHandle {
    url: String,
    _store_dir: TempDir,
    _ports_dir: TempDir,
    child: Child,
}

impl Drop for NatsServerHandle {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) async fn spawn_nats_server() -> Result<Option<NatsServerHandle>> {
    spawn_configured_nats_server(None).await
}

/// [`spawn_nats_server`], with `config` loaded as a nats-server configuration
/// file. The command-line options still win where the two overlap.
async fn spawn_configured_nats_server(config: Option<&str>) -> Result<Option<NatsServerHandle>> {
    let Some(binary) = nats_server_binary() else {
        eprintln!("skipping NATS integration test: nats-server binary not found");
        return Ok(None);
    };

    const MAX_START_ATTEMPTS: usize = 5;
    for attempt in 1..=MAX_START_ATTEMPTS {
        let store_dir = tempfile::tempdir().context("create NATS test store")?;
        let ports_dir = tempfile::tempdir().context("create NATS ports dir")?;
        let mut command = Command::new(&binary);
        if let Some(config) = config {
            let path = store_dir.path().join("nats-server.conf");
            std::fs::write(&path, config).context("write NATS test config")?;
            command.arg("-c").arg(path);
        }
        let mut child = command
            .arg("-js")
            .arg("-sd")
            .arg(store_dir.path())
            .arg("-a")
            .arg("127.0.0.1")
            .arg("-p")
            .arg("-1")
            .arg("--auth")
            .arg(TOKEN)
            .arg("--ports_file_dir")
            .arg(ports_dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("spawn nats-server")?;
        let url = read_nats_ports_file(
            ports_dir.path(),
            &mut child,
            Instant::now() + Duration::from_secs(15),
        )
        .await?;

        match wait_for_nats_ready(&mut child, &url).await {
            Ok(()) => {
                return Ok(Some(NatsServerHandle {
                    url,
                    _store_dir: store_dir,
                    _ports_dir: ports_dir,
                    child,
                }));
            }
            Err(error) => {
                let exited_during_startup = child.try_wait()?.is_some();
                let _ = child.kill();
                let _ = child.wait();
                if exited_during_startup && attempt < MAX_START_ATTEMPTS {
                    eprintln!(
                        "nats-server exited during startup attempt {attempt}; retrying with a new port: {error:#}"
                    );
                    continue;
                }
                return Err(error).context(format!(
                    "start nats-server after {attempt} attempt{}",
                    if attempt == 1 { "" } else { "s" }
                ));
            }
        }
    }

    unreachable!("NATS startup loop always returns")
}

async fn wait_for_nats_ready(child: &mut Child, url: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let result = async_nats::ConnectOptions::new()
            .token(TOKEN.to_string())
            .connect(url)
            .await;
        match result {
            Ok(client) => return client.flush().await.context("flush NATS test client"),
            Err(error) if child.try_wait()?.is_some() => {
                anyhow::bail!("nats-server exited during startup: {error}");
            }
            Err(_) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => return Err(error).context("wait for nats-server readiness"),
        }
    }
}

fn nats_server_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("NATS_SERVER_BIN") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Some(path);
        }
    }
    which::which("nats-server").ok()
}

/// Connect to `server` and wrap it as a JetStream context, the way every
/// test in this file needs its NATS connection.
pub(crate) async fn test_jetstream(server: &NatsServerHandle) -> Result<jetstream::Context> {
    let client = async_nats::ConnectOptions::new()
        .token(TOKEN.to_string())
        .connect(&server.url)
        .await
        .context("connect test NATS client")?;
    Ok(jetstream::new(client))
}

/// A JetStream context on the first server of a test cluster. The cluster's
/// servers take no token.
async fn cluster_jetstream(
    cluster: &[harnx_test_bins::NatsServerHandle],
) -> Result<jetstream::Context> {
    let client = async_nats::connect(cluster[0].url())
        .await
        .context("connect test NATS client to the cluster")?;
    Ok(jetstream::new(client))
}

/// The live replica count on a bucket's backing stream, read back from the
/// server rather than assumed — the assertion every test in this file that
/// claims to check a reconcile outcome actually needs.
async fn live_num_replicas(jetstream: &jetstream::Context, bucket: &str) -> Result<usize> {
    Ok(jetstream
        .get_stream(format!("KV_{bucket}"))
        .await
        .with_context(|| format!("get backing stream for '{bucket}'"))?
        .info()
        .await
        .with_context(|| format!("stream info for '{bucket}'"))?
        .config
        .num_replicas)
}

#[tokio::test]
async fn ensure_bucket_sets_ttl_and_reconciles_existing_bucket() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: no nats-server binary available");
        return Ok(());
    };
    let jetstream = test_jetstream(&server).await?;

    // Pre-create the bucket with no TTL, standing in for a bucket made by an
    // older build.
    jetstream
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "ttl_probe".to_string(),
            history: 1,
            num_replicas: 1,
            max_age: Duration::ZERO,
            storage: async_nats::jetstream::stream::StorageType::File,
            ..Default::default()
        })
        .await
        .context("pre-create bucket")?;

    ensure_bucket_with_ttl(&jetstream, "ttl_probe", REGISTRATION_TTL, 1)
        .await
        .context("ensure bucket")?;

    let info = jetstream
        .get_stream("KV_ttl_probe")
        .await
        .context("get backing stream")?
        .info()
        .await
        .context("stream info")?
        .clone();
    assert_eq!(info.config.max_age, REGISTRATION_TTL);
    Ok(())
}

/// Re-requesting the replica count a bucket already has is a no-op: no error,
/// and the stream still reports the same count.
#[tokio::test]
async fn ensure_bucket_reconciles_replicas_noop_when_already_matching() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: no nats-server binary available");
        return Ok(());
    };
    let jetstream = test_jetstream(&server).await?;

    ensure_bucket_with_ttl(&jetstream, "replicas_noop", REGISTRATION_TTL, 1)
        .await
        .context("create bucket at replicas=1")?;
    // Same request again: nothing to reconcile, must still succeed.
    ensure_bucket_with_ttl(&jetstream, "replicas_noop", REGISTRATION_TTL, 1)
        .await
        .context("re-ensure bucket at replicas=1")?;

    assert_eq!(live_num_replicas(&jetstream, "replicas_noop").await?, 1);
    Ok(())
}

/// Raising the replica count on a bucket that already exists must never stop
/// harnx starting, even on a dev server that cannot really host 3 copies.
///
/// A single, non-clustered `nats-server` refuses the raise outright
/// (`replicas > 1 not supported in non-clustered mode`, error 10074), the same
/// answer it gives a brand-new stream, so this exercises a genuine rejection: the
/// `if let Err(..) = reconcile_bucket_config(..)` wrapping around the update in
/// `ensure_bucket_with_ttl` must keep it non-fatal and leave the bucket as it
/// was. That the raise lands where the cluster can host it is
/// `raising_replicas_on_existing_bucket_applies_on_a_cluster`.
#[tokio::test]
async fn ensure_bucket_raising_replicas_on_existing_bucket_does_not_fail_startup() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: no nats-server binary available");
        return Ok(());
    };
    let jetstream = test_jetstream(&server).await?;

    ensure_bucket_with_ttl(&jetstream, "raise_replicas", REGISTRATION_TTL, 1)
        .await
        .context("create bucket at replicas=1")?;
    ensure_bucket_with_ttl(&jetstream, "raise_replicas", REGISTRATION_TTL, 3)
        .await
        .context("raising replicas on an existing bucket must not fail startup")?;

    assert_eq!(
        live_num_replicas(&jetstream, "raise_replicas").await?,
        1,
        "a refused raise leaves the bucket as it was"
    );
    Ok(())
}

/// Where the cluster can host the copies, raising `replicas` on a bucket that
/// already exists actually raises the live stream's replica count, through
/// both reconcile paths: the TTL buckets' and the one the lease and session
/// metadata buckets use.
#[tokio::test]
async fn raising_replicas_on_existing_bucket_applies_on_a_cluster() -> Result<()> {
    harnx_core::require_nextest();
    let Some(cluster) = harnx_test_bins::spawn_nats_cluster().await? else {
        eprintln!("skipping: no nats-server binary available");
        return Ok(());
    };
    let jetstream = cluster_jetstream(&cluster).await?;

    ensure_bucket_with_ttl(&jetstream, "raise_with_ttl", REGISTRATION_TTL, 1)
        .await
        .context("create TTL bucket at replicas=1")?;
    ensure_bucket_with_ttl(&jetstream, "raise_with_ttl", REGISTRATION_TTL, 3)
        .await
        .context("raise replicas on an existing TTL bucket")?;
    assert_eq!(
        live_num_replicas(&jetstream, "raise_with_ttl").await?,
        3,
        "the raise must actually apply to a TTL bucket"
    );

    jetstream
        .create_key_value(kv::Config {
            bucket: "raise_plain".to_string(),
            num_replicas: 1,
            ..Default::default()
        })
        .await
        .context("create bucket at replicas=1")?;
    reconcile_bucket_replicas(&jetstream, "raise_plain", 3)
        .await
        .context("raise replicas on an existing bucket")?;
    assert_eq!(
        live_num_replicas(&jetstream, "raise_plain").await?,
        3,
        "the raise must actually apply"
    );
    Ok(())
}

/// Reconcile never lowers replicas: a caller that only knows a smaller value
/// than a bucket already has (e.g. a stale default, or a caller that never
/// resolved the cluster's real config) must not be able to downgrade its
/// actual fault tolerance. See `reconcile_bucket_replicas`'s doc comment for
/// why — this is exactly the bug the hourly remote-session GC lease hit
/// before it resolved its cluster's real `replicas`.
#[tokio::test]
async fn reconcile_bucket_replicas_never_lowers_an_existing_higher_count() -> Result<()> {
    harnx_core::require_nextest();
    let Some(cluster) = harnx_test_bins::spawn_nats_cluster().await? else {
        eprintln!("skipping: no nats-server binary available");
        return Ok(());
    };
    let jetstream = cluster_jetstream(&cluster).await?;

    ensure_bucket_with_ttl(&jetstream, "no_lower", REGISTRATION_TTL, 1)
        .await
        .context("create bucket at replicas=1")?;

    // Raise it out-of-band (bypassing our reconcile function) to stand in
    // for a bucket a real cluster already correctly reconciled up to 3. A
    // single server refuses any count above 1, hence the cluster.
    let mut config = jetstream
        .get_stream("KV_no_lower")
        .await
        .context("get backing stream")?
        .info()
        .await
        .context("stream info")?
        .config
        .clone();
    config.num_replicas = 3;
    jetstream
        .update_stream(config)
        .await
        .context("raise replicas out of band to simulate an already-reconciled bucket")?;

    // A caller that only knows `1` (a stale default, or one that never
    // resolved the cluster's actual configured value) must not drag this
    // back down.
    reconcile_bucket_replicas(&jetstream, "no_lower", 1)
        .await
        .context("reconcile with a lower request must not error")?;

    assert_eq!(
        live_num_replicas(&jetstream, "no_lower").await?,
        3,
        "reconcile must never lower an existing bucket's replicas"
    );
    Ok(())
}

/// A bucket's owner reconciles it periodically, so `reconcile_bucket` updates
/// the stream once to apply a setting and sends no update after that, while
/// the bucket already matches.
#[tokio::test]
async fn reconcile_bucket_updates_the_stream_only_when_a_setting_differs() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: no nats-server binary available");
        return Ok(());
    };
    let jetstream = test_jetstream(&server).await?;
    jetstream
        .create_key_value(kv::Config {
            bucket: "settings".to_string(),
            num_replicas: 1,
            ..Default::default()
        })
        .await
        .context("create an uncompressed bucket")?;
    let observer = test_jetstream(&server).await?;
    let mut updates = observer
        .client()
        .subscribe("$JS.API.STREAM.UPDATE.KV_settings")
        .await?;
    // A round trip on the observer's connection, so the server has
    // registered the subscription before the first update.
    observer.query_account().await?;

    let compress = |config: &mut stream::Config| config.compression = Some(stream::Compression::S2);
    reconcile_bucket(&jetstream, "settings", 1, compress).await?;
    reconcile_bucket(&jetstream, "settings", 1, compress).await?;
    reconcile_bucket_replicas(&jetstream, "settings", 1).await?;
    // And again, so every update request has reached the subscriber.
    observer.query_account().await?;

    let mut sent = 0;
    while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(100), updates.next()).await {
        sent += 1;
    }
    assert_eq!(sent, 1, "only the first reconcile changed anything");
    let config = jetstream
        .get_stream("KV_settings")
        .await?
        .info()
        .await?
        .config
        .clone();
    assert_eq!(config.compression, Some(stream::Compression::S2));
    Ok(())
}

/// The `Nats-TTL` header on the latest message for `key` in `bucket`.
async fn ttl_of(jetstream: &jetstream::Context, bucket: &str, key: &str) -> Result<Option<String>> {
    let message = jetstream
        .get_stream(format!("KV_{bucket}"))
        .await?
        .get_last_raw_message_by_subject(&format!("$KV.{bucket}.{key}"))
        .await
        .with_context(|| format!("read the latest message for {key}"))?;
    Ok(message
        .headers
        .get(async_nats::header::NATS_MESSAGE_TTL)
        .map(|ttl| ttl.as_str().to_owned()))
}

/// A bucket created with `limit_markers` takes purge markers that expire, and
/// a revision-conditioned purge still loses to a newer write. A bucket that
/// allows no TTLs still gets its marker, without one.
#[tokio::test]
async fn purges_leave_expiring_markers_where_the_bucket_allows_them() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: no nats-server binary available");
        return Ok(());
    };
    let jetstream = test_jetstream(&server).await?;
    let hour = Some(DELETION_MARKER_TTL.as_secs().to_string());
    let expiring = jetstream
        .create_key_value(kv::Config {
            bucket: "expiring".to_string(),
            limit_markers: Some(EXPIRY_MARKER_TTL),
            ..Default::default()
        })
        .await?;
    expiring.put("any", "value".into()).await?;
    let revision = expiring.put("exact", "value".into()).await?;

    markers::purge(&expiring, "any", None).await?;
    markers::purge(&expiring, "exact", Some(revision)).await?;

    assert_eq!(ttl_of(&jetstream, "expiring", "any").await?, hour);
    assert_eq!(ttl_of(&jetstream, "expiring", "exact").await?, hour);
    let stale = expiring.put("raced", "value".into()).await?;
    expiring.put("raced", "newer".into()).await?;
    assert!(
        markers::purge(&expiring, "raced", Some(stale))
            .await
            .is_err(),
        "a purge at a stale revision must fail"
    );
    assert_eq!(expiring.get("raced").await?, Some("newer".into()));

    let plain = jetstream
        .create_key_value(kv::Config {
            bucket: "plain".to_string(),
            ..Default::default()
        })
        .await?;
    plain.put("any", "value".into()).await?;
    markers::purge(&plain, "any", None).await?;
    assert_eq!(ttl_of(&jetstream, "plain", "any").await?, None);
    assert_eq!(plain.get("any").await?, None);
    Ok(())
}

/// `allow_expiring_markers` brings a bucket created without TTLs to what
/// `limit_markers` creates, so opening it with that config afterwards finds
/// it unchanged.
#[tokio::test]
async fn reconciling_allows_expiring_markers_on_an_existing_bucket() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: no nats-server binary available");
        return Ok(());
    };
    let jetstream = test_jetstream(&server).await?;
    let config = |limit_markers| kv::Config {
        bucket: "older".to_string(),
        num_replicas: 1,
        limit_markers,
        ..Default::default()
    };
    jetstream.create_key_value(config(None)).await?;

    reconcile_bucket(&jetstream, "older", 1, allow_expiring_markers).await?;

    jetstream
        .create_key_value(config(Some(EXPIRY_MARKER_TTL)))
        .await
        .context("the reconciled bucket matches a limit_markers create")?;
    Ok(())
}

/// Read the client URL out of the ports file nats-server writes once it has
/// bound its listeners.
///
/// The file is named `<executable_name>_<pid>.ports`, so it's found by scanning
/// the (private) directory rather than by rebuilding the name — `NATS_SERVER_BIN`
/// can point at a differently named binary. nats-server writes into the file
/// directly rather than renaming it into place, so a partial read is possible;
/// failing to parse is treated the same as not-yet-written.
async fn read_nats_ports_file(
    dir: &std::path::Path,
    child: &mut Child,
    deadline: Instant,
) -> Result<String> {
    loop {
        if let Some(url) = first_nats_client_url(dir) {
            return Ok(url);
        }
        // `std::process::Child` does not kill on drop, so every failure path here
        // has to reap the server or it keeps running after the test gives up.
        match child.try_wait() {
            Ok(Some(status)) => {
                anyhow::bail!("nats-server exited during startup: {status}")
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error).context("poll nats-server during startup");
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(
                "timed out waiting for the nats-server ports file in {}",
                dir.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn first_nats_client_url(dir: &std::path::Path) -> Option<String> {
    for entry in std::fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if path.extension().is_some_and(|ext| ext == "ports") {
            let contents = std::fs::read_to_string(&path).ok()?;
            let parsed: serde_json::Value = serde_json::from_str(&contents).ok()?;
            let url = parsed.get("nats")?.get(0)?.as_str()?;
            return Some(url.to_string());
        }
    }
    None
}
