// SPDX-License-Identifier: MIT OR Apache-2.0

use harnx_blob_store::plans::{
    self, NoteDocument, NoteFrontMatter, PlanDocument, PlanFrontMatter, TaskDocument,
    TaskFrontMatter,
};

use super::*;

const PLAN: &str = "cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling";
const CREATED: &str = "2026-01-01T00:00:00Z";
const LATER: &str = "2026-02-02T00:00:00Z";

struct Docs {
    plan: PlanDocument,
    tasks: Vec<TaskDocument>,
    notes: Vec<NoteDocument>,
}

fn task(id: &str) -> TaskDocument {
    TaskDocument {
        front: TaskFrontMatter {
            id: id.into(),
            title: "Build".into(),
            summary: Some("Build it".into()),
            author: None,
            assignee: None,
            executor: None,
            tags: Vec::new(),
            plan: PLAN.into(),
            status: "open".into(),
            created_at: CREATED.into(),
            updated_at: None,
            dependencies: vec!["t0".into()],
        },
        body: "Steps.\n".into(),
    }
}

fn docs() -> Docs {
    Docs {
        plan: PlanDocument {
            front: PlanFrontMatter {
                id: "plan-review-tooling".into(),
                title: Some("Review me".into()),
                summary: Some("Why".into()),
                created_at: CREATED.into(),
                ..Default::default()
            },
            body: "Goals.\n".into(),
        },
        tasks: vec![task("t1")],
        notes: vec![NoteDocument {
            front: NoteFrontMatter {
                id: "n1".into(),
                summary: Some("Findings".into()),
                author: None,
                created_at: CREATED.into(),
                updated_at: None,
            },
            body: "Facts.\n".into(),
        }],
    }
}

fn item(url: String, kind: PlanItemKind, content: String) -> ItemContent {
    ItemContent {
        url,
        kind,
        title: String::new(),
        content,
        revision: 1,
    }
}

fn content(docs: &Docs) -> PlanContent {
    let mut items = vec![item(
        PLAN.into(),
        PlanItemKind::Index,
        plans::serialize_plan(&docs.plan).unwrap(),
    )];
    items.extend(docs.tasks.iter().map(|task| {
        item(
            format!("{PLAN}/tasks/{}", task.front.id),
            PlanItemKind::Task,
            plans::serialize_task(task).unwrap(),
        )
    }));
    items.extend(docs.notes.iter().map(|note| {
        item(
            format!("{PLAN}/notes/{}", note.front.id),
            PlanItemKind::Note,
            plans::serialize_note(note).unwrap(),
        )
    }));
    PlanContent {
        plan_url: PLAN.into(),
        origin: PlanOrigin::Nats,
        items,
        attachments: Vec::new(),
    }
}

fn version(change: fn(&mut Docs)) -> String {
    let mut docs = docs();
    change(&mut docs);
    content(&docs).version()
}

