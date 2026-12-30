//! Local nextest runner. Keep CI's base-relative selection independent of the
//! last successful run, then apply the same rules to the intervening edits.

mod inputs;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use guppy::graph::PackageGraph;
use serde::{Deserialize, Serialize};

use super::{package_graph, select, AffectedConfig, BaseCheckout, Selection, CONFIG_PATH};
use crate::{git, run_command};
use inputs::{changed_since, execution_context, snapshot, Files, Hash};

pub struct TestArgs {
    base: Option<String>,
    force: bool,
}

pub fn parse_args(args: &[OsString]) -> Result<TestArgs> {
    let mut base = None;
    let mut force = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match super::utf8(arg)? {
            "--force" => force = true,
            "--base" => {
                let rev = args
                    .next()
                    .and_then(|s| s.to_str())
                    .filter(|rev| !rev.is_empty() && !rev.starts_with('-'))
                    .context("--base needs a revision")?;
                base = Some(rev.to_owned());
            }
            "-h" | "--help" => {
                println!("Usage: cargo xtask test [--base <rev>] [--force]\n\nRun affected nextest suites. Use --force to rerun cached packages.");
                std::process::exit(0);
            }
            other => bail!("unexpected test argument `{other}`"),
        }
    }
    Ok(TestArgs { base, force })
}

pub fn run(args: TestArgs) -> Result<()> {
    let root = git::toplevel()?;
    let base = match args.base {
        Some(rev) => git::output(
            &root,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{rev}^{{commit}}"),
            ],
        )?
        .trim()
        .to_owned(),
        None => git::default_base(&root, "HEAD")?,
    };
    let dir = crate::cargo_metadata()?.target_directory.join("xtask");
    fs::create_dir_all(&dir)?;
    // Agents sharing a worktree can reach verification at the same time.
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("test.lock"))?;
    lock.lock()?;
    let cache = TestCache {
        path: dir.join("test-v1.json"),
        context: execution_context(&root, &base)?,
    };
    run_suites(&root, &base, cache, args.force, |selection| {
        let mut command = Command::new("cargo");
        command
            .current_dir(&root)
            .args(["nextest", "run"])
            .args(selection.nextest_args());
        run_command(&mut command, "cargo nextest run")
    })
}

pub(super) struct TestCache {
    pub(super) path: PathBuf,
    pub(super) context: Hash,
}

#[derive(Serialize, Deserialize)]
struct Passes {
    context: Hash,
    files: Files,
    packages: BTreeSet<String>,
}

pub(super) fn run_suites(
    root: &Path,
    base: &str,
    cache: TestCache,
    force: bool,
    nextest: impl FnOnce(&Selection) -> Result<()>,
) -> Result<()> {
    let files = snapshot(root, base)?;
    let previous = cache.load(force)?;
    // The same base and working-tree delta produce the same selection.
    // Avoid exporting the base and running cargo metadata on both trees.
    if let Some(pass) = previous.as_ref().filter(|pass| pass.files == files) {
        report(pass.packages.len(), 0);
        return Ok(());
    }
    let paths = files.keys().cloned().collect::<Vec<_>>();
    let config = AffectedConfig::load(&root.join(CONFIG_PATH))?;
    let graph = package_graph(root)?;
    let old = BaseCheckout::create(root, base)?.package_graph()?;
    let selected = select(&old, &graph, &config, &paths)?;
    let packages = package_names(&selected, &graph);
    if packages.is_empty() {
        eprintln!("No affected packages. Skipping nextest.");
        return Ok(());
    }

    let mut pending = packages.clone();
    if let Some(pass) = previous {
        let hits = pass.reusable(&files, &graph, &config)?;
        pending.retain(|name| !hits.contains(name));
    }
    report(packages.len(), pending.len());
    if !pending.is_empty() {
        let remaining = if pending.len() == packages.len() {
            selected
        } else {
            Selection::Packages(pending)
        };
        nextest(&remaining)?;
    }
    // Also advance the snapshot after unrelated edits so the next run
    // can skip the graph comparison entirely.
    if snapshot(root, base)? != files {
        bail!("working tree changed during testing; run cargo xtask test again");
    }
    cache.save(files, packages)
}

fn report(total: usize, pending: usize) {
    eprintln!(
        "Affected packages: {total}, cached: {}, to run: {pending}",
        total - pending
    );
}

impl TestCache {
    fn load(&self, force: bool) -> Result<Option<Passes>> {
        if force {
            // A failed forced run must not leave a previous pass reusable.
            if self.path.try_exists()? {
                fs::remove_file(&self.path)?;
            }
            return Ok(None);
        }
        Ok(fs::read(&self.path)
            .ok()
            .and_then(|data| serde_json::from_slice::<Passes>(&data).ok())
            .filter(|pass| pass.context == self.context && !pass.packages.is_empty()))
    }

    fn save(self, files: Files, packages: BTreeSet<String>) -> Result<()> {
        let passes = Passes {
            context: self.context,
            files,
            packages,
        };
        let mut temp = tempfile::NamedTempFile::new_in(
            self.path.parent().context("missing cache directory")?,
        )?;
        serde_json::to_writer(&mut temp, &passes)?;
        temp.persist(self.path)?;
        Ok(())
    }
}

impl Passes {
    fn reusable(
        self,
        files: &Files,
        graph: &PackageGraph,
        config: &AffectedConfig,
    ) -> Result<BTreeSet<String>> {
        let changed = changed_since(&self.files, files);
        // We don't retain the previous Cargo graph. Never diff a lockfile
        // against the current graph twice: determinator would see no update.
        if changed.iter().any(|p| {
            matches!(
                Path::new(p).file_name().and_then(|n| n.to_str()),
                Some("Cargo.toml" | "Cargo.lock")
            )
        }) {
            return Ok(BTreeSet::new());
        }
        let stale = select(graph, graph, config, &changed)?;
        let stale = package_names(&stale, graph);
        let mut hits = self.packages;
        hits.retain(|name| !stale.contains(name));
        Ok(hits)
    }
}

fn package_names(selection: &Selection, graph: &PackageGraph) -> BTreeSet<String> {
    match selection {
        Selection::Workspace => graph
            .workspace()
            .iter()
            .map(|p| p.name().to_owned())
            .collect(),
        Selection::Packages(names) => names.clone(),
    }
}
