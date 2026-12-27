use super::*;
use std::path::PathBuf;

const IMAGE_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nimage";

fn write_image(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, IMAGE_BYTES).unwrap();
    path
}

/// Paste into a draft, then return the attachment names and the draft.
async fn paste_into_draft(text: String) -> (Vec<String>, String) {
    let mut tui = Tui::init(&test_config()).await.unwrap();
    tui.set_input_text("look: ");
    tui.handle_paste(text).await;
    let staging_dir = tui.app.attachment_dir.clone();
    let names = tui
        .app
        .attachments
        .iter()
        .map(|attachment| {
            assert_eq!(attachment.path.parent(), staging_dir.as_deref());
            assert_eq!(std::fs::read(&attachment.path).unwrap(), IMAGE_BYTES);
            attachment.display_name.clone()
        })
        .collect();
    let draft = tui.app.input.lines().join("\n");
    tui.cleanup_attachments();
    (names, draft)
}

#[tokio::test]
async fn pasted_image_path_attaches_a_copy_and_keeps_the_draft() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["orca-paste-1-a.png", "Screen Shot 1.JPG"] {
        let path = write_image(&dir, name);
        let (names, draft) = paste_into_draft(path.display().to_string()).await;
        assert_eq!(names, [name]);
        assert_eq!(draft, "look: ");
        assert!(path.exists(), "detaching must not delete the pasted file");
    }
}

#[tokio::test]
async fn pasted_shell_quoted_image_paths_attach_every_image() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ["a b.png", "it's.webp"].map(|name| write_image(&dir, name));
    let quoted = shell_words::join(paths.iter().map(|path| path.to_str().unwrap()));
    let (names, draft) = paste_into_draft(format!("{quoted} ")).await;
    assert_eq!(names, ["a b.png", "it's.webp"]);
    assert_eq!(draft, "look: ");
}

#[tokio::test]
async fn many_pasted_images_attach_instead_of_becoming_a_text_file() {
    let dir = tempfile::tempdir().unwrap();
    let expected: Vec<String> = (1..=9).map(|n| format!("{n}.png")).collect();
    let paths: Vec<String> = expected
        .iter()
        .map(|name| write_image(&dir, name).display().to_string())
        .map(|path| shell_words::quote(&path).into_owned())
        .collect();
    let (names, draft) = paste_into_draft(paths.join("\n")).await;
    assert_eq!(names, expected);
    assert_eq!(draft, "look: ");
}

#[tokio::test]
async fn paste_that_is_not_only_existing_images_stays_text() {
    let dir = tempfile::tempdir().unwrap();
    let image = write_image(&dir, "shot.png").display().to_string();
    let notes = write_image(&dir, "notes.txt").display().to_string();
    let missing = dir.path().join("missing.png").display().to_string();
    let folder = dir.path().join("folder.png");
    std::fs::create_dir(&folder).unwrap();
    for text in [
        format!("compare {image}"),
        shell_words::join([&image, &missing]),
        notes,
        missing,
        folder.display().to_string(),
        "shot.png".to_string(),
        " ".to_string(),
    ] {
        let (names, draft) = paste_into_draft(text.clone()).await;
        assert!(names.is_empty(), "attached {names:?} for {text:?}");
        assert_eq!(draft, format!("look: {text}"));
    }
}

#[tokio::test]
async fn pasted_image_that_cannot_be_copied_stays_in_the_draft() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_image(&dir, "shot.png").display().to_string();
    let mut tui = Tui::init(&test_config()).await.unwrap();
    // Copying into a staging directory that is gone fails on every platform.
    tui.app.attachment_dir = Some(dir.path().join("gone"));
    tui.handle_paste(path.clone()).await;
    assert!(tui.app.attachments.is_empty());
    assert_eq!(tui.app.input.lines().join("\n"), path);
    assert!(tui
        .app
        .transcript
        .iter()
        .any(|item| matches!(item, TranscriptItem::ErrorText(error) if error.contains(&path))));
}

#[tokio::test]
async fn pasted_image_reaches_the_model_as_media() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_image(&dir, "shot.png");
    let config = test_config();
    let mut tui = Tui::init(&config).await.unwrap();
    tui.handle_paste(path.display().to_string()).await;
    let paths = tui
        .app
        .attachments
        .iter()
        .map(|attachment| attachment.path.display().to_string())
        .collect();
    let input = harnx_runtime::config::input::from_files(&config, "", paths, None)
        .await
        .unwrap();
    assert_eq!(input.medias.len(), 1);
    assert!(input.medias[0].starts_with("data:image/png;base64,"));
    tui.cleanup_attachments();
}
