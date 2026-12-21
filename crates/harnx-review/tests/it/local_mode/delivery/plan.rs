// SPDX-License-Identifier: MIT OR Apache-2.0

//! Plan review submit delivery into real harnx sessions.

use super::{delivered, local_route, prompts, session, LOCAL_WORKER};
use crate::{
    local_mode::tools::plan::{plan_harness, PlanComment, PlanDraft},
    nats_auth::fixture::AuthFixture,
};
use harnx_blob_store::plans;
use harnx_core::cid_url::CidUrl;
use harnx_review::auth::config::OAuthProvider;
use harnx_runtime::config::LOCAL_CLUSTER_KEY;
use std::time::Duration;

#[tokio::test]
async fn plan_submit_prompts_current_generation_sessions_with_the_selected_comments() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (h, s) = plan_harness(&f).await;
    // Rows are walked in key order; the stale row sorts first, so by the time the live
    // recipients have their prompt it has been handled.
    let mut keys = [
        session(&h, LOCAL_CLUSTER_KEY, local_route()).await,
        session(&h, LOCAL_CLUSTER_KEY, local_route()).await,
        session(&h, LOCAL_CLUSTER_KEY, local_route()).await,
    ];
    keys.sort();
    let [stale, first, second] = keys;
    let unrelated = session(&h, LOCAL_CLUSTER_KEY, local_route()).await;
    for key in [&stale, &first, &second, &unrelated] {
        h.lease(key, LOCAL_WORKER).await;
    }
    let linked = h.link_plan(&first, &s.plan).await.unwrap();
    h.link_plan(&second, &s.plan).await.unwrap();
    h.link_plan(&stale, &s.plan).await.unwrap();
    h.put_stale_plan(&s.plan, &stale, "earlier").await;
    let draft = PlanDraft {
        plan: &s.plan,
        generation: linked["generation"].clone(),
    };
    let revision = h.item_revision(&s.plan, &s.task).await;
    let comment = |comment| h.plan_comment(&draft, comment);

    let (line, _) = comment(PlanComment::line(
        "Line two is vague.",
        &s.task,
        revision,
        2,
    ))
    .await;
    let (whole, _) = comment(PlanComment::whole(
        "Split this task.",
        &s.task,
        Some(revision),
    ))
    .await;
    let (media, _) = comment(PlanComment::whole("Mockup needs a header.", &s.html, None)).await;
    let (unselected, _) = comment(PlanComment::whole("Not ready yet.", &s.svg, None)).await;
    h.plan_submit(&s.plan, &[&line, &whole, &media]).await;

    let first_prompts = delivered(&h, &first, 1).await;
    let second_prompts = delivered(&h, &second, 1).await;
    assert_eq!(first_prompts[0].1, second_prompts[0].1);
    assert_ne!(
        first_prompts[0].0, second_prompts[0].0,
        "one id per session"
    );
    let text = &first_prompts[0].1;
    let plan_url = s.plan.to_string();
    // The prompt names the bare page URL: the link's token stays out of delivered text.
    let (page, token) = linked["url"]
        .as_str()
        .unwrap()
        .split_once("?token=")
        .unwrap();
    assert!(
        text.starts_with(&format!("Plan review submitted for {plan_url}\n{page}\n")),
        "{text}"
    );
    assert!(!text.contains(token), "{text}");
    for expected in [
        format!("plan_url: {plan_url}"),
        format!("generation: {}", draft.generation.as_str().unwrap()),
        "3 submitted comment(s)".to_owned(),
        format!("comment_id: {line}"),
        format!("item: {} (lines 2-2)\nrevision: {revision}\n", s.task),
        "quote:\n<quoted-plan-content>\nid: t1\n</quoted-plan-content>\n".to_owned(),
        "body:\nLine two is vague.".to_owned(),
        format!("comment_id: {whole}"),
        format!("item: {} (whole item)\nrevision: {revision}\n", s.task),
        format!("comment_id: {media}"),
        format!("item: {} (whole attachment)\n", s.html),
        format!("reviews_resolve, passing plan_url {plan_url}"),
    ] {
        assert!(text.contains(&expected), "missing {expected:?} in {text}");
    }
    assert!(
        !text.contains(&unselected) && !text.contains("Not ready yet."),
        "{text}"
    );
    for key in [&stale, &unrelated] {
        assert!(
            prompts(&h, key).await.is_empty(),
            "{key} must not be prompted"
        );
    }

    // The same selection again changes nothing, so nobody is prompted again.
    h.plan_submit(&s.plan, &[&line, &whole, &media]).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(delivered(&h, &first, 1).await.len(), 1);
}

