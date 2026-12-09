use super::super::bounded::{bounded_document, ReadDocument};
use super::super::params::*;
use super::super::store::*;
use super::{pagination::KeyPage, require_plan, OperationContext};
use anyhow::anyhow;
use harnx_blob_store::plans::{
    create_document, delete_document, get_document, get_documents, list_document_keys, parse_note,
    serialize_note, update_document, NoteDocument, NoteFrontMatter,
};
use harnx_core::cid_url::{CidUrl, PlanItem};
use rmcp::model::{CallToolResult, ErrorData};
use serde_json::{json, Value};

pub(crate) async fn list(
    context: &OperationContext<'_>,
    params: ListNotesParams,
) -> Result<CallToolResult, ErrorData> {
    let plan = parse_plan_url(&params.plan)?;
    require_plan(context, &plan).await?;
    let prefix = format!(
        "{}notes/",
        harnx_blob_store::plans::plan_prefix(&plan).map_err(map_internal)?
    );
    let keys = list_document_keys(context.store, &prefix)
        .await
        .map_err(map_internal)?;
    let page = KeyPage::select(keys, &prefix, params.limit, params.cursor.as_deref())?;
    let documents = get_documents(context.store, &page.keys)
        .await
        .map_err(map_internal)?;
    let notes = documents
        .into_iter()
        .map(|(_, stored)| parse_note(&stored.content).map(|note| listed_note_json(&note)))
        .collect::<anyhow::Result<Vec<_>>>()
        .map_err(map_internal)?;
    result_page(notes, page.next_cursor, context.structured_result)
}

fn resolve_requested_note_id(plan: &CidUrl, id: Option<&str>) -> Result<Option<String>, ErrorData> {
    id.map(|id| {
        if id.starts_with("cid:") {
            match parse_note_url(plan, id)? {
                CidUrl::Plan {
                    item: PlanItem::Note(id),
                    ..
                } => validate_item_id(&id),
                _ => Err(ErrorData::invalid_params("expected note URL", None)),
            }
        } else {
            validate_item_id(id)
        }
    })
    .transpose()
}

pub(crate) async fn add(
    context: &OperationContext<'_>,
    params: AddNoteParams,
) -> Result<CallToolResult, ErrorData> {
    let plan = parse_plan_url(&params.plan)?;
    require_plan(context, &plan).await?;
    let requested_id = resolve_requested_note_id(&plan, params.id.as_deref())?;
    for _ in 0..100 {
        let id = requested_id.clone().unwrap_or_else(gen_id);
        let url = item_url(&plan, PlanItem::Note(id));
        let document = NoteDocument {
            front: NoteFrontMatter {
                id: url.to_string(),
                summary: params.summary.clone(),
                author: params.author.clone(),
                created_at: now_iso(),
                updated_at: None,
            },
            body: params.body.clone(),
        };
        let serialized = serialize_note(&document).map_err(map_internal)?;
        match create_document(context.store, &url, &serialized).await {
            Ok(_) => {
                let path = format!("{url}.md");
                let summary = change_summary(DocumentChange {
                    before: "",
                    after: &serialized,
                    path: &path,
                });
                context.touch(&plan).await;
                return result_with_change_and_resources(
                    ChangeResult {
                        message: format!("added note {url} to plan {plan}"),
                        summary,
                    },
                    item_resources(&plan, &url, "note", &note_label(&document, &url)),
                );
            }
            Err(error) => {
                let exists = get_document(context.store, &url)
                    .await
                    .map_err(map_internal)?
                    .is_some();
                if exists && requested_id.is_none() {
                    continue;
                }
                if exists {
                    return Err(ErrorData::invalid_params(
                        format!("note already exists: {url}"),
                        None,
                    ));
                }
                return Err(map_internal(error));
            }
        }
    }
    Err(ErrorData::internal_error(
        "could not allocate a unique note ID",
        None,
    ))
}

pub(crate) async fn get(
    context: &OperationContext<'_>,
    params: GetNoteParams,
) -> Result<CallToolResult, ErrorData> {
    let (plan, url) = note_location(&params.plan, &params.note_id)?;
    let stored = get_document(context.store, &url)
        .await
        .map_err(map_internal)?
        .ok_or_else(|| ErrorData::invalid_params(format!("note not found: {url}"), None))?;
    let note = parse_note(&stored.content).map_err(map_internal)?;
    let resources = item_resources(&plan, &url, "note", &note_label(&note, &url));
    bounded_document(
        context,
        ReadDocument {
            subject: "Note",
            url,
            value: note_json(&note),
            resources,
        },
    )
    .await
}

fn note_location(plan: &str, id: &str) -> Result<(CidUrl, CidUrl), ErrorData> {
    let plan = parse_plan_url(plan)?;
    let note = if id.starts_with("cid:") {
        parse_note_url(&plan, id)?
    } else {
        item_url(&plan, PlanItem::Note(validate_item_id(id)?))
    };
    Ok((plan, note))
}

