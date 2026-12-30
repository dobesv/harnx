// SPDX-License-Identifier: MIT OR Apache-2.0

//! A linked session reading submitted feedback for either supported review target.

use super::{specs, Caller, ReviewTools};
use crate::{
    error::{Error, Result},
    reviews::feedback::{read_feedback, FeedbackQuery},
};
use serde_json::Value;

impl ReviewTools {
    pub(super) async fn feedback(
        &self,
        caller: &Caller,
        args: specs::FeedbackArgs,
    ) -> Result<Value> {
        let review = args.review().map_err(Error::invalid)?;
        let (target, stored) = self.linked_review(caller, review, &args.generation).await?;
        let query = FeedbackQuery {
            generation: Some(args.generation),
            revision: args.revision,
            comment_id: args.comment_id,
            byte_offset: args.byte_offset,
        };
        read_feedback(self.plans.as_ref(), &target, &stored, &query).await
    }
}
