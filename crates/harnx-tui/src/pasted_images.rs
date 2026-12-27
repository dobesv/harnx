//! Attach images that the terminal pastes as file paths.
//!
//! A bracketed paste carries only text, so terminals such as Orca save a
//! clipboard image to a temporary file and paste its path. The agent often
//! can't read that path from its sandbox, so the image itself is attached.

use crate::types::Tui;
use std::path::{Path, PathBuf};

// qual:allow(coupling, oi) reason: "Tui handlers live in focused modules; the shared frontend state is defined in types.rs"
impl Tui {
    /// Attach the images a paste refers to. Returns false, leaving the paste to
    /// the caller, unless the whole paste is paths of existing images and at
    /// least one could be attached. Each failed copy reports its own error.
    pub(super) async fn attach_pasted_images(&mut self, text: &str) -> bool {
        let attached_before = self.app.attachments.len();
        for path in pasted_image_paths(text) {
            self.attach_input_file(&path).await;
        }
        self.app.attachments.len() > attached_before
    }
}

/// Image files named by a paste that holds nothing but absolute paths: one path
/// as is, or shell-quoted paths as terminals write dropped files.
fn pasted_image_paths(text: &str) -> Vec<PathBuf> {
    let text = text.trim();
    // Before splitting: a raw path may hold spaces or Windows backslashes.
    if is_image_file(text) {
        return vec![text.into()];
    }
    match shell_words::split(text) {
        Ok(words) if words.iter().all(|word| is_image_file(word)) => {
            words.into_iter().map(PathBuf::from).collect()
        }
        _ => Vec::new(),
    }
}

fn is_image_file(path: &str) -> bool {
    // The extension check comes first so ordinary text never touches the disk.
    harnx_runtime::config::input::is_image(path)
        && Path::new(path).is_absolute()
        && Path::new(path).is_file()
}
