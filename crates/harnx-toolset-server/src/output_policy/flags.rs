//! Output policy flags for hand-written command-line parsers (openapi,
//! fetch), with the same names and syntax as [`super::OutputPolicyArgs`].

use super::{OutputPolicies, ResultShape, ToolPolicyOverride};
use crate::result_limits::parse_max_result_bytes;

/// Output policy flags collected by a hand-written parser.
#[derive(Clone, Debug, Default)]
pub struct OutputPolicyFlags {
    /// `--max-result-bytes`.
    pub max_result_bytes: Option<usize>,
    /// `--result-shape`.
    pub result_shape: Option<ResultShape>,
    /// `--no-retain-result`.
    pub no_retain_result: bool,
    /// `--no-result-outline`.
    pub no_result_outline: bool,
    /// `--tool-result-policy`, in command-line order (the first match wins).
    pub tool_result_policies: Vec<ToolPolicyOverride>,
}

impl OutputPolicyFlags {
    /// The flags that take a value, as `--flag VALUE` or `--flag=VALUE`.
    pub const VALUE_FLAGS: &'static [&'static str] = &[
        "--max-result-bytes",
        "--result-shape",
        "--tool-result-policy",
    ];

    /// Record a valueless output policy flag; false for any other argument.
    pub fn set_switch(&mut self, arg: &str) -> bool {
        match arg {
            "--no-retain-result" => self.no_retain_result = true,
            "--no-result-outline" => self.no_result_outline = true,
            _ => return false,
        }
        true
    }

    /// Parse the value of one of [`Self::VALUE_FLAGS`]. The error names the
    /// flag; callers add their binary's prefix.
    pub fn assign(&mut self, flag: &str, value: &str) -> Result<(), String> {
        let invalid = |error: String| format!("invalid {flag}: {error}");
        match flag {
            "--max-result-bytes" => {
                self.max_result_bytes = Some(parse_max_result_bytes(value).map_err(invalid)?)
            }
            "--result-shape" => self.result_shape = Some(value.parse().map_err(invalid)?),
            "--tool-result-policy" => self
                .tool_result_policies
                .push(value.parse().map_err(invalid)?),
            _ => return Err(format!("{flag} is not an output policy flag")),
        }
        Ok(())
    }

    /// The policies these flags describe.
    pub fn build(&self) -> Result<OutputPolicies, String> {
        let mut builder = OutputPolicies::builder()
            .retain(!self.no_retain_result)
            .outline(!self.no_result_outline);
        if let Some(bytes) = self.max_result_bytes {
            builder = builder.max_bytes(bytes);
        }
        if let Some(shape) = self.result_shape {
            builder = builder.shape(shape);
        }
        for entry in &self.tool_result_policies {
            builder = builder.tool_override(entry.clone());
        }
        builder
            .build()
            .map_err(|error| format!("invalid --max-result-bytes: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(pairs: &[(&str, &str)], switches: &[&str]) -> Result<OutputPolicies, String> {
        let mut flags = OutputPolicyFlags::default();
        for switch in switches {
            assert!(flags.set_switch(switch), "{switch} is a switch");
        }
        for (flag, value) in pairs {
            flags.assign(flag, value)?;
        }
        flags.build()
    }

    #[test]
    fn flags_build_defaults_and_first_matching_override() {
        let policies = parse(
            &[
                ("--max-result-bytes", "65536"),
                ("--result-shape", "json"),
                ("--tool-result-policy", "search*=max_bytes:32768"),
                ("--tool-result-policy", "search*=max_bytes:2048"),
                ("--tool-result-policy", "getFile=shape:raw,retain:false"),
            ],
            &["--no-result-outline"],
        )
        .unwrap();
        let default = policies.for_tool("listItems");
        assert_eq!(default.max_bytes, 65536);
        assert_eq!(default.shape, ResultShape::Json);
        assert!(default.retain);
        assert!(!default.outline);
        assert_eq!(policies.for_tool("searchIssues").max_bytes, 32768);
        let file = policies.for_tool("getFile");
        assert_eq!(file.shape, ResultShape::Raw);
        assert!(!file.retain);
        assert_eq!(file.max_bytes, 65536);
    }

    #[test]
    fn no_retain_switch_and_unknown_switches() {
        let policies = parse(&[], &["--no-retain-result"]).unwrap();
        assert!(!policies.for_tool("anything").retain);
        assert!(!OutputPolicyFlags::default().set_switch("--insecure"));
    }

    #[test]
    fn invalid_values_name_the_flag() {
        for (flag, value) in [
            ("--max-result-bytes", "12"),
            ("--result-shape", "yaml-ish"),
            ("--tool-result-policy", "no-equals-sign"),
            ("--not-a-policy-flag", "x"),
        ] {
            let error = parse(&[(flag, value)], &[]).unwrap_err();
            assert!(error.contains(flag), "{error}");
        }
    }
}
