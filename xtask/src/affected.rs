//! `cargo xtask affected`: print the cargo package arguments that select the
//! tests a change can break, e.g. `cargo nextest run $(cargo xtask affected)`.
//!
//! guppy's determinator maps the changed files to packages and diffs the
//! dependency graph at the base commit against the working tree. The extra
//! edges it cannot see live in `.config/affected.toml`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use determinator::rules::DeterminatorRules;
use determinator::Determinator;
use globset::{Glob, GlobSet, GlobSetBuilder};
use guppy::graph::{DependencyDirection, PackageGraph};
use guppy::MetadataCommand;
use serde::Deserialize;
use tempfile::TempDir;

use crate::export;
use crate::git::{self, output as git_output};

pub mod test;

const CONFIG_PATH: &str = ".config/affected.toml";

pub struct AffectedArgs {
    base: Option<String>,
}

pub fn parse_affected_args(args: &[OsString]) -> Result<AffectedArgs> {
    let mut base = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--base") => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--base needs a revision"))?;
                base = Some(utf8(value)?.to_owned());
            }
            Some(other) => bail!("unexpected affected argument `{other}`"),
            None => bail!("affected arguments must be valid UTF-8"),
        }
    }
    Ok(AffectedArgs { base })
}

pub fn affected(args: AffectedArgs) -> Result<()> {
    let root = git::toplevel()?;
    let base = match args.base {
        Some(base) => base,
        None => git::default_base(&root, "HEAD")?,
    };
    let config = AffectedConfig::load(&root.join(CONFIG_PATH))?;
    let selection = select_from_checkout(&root, &base, &config)?;
    println!("{}", selection.cargo_args().join(" "));
    Ok(())
}

/// The selection for the working tree at `root` against `base`.
fn select_from_checkout(root: &Path, base: &str, config: &AffectedConfig) -> Result<Selection> {
    let changed = changed_paths(root, base)?;
    let new = package_graph(root)?;
    let old = BaseCheckout::create(root, base)?.package_graph()?;
    select(&old, &new, config, &changed)
}

/// Which packages to test: every package, or the named ones (possibly none).
#[derive(Debug, PartialEq, Eq)]
pub enum Selection {
    Workspace,
    Packages(BTreeSet<String>),
}

impl Selection {
    pub fn cargo_args(&self) -> Vec<String> {
        match self {
            Selection::Workspace => vec!["--workspace".to_owned()],
            Selection::Packages(packages) => packages
                .iter()
                .flat_map(|name| ["-p".to_owned(), name.clone()])
                .collect(),
        }
    }

    /// Arguments that make nextest run these packages' tests from a build of
    /// the whole workspace. Cargo resolves features for the packages named on
    /// its command line, so `-p` compiles another copy of most dependencies
    /// and workspace crates for each different selection. Naming the
    /// workspace and filtering the tests shares one copy between all of them.
    pub fn nextest_args(&self) -> Vec<String> {
        let mut args = vec!["--workspace".to_owned()];
        if let Selection::Packages(packages) = self {
            let filter = packages
                .iter()
                .map(|name| format!("package(={name})"))
                .collect::<Vec<_>>()
                .join(" | ");
            // No package gives an empty filter, which nextest rejects rather
            // than running everything.
            args.extend(["-E".to_owned(), filter]);
        }
        args
    }
}

