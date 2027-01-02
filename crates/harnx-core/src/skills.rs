//! Skills: the `SKILL.md` format and the names that locate skills.

use std::path::{Component, Path};

use anyhow::{bail, ensure, Context, Result};
use serde::{de::IntoDeserializer, Deserialize, Serialize};

use crate::agent_config::{deserialize_use_tools, split_markdown};

/// Largest instructions a skill may have, so that a load fits in one broker message.
pub const MAX_SKILL_TEXT_BYTES: usize = 256 * 1024;

const MAX_SKILL_NAME_LEN: usize = 64;

/// A skill read from its `SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    /// The folder name, without the package.
    pub name: String,
    /// The package that holds the skill; `None` for the config dir.
    pub package: Option<String>,
    /// Empty when the file has none.
    pub description: String,
    /// Tool selectors as written in the file.
    pub use_tools: Vec<String>,
    /// The instructions after the front matter, trimmed.
    pub text: String,
}

/// One entry of an agent's `skills:` list.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "RawSkillEntry")]
pub struct SkillEntry {
    pub name: String,
    pub load: SkillLoad,
}

/// Keeps `load` as text, so that an error about its value can name the skill.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSkillEntry {
    name: String,
    load: Option<String>,
}

impl TryFrom<RawSkillEntry> for SkillEntry {
    type Error = String;

    fn try_from(RawSkillEntry { name, load }: RawSkillEntry) -> Result<Self, String> {
        let load = match load {
            Some(load) => SkillLoad::deserialize(load.into_deserializer()).map_err(
                |e: serde::de::value::Error| format!("invalid `load` for skill '{name}': {e}"),
            )?,
            None => SkillLoad::default(),
        };
        Ok(Self { name, load })
    }
}

/// When an agent gets a skill's instructions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillLoad {
    #[default]
    Always,
    Template,
    Lazy,
}

/// Keys other than these are accepted and ignored.
#[derive(Deserialize)]
struct SkillFrontMatter {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default, deserialize_with = "deserialize_use_tools")]
    use_tools: Option<Vec<String>>,
}

/// Split a resolved skill name, `name` or `package/name`, into its parts.
///
/// Both parts become path components, so this rejects any that could lead
/// outside the skills folder.
pub fn split_skill_name(resolved_name: &str) -> Result<(Option<&str>, &str)> {
    let (package, name) = match resolved_name.split_once('/') {
        Some((package, name)) => (Some(package), name),
        None => (None, resolved_name),
    };
    if let Some(package) = package {
        let mut components = Path::new(package).components();
        let single_folder = matches!(components.next(), Some(Component::Normal(_)))
            && components.next().is_none()
            && !package.contains('\\');
        if !single_folder {
            bail!("unsafe package name '{package}'");
        }
    }
    let valid = name.len() <= MAX_SKILL_NAME_LEN
        && name.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        });
    ensure!(
        valid,
        "invalid skill name '{name}': use lowercase letters, digits and single hyphens, \
         at most {MAX_SKILL_NAME_LEN} characters"
    );
    Ok((package, name))
}

