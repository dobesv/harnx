//! Loading skills from the config dir and packages.

use anyhow::{Context, Result};
use harnx_core::config_paths::skill_file;
use harnx_core::skills::{split_skill_name, Skill};

// qual:api — agent skill resolution will call this; only tests do so far.
/// Load the skill with a resolved name, `name` or `package/name`.
///
/// Reads only that skill's `SKILL.md`, so other skills can't affect the result.
pub fn load_skill(resolved_name: &str) -> Result<Skill> {
    read_skill(resolved_name).with_context(|| format!("Failed to load skill '{resolved_name}'"))
}

fn read_skill(resolved_name: &str) -> Result<Skill> {
    let (package, name) = split_skill_name(resolved_name)?;
    let path = skill_file(package, name);
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("Failed to read '{}'", path.display()))?;
    Skill::from_markdown(package, name, &content)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{env_lock, EnvGuard};
    use super::*;
    use std::path::Path;

    /// A temporary config dir that the process environment points at.
    struct ConfigDir {
        temp: tempfile::TempDir,
        _env: [EnvGuard; 2],
        // Declared last so it's released after the variables are restored.
        _lock: tokio::sync::MutexGuard<'static, ()>,
    }

    impl ConfigDir {
        fn new() -> Self {
            let _lock = env_lock();
            let temp = tempfile::tempdir().unwrap();
            let _env = [
                EnvGuard::new("HARNX_CONFIG_DIR", temp.path()),
                EnvGuard::remove("HARNX_CONFIG_FILE"),
            ];
            Self { temp, _env, _lock }
        }

        fn path(&self) -> &Path {
            self.temp.path()
        }
    }

    fn write_skill(dir: &Path, name: &str, text: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let content = format!("---\nname: {name}\n---\n{text}\n");
        std::fs::write(dir.join("SKILL.md"), content).unwrap();
    }

    fn error(resolved_name: &str) -> String {
        format!("{:#}", load_skill(resolved_name).unwrap_err())
    }

    #[test]
    fn loads_config_and_package_skills() {
        let temp = ConfigDir::new();
        write_skill(&temp.path().join("skills/release"), "release", "Top level");
        write_skill(
            &temp.path().join("packages/pkg/skills/release"),
            "release",
            "Packaged",
        );
        // Malformed siblings, which a scan of either skills folder would trip on.
        for skills in ["skills", "packages/pkg/skills"] {
            let broken = temp.path().join(skills).join("broken");
            std::fs::create_dir_all(&broken).unwrap();
            std::fs::write(broken.join("SKILL.md"), "no front matter").unwrap();
        }

        let top = load_skill("release").unwrap();
        assert_eq!((top.package, top.text.as_str()), (None, "Top level"));
        let packaged = load_skill("pkg/release").unwrap();
        assert_eq!(packaged.package.as_deref(), Some("pkg"));
        assert_eq!(packaged.text, "Packaged");
    }

    #[cfg(unix)]
    #[test]
    fn follows_a_symlinked_skill_folder() {
        let temp = ConfigDir::new();
        let elsewhere = temp.path().join("elsewhere");
        write_skill(&elsewhere, "linked", "Linked");
        std::fs::create_dir(temp.path().join("skills")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, temp.path().join("skills/linked")).unwrap();

        assert_eq!(load_skill("linked").unwrap().text, "Linked");
    }

    #[test]
    fn errors_name_the_skill() {
        let temp = ConfigDir::new();
        write_skill(&temp.path().join("skills/wrong"), "other", "Body");

        for (name, cause) in [
            ("absent", "Failed to read"),
            ("pkg/absent", "Failed to read"),
            ("wrong", "but the folder is 'wrong'"),
        ] {
            let error = error(name);
            assert!(error.contains(&format!("skill '{name}'")), "{error}");
            assert!(error.contains(cause), "{error}");
        }
    }

    #[test]
    fn names_cannot_reach_outside_the_skills_folder() {
        let temp = ConfigDir::new();
        // Files that would load if `..` were joined into the path.
        std::fs::create_dir_all(temp.path().join("skills")).unwrap();
        std::fs::create_dir_all(temp.path().join("packages")).unwrap();
        write_skill(temp.path(), "..", "Outside");
        write_skill(&temp.path().join("skills/release"), "release", "Inside");

        for name in ["..", "../release", "pkg/..", "pkg/../release"] {
            let error = error(name);
            assert!(error.contains(&format!("skill '{name}'")), "{error}");
            assert!(!error.contains("Failed to read"), "{error}");
        }
    }
}
