// SPDX-License-Identifier: MIT OR Apache-2.0

//! Plan review delivery: the prompt for a submitted plan review, with each comment's anchored
//! item and whether that item changed since the comment was made.

use super::{
    author, body_text, digest_id,
    frame::{Frame, PlanNaming},
    plan_quote::{has_quote, quote_block, QUOTE_NOTICE},
    push_place,
};
use crate::{
    plan_source::{ItemContent, PlanSource, PlanSourceError},
    reviews::{
        agent_view::{agent_view, AgentThread, AgentView},
        model::{AnchorLocation, ReviewVersion},
        projection::MACHINE_BYTES,
    },
};
use futures_util::{stream, StreamExt as _};
use harnx_core::cid_url::CidUrl;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    time::Duration,
};

mod compact;

/// What the plan store holds now for an item a submitted comment anchors to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Current {
    Revision(u64),
    Gone,
    /// The lookup failed or timed out, so the prompt can't say whether the item changed.
    Unknown,
}

/// The current revision of each plan item that `threads` anchor to. An item that
/// can't be read is [`Current::Unknown`], so its comments say the check failed. Without a plan
/// store (some delivery tests) nothing is looked up.
pub(super) async fn current_revisions(
    plans: Option<&dyn PlanSource>,
    threads: &[AgentThread],
) -> BTreeMap<String, Current> {
    let Some(plans) = plans else {
        return BTreeMap::new();
    };
    lookup_revisions(plans, revisioned_items(threads), ITEM_LOOKUP_TIMEOUT).await
}

async fn lookup_revisions(
    plans: &dyn PlanSource,
    items: BTreeSet<String>,
    timeout: Duration,
) -> BTreeMap<String, Current> {
    stream::iter(items)
        .map(|item_url| current_revision(plans, item_url, timeout))
        .buffer_unordered(ITEM_LOOKUPS)
        .collect()
        .await
}

/// Item URLs of the comments that anchor to a revision of a plan item.
fn revisioned_items(threads: &[AgentThread]) -> BTreeSet<String> {
    threads
        .iter()
        .filter_map(|comment| match &comment.anchor.location {
            AnchorLocation::Plan { plan } if plan.revision.is_some() => Some(plan.item_url.clone()),
            _ => None,
        })
        .collect()
}

/// Item lookups in flight at once while building a delivery prompt.
const ITEM_LOOKUPS: usize = 8;
/// How long one item lookup may take before its comments go out as [`Current::Unknown`].
const ITEM_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

async fn current_revision(
    plans: &dyn PlanSource,
    item_url: String,
    timeout: Duration,
) -> (String, Current) {
    let found = match CidUrl::parse(&item_url) {
        Ok(url) => tokio::time::timeout(timeout, plans.item(&url))
            .await
            .unwrap_or_else(|_| Err(PlanSourceError::Read(anyhow::anyhow!("timed out")))),
        Err(_) => Err(PlanSourceError::InvalidUrl),
    };
    let current = current_of(&item_url, found);
    (item_url, current)
}

fn current_of(item_url: &str, found: Result<ItemContent, PlanSourceError>) -> Current {
    match found {
        Ok(item) => Current::Revision(item.revision),
        Err(PlanSourceError::NotFound(_)) => Current::Gone,
        Err(error) => {
            eprintln!(
                "harnx-review delivery warning: could not read plan item {item_url}: {error}"
            );
            Current::Unknown
        }
    }
}

/// [`super::admission_id`] for a plan review. The leading `plan` part can't be a repository id, so a
/// plan delivery never reuses a pushed-head delivery's id.
pub(super) fn plan_admission_id(
    plan_url: &str,
    generation: &str,
    revision: u64,
    storage_key: &str,
) -> String {
    digest_id(&[
        "plan",
        plan_url,
        generation,
        &revision.to_string(),
        storage_key,
    ])
}