impl Skill {
    /// Parse the `SKILL.md` in the folder `name` of `package`.
    pub fn from_markdown(package: Option<&str>, name: &str, content: &str) -> Result<Self> {
        let parts = split_markdown(content)
            .filter(|parts| !parts.front_matter.is_empty())
            .context("missing front matter")?;
        let front: SkillFrontMatter =
            serde_yaml::from_str(parts.front_matter).context("invalid front matter")?;
        ensure!(
            front.name == name,
            "front matter `name` is '{}' but the folder is '{name}'",
            front.name
        );
        ensure!(
            parts.prompt.len() <= MAX_SKILL_TEXT_BYTES,
            "instructions are {} bytes; the limit is {MAX_SKILL_TEXT_BYTES}",
            parts.prompt.len()
        );
        Ok(Self {
            name: front.name,
            package: package.map(str::to_string),
            description: front.description,
            use_tools: front.use_tools.unwrap_or_default(),
            text: parts.prompt.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(content: &str) -> Result<Skill> {
        Skill::from_markdown(None, "release", content)
    }

    fn error(content: &str) -> String {
        format!("{:#}", parse(content).unwrap_err())
    }

    #[test]
    fn parses_every_field() {
        let skill = Skill::from_markdown(
            Some("pkg"),
            "release",
            "---\nname: release\ndescription: Cut a release\nuse_tools: github_list, fs_{read,write}\n---\n\nRun {{ x }}.\n",
        )
        .unwrap();
        assert_eq!(
            skill,
            Skill {
                name: "release".into(),
                package: Some("pkg".into()),
                description: "Cut a release".into(),
                use_tools: vec!["github_list".into(), "fs_{read,write}".into()],
                text: "Run {{ x }}.".into(),
            }
        );
    }

    #[test]
    fn other_keys_are_ignored_and_optional_ones_default() {
        let skill =
            parse("---\nname: release\nallowed-tools: Bash\nlicense: MIT\n---\nBody").unwrap();
        assert_eq!(skill.description, "");
        assert!(skill.use_tools.is_empty());
    }

    #[test]
    fn rejects_missing_or_invalid_front_matter() {
        for content in ["Body", "---\nname: release\nBody", "---\n---\nBody"] {
            assert_eq!(error(content), "missing front matter", "{content:?}");
        }
        for content in ["---\nname: [\n---\n", "---\njust text\n---\n"] {
            assert!(
                error(content).starts_with("invalid front matter"),
                "{content:?}"
            );
        }
    }

    #[test]
    fn rejects_missing_or_mismatched_name() {
        assert!(error("---\ndescription: d\n---\n").contains("missing field `name`"));
        assert!(error("---\nname: other\n---\n").contains("'other' but the folder is 'release'"));
    }

    #[test]
    fn limits_instructions_to_256_kib() {
        let file = |text: &str| format!("---\nname: release\n---\n{text}\n");
        // Two bytes per character, so counting characters would allow twice as much.
        let largest = "\u{e9}".repeat(128 * 1024);
        assert_eq!(parse(&file(&largest)).unwrap().text.len(), 256 * 1024);
        assert!(error(&file(&format!("{largest}a"))).contains("262145 bytes"));
    }

    #[test]
    fn accepts_well_formed_names() {
        let longest = "a".repeat(64);
        for name in ["a", "release", "v2-release-3", longest.as_str()] {
            assert_eq!(split_skill_name(name).unwrap(), (None, name));
        }
        assert_eq!(
            split_skill_name("My_pkg/release").unwrap(),
            (Some("My_pkg"), "release")
        );
    }

    #[test]
    fn rejects_unsafe_and_malformed_names() {
        let too_long = "a".repeat(65);
        for name in [
            "",
            ".",
            "..",
            "Release",
            "re_lease",
            "re.lease",
            "-release",
            "release-",
            "re--lease",
            "rel\u{e9}ase",
            "a\\b",
            "pkg/",
            "pkg/..",
            "pkg/a/b",
            "/release",
            "../release",
            "./release",
            "a\\b/release",
            "..\\x/release",
            too_long.as_str(),
        ] {
            assert!(split_skill_name(name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn skill_entry_defaults_to_always_and_is_strict() {
        let entry = |yaml: &str| serde_yaml::from_str::<SkillEntry>(yaml);
        assert_eq!(entry("name: a").unwrap().load, SkillLoad::Always);
        assert_eq!(
            entry("{name: a, load: template}").unwrap().load,
            SkillLoad::Template
        );
        assert_eq!(
            entry("{name: a, load: lazy}").unwrap().load,
            SkillLoad::Lazy
        );
        let error = entry("{name: a, load: never}").unwrap_err().to_string();
        assert!(
            error.contains("skill 'a'") && error.contains("never"),
            "{error}"
        );
        assert!(entry("{name: a, laod: lazy}").is_err());
        assert!(entry("load: lazy").is_err());
    }
}