pub fn select(
    old: &PackageGraph,
    new: &PackageGraph,
    config: &AffectedConfig,
    changed: &[String],
) -> Result<Selection> {
    let workspace: BTreeSet<String> = new
        .workspace()
        .iter()
        .map(|package| package.name().to_owned())
        .collect();
    config.check_package_names(&workspace)?;

    let mut determinator = Determinator::new(old, new);
    determinator
        .set_rules(&config.determinator)
        .context("invalid determinator rules")?;
    determinator.add_changed_paths(changed.iter().map(String::as_str));
    let mut packages: BTreeSet<String> = determinator
        .compute()
        .affected_set
        .packages(DependencyDirection::Forward)
        .filter(|package| package.in_workspace())
        .map(|package| package.name().to_owned())
        .collect();
    let extra: Vec<String> = config.test_packages(&packages, changed).collect();
    packages.extend(extra);

    Ok(if packages.is_superset(&workspace) {
        Selection::Workspace
    } else {
        Selection::Packages(packages)
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct AffectedConfig {
    #[serde(default)]
    determinator: DeterminatorRules,
    #[serde(default)]
    test_edge: Vec<TestEdge>,
    #[serde(default)]
    test_path: Vec<TestPath>,
}

/// Tests in `test` launch a binary built by one of the `on-affected` packages.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct TestEdge {
    on_affected: Vec<String>,
    test: Vec<String>,
}

/// Tests in `test` read files matching `globs`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestPath {
    #[serde(deserialize_with = "deserialize_globs")]
    globs: GlobSet,
    test: Vec<String>,
}

impl AffectedConfig {
    fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        Ok(toml::from_str(text)?)
    }

    fn test_packages<'a>(
        &'a self,
        affected: &'a BTreeSet<String>,
        changed: &'a [String],
    ) -> impl Iterator<Item = String> + 'a {
        let from_edges = self
            .test_edge
            .iter()
            .filter(|edge| edge.on_affected.iter().any(|name| affected.contains(name)))
            .flat_map(|edge| edge.test.iter());
        let from_paths = self
            .test_path
            .iter()
            .filter(|rule| changed.iter().any(|path| rule.globs.is_match(path)))
            .flat_map(|rule| rule.test.iter());
        from_edges.chain(from_paths).cloned()
    }

    /// A renamed or removed package would otherwise silently drop its edges.
    fn check_package_names(&self, workspace: &BTreeSet<String>) -> Result<()> {
        let edge_names = self
            .test_edge
            .iter()
            .flat_map(|edge| edge.on_affected.iter().chain(&edge.test));
        let path_names = self.test_path.iter().flat_map(|rule| rule.test.iter());
        let unknown: Vec<&String> = edge_names
            .chain(path_names)
            .filter(|name| !workspace.contains(*name))
            .collect();
        if unknown.is_empty() {
            Ok(())
        } else {
            bail!("{CONFIG_PATH} names packages not in the workspace: {unknown:?}")
        }
    }
}

fn deserialize_globs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<GlobSet, D::Error> {
    let globs = Vec::<String>::deserialize(deserializer)?;
    let mut builder = GlobSetBuilder::new();
    for glob in &globs {
        builder.add(Glob::new(glob).map_err(serde::de::Error::custom)?);
    }
    builder.build().map_err(serde::de::Error::custom)
}