pub(crate) async fn update(
    context: &OperationContext<'_>,
    params: UpdateNoteParams,
) -> Result<CallToolResult, ErrorData> {
    let (plan, url) = note_location(&params.plan, &params.note_id)?;
    let edit_params = params.clone();
    let mut before_body = String::new();
    let stored = update_document(context.store, &url, |content| {
        let note = parse_note(content)?;
        before_body.clone_from(&note.body);
        update_note_document(note, &edit_params)
    })
    .await
    .map_err(map_internal)?;
    let note = parse_note(&stored.content).map_err(map_internal)?;
    let path = format!("{url}.md");
    let summary = change_summary(DocumentChange {
        before: &before_body,
        after: &note.body,
        path: &path,
    });
    context.touch(&plan).await;
    result_with_change_and_resources(
        ChangeResult {
            message: format!("updated note {url} (revision {})", stored.revision),
            summary,
        },
        item_resources(&plan, &url, "note", &note_label(&note, &url)),
    )
}

fn update_note_document(
    mut note: NoteDocument,
    params: &UpdateNoteParams,
) -> anyhow::Result<String> {
    note.front.summary = params.summary.clone().or(note.front.summary);
    note.front.author = params.author.clone().or(note.front.author);
    note.front.updated_at = Some(now_iso());
    note.body = apply_body_edit(
        &note.body,
        BodyEdit {
            replace: params.replace_body.clone(),
            append: params.append_body.clone(),
            replace_in: params.replace_in_body.clone(),
        },
    )
    .map_err(|error| anyhow!(error.message.to_string()))?;
    serialize_note(&note)
}

pub(crate) async fn delete(
    context: &OperationContext<'_>,
    params: DeleteNoteParams,
) -> Result<CallToolResult, ErrorData> {
    let (plan, url) = note_location(&params.plan, &params.note_id)?;
    let content = delete_document(context.store, &url)
        .await
        .map_err(map_internal)?
        .ok_or_else(|| ErrorData::invalid_params(format!("note not found: {url}"), None))?;
    let path = format!("{url}.md");
    let summary = change_summary(DocumentChange {
        before: &content,
        after: "",
        path: &path,
    });
    context.touch(&plan).await;
    result_with_change(ChangeResult {
        message: format!("deleted note {url}"),
        summary,
    })
}

fn note_json(note: &NoteDocument) -> Value {
    json!({
        "id": note.front.id,
        "summary": note.front.summary,
        "author": note.front.author,
        "created_at": note.front.created_at,
        "updated_at": note.front.updated_at,
        "body": note.body,
    })
}

const NOTE_BODY_PREVIEW_CHARS: usize = 200;

fn listed_note_json(note: &NoteDocument) -> Value {
    let mut value = note_json(note);
    value["body"] = Value::String(truncate_note_preview(&note.body));
    value
}

fn truncate_note_preview(body: &str) -> String {
    let mut chars = body.chars();
    let preview: String = chars.by_ref().take(NOTE_BODY_PREVIEW_CHARS).collect();
    if chars.next().is_some() {
        let mut truncated: String = preview.chars().take(NOTE_BODY_PREVIEW_CHARS - 1).collect();
        truncated.push('…');
        truncated
    } else {
        preview
    }
}

fn note_label(note: &NoteDocument, url: &CidUrl) -> String {
    non_empty(note.front.summary.as_deref())
        .map(ToOwned::to_owned)
        .or_else(|| plan_item_id(&url.to_string()))
        .unwrap_or_else(|| url.to_string())
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn note_preview_preserves_empty_short_and_boundary_bodies() {
        for body in ["", "short", &"x".repeat(NOTE_BODY_PREVIEW_CHARS)] {
            assert_eq!(truncate_note_preview(body), body);
        }
    }

    #[test]
    fn note_preview_is_bounded_and_marks_truncation() {
        let body = "x".repeat(NOTE_BODY_PREVIEW_CHARS + 1);
        let preview = truncate_note_preview(&body);
        assert_eq!(preview.chars().count(), NOTE_BODY_PREVIEW_CHARS);
        assert!(preview.ends_with('…'));
        assert_eq!(
            preview,
            format!("{}…", "x".repeat(NOTE_BODY_PREVIEW_CHARS - 1))
        );
    }

    #[test]
    fn note_preview_never_splits_unicode_characters() {
        let body = "é🙂".repeat(NOTE_BODY_PREVIEW_CHARS);
        let preview = truncate_note_preview(&body);
        assert_eq!(preview.chars().count(), NOTE_BODY_PREVIEW_CHARS);
        assert!(preview.ends_with('…'));
        assert!(preview.is_char_boundary(preview.len()));
    }
}
