// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether the plan text that reviewers approved is the current one.

use crate::plan_source::{PlanSource, PlanSourceError, PlanUrl};
use serde_json::{json, Value};
use std::time::Duration;

/// Past this the answer goes out without the version.
const PLAN_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Fixed, so that any number of approvals takes the same room on a page.
const APPROVAL_NOTE: &str = "Compare the plan_version of each approval in reviewers with \
    current_plan_version. Same: the approval is for the current plan. Different: Approved an \
    earlier version. No plan_version: it is unknown which version was approved. If \
    current_plan_version is null, the plan could not be read and no approval can be compared. \
    Approval is not permission to execute the plan.";

/// The plan as it is now.
pub(super) struct CurrentPlan {
    /// `None` if the plan can't be read.
    version: Option<String>,
}

impl CurrentPlan {
    pub async fn read(plans: &dyn PlanSource, plan_url: Option<&str>) -> Option<Self> {
        let plan_url = plan_url?;
        let version = plan_version(plans, plan_url).await;
        if let Err(error) = &version {
            eprintln!("harnx-review feedback warning: could not read plan {plan_url}: {error}");
        }
        Some(Self {
            version: version.ok(),
        })
    }

    pub fn add_to(&self, answer: &mut Value) {
        answer["current_plan_version"] = json!(self.version);
        answer["approval_note"] = json!(APPROVAL_NOTE);
    }
}

async fn plan_version(plans: &dyn PlanSource, plan_url: &str) -> Result<String, PlanSourceError> {
    let plan = PlanUrl::parse(plan_url)?;
    let version = tokio::time::timeout(PLAN_READ_TIMEOUT, plans.text_version(&plan)).await;
    version.unwrap_or(Err(PlanSourceError::Unavailable))
}