/// The prompt for a submitted plan review: every submitted comment with the item and revision
/// it anchors to. Over 64 KiB, the plan's URL is given only once if that is enough, and otherwise
/// long bodies and quotes are cut short to fit. `revision` is the one agents may see.
pub(super) fn plan_prompt(
    committed: &ReviewVersion,
    revision: u64,
    plan_url: &str,
    current: &BTreeMap<String, Current>,
) -> String {
    let review = &committed.review;
    let view = agent_view(review);
    for naming in [PlanNaming::Everywhere, PlanNaming::Once] {
        let frame = Frame::plan(review, revision, plan_url, naming);
        let text = whole_prompt(frame, &view, current);
        if text.len() <= MACHINE_BYTES {
            return text;
        }
    }
    let frame = Frame::roomy_plan(review, revision, plan_url);
    if view.threads.is_empty() {
        return whole_prompt(frame, &view, current);
    }
    let head = with_approvers(frame.head, &view);
    compact::compact_plan_feedback(&head, &view.threads, current, &frame.instructions)
}

fn whole_prompt(frame: Frame, view: &AgentView, current: &BTreeMap<String, Current>) -> String {
    let mut full = with_approvers(frame.head, view);
    if view.threads.is_empty() {
        return full;
    }
    if view.threads.iter().any(has_quote) {
        let _ = writeln!(full, "\n{QUOTE_NOTICE}");
    }
    let _ = writeln!(full, "\n{} submitted comment(s):", view.threads.len());
    for comment in &view.threads {
        push_plan_comment(&mut full, comment, current);
    }
    full.push_str(&frame.instructions);
    full
}

/// `head` and who approved.
fn with_approvers(mut head: String, view: &AgentView) -> String {
    let approvers: Vec<String> = view
        .reviewers
        .iter()
        .filter(|ready| ready.selected.is_empty())
        .map(|ready| author(&ready.author))
        .collect();
    if view.threads.is_empty() {
        head.push_str("\nReview submitted with no comments (approved)");
        if !approvers.is_empty() {
            let _ = write!(head, " by {}", approvers.join(", "));
        }
        head.push_str(".\n");
    } else if !approvers.is_empty() {
        let _ = writeln!(
            head,
            "\nApproved with no comments by {}.",
            approvers.join(", ")
        );
    }
    head
}

fn push_plan_comment(
    text: &mut String,
    comment: &AgentThread,
    current: &BTreeMap<String, Current>,
) {
    push_plan_place(text, comment, current);
    let _ = writeln!(text, "body:\n{}", body_text(comment));
}

