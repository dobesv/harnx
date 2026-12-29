// SPDX-License-Identifier: MIT OR Apache-2.0

//! The directories plan files may come from.

use super::super::PlanSourceError;
use anyhow::Context as _;
use std::{
    fmt, io,
    path::{absolute, is_separator, Component, Path, PathBuf},
    sync::Arc,
};

const OUTSIDE: &str =
    "outside the directories plans may come from (the working directory and --plan-dir)";

/// The directories plan files may come from. An agent names the files, and the server can read
/// more than the agent may.
#[derive(Clone, Debug)]
pub struct PlanRoots {
    canonical: Vec<Root>,
    /// As they were given, for a path that can't be resolved because its file is missing.
    given: Vec<PathBuf>,
}

/// One directory plan files may come from.
#[derive(Clone, Debug)]
pub(super) struct Root {
    /// With links resolved.
    pub path: PathBuf,
    /// The directory that was at `path` when the server started. Files are opened through this, so
    /// that whoever can rename the directory or one above it can't put another in its place.
    pub dir: Arc<cap_std::fs::Dir>,
}

impl Root {
    /// Opens the directory at `path`, which has no links.
    pub(super) fn open(path: PathBuf) -> io::Result<Self> {
        let dir = cap_std::fs::Dir::open_ambient_dir(&path, cap_std::ambient_authority())?;
        Ok(Self {
            path,
            dir: Arc::new(dir),
        })
    }
}

impl PlanRoots {
    /// `cwd`, which must be an existing directory, and every one of `plan_dirs` that exists. A
    /// missing one is skipped with a warning, so that a shared client configuration can name a
    /// directory that not every user has. Anything else wrong with one is an error.
    pub fn open(cwd: &Path, plan_dirs: &[PathBuf]) -> anyhow::Result<Self> {
        let mut roots = Self {
            canonical: Vec::new(),
            given: Vec::new(),
        };
        roots
            .add(cwd)
            .with_context(|| format!("working directory {}", cwd.display()))?;
        for dir in plan_dirs {
            match roots.add(dir) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => eprintln!(
                    "harnx-review skipped --plan-dir {}, which does not exist; create it and \
                     restart harnx-review to read plans from it",
                    dir.display()
                ),
                added => added.with_context(|| format!("--plan-dir {}", dir.display()))?,
            }
        }
        Ok(roots)
    }

    fn add(&mut self, dir: &Path) -> io::Result<()> {
        let path = dir.canonicalize()?;
        if !path.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        self.canonical.push(Root::open(path)?);
        self.given.push(normalized(dir)?);
        Ok(())
    }

    /// The canonical path of the file `given` names, relative to `cwd`, if that is inside a root.
    /// What it names may not be a file. The error for one outside is the same whether or not
    /// anything is there. A path with `..` is refused by its text, since what it names depends on
    /// the links before it. Errors name the path as `given`.
    pub(super) fn resolve(&self, cwd: &Path, given: &Path) -> Result<String, PlanSourceError> {
        let refused = |reason: String| PlanSourceError::InvalidFile {
            path: given.display().to_string(),
            reason,
        };
        if given.components().any(|part| part == Component::ParentDir) {
            return Err(refused("must not contain ..".to_owned()));
        }
        let path = absolute(cwd.join(given)).map_err(|error| refused(error.to_string()))?;
        let canonical = match path.canonicalize() {
            Ok(canonical) if self.holds(&canonical) => canonical,
            Err(error) if self.names(&path) && !self.leaves(&path) => {
                return Err(refused(error.to_string()))
            }
            _ => return Err(refused(OUTSIDE.to_owned())),
        };
        canonical
            .into_os_string()
            .into_string()
            .map_err(|_| PlanSourceError::InvalidPaths("plan file paths must be valid UTF-8"))
    }

    /// Whether `canonical`, a path without links, is inside a root. Only compares text, so one
    /// with `.` or `..`, which no canonical path has, counts as outside.
    fn holds(&self, canonical: &Path) -> bool {
        self.holding(canonical).is_some()
    }

    /// The root that [`Self::holds`] `canonical`. Of several it is the outermost, since whoever can
    /// write in that one can replace the others.
    pub(super) fn holding(&self, canonical: &Path) -> Option<&Root> {
        let roots = self.canonical.iter();
        roots
            .filter(|root| !has_dots(canonical) && canonical.starts_with(&root.path))
            .min_by_key(|root| root.path.as_os_str().len())
    }

    /// Whether `path` is inside a root by its text alone.
    fn names(&self, path: &Path) -> bool {
        let canonical = self.canonical.iter().map(|root| &root.path);
        let mut roots = canonical.chain(&self.given);
        roots.any(|root| path.starts_with(root))
    }

    /// Whether a link takes `path`, which can't be resolved, out of the roots. The closest parent
    /// that can be resolved tells. A link that can't be resolved counts as leaving, since saying
    /// that its target is missing would tell what is outside.
    fn leaves(&self, path: &Path) -> bool {
        for ancestor in path.ancestors() {
            if let Ok(canonical) = ancestor.canonicalize() {
                return !self.holds(&canonical);
            }
            if ancestor.is_symlink() {
                return true;
            }
        }
        true
    }
}

