// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `reviews` tools of a running instance, for one MCP client.

use super::Runtime;
use crate::tools::{StandaloneDeps, StandaloneHost, WaitLinks};
use anyhow::Context;
use std::{path::Path, time::Duration};

impl Runtime {
    /// What the `reviews` tools need to serve one MCP client that works in `cwd`. Its wait
    /// commands run this program on this instance's store. Fails without the file store.
    pub fn standalone_deps(
        &self,
        cwd: &Path,
        retention: Duration,
    ) -> anyhow::Result<StandaloneDeps> {
        const NO_FILES: &str = "an MCP client needs the file store";
        let files = self.file_store.clone().context(NO_FILES)?;
        let config = self.service.cache.config();
        Ok(StandaloneDeps {
            service: self.service.clone(),
            store: self.store.clone(),
            access: self.access.clone(),
            plans: self.plans.clone(),
            file_plans: self.file_plans.clone().context(NO_FILES)?,
            plan_roots: self.plan_roots.clone().context(NO_FILES)?,
            host: StandaloneHost::new(cwd)?,
            waits: WaitLinks {
                exe: std::env::current_exe()?,
                store_dir: files.root().to_owned(),
                url_base: config.public_base.clone(),
                retention,
                max_file_bytes: config.limits.max_file_bytes,
            },
            files,
        })
    }
}