type Case = (&'static str, fn(&mut Docs));

#[test]
fn reviewable_text_changes_the_version() {
    let cases: &[Case] = &[
        ("plan title", |d| d.plan.front.title = Some("Other".into())),
        ("plan summary", |d| {
            d.plan.front.summary = Some("Other".into())
        }),
        ("plan body", |d| d.plan.body.push_str("More.\n")),
        ("task title", |d| d.tasks[0].front.title = "Other".into()),
        ("task summary", |d| d.tasks[0].front.summary = None),
        ("task body", |d| d.tasks[0].body.push_str("- [x] done\n")),
        ("dependency added", |d| {
            d.tasks[0].front.dependencies.push("t2".into())
        }),
        ("dependencies removed", |d| {
            d.tasks[0].front.dependencies.clear()
        }),
        ("task added", |d| d.tasks.push(task("t2"))),
        ("task removed", |d| d.tasks.clear()),
        ("note summary", |d| {
            d.notes[0].front.summary = Some("Other".into())
        }),
        ("note body", |d| d.notes[0].body.push_str("More.\n")),
        ("note added", |d| {
            let mut note = d.notes[0].clone();
            note.front.id = "n2".into();
            d.notes.push(note);
        }),
        ("note removed", |d| d.notes.clear()),
    ];
    let before = version(|_| {});
    for (name, change) in cases {
        assert_ne!(version(*change), before, "{name}");
    }
}

#[test]
fn bookkeeping_leaves_the_version_alone() {
    let cases: &[Case] = &[
        ("task status", |d| d.tasks[0].front.status = "closed".into()),
        ("task tags", |d| d.tasks[0].front.tags.push("ready".into())),
        ("task assignee", |d| {
            d.tasks[0].front.assignee = Some("a".into())
        }),
        ("task executor", |d| {
            d.tasks[0].front.executor = Some("e".into())
        }),
        ("task author", |d| {
            d.tasks[0].front.author = Some("a".into())
        }),
        ("task timestamps", |d| {
            d.tasks[0].front.created_at = LATER.into();
            d.tasks[0].front.updated_at = Some(LATER.into());
        }),
        ("plan assignee", |d| {
            d.plan.front.assignee = Some("a".into())
        }),
        ("plan executor", |d| {
            d.plan.front.executor = Some("e".into())
        }),
        ("plan branch", |d| {
            d.plan.front.git_branch = Some("feat/x".into())
        }),
        ("plan timestamps", |d| {
            d.plan.front.updated_at = Some(LATER.into())
        }),
        ("note timestamps", |d| {
            d.notes[0].front.updated_at = Some(LATER.into())
        }),
    ];
    let before = version(|_| {});
    assert!(before.starts_with("v1-nats-"), "{before}");
    for (name, change) in cases {
        assert_eq!(version(*change), before, "{name}");
    }
}

#[test]
fn load_order_titles_and_revisions_are_ignored() {
    let mut docs = docs();
    docs.tasks.push(task("t2"));
    let mut loaded = content(&docs);
    let before = loaded.version();
    loaded.items.reverse();
    for item in &mut loaded.items {
        // Derived from the content, or moved by any write.
        item.title = "derived".into();
        item.revision += 1;
    }
    assert_eq!(loaded.version(), before);
}

#[test]
fn reordering_dependencies_changes_the_version() {
    assert_ne!(
        version(|d| d.tasks[0].front.dependencies = vec!["t0".into(), "t2".into()]),
        version(|d| d.tasks[0].front.dependencies = vec!["t2".into(), "t0".into()]),
    );
}

#[test]
fn absent_and_empty_fields_differ_and_field_boundaries_count() {
    assert_ne!(
        version(|d| d.plan.front.summary = None),
        version(|d| d.plan.front.summary = Some(String::new())),
    );
    assert_ne!(
        version(|d| {
            d.plan.front.title = Some("ab".into());
            d.plan.front.summary = Some("c".into());
        }),
        version(|d| {
            d.plan.front.title = Some("a".into());
            d.plan.front.summary = Some("bc".into());
        }),
    );
}

#[test]
fn file_plans_and_unparseable_records_are_hashed_whole() {
    let mut closed = docs();
    closed.tasks[0].front.status = "closed".into();
    let file = |docs: &Docs| PlanContent {
        origin: PlanOrigin::File,
        ..content(docs)
    };
    let version = file(&docs()).version();
    assert!(version.starts_with("v1-file-"), "{version}");
    assert_ne!(file(&closed).version(), version);

    let mut broken = content(&docs());
    broken.items[1].content = "no front matter".into();
    let before = broken.version();
    assert!(before.starts_with("v1-nats-"), "{before}");
    broken.items[1].content.push(' ');
    assert_ne!(broken.version(), before);
}

#[test]
fn an_unparseable_index_is_hashed_whole() {
    // No `id`, so it isn't a plan record and even bookkeeping counts.
    let with_assignee = |assignee: &str| {
        let mut plan = content(&docs());
        plan.items[0].content = format!("---\nassignee: {assignee}\n---\nGoals.\n");
        plan.version()
    };
    assert_ne!(with_assignee("a"), with_assignee("b"));
}

/// A record that doesn't parse whose content is a parsed record's body.
#[test]
fn a_raw_record_does_not_collide_with_a_parsed_one() {
    let parsed = content(&docs());
    let mut raw = parsed.clone();
    raw.items[2].content = docs().notes[0].body.clone();
    assert_ne!(raw.version(), parsed.version());
}

const STORED_PLAN: &str = r#"---
id: plan-review-tooling
title: Review me
assignee: someone
github_issue: 7
unknown_field: ignored
created_at: 2026-01-01T00:00:00Z
---
# Goals

Ship it.
"#;

const STORED_TASK: &str = r#"---
id: t2
title: Build
summary: Build it
plan: cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling
status: closed
tags: [ready]
dependencies:
- t1
created_at: 2026-01-02T00:00:00Z
---
Steps.
"#;

const STORED_NOTE: &str = r#"---
id: n1
summary: Findings
author: someone
created_at: 2026-01-03T00:00:00Z
---
Facts.
"#;

/// Stored approvals keep these strings, so a change that moves them silently outdates every
/// approval. If this test fails, the hashed fields, their encoding or the record parser
/// changed: give the new form a new `v<N>-` prefix rather than only updating the values.
#[test]
fn versions_of_stored_text_are_pinned() {
    let nats = PlanContent {
        plan_url: PLAN.into(),
        origin: PlanOrigin::Nats,
        items: vec![
            item(PLAN.into(), PlanItemKind::Index, STORED_PLAN.into()),
            item(
                format!("{PLAN}/tasks/t2"),
                PlanItemKind::Task,
                STORED_TASK.into(),
            ),
            item(
                format!("{PLAN}/notes/n1"),
                PlanItemKind::Note,
                STORED_NOTE.into(),
            ),
        ],
        attachments: Vec::new(),
    };
    assert_eq!(
        nats.version(),
        "v1-nats-8faf15156f1e5caf2422b34e0e7bd890efa96a6ae4cf1f65325db3e184a98d86"
    );

    let plan = "cid:plan:files/0123456789abcdef/plan";
    let file = PlanContent {
        plan_url: plan.into(),
        origin: PlanOrigin::File,
        items: vec![
            item(
                plan.into(),
                PlanItemKind::Index,
                "# Plan\n\nstatus: open\n".into(),
            ),
            item(
                format!("{plan}/tasks/task"),
                PlanItemKind::Task,
                "- [ ] Build it\n".into(),
            ),
        ],
        ..nats
    };
    assert_eq!(
        file.version(),
        "v1-file-4a778a237630430294ec2500d12da84283989a305eca512fc4c9ba0378466dad"
    );
}