/// The directories with links resolved, separated by commas.
impl fmt::Display for PlanRoots {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let roots: Vec<_> = self
            .canonical
            .iter()
            .map(|root| root.path.to_string_lossy())
            .collect();
        f.write_str(&roots.join(", "))
    }
}

/// Whether `path` has a `.` or `..` component. [`Path::components`] would drop most `.` ones.
fn has_dots(path: &Path) -> bool {
    path.as_os_str()
        .as_encoded_bytes()
        .split(|byte| is_separator(char::from(*byte)))
        .any(|part| matches!(part, b"." | b".."))
}

/// `path` made absolute, with `.` and `..` resolved by its text alone.
fn normalized(path: &Path) -> io::Result<PathBuf> {
    absolute(path).map(|path| path.components().fold(PathBuf::new(), step))
}

/// `base` with `component` applied to its text.
fn step(base: PathBuf, component: Component) -> PathBuf {
    match component {
        Component::CurDir => base,
        // The root has no parent, and `..` stays there.
        Component::ParentDir => base.parent().map(Path::to_owned).unwrap_or(base),
        other => base.join(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// `base/work`, the only root, beside `base/outside`. Each has a `there.md`.
    struct Fixture {
        base: tempfile::TempDir,
        roots: PlanRoots,
    }

    impl Fixture {
        fn new() -> Self {
            let base = tempfile::tempdir().unwrap();
            for dir in ["work", "outside"] {
                fs::create_dir(base.path().join(dir)).unwrap();
                fs::write(base.path().join(dir).join("there.md"), "x").unwrap();
            }
            let roots = PlanRoots::open(&base.path().join("work"), &[]).unwrap();
            Self { base, roots }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.base.path().join(name)
        }

        /// The reason `path` is refused.
        fn refusal(&self, path: &Path) -> String {
            let error = self.roots.resolve(&self.path("work"), path).unwrap_err();
            let PlanSourceError::InvalidFile {
                path: named,
                reason,
            } = error
            else {
                panic!("{error}");
            };
            assert_eq!(named, path.display().to_string());
            reason
        }

        fn assert_outside(&self, path: impl AsRef<Path>) {
            assert_eq!(self.refusal(path.as_ref()), OUTSIDE);
        }
    }

    #[test]
    fn a_path_outside_is_refused_the_same_whatever_is_there() {
        let fx = Fixture::new();
        for name in [
            "there.md",
            "missing.md",
            "missing/a.md",
            "there.md/a.md",
            "",
        ] {
            fx.assert_outside(fx.path("outside").join(name));
        }
        // Shares only the start of its name with the root.
        fs::create_dir(fx.path("work2")).unwrap();
        fs::write(fx.path("work2/there.md"), "x").unwrap();
        fx.assert_outside(fx.path("work2/there.md"));
    }

    #[test]
    fn a_missing_file_inside_says_so() {
        let fx = Fixture::new();
        let missing = fs::metadata(fx.path("work/missing.md")).unwrap_err();
        let inside = fx.path("work/missing.md");
        for path in [Path::new("missing.md"), &inside] {
            assert_eq!(fx.refusal(path), missing.to_string());
        }
        assert_ne!(fx.refusal(Path::new("missing/a.md")), OUTSIDE);
    }

    /// What `..` names depends on links before it. Following those would tell what is outside, and
    /// not following them could register another file than the one named.
    #[test]
    fn parent_steps_are_refused_whatever_is_there() {
        let fx = Fixture::new();
        for path in [
            "..",
            "../outside/there.md",
            "../work/there.md",
            "missing/../there.md",
            "there.md/..",
        ] {
            assert_eq!(fx.refusal(Path::new(path)), "must not contain ..");
            assert_eq!(
                fx.refusal(&fx.path("work").join(path)),
                "must not contain .."
            );
        }
        fs::write(fx.path("work/a..b.md"), "x").unwrap();
        let cwd = fx.path("work");
        fx.roots.resolve(&cwd, Path::new("a..b.md")).unwrap();
    }

    #[test]
    fn the_outermost_of_nested_roots_holds_a_path() {
        let fx = Fixture::new();
        let base = fx.base.path().canonicalize().unwrap();
        let work = base.join("work");
        for (cwd, dir) in [(&work, &base), (&base, &work)] {
            let roots = PlanRoots::open(cwd, std::slice::from_ref(dir)).unwrap();
            let holding = roots.holding(&work.join("there.md")).unwrap();
            assert_eq!(holding.path, base);
        }
    }

    /// A stored record may have been rewritten.
    #[test]
    fn a_recorded_path_with_dots_is_outside() {
        let fx = Fixture::new();
        let root = fx.path("work").canonicalize().unwrap();
        assert!(fx.roots.holds(&root.join("there.md")));
        assert!(fx.roots.holds(&root.join("..there.md")));
        for path in ["../../x", "a/../there.md", "./there.md", "a/.", ".."] {
            // As text, since `join` resolves dots on Windows.
            let mut dotted = root.clone().into_os_string();
            dotted.push(std::path::MAIN_SEPARATOR_STR);
            dotted.push(path);
            assert!(!fx.roots.holds(Path::new(&dotted)), "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_roots_is_refused_the_same_whatever_is_there() {
        use std::os::unix::fs::symlink;
        let fx = Fixture::new();
        symlink(fx.path("outside"), fx.path("work/dir")).unwrap();
        for name in ["there.md", "missing.md"] {
            symlink(
                fx.path("outside").join(name),
                fx.path("work").join(name).with_extension("link"),
            )
            .unwrap();
            fx.assert_outside(Path::new("dir").join(name));
        }
        fx.assert_outside("there.link");
        fx.assert_outside("missing.link");
    }

    #[cfg(unix)]
    #[test]
    fn a_root_may_be_named_through_a_link() {
        let fx = Fixture::new();
        std::os::unix::fs::symlink(fx.path("outside"), fx.path("alias")).unwrap();
        let alias = fx.path("alias");
        let roots = PlanRoots::open(&fx.path("work"), std::slice::from_ref(&alias)).unwrap();
        let cwd = fx.path("work");
        roots.resolve(&cwd, &alias.join("there.md")).unwrap();
        let error = roots.resolve(&cwd, &alias.join("missing.md")).unwrap_err();
        assert!(!error.to_string().contains(OUTSIDE), "{error}");
    }

    #[test]
    fn a_plan_dir_that_is_not_a_directory_is_named() {
        let fx = Fixture::new();
        let dir = fx.path("outside/there.md");
        let error = PlanRoots::open(&fx.path("work"), std::slice::from_ref(&dir));
        let error = format!("{:#}", error.unwrap_err());
        let named = format!("--plan-dir {}: ", dir.display());
        assert!(error.starts_with(&named), "{error}");
    }

    #[test]
    fn a_plan_dir_that_does_not_exist_is_skipped() {
        let fx = Fixture::new();
        let (cwd, missing) = (fx.path("work"), fx.path("missing"));
        let dirs = [missing.clone(), fx.path("outside")];
        let roots = PlanRoots::open(&cwd, &dirs).unwrap();
        let refused = |path: &Path| roots.resolve(&cwd, path).unwrap_err().to_string();
        assert!(refused(&missing.join("a.md")).contains(OUTSIDE));
        // Creating it later doesn't allow it.
        fs::create_dir(&missing).unwrap();
        fs::write(missing.join("a.md"), "x").unwrap();
        assert!(refused(&missing.join("a.md")).contains(OUTSIDE));
        roots.resolve(&cwd, Path::new("there.md")).unwrap();
        // The directories after it are still used.
        roots.resolve(&cwd, &dirs[1].join("there.md")).unwrap();
    }

    #[test]
    fn a_missing_working_directory_is_an_error() {
        let fx = Fixture::new();
        PlanRoots::open(&fx.path("missing"), &[]).unwrap_err();
    }
}
