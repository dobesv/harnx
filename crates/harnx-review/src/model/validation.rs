// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{CompareRequest, Snapshot, Source};
use crate::error::{Error, Result};
use crate::policy;

pub fn validate_ref(value: &str) -> Result<()> {
    if invalid_ref_boundaries(value)
        || value.contains("..")
        || value.contains("@{")
        || value.contains("//")
        || value
            .split('/')
            .any(|s| s.starts_with('.') || s.ends_with(".lock"))
        || value
            .bytes()
            .any(|c| c.is_ascii_control() || c == b' ' || b"~^:?*[\\".contains(&c))
    {
        return Err(Error::invalid("invalid ref"));
    }
    Ok(())
}

pub fn is_oid(value: &str) -> bool {
    value.len() == policy::GIT_OID_HEX_BYTES
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub fn validate_path(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > policy::PATH_BYTES
        || value.starts_with('/')
        || value.contains(['\\', '\0', ':'])
        || value
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == ".." || s.eq_ignore_ascii_case(".git"))
    {
        return Err(Error::invalid("invalid repository path"));
    }
    Ok(())
}

impl CompareRequest {
    pub fn validate(&self) -> Result<()> {
        self.repo.validate()?;
        validate_ref(&self.head)?;
        if self.merge_base_sha.as_ref().is_some_and(|id| !is_oid(id)) {
            return Err(Error::invalid(
                "merge-base pin requires full lowercase commit id",
            ));
        }
        if self.repo_id == Some(0) {
            return Err(Error::invalid("invalid repository id"));
        }
        if let Some(base) = &self.base {
            validate_ref(base)?;
            if base == "WORKTREE" {
                return Err(Error::invalid("WORKTREE can only be head"));
            }
        }
        if self.head == "WORKTREE" && self.source != Source::Local {
            return Err(Error::invalid("WORKTREE requires configured-local source"));
        }
        for label in [&self.base_label, &self.head_label].into_iter().flatten() {
            validate_branch_label(label)?;
        }
        Ok(())
    }
}

/// Checks a `base_label`/`head_label`: a valid ref name that can't be mistaken for a pin.
pub fn validate_branch_label(label: &str) -> Result<()> {
    validate_ref(label)?;
    if is_oid(label) || label == "WORKTREE" {
        return Err(Error::invalid("branch label must be a branch, not a pin"));
    }
    Ok(())
}

impl Snapshot {
    pub fn validate_locator(&self) -> Result<()> {
        self.repo.name.validate()?;
        if self.repo.id == 0 {
            return Err(Error::invalid("invalid repository id"));
        }
        if [&self.base_sha, &self.head_sha, &self.merge_base_sha]
            .into_iter()
            .any(|id| !is_oid(id))
        {
            return Err(Error::invalid(
                "snapshot requires full lowercase commit ids",
            ));
        }
        if let Some(pin) = &self.worktree {
            if self.source != Source::Local
                || pin.mapping.len() > policy::MAPPING_BYTES
                || pin.fingerprint.len() != policy::FINGERPRINT_HEX_BYTES
                || !pin
                    .fingerprint
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(Error::invalid("invalid local snapshot"));
            }
        }
        Ok(())
    }
}

fn invalid_ref_boundaries(value: &str) -> bool {
    value.is_empty()
        || value.len() > policy::REF_BYTES
        || value.starts_with(['-', '/'])
        || value.ends_with(['/', '.'])
}
