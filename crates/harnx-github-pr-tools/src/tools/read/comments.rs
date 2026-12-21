// SPDX-License-Identifier: MIT OR Apache-2.0

//! `list_pull_request_comments`: conversation comments, reviews and inline review comments
//! merged into one list, oldest first.

use super::{continuation, ToolDeps};
use crate::{
    pr_ref::PrRef,
    tools::{
        output::{self, ListField},
        rest::{Api, ApiError, Paged},
        specs::CommentsArgs,
        ToolResult,
    },
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};

/// Pages read per source (1000 items at 100 per page).
const COMMENT_PAGES: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Comment,
    Review,
    ReviewComment,
}

/// One source's items and whether its page cap stopped it.
struct Source {
    kind: Kind,
    paged: Paged,
}

impl ToolDeps {
    pub(in crate::tools) async fn list_comments(&self, args: CommentsArgs) -> ToolResult {
        let since = args
            .since
            .as_deref()
            .map(continuation::parse_since)
            .transpose()?;
        let target = self.target(&args, args.max_output_bytes).await?;
        let pr = &target.pr;
        let since_arg = args.since.as_deref();
        let sources = self.read(&target, |api| read(api, pr, since_arg)).await?;
        let Merged {
            mut items,
            kept,
            cutoff,
            stalled,
        } = merge(&sources, since);
        let mut result = json!({"pull_request": pr.label(), "complete": true});
        // A capped source may have more items, even when its newest are in the list.
        if sources.iter().any(|source| source.paged.capped) {
            result["complete"] = false.into();
            result["incomplete_reason"] = "page_cap".into();
        }
        continuation::reserve(&mut result);
        let dropped = items.split_off(kept);
        let field = ListField {
            path: &["items"],
            omitted: "omitted_items",
            text: Some("body"),
            already_omitted: dropped.len(),
        };
        // Only kept items: past the cutoff a capped source may have unread items, so the
        // continuation must not start beyond it.
        let times: Vec<DateTime<Utc>> = items.iter().map(|(at, _)| *at).collect();
        let values = items.into_iter().map(|(_, value)| value).collect();
        let included = output::fit_list(&mut result, field, values, target.budget)?;
        // With everything kept included, a capped source continues after its last item.
        // A stalled source's unread items may be anywhere from `since` on, so no
        // `next_since` is safe: any later time could skip one for good.
        let next = (!stalled)
            .then(|| times.get(included).or(cutoff.as_ref()).copied())
            .flatten();
        continuation::finish(&mut result, next, &times, (included, since));
        Ok(result)
    }
}

/// Every source's items from `since`, oldest first; how many come up to the first capped
/// source's last item; and that item's time when a source was capped. Past that point
/// items from the capped source may be missing, so the list stops there and `next_since`
/// picks them up. A capped source no continuation can move through only marks the
/// result incomplete: GitHub's reviews list takes no `since`, and the comment lists filter
/// `since` by update time, so 1000 older comments edited since then fill every read and
/// none of them is new enough to advance `next_since`. Cutting there would move
/// `next_since` past comments nobody read, and so would a cut in another source, so such
/// a stalled source withholds `next_since` altogether.
fn merge(sources: &[Source], since: Option<DateTime<Utc>>) -> Merged {
    // The last item time of each capped source a continuation can move through: `None`
    // for one stalled before `since`.
    let lasts: Vec<Option<DateTime<Utc>>> = sources
        .iter()
        .filter(|source| source.paged.capped && source.kind != Kind::Review)
        .map(|source| {
            source
                .paged
                .items
                .iter()
                .filter_map(|item| created(source.kind, item))
                .max()
                .filter(|last| since.is_none_or(|since| *last >= since))
        })
        .collect();
    let stalled = lasts.iter().any(Option::is_none);
    let cutoff = lasts.into_iter().flatten().min();
    let mut items: Vec<(DateTime<Utc>, Value)> = sources
        .iter()
        .flat_map(|source| {
            source
                .paged
                .items
                .iter()
                .filter_map(|item| entry(source.kind, item))
        })
        .filter(|(at, _)| since.is_none_or(|since| *at >= since))
        .collect();
    items.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1["id"].as_u64().cmp(&b.1["id"].as_u64()))
    });
    let kept = cutoff.map_or(items.len(), |cutoff| {
        items.partition_point(|(at, _)| *at <= cutoff)
    });
    Merged {
        items,
        kept,
        cutoff,
        stalled,
    }
}

/// The merged items with their times, oldest first.
struct Merged {
    items: Vec<(DateTime<Utc>, Value)>,
    /// Items up to `cutoff`.
    kept: usize,
    /// The last item time of the first capped source.
    cutoff: Option<DateTime<Utc>>,
    /// A capped source holds only items from before `since`, so its unread items could
    /// be anywhere from `since` on.
    stalled: bool,
}

async fn read(api: Api, pr: &PrRef, since: Option<&str>) -> Result<Vec<Source>, ApiError> {
    let number = pr.number.to_string();
    let mut sources = Vec::new();
    for (kind, parent, leaf) in [
        (Kind::Comment, "issues", "comments"),
        (Kind::Review, "pulls", "reviews"),
        (Kind::ReviewComment, "pulls", "comments"),
    ] {
        let mut url = api.url(pr, &[parent, &number, leaf]);
        // GitHub filters comments by update time, a superset of what `since` keeps.
        if let (Some(since), true) = (since, kind != Kind::Review) {
            url.query_pairs_mut().append_pair("since", since);
        }
        let paged = api.paged(&url, None, COMMENT_PAGES).await?;
        sources.push(Source { kind, paged });
    }
    Ok(sources)
}

/// When `item` was created; a pending (unsubmitted) review has no time.
fn created(kind: Kind, item: &Value) -> Option<DateTime<Utc>> {
    let key = if kind == Kind::Review {
        "submitted_at"
    } else {
        "created_at"
    };
    DateTime::parse_from_rfc3339(item[key].as_str()?)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn entry(kind: Kind, item: &Value) -> Option<(DateTime<Utc>, Value)> {
    let at = created(kind, item)?;
    let mut entry = json!({
        "kind": match kind {
            Kind::Comment => "comment",
            Kind::Review => "review",
            Kind::ReviewComment => "review_comment",
        },
        "id": item["id"],
        "author": item["user"]["login"],
        "created_at": at.to_rfc3339_opts(SecondsFormat::Secs, true),
        "html_url": item["html_url"],
    });
    match kind {
        Kind::Comment => {}
        Kind::Review => entry["state"] = item["state"].clone(),
        Kind::ReviewComment => {
            entry["path"] = item["path"].clone();
            entry["line"] = if item["line"].is_null() {
                item["original_line"].clone()
            } else {
                item["line"].clone()
            };
            entry["in_reply_to_id"] = item["in_reply_to_id"].clone();
        }
    }
    entry["body"] = item["body"].as_str().unwrap_or_default().into();
    Some((at, entry))
}