#[tokio::test]
async fn oversized_plan_feedback_cuts_each_body_short() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (h, s) = plan_harness(&f).await;
    let key = session(&h, LOCAL_CLUSTER_KEY, local_route()).await;
    h.lease(&key, LOCAL_WORKER).await;
    let draft = h.plan_draft(&key, &s.plan).await;
    let revision = h.item_revision(&s.plan, &s.task).await;

    // Feedback over 64 KiB keeps every comment, each body cut short to its share. Each body
    // is a different letter, so a check can only be met by its own comment.
    let bodies: Vec<String> = ('a'..='e')
        .map(|c| c.to_string().repeat(16 * 1024))
        .collect();
    let mut big = Vec::new();
    for body in &bodies {
        let comment = PlanComment::whole(body, &s.task, Some(revision));
        big.push(h.plan_comment(&draft, comment).await.0);
    }
    let selected: Vec<&str> = big.iter().map(String::as_str).collect();
    h.plan_submit(&s.plan, &selected).await;
    let prompts = delivered(&h, &key, 1).await;
    let fallback = &prompts[0].1;
    assert!(fallback.len() <= 64 * 1024, "{}", fallback.len());
    assert!(fallback.contains("larger than 64 KiB"), "{fallback}");
    assert_eq!(
        fallback.matches("[cut short:").count(),
        big.len(),
        "{fallback}"
    );
    for (id, body) in big.iter().zip(&bodies) {
        let entry = format!("comment_id: {id}\nversion: 1\n");
        assert!(fallback.contains(&entry), "missing {id} in {fallback}");
        let letter = &body[..1];
        assert!(
            fallback.contains(&format!("body:\n{}", &body[..8 * 1024])),
            "{id} keeps the start of its body"
        );
        assert!(!fallback.contains(body.as_str()), "{id} is cut short");
        assert!(
            fallback.contains(&format!("{letter}\n[cut short: ")),
            "{id}'s body ends in the cut marker"
        );
    }
}

#[tokio::test]
async fn plan_submit_reports_items_changed_or_deleted_since_commenting() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (h, s) = plan_harness(&f).await;
    let key = session(&h, LOCAL_CLUSTER_KEY, local_route()).await;
    h.lease(&key, LOCAL_WORKER).await;
    let draft = h.plan_draft(&key, &s.plan).await;

    // A second task to delete, a copy of the seeded one.
    let doomed = CidUrl::parse(&s.task.to_string().replace("/tasks/t1", "/tasks/t2")).unwrap();
    let content = plans::get_document(&s.kv, &s.task)
        .await
        .unwrap()
        .unwrap()
        .content
        .replace("id: t1", "id: t2");
    plans::create_document(&s.kv, &doomed, &content)
        .await
        .unwrap();

    let revision = h.item_revision(&s.plan, &s.task).await;
    let doomed_revision = h.item_revision(&s.plan, &doomed).await;
    let (changed, _) = h
        .plan_comment(
            &draft,
            PlanComment::line("Line two is vague.", &s.task, revision, 2),
        )
        .await;
    let (deleted, _) = h
        .plan_comment(
            &draft,
            PlanComment::whole("Drop this task.", &doomed, Some(doomed_revision)),
        )
        .await;

    // The plan moves on before the review is submitted.
    let edited = plans::update_document(&s.kv, &s.task, |content| {
        Ok(format!("{content}One more line.\n"))
    })
    .await
    .unwrap();
    plans::delete_document(&s.kv, &doomed).await.unwrap();
    h.plan_submit(&s.plan, &[&changed, &deleted]).await;

    let prompts = delivered(&h, &key, 1).await;
    let text = &prompts[0].1;
    for expected in [
        format!("comment_id: {changed}\n"),
        format!("comment_id: {deleted}\n"),
        format!(
            "item: {} (lines 2-2)\nrevision: {revision} (changed since; current revision {})\n",
            s.task, edited.revision
        ),
        "body:\nLine two is vague.".to_owned(),
        format!(
            "item: {doomed} (whole item)\nrevision: {doomed_revision} (the item no longer exists)\n"
        ),
        "body:\nDrop this task.".to_owned(),
    ] {
        assert!(text.contains(&expected), "missing {expected:?} in {text}");
    }
}