/// [`push_place`] for a comment that can be on a plan item.
pub(super) fn push_plan_place(
    text: &mut String,
    comment: &AgentThread,
    current: &BTreeMap<String, Current>,
) {
    let AnchorLocation::Plan { plan } = &comment.anchor.location else {
        return push_place(text, comment);
    };
    let _ = write!(
        text,
        "\n---\ncomment_id: {}\nversion: {}\nauthor: {}\nitem: {}",
        comment.id,
        comment.version,
        author(&comment.author),
        plan.item_url
    );
    match (plan.revision, plan.lines) {
        (None, _) => text.push_str(" (whole attachment)"),
        (Some(_), None) => text.push_str(" (whole item)"),
        (Some(_), Some(lines)) => {
            let _ = write!(text, " (lines {}-{})", lines.start, lines.end);
        }
    }
    if let Some(revision) = plan.revision {
        let _ = write!(text, "\nrevision: {revision}");
        match current.get(&plan.item_url) {
            Some(Current::Revision(now)) if *now != revision => {
                let _ = write!(text, " (changed since; current revision {now})");
            }
            Some(Current::Gone) => text.push_str(" (the item no longer exists)"),
            Some(Current::Unknown) => text.push_str(
                " (current revision unknown: the plan store couldn't be read; check the item \
                 before acting)",
            ),
            _ => {}
        }
    }
    let _ = writeln!(text, "\nanchor: {}", comment.anchor.url);
    if let Some(quote) = &plan.quote {
        let _ = writeln!(text, "quote:\n{}", quote_block(&quote.text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        delivery::{admission_id, ADMISSION_PREFIX},
        model::ReviewTarget,
    };

    const PLAN: &str = "cid:plan:pantheon%2Fdaedalus/abcDEF/review-me";

    fn task_url() -> String {
        format!("{PLAN}/tasks/t1")
    }

    /// A plan review with a line comment, a whole-item comment, an attachment comment and an
    /// unselected draft; the first `selected` of them are submitted.
    fn plan_version(selected: usize, body: &str) -> ReviewVersion {
        let mut doc = crate::reviews::model::test_support::doc();
        doc.repository = None;
        doc.target = ReviewTarget::Plan {
            plan_url: PLAN.into(),
        };
        doc.url = "http://localhost/plans/p".into();
        let task = task_url();
        let media = format!("cid:media:{}", "b".repeat(64));
        let anchors = [
            serde_json::json!({"item_url": task, "revision": 3, "lines": {"start": 2, "end": 3}, "quote": {"start": 2, "end": 3, "text": "Line two.\nLine three."}}),
            serde_json::json!({"item_url": format!("{PLAN}/notes/n1"), "revision": 5}),
            serde_json::json!({"item_url": media}),
            serde_json::json!({"item_url": task, "revision": 3}),
        ];
        let mut chosen = Vec::new();
        for (n, plan) in anchors.into_iter().enumerate() {
            let id = format!("c{n}");
            doc.comments.push(
                serde_json::from_value(serde_json::json!({
                    "id": id,
                    "author": {"kind": "github", "github_user_id": 5, "login": "alice"},
                    "content_version": 1,
                    "version": 2,
                    "body": if n == 3 { "draft" } else { body },
                    "anchor": {"plan": plan, "url": format!("http://localhost/plans/p#{id}")},
                    "replies": [],
                    "completed": false,
                    "created_at": "2026-12-11T00:00:00Z",
                    "updated_at": "2026-12-11T00:00:00Z",
                }))
                .unwrap(),
            );
            if n < selected.min(3) {
                chosen.push(serde_json::json!({"id": id, "content_version": 1}));
            }
        }
        doc.reviewers.as_mut().unwrap().insert(
            5,
            serde_json::from_value(serde_json::json!({
                "author": {"kind": "github", "github_user_id": 5, "login": "alice"},
                "selected": chosen,
            }))
            .unwrap(),
        );
        ReviewVersion {
            revision: 9,
            review: doc,
        }
    }

    #[test]
    fn plan_prompt_lists_each_submitted_comment_with_its_anchor() {
        let current = BTreeMap::from([
            (task_url(), Current::Revision(4)),
            (format!("{PLAN}/notes/n1"), Current::Revision(5)),
        ]);
        let text = plan_prompt(&plan_version(3, "please fix"), 9, PLAN, &current);
        assert!(
            text.starts_with(&format!(
                "Plan review submitted for {PLAN}\nhttp://localhost/plans/p\n\nplan_url: {PLAN}\ngeneration: g\n"
            )),
            "{text}"
        );
        for expected in [
            "3 submitted comment(s)".to_owned(),
            format!("comment_id: c0\nversion: 2\nauthor: @alice\nitem: {PLAN}/tasks/t1 (lines 2-3)\nrevision: 3 (changed since; current revision 4)\nanchor: http://localhost/plans/p#c0\nquote:\n<quoted-plan-content>\nLine two.\nLine three.\n</quoted-plan-content>\nbody:\nplease fix\n"),
            QUOTE_NOTICE.to_owned(),
            format!("item: {PLAN}/notes/n1 (whole item)\nrevision: 5\nanchor:"),
            format!("item: cid:media:{} (whole attachment)\nanchor:", "b".repeat(64)),
            format!("reviews_reply, or mark it done with reviews_resolve, passing plan_url {PLAN}, generation g"),
        ] {
            assert!(text.contains(&expected), "missing {expected:?} in {text}");
        }
        assert!(!text.contains("draft") && !text.contains("c3"), "{text}");

        let gone = BTreeMap::from([(task_url(), Current::Gone)]);
        let text = plan_prompt(&plan_version(1, "please fix"), 9, PLAN, &gone);
        assert!(
            text.contains("revision: 3 (the item no longer exists)"),
            "{text}"
        );
        assert!(text.contains("1 submitted comment(s)"), "{text}");
    }

    #[test]
    fn plan_prompt_says_when_the_current_revision_is_unknown() {
        let unknown = BTreeMap::from([(task_url(), Current::Unknown)]);
        let text = plan_prompt(&plan_version(1, "please fix"), 9, PLAN, &unknown);
        assert!(
            text.contains("revision: 3 (current revision unknown: the plan store couldn't be read; check the item before acting)\n"),
            "{text}"
        );
    }

    /// Answers `item` by the URL's last segment: `t<N>` is revision N, `gone` is deleted,
    /// `broken` fails and `slow` never answers.
    struct Items;

    #[async_trait::async_trait]
    impl PlanSource for Items {
        async fn load(
            &self,
            _: &crate::plan_source::PlanUrl,
        ) -> Result<crate::plan_source::PlanContent, PlanSourceError> {
            unreachable!()
        }
        async fn linked_attachment(
            &self,
            _: &crate::plan_source::PlanUrl,
            _: &CidUrl,
        ) -> Result<Option<crate::plan_source::AttachmentInfo>, PlanSourceError> {
            unreachable!()
        }
        async fn item(&self, url: &CidUrl) -> Result<ItemContent, PlanSourceError> {
            let url = url.to_string();
            match url.rsplit('/').next().unwrap_or_default() {
                "gone" => Err(PlanSourceError::NotFound(url)),
                "broken" => Err(PlanSourceError::Read(anyhow::anyhow!("broker down"))),
                "slow" => std::future::pending().await,
                id => Ok(ItemContent {
                    url: url.clone(),
                    kind: crate::plan_source::PlanItemKind::Task,
                    title: String::new(),
                    content: String::new(),
                    revision: id.trim_start_matches('t').parse().unwrap(),
                }),
            }
        }
        async fn attachment(
            &self,
            _: &CidUrl,
            _: u64,
        ) -> Result<crate::plan_source::AttachmentBytes, PlanSourceError> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn failed_and_timed_out_lookups_are_unknown() {
        let task = |id: &str| format!("{PLAN}/tasks/{id}");
        let items = ["t4", "gone", "broken", "slow"].map(task);
        let started = std::time::Instant::now();
        let current = lookup_revisions(
            &Items,
            items
                .iter()
                .cloned()
                .chain(["not a url".to_owned()])
                .collect(),
            Duration::from_millis(50),
        )
        .await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the timeout applies"
        );
        assert_eq!(
            current,
            BTreeMap::from([
                (task("t4"), Current::Revision(4)),
                (task("gone"), Current::Gone),
                (task("broken"), Current::Unknown),
                (task("slow"), Current::Unknown),
                ("not a url".to_owned(), Current::Unknown),
            ])
        );
    }

    #[test]
    fn plan_approval_names_the_approver() {
        let text = plan_prompt(&plan_version(0, "x"), 9, PLAN, &BTreeMap::new());
        assert!(
            text.ends_with("Review submitted with no comments (approved) by @alice.\n"),
            "{text}"
        );
    }

    #[test]
    fn oversized_plan_feedback_keeps_the_start_of_every_body() {
        let body = format!("{}{}", "x".repeat(30 * 1024), "TAIL");
        let text = plan_prompt(&plan_version(3, &body), 9, PLAN, &BTreeMap::new());
        assert!(text.len() <= MACHINE_BYTES, "{}", text.len());
        assert!(!text.contains("TAIL"), "bodies are cut short");
        assert_eq!(text.matches("[cut short:").count(), 3, "{text}");
        assert!(!text.contains("more\n"), "every comment fits: {text}");
        for expected in [
            "larger than 64 KiB".to_owned(),
            "http://localhost/plans/p".to_owned(),
            QUOTE_NOTICE.to_owned(),
            format!("comment_id: c0\nversion: 2\nauthor: @alice\nitem: {PLAN}/tasks/t1"),
            format!("item: cid:media:{}", "b".repeat(64)),
            format!("body:\n{}", "x".repeat(10 * 1024)),
            "reviews_resolve".to_owned(),
        ] {
            assert!(text.contains(&expected), "missing {expected:?} in {text}");
        }
    }

    #[test]
    fn plan_feedback_past_the_comment_floor_counts_the_rest() {
        let mut version = plan_version(1, "x");
        let first = version.review.comments[0].clone();
        version.review.comments.clear();
        let mut selected = Vec::new();
        for n in 0..100 {
            let mut comment = first.clone();
            comment.id = format!("c{n}");
            comment.body = "y".repeat(2 * 1024);
            selected.push(serde_json::json!({"id": comment.id, "content_version": 1}));
            version.review.comments.push(comment);
        }
        version.review.reviewers.as_mut().unwrap().insert(
            5,
            serde_json::from_value(serde_json::json!({
                "author": {"kind": "github", "github_user_id": 5, "login": "alice"},
                "selected": selected,
            }))
            .unwrap(),
        );
        let text = plan_prompt(&version, 9, PLAN, &BTreeMap::new());
        assert!(text.len() <= MACHINE_BYTES, "{}", text.len());
        assert!(text.contains("comment_id: c0\n") && !text.contains("comment_id: c99\n"));
        assert!(
            text.contains(" more\n") && text.contains("reviews_reply"),
            "{text}"
        );
    }

    #[test]
    fn plan_admission_ids_never_match_pushed_head_ids() {
        let key = "a".repeat(64);
        let id = plan_admission_id(PLAN, "g", 3, &key);
        assert_eq!(id, plan_admission_id(PLAN, "g", 3, &key));
        assert!(id.starts_with(ADMISSION_PREFIX));
        assert_ne!(id, admission_id(7, "abc", "g", 3, &key));
        for other in [
            plan_admission_id("cid:plan:a/b/c", "g", 3, &key),
            plan_admission_id(PLAN, "h", 3, &key),
            plan_admission_id(PLAN, "g", 4, &key),
            plan_admission_id(PLAN, "g", 3, &"b".repeat(64)),
        ] {
            assert_ne!(id, other);
        }
    }

    /// `wait` has the agent's access, and a sandbox may deny it a file that is still there. For the
    /// server, a path it can't resolve is gone.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_plan_file_in_a_closed_directory_is_unknown_to_wait_and_gone_for_the_server() {
        use crate::{
            plan_source::{FilePlanSource, FilePlans, PlanRoots},
            reviews::bucket::files::FileStore,
        };
        use std::{fs, os::unix::fs::PermissionsExt, sync::Arc};
        let dir = tempfile::tempdir().unwrap();
        let closed = dir.path().join("closed");
        fs::create_dir(&closed).unwrap();
        fs::write(closed.join("plan.md"), "x").unwrap();
        let retention = Duration::from_secs(3600);
        let store = FileStore::open(&dir.path().join("store"), retention).unwrap();
        let plans = Arc::new(FilePlans::open(&store, 64).unwrap());
        let roots = PlanRoots::open(dir.path(), &[]).unwrap();
        let paths = ["closed/plan.md".into()];
        let plan = plans.register(dir.path(), &paths, &roots).await.unwrap();
        let wait = FilePlanSource::unrestricted(plans.clone());
        let server = FilePlanSource::within(plans, roots);
        let current = async |source: &FilePlanSource| {
            let found = current_revision(source, plan.to_string(), Duration::from_secs(60));
            found.await.1
        };
        assert!(matches!(current(&wait).await, Current::Revision(_)));

        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
        // Permission bits don't stop root.
        let denied = fs::read(closed.join("plan.md")).is_err();
        let found = (current(&wait).await, current(&server).await);
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
        if denied {
            assert!(matches!(found, (Current::Unknown, Current::Gone)));
        }
        fs::remove_file(closed.join("plan.md")).unwrap();
        assert!(matches!(current(&wait).await, Current::Gone));
    }
}