/// Tracked changes since `base` in the working tree, plus untracked files, so
/// uncommitted work is covered too.
fn changed_paths(root: &Path, base: &str) -> Result<Vec<String>> {
    let tracked = git_output(
        root,
        &["diff", "-z", "--name-only", "--no-renames", base, "--"],
    )?;
    let untracked = git_output(root, &["ls-files", "-z", "--others", "--exclude-standard"])?;
    let untracked = untracked
        .split_terminator('\0')
        .filter(|path| trackable(&root.join(path)));
    Ok(tracked
        .split_terminator('\0')
        .chain(untracked)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Whether git could add `path`. Agent sandboxes bind `/dev/null` over
/// dotfiles such as `.bashrc` in the checkout. Git lists them as untracked,
/// because the directory entry under each mount is a regular file, so
/// counting them would select the whole workspace on every sandboxed run.
fn trackable(path: &Path) -> bool {
    fs::symlink_metadata(path).map_or(true, |metadata| {
        let kind = metadata.file_type();
        kind.is_file() || kind.is_symlink()
    })
}

fn package_graph(dir: &Path) -> Result<PackageGraph> {
    PackageGraph::from_command(MetadataCommand::new().current_dir(dir))
        .with_context(|| format!("failed to load the package graph in {}", dir.display()))
}

/// Every tracked file of the base commit, exported to a scratch directory
/// that is removed on drop. `cargo metadata` needs the manifests, the lock
/// file, the cargo config and toolchain file, and the files cargo discovers
/// targets from; exporting the whole tree is as fast as a checkout and keeps
/// that list from going stale.
struct BaseCheckout {
    scratch: TempDir,
}

impl BaseCheckout {
    fn create(root: &Path, base: &str) -> Result<Self> {
        let scratch = export::scratch_dir("affected")?;
        let tree = scratch.path().join("tree");
        export::export_revision(root, base, &tree, &scratch.path().join("index"), &[])?;
        Ok(Self { scratch })
    }

    fn path(&self) -> PathBuf {
        self.scratch.path().join("tree")
    }

    fn package_graph(&self) -> Result<PackageGraph> {
        package_graph(&self.path())
    }
}

fn utf8(value: &std::ffi::OsStr) -> Result<&str> {
    value
        .to_str()
        .ok_or_else(|| anyhow!("`{}` is not valid UTF-8", value.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    mod cache;

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
    }

    fn graph() -> &'static PackageGraph {
        static GRAPH: OnceLock<PackageGraph> = OnceLock::new();
        GRAPH.get_or_init(|| package_graph(&workspace_root()).expect("workspace package graph"))
    }

    fn config() -> AffectedConfig {
        AffectedConfig::load(&workspace_root().join(CONFIG_PATH)).expect("affected config")
    }

    /// Selection for `changed` against an unchanged dependency graph.
    fn select_paths(changed: &[&str]) -> Selection {
        let changed: Vec<String> = changed.iter().map(|path| (*path).to_owned()).collect();
        select(graph(), graph(), &config(), &changed).expect("selection")
    }

    fn packages(selection: Selection) -> BTreeSet<String> {
        match selection {
            Selection::Packages(packages) => packages,
            Selection::Workspace => panic!("expected a package subset, got the whole workspace"),
        }
    }

    #[test]
    fn checked_in_config_names_only_workspace_packages() {
        let workspace = graph()
            .workspace()
            .iter()
            .map(|package| package.name().to_owned())
            .collect();
        config()
            .check_package_names(&workspace)
            .expect("known package names");
    }

    #[test]
    fn unknown_package_in_config_is_rejected() {
        let config = AffectedConfig::parse(
            "[[test-edge]]\non-affected = [\"harnx-renamed\"]\ntest = [\"harnx\"]\n",
        )
        .expect("parse");
        let workspace = BTreeSet::from(["harnx".to_owned()]);
        let error = config.check_package_names(&workspace).unwrap_err();
        assert!(error.to_string().contains("harnx-renamed"), "{error}");
    }

    #[test]
    fn leaf_crate_change_adds_the_tests_that_launch_its_binary() {
        let selected = packages(select_paths(&["crates/harnx-fs-tools/src/lib.rs"]));
        assert!(selected.contains("harnx-fs-tools"), "{selected:?}");
        assert!(selected.contains("harnx-runtime"), "{selected:?}");
        assert!(!selected.contains("harnx-grep-tools"), "{selected:?}");
    }

    #[test]
    fn test_only_edges_do_not_propagate_to_dependents() {
        let selected = packages(select_paths(&["crates/harnx-fs-tools/src/lib.rs"]));
        // harnx-serve depends on harnx-runtime; a test edge must not pull it in.
        assert!(!selected.contains("harnx-serve"), "{selected:?}");
    }

    #[test]
    fn embedded_file_marks_the_embedding_crate_changed() {
        let selected = packages(select_paths(&["crates/harnx/models.yaml"]));
        assert!(selected.contains("harnx"), "{selected:?}");
        assert!(selected.contains("harnx-client"), "{selected:?}");
    }

    #[test]
    fn agent_package_change_selects_the_tests_that_read_it() {
        let selected = packages(select_paths(&["packages/pantheon/agents/zeus.md"]));
        assert_eq!(
            selected,
            BTreeSet::from([
                "harnx".to_owned(),
                "harnx-bash-tools".to_owned(),
                "harnx-runtime".to_owned(),
            ])
        );
    }

    #[test]
    fn docs_only_change_selects_nothing() {
        assert_eq!(
            select_paths(&[
                "docs/healthz.md",
                ".changeset/example.md",
                "web/src/App.tsx"
            ]),
            Selection::Packages(BTreeSet::new())
        );
    }

    #[test]
    fn unowned_path_selects_the_whole_workspace() {
        assert_eq!(
            select_paths(&["scripts/new-script.sh"]),
            Selection::Workspace
        );
        assert_eq!(
            select_paths(&[".config/nextest.toml"]),
            Selection::Workspace
        );
        assert_eq!(select_paths(&[".gitattributes"]), Selection::Workspace);
    }

    /// A git repository holding a three-crate workspace, committed: `app`
    /// depends on `lib`, and `tool` stands alone.
    struct Fixture {
        scratch: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_rules("")
        }

        fn with_rules(rules: &str) -> Self {
            let fixture = Self {
                scratch: export::scratch_dir("affected-test").expect("scratch dir"),
            };
            fixture.write(
                "Cargo.toml",
                "[workspace]\nmembers = [\"app\", \"lib\", \"tool\"]\nresolver = \"2\"\n",
            );
            fixture.write(CONFIG_PATH, rules);
            fixture.write_manifest("app", "lib = { path = \"../lib\" }\n");
            fixture.write_manifest("lib", "");
            fixture.write_manifest("tool", "");
            for name in ["app", "lib", "tool"] {
                fixture.write(&format!("{name}/src/lib.rs"), "");
            }
            fixture.git(&["init", "--quiet", "--initial-branch=main"]);
            // cargo metadata writes the lock file, which the base must hold.
            package_graph(&fixture.root()).expect("fixture package graph");
            fixture.git(&["add", "--all"]);
            fixture.git(&[
                "-c",
                "user.name=xtask",
                "-c",
                "user.email=xtask@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "--message=base",
            ]);
            fixture
        }

        fn root(&self) -> PathBuf {
            self.scratch.path().join("repo")
        }

        fn write(&self, path: &str, text: &str) {
            write_file(&self.root().join(path), text);
        }

        fn write_manifest(&self, name: &str, dependencies: &str) {
            self.write(
                &format!("{name}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{dependencies}"
                ),
            );
        }

        fn git(&self, args: &[&str]) -> String {
            git_output(&self.root(), args).expect("git")
        }

        /// What `cargo xtask affected --base HEAD` selects in `checkout`.
        fn select_in(&self, checkout: &Path, rules: &str) -> Selection {
            let config = AffectedConfig::parse(rules).expect("rules");
            select_from_checkout(checkout, "HEAD", &config).expect("selection")
        }

        fn select(&self, rules: &str) -> Selection {
            self.select_in(&self.root(), rules)
        }
    }

    fn write_file(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
        fs::write(path, text).expect("write");
    }

    fn names(names: &[&str]) -> Selection {
        Selection::Packages(names.iter().map(|name| (*name).to_owned()).collect())
    }

    #[test]
    fn checkout_without_changes_selects_nothing() {
        assert_eq!(Fixture::new().select(""), names(&[]));
    }

    #[test]
    fn checkout_source_change_selects_the_crate_and_its_dependents() {
        let fixture = Fixture::new();
        fixture.write("lib/src/lib.rs", "pub fn changed() {}\n");
        assert_eq!(fixture.select(""), names(&["app", "lib"]));
    }

    #[test]
    fn checkout_dependency_change_selects_the_changed_manifest() {
        let fixture = Fixture::new();
        fixture.write_manifest("tool", "lib = { path = \"../lib\" }\n");
        assert_eq!(fixture.select(""), names(&["tool"]));
    }

    #[test]
    fn checkout_path_rule_marks_its_packages_changed() {
        let fixture = Fixture::new();
        fixture.write("docs/guide.md", "new\n");
        let rules =
            "[[determinator.path-rule]]\nglobs = [\"docs/**\"]\nmark-changed = [\"tool\"]\n";
        assert_eq!(fixture.select(rules), names(&["tool"]));
        assert_eq!(fixture.select(""), Selection::Workspace);
    }

    #[cfg(unix)]
    #[test]
    fn only_files_and_symlinks_are_trackable() {
        let scratch = export::scratch_dir("affected-test").expect("scratch dir");
        let file = scratch.path().join("file");
        let link = scratch.path().join("link");
        write_file(&file, "");
        std::os::unix::fs::symlink(&file, &link).expect("symlink");

        assert!(trackable(&file));
        assert!(trackable(&link));
        // Vanished since git listed it: keep it rather than guess.
        assert!(trackable(&scratch.path().join("missing")));
        // What the sandbox binds over dotfiles in the checkout.
        assert!(!trackable(Path::new("/dev/null")));
    }

    #[test]
    fn linked_worktree_selects_like_the_main_checkout() {
        let fixture = Fixture::new();
        let linked = fixture.scratch.path().join("linked");
        let linked_arg = linked.to_str().expect("UTF-8 path");
        fixture.git(&["worktree", "add", "--quiet", "--detach", linked_arg, "HEAD"]);
        write_file(&linked.join("lib/src/lib.rs"), "pub fn changed() {}\n");
        assert_eq!(fixture.select_in(&linked, ""), names(&["app", "lib"]));
    }

    #[test]
    fn cargo_args_name_each_package() {
        let selection = Selection::Packages(BTreeSet::from([
            "harnx".to_owned(),
            "harnx-core".to_owned(),
        ]));
        assert_eq!(selection.cargo_args(), ["-p", "harnx", "-p", "harnx-core"]);
        assert_eq!(Selection::Workspace.cargo_args(), ["--workspace"]);
        assert!(Selection::Packages(BTreeSet::new()).cargo_args().is_empty());
    }

    #[test]
    fn nextest_args_filter_a_whole_workspace_build() {
        let selection = Selection::Packages(BTreeSet::from([
            "harnx".to_owned(),
            "harnx-core".to_owned(),
        ]));
        assert_eq!(
            selection.nextest_args(),
            [
                "--workspace",
                "-E",
                "package(=harnx) | package(=harnx-core)"
            ]
        );
        assert_eq!(Selection::Workspace.nextest_args(), ["--workspace"]);
    }
}
