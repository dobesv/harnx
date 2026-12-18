//! Counts shared by the text and JSON validation reports.

use serde::Serialize;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub files_checked: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub agent_test_cases: usize,
    pub errors: usize,
    pub warnings: usize,
    /// Findings an `allow` rule removed.
    pub suppressed: usize,
    /// Tool references the check couldn't confirm or rule out.
    pub tools_unverified: usize,
    /// Tool references matched by `ignore_tools`.
    pub tools_ignored: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl Summary {
    pub(super) fn render_text(&self) -> String {
        let mut parts = vec![
            counted(self.files_checked, "file checked", "files checked"),
            counted(self.errors, "error", "errors"),
            counted(self.warnings, "warning", "warnings"),
        ];
        if self.agent_test_cases > 0 {
            parts.push(counted(
                self.agent_test_cases,
                "agent test case",
                "agent test cases",
            ));
        }
        if self.suppressed > 0 {
            parts.push(format!("{} suppressed", self.suppressed));
        }
        parts.push(counted(
            self.tools_unverified,
            "tool reference unverified",
            "tool references unverified",
        ));
        if self.tools_ignored > 0 {
            parts.push(counted(
                self.tools_ignored,
                "tool reference ignored",
                "tool references ignored",
            ));
        }
        parts.join(", ")
    }
}

fn counted(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}
