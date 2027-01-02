//! Loading skills from the config dir and packages.

use std::collections::HashSet;

use anyhow::{anyhow, bail, ensure, Context, Result};
use harnx_core::config_paths::skill_file;
use harnx_core::package_namespace::{pkg_from_qualified, resolve_package_relative_name};
use harnx_core::skills::{split_skill_name, Skill, SkillLoad};

use super::{AgentConfig, Config};

impl Config {
    /// Read the skills `agent` lists, which it needs before its prompt can be
    /// rendered. Call this after `patches`, so that a skill they remove is
    /// never read.
    pub fn resolve_agent_skills(agent: &mut AgentConfig) -> Result<()> {
        // One message, because some callers log only the outermost error.
        let skills = read_agent_skills(agent)
            .map_err(|error| anyhow!("agent '{}': {error:#}", agent.name()))?;
        agent.set_resolved_skills(skills);
        Ok(())
    }

    /// Read the skills of an agent a frontend selects, leaving them out if that
    /// fails. A frontend renders the prompt only to preview it and doesn't
    /// apply `patches`, which might remove the skill that fails. The worker
    /// that runs the session applies them and reports the error if it still
    /// matters.
    pub(super) fn preview_agent_skills(agent: &mut AgentConfig) {
        let skills = read_agent_skills(agent).unwrap_or_else(|error| {
            log::warn!(
                "previewing agent '{}' without skills: {error:#}",
                agent.name()
            );
            Vec::new()
        });
        agent.set_resolved_skills(skills);
    }
}

fn read_agent_skills(agent: &AgentConfig) -> Result<Vec<Skill>> {
    let package = pkg_from_qualified(agent.name());
    let mut names = HashSet::new();
    let mut skills = Vec::new();
    for entry in agent.skills() {
        let name = resolve_package_relative_name(&entry.name, package);
        match entry.load {
            SkillLoad::Always => {}
            SkillLoad::Template => bail!("skill '{name}': `load: template` is not yet supported"),
            SkillLoad::Lazy => bail!("skill '{name}': `load: lazy` is not yet supported"),
        }
        // Checked on resolved names, since `x` and `pkg/x` can be one skill.
        ensure!(
            names.insert(name.clone()),
            "skill '{name}' is listed more than once"
        );
        skills.push(load_skill(&name)?);
    }
    Ok(skills)
}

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

    fn resolve(agent: &str, entries: &str) -> Result<Vec<String>> {
        let content = format!("---\nskills: [{entries}]\n---\nHi");
        let mut agent = AgentConfig::from_markdown(agent, &content)?;
        Config::resolve_agent_skills(&mut agent)?;
        let skills = agent.resolved_skills()?;
        Ok(skills.iter().map(|skill| skill.text.clone()).collect())
    }

    #[test]
    fn agent_skill_names_are_relative_to_its_package() {
        let temp = ConfigDir::new();
        write_skill(&temp.path().join("skills/release"), "release", "Top level");
        let packaged = temp.path().join("packages/pkg/skills/release");
        write_skill(&packaged, "release", "Packaged");

        assert_eq!(
            resolve("pkg/main", "{name: release}, {name: /release}").unwrap(),
            ["Packaged", "Top level"]
        );
        assert_eq!(
            resolve("main", "{name: release}, {name: pkg/release}").unwrap(),
            ["Top level", "Packaged"]
        );
    }

    #[test]
    fn agent_skill_errors_name_the_agent_and_skill() {
        let temp = ConfigDir::new();
        let skills = temp.path().join("packages/pkg/skills");
        write_skill(&skills.join("release"), "release", "Packaged");
        std::fs::create_dir_all(skills.join("broken")).unwrap();
        std::fs::write(skills.join("broken/SKILL.md"), "no front matter").unwrap();

        for (entries, skill, cause) in [
            ("{name: absent}", "pkg/absent", "Failed to read"),
            ("{name: broken}", "pkg/broken", "missing front matter"),
            (
                "{name: release}, {name: pkg/release}",
                "pkg/release",
                "more than once",
            ),
            (
                "{name: release, load: template}",
                "pkg/release",
                "`load: template` is not yet supported",
            ),
            (
                "{name: release, load: lazy}",
                "pkg/release",
                "`load: lazy` is not yet supported",
            ),
        ] {
            let error = resolve("pkg/main", entries).unwrap_err().to_string();
            for part in ["agent 'pkg/main'", &format!("skill '{skill}'"), cause] {
                assert!(error.contains(part), "{entries}: {error}");
            }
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
