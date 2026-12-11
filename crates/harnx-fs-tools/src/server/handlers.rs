use base64::Engine;
use harnx_toolset_server::content::WithAudience;

// Auto-split from server.rs for cohesion. See server/mod.rs.
use super::mutation_result::Report;
use super::*;

type ReadLinesPage<'a> = (Vec<(usize, &'a str)>, usize, usize);

/// One text for the `rollback_file` tool wherever the filesystem server
/// advertises it (toolset and `--mcp-stdio` back-compat list). The bash
/// toolset carries the same wording in its own crate; keep them in sync.
pub(crate) const ROLLBACK_FILE_DESCRIPTION: &str = "Restore the files recorded in a harnx history snapshot into the working tree. The commit_id is a snapshot id, in full or as a prefix of at least 7 hex digits. The first id on a summary line is the state before that change and the second is the state after it; the 'commit' line of a full diff is the state after. Only the paths recorded in the snapshot are restored, as uncommitted working-tree changes: paths absent from the snapshot are kept, and HEAD, refs and the index are not moved. A snapshot with an empty tree restores nothing, so it cannot undo a file creation. To undo one change, reverse-apply its diff with the repository and ids from the summary line: git -C <repo> diff --binary <before> <after> | git -C <repo> apply -R.";

impl FsServer {
    pub(crate) async fn observation_for_args(
        &self,
        tool: &str,
        args: &Value,
    ) -> Option<ExecutionContextObservation> {
        let path = self.progress_location_for_args(tool, args)?;
        let current_dir = std::env::current_dir().ok();
        let workspace = self
            .allowlist
            .default_read_directory(current_dir.as_deref())
            .unwrap_or_else(|| path.clone());
        Some(ExecutionContextObservation::observe_async(workspace, path).await)
    }

    pub(crate) fn progress_location_for_args(&self, tool: &str, args: &Value) -> Option<PathBuf> {
        match tool {
            "read" | "ls" => validate_path(args.get("path")?.as_str()?, &self.allowlist).ok(),
            "write" | "write_attachment" | "write_bytes" | "edit" | "insert" | "re_replace" => {
                validate_write_path(args.get("path")?.as_str()?, &self.allowlist).ok()
            }
            "grep" | "find" => match args.get("path").and_then(Value::as_str) {
                Some(path) => validate_path(path, &self.allowlist).ok(),
                None => default_search_path(&self.allowlist).ok(),
            },
            "rollback_file" => {
                validate_write_path(args.get("repo_path")?.as_str()?, &self.allowlist).ok()
            }
            _ => None,
        }
    }

    pub fn new(allowlist: ResolvedAllowlist) -> Self {
        Self {
            allowlist: Arc::new(allowlist),
            attachment_resolver: None,
            sandbox_transport: false,
            history: Arc::new(HistoryManager::new()),
            repo_locks: Arc::new(Mutex::new(HashMap::new())),
            file_locks: Arc::new(Mutex::new(HashMap::new())),
            structure_cache: Arc::default(),
        }
    }

    fn repo_lock_key_for_path(path: &Path) -> PathBuf {
        harnx_git_history::discover::find_repo_for_path(path)
            .or_else(|| path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| path.to_path_buf())
    }

    pub(super) fn repo_lock_for_path(&self, path: &Path) -> Arc<RwLock<()>> {
        let key = Self::repo_lock_key_for_path(path);
        let mut locks = self
            .repo_locks
            .lock()
            .expect("repo lock registry mutex poisoned");
        locks.retain(|_, weak| weak.strong_count() > 0);

        if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
            return lock;
        }

        let lock = Arc::new(RwLock::new(()));
        locks.insert(key, Arc::downgrade(&lock));
        lock
    }

    pub(super) fn lock_for_path(&self, path: &Path) -> Arc<AsyncMutex<()>> {
        let mut locks = self
            .file_locks
            .lock()
            .expect("per-file lock registry mutex poisoned");
        locks.retain(|_, weak| weak.strong_count() > 0);

        if let Some(lock) = locks.get(path).and_then(Weak::upgrade) {
            return lock;
        }

        let lock = Arc::new(AsyncMutex::new(()));
        locks.insert(path.to_path_buf(), Arc::downgrade(&lock));
        lock
    }

    #[cfg(test)]
    pub(crate) async fn repo_read_guard_for_path(
        &self,
        path: &Path,
    ) -> tokio::sync::OwnedRwLockReadGuard<()> {
        self.repo_lock_for_path(path).read_owned().await
    }

    #[cfg(test)]
    pub(crate) async fn repo_write_guard_for_path(
        &self,
        path: &Path,
    ) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.repo_lock_for_path(path).write_owned().await
    }

    pub(crate) async fn snapshot_before(&self, path: &Path, label: &str) -> Option<gix::ObjectId> {
        self.history
            .snapshot_file(path, label)
            .await
            .map_err(|e| {
                log::warn!("history before-snapshot failed: {e}");
            })
            .ok()
    }

    #[cfg(test)]
    pub(crate) async fn snapshot_after_diff(
        &self,
        path: &Path,
        before: Option<gix::ObjectId>,
        label: &str,
    ) -> Option<String> {
        self.snapshot_after_change(path, before, label, DiffLevel::Full)
            .await
    }

    pub(super) fn paginate_read_lines<'a>(
        params: &ReadFileParams,
        mut numbered_lines: Vec<(usize, &'a str)>,
        notices: &mut Vec<String>,
    ) -> Result<ReadLinesPage<'a>, ErrorData> {
        let total_matching_lines = numbered_lines.len();

        // `offset` is 1-indexed. Reject an explicit 0 rather than silently
        // coercing it, matching read_exec_log's contract.
        if params.offset == Some(0) {
            return Err(ErrorData::invalid_params("offset must be >= 1", None));
        }
        let offset = params.offset.unwrap_or(1);

        // Validate the offset once, regardless of whether `tail` is also set,
        // so both code paths reject an offset past the end of the result set.
        if offset > total_matching_lines {
            return Err(ErrorData::internal_error(
                format!(
                    "Offset {} is beyond end of result set ({} matching lines total)",
                    offset, total_matching_lines
                ),
                None,
            ));
        }

        if let Some(tail) = params.tail {
            if tail == 0 {
                return Err(ErrorData::internal_error(
                    "tail must be at least 1".to_string(),
                    None,
                ));
            }

            // When combined with `offset`, first skip to the offset line, then
            // tail the remaining window. `offset` is 1-indexed; offset=1 (or
            // absent) means "no skip".
            let skip = offset - 1;
            let window_len = total_matching_lines - skip;
            if tail < window_len {
                notices.push(format!(
                    "showing last {} of {} matching lines",
                    tail, window_len
                ));
            }

            let start = total_matching_lines.saturating_sub(tail).max(skip);
            numbered_lines = numbered_lines.into_iter().skip(start).collect();
            return Ok((numbered_lines, start + 1, total_matching_lines));
        }

        let limit = params.limit.unwrap_or(DEFAULT_MAX_LINES);

        if limit == 0 {
            return Err(ErrorData::internal_error(
                "limit must be at least 1".to_string(),
                None,
            ));
        }

        let start = offset - 1;
        let end = start.saturating_add(limit).min(total_matching_lines);
        if end < total_matching_lines {
            notices.push(format!(
                "{} more matching lines. Use offset={} to continue",
                total_matching_lines - end,
                end + 1
            ));
        }

        Ok((numbered_lines[start..end].to_vec(), offset, end))
    }

    fn build_insert_content(params: &InsertParams, content: &str) -> Result<String, ErrorData> {
        let lines = content.split_inclusive('\n').collect::<Vec<_>>();
        let total_lines = lines.len();
        let append_mode = params.insert_line.is_none();
        let insert_line = params.insert_line.unwrap_or(total_lines);
        if insert_line > total_lines {
            return Err(ErrorData::invalid_params(
                format!(
                    "insert_line {} out of range for file with {} lines",
                    insert_line, total_lines
                ),
                None,
            ));
        }

        if params.column == Some(0) {
            return Err(invalid_params(
                "column is 1-indexed; 0 is invalid (use 1 for start of line or omit for whole-line insert)",
            ));
        }

        if insert_line == 0 {
            return Ok(format!("{}{}", params.insert_text, content));
        }

        if append_mode || params.column.unwrap_or(1) <= 1 {
            return Ok(format!(
                "{}{}{}",
                lines[..insert_line].join(""),
                params.insert_text,
                lines[insert_line..].join("")
            ));
        }

        Self::insert_with_column(params, &lines, insert_line)
    }

    fn insert_with_column(
        params: &InsertParams,
        lines: &[&str],
        insert_line: usize,
    ) -> Result<String, ErrorData> {
        let line = lines[insert_line - 1];
        let (stripped_line, had_newline) = match line.strip_suffix('\n') {
            Some(stripped) => (stripped, true),
            None => (line, false),
        };
        let column = params.column.expect("column validated by caller");
        let insert_index = column - 1;
        if insert_index > stripped_line.len() || !stripped_line.is_char_boundary(insert_index) {
            return Err(ErrorData::internal_error(
                format!(
                    "column {} is not a valid UTF-8 character boundary in line {}",
                    column, insert_line
                ),
                None,
            ));
        }

        let new_line = if had_newline {
            format!(
                "{}{}{}\n",
                &stripped_line[..insert_index],
                params.insert_text,
                &stripped_line[insert_index..]
            )
        } else {
            format!(
                "{}{}{}",
                &stripped_line[..insert_index],
                params.insert_text,
                &stripped_line[insert_index..]
            )
        };

        Ok(format!(
            "{}{}{}",
            lines[..insert_line - 1].join(""),
            new_line,
            lines[insert_line..].join("")
        ))
    }

    fn find_files_pattern(search_path: &Path, pattern: &str) -> String {
        let mut base_str = without_verbatim_prefix(&search_path.display().to_string());
        if std::path::MAIN_SEPARATOR != '/' {
            base_str = base_str.replace(std::path::MAIN_SEPARATOR, "/");
        }
        let escaped_base = glob::Pattern::escape(&base_str);
        format!("{escaped_base}/{pattern}")
    }

    fn collect_found_paths(
        search_path: &Path,
        glob_results: glob::Paths,
        max_results: usize,
    ) -> Vec<String> {
        let mut paths = Vec::new();
        for entry in glob_results {
            if paths.len() > max_results {
                break;
            }
            if let Ok(path) = entry {
                let relative = path
                    .strip_prefix(search_path)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                paths.push(relative);
            }
        }
        paths
    }

    fn image_mime_from_magic(bytes: &[u8]) -> Option<&'static str> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Some("image/png");
        }
        if bytes.starts_with(b"\xFF\xD8\xFF") {
            return Some("image/jpeg");
        }
        if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            return Some("image/gif");
        }
        if Self::is_webp(bytes) {
            return Some("image/webp");
        }

        None
    }

    fn is_webp(bytes: &[u8]) -> bool {
        bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
    }

    fn image_mime_from_ext(path: &std::path::Path) -> Option<&'static str> {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())?;

        match ext.as_str() {
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "gif" => Some("image/gif"),
            "webp" => Some("image/webp"),
            _ => None,
        }
    }

    pub(crate) fn detect_image_mime(path: &std::path::Path, bytes: &[u8]) -> Option<&'static str> {
        Self::image_mime_from_magic(bytes).or_else(|| Self::image_mime_from_ext(path))
    }

    fn try_read_image_content(
        path: &std::path::Path,
        bytes: &[u8],
        params_path: &str,
    ) -> Option<Result<CallToolResult, ErrorData>> {
        const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
        let mime = Self::detect_image_mime(path, bytes)?;

        if bytes.len() > MAX_IMAGE_BYTES {
            return Some(tool_error(format!(
                "'{}' image too large ({} bytes, max {}).",
                params_path,
                bytes.len(),
                MAX_IMAGE_BYTES
            )));
        }

        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        let summary = format!(
            "Read image '{}' ({}, {} bytes)",
            params_path,
            mime,
            bytes.len()
        );

        Some(Ok(CallToolResult::success(vec![
            ContentBlock::image(data, mime.to_string()).with_audience(vec![Role::Assistant]),
            ContentBlock::text(summary).with_audience(vec![Role::User]),
        ])))
    }
    /// A model gets control characters and invalid bytes dropped; a script gets
    /// the bytes `cat` would print, with invalid UTF-8 shown as U+FFFD.
    pub(super) fn decode_file(bytes: &[u8], style: ResultStyle) -> String {
        let decoded = String::from_utf8_lossy(bytes);
        match style {
            ResultStyle::Model => sanitize_output_text(&decoded),
            ResultStyle::Script => decoded.into_owned(),
        }
    }

    /// A script splits on `\n` only, so a CRLF file keeps its `\r`.
    pub(super) fn split_file_lines(text: &str, style: ResultStyle) -> Vec<&str> {
        match style {
            ResultStyle::Model => text.lines().collect(),
            ResultStyle::Script => text.split_terminator('\n').collect(),
        }
    }

    pub(super) fn nothing_to_read(
        path: &str,
        message: String,
        style: ResultStyle,
    ) -> CallToolResult {
        match style {
            ResultStyle::Model => CallToolResult::success(vec![ContentBlock::text(message)]),
            ResultStyle::Script => empty_read_result(path, message),
        }
    }

    /// The lines matching `grep` (all of them without one), numbered from 1.
    pub(super) fn matching_lines<'a>(
        all_lines: &[&'a str],
        grep: Option<&str>,
    ) -> Result<Vec<(usize, &'a str)>, ErrorData> {
        let regex = grep
            .map(|pattern| {
                Regex::new(pattern).map_err(|err| {
                    ErrorData::invalid_params(
                        format!("invalid grep regex '{pattern}': {err}"),
                        None,
                    )
                })
            })
            .transpose()?;
        Ok(all_lines
            .iter()
            .enumerate()
            .filter(|(_, line)| match &regex {
                Some(regex) => regex.is_match(line).unwrap_or(false),
                None => true,
            })
            .map(|(index, line)| (index + 1, *line))
            .collect())
    }

    pub async fn read_file_impl(
        &self,
        mut params: ReadFileParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        params
            .line_numbers
            .get_or_insert(style == ResultStyle::Model);
        let overflow = super::overflow::policy(&params, style)?;
        let path = validate_path(&params.path, &self.allowlist).map_err(invalid_params)?;
        let metadata = std::fs::metadata(&path)
            .map_err(|err| internal_error(format!("cannot access '{}': {err}", params.path)))?;

        if !metadata.is_file() {
            return tool_error(format!(
                "'{}' is not a regular file. Use list_directory for directories.",
                params.path
            ));
        }

        if params.is_structural() && metadata.len() > crate::structure::MAX_SOURCE_BYTES as u64 {
            return tool_error("Structural reads are limited to 4 MiB files. Use ordinary content reads or search.");
        }

        if metadata.len() > READ_MAX_FILE_BYTES {
            return tool_error(format!(
                "File too large ({} bytes, max {}). Use offset/limit, tail, or search_files.",
                metadata.len(),
                format_size(READ_MAX_FILE_BYTES as usize)
            ));
        }

        let bytes = std::fs::read(&path)
            .map_err(|err| internal_error(format!("failed to read '{}': {err}", params.path)))?;

        if params.is_structural() {
            return self.structural_read(&path, bytes, &params, style).await;
        }
        if params.max_depth.is_some() || params.byte_offset.is_some() {
            return Err(invalid_params(
                "max_depth requires view=outline; byte_offset requires select",
            ));
        }

        if let Some(result) = Self::try_read_image_content(&path, &bytes, &params.path) {
            return result.map(|result| Self::strict_image_result(result, &params));
        }

        if is_binary_content(&bytes) {
            return tool_error(format!("'{}' appears to be a binary file.", params.path));
        }

        super::overflow::read(&path, &bytes, &params, overflow)
            .await
            .map(Ok)
            .unwrap_or_else(|| Self::read_text_result(&bytes, &params, style))
    }

    // qual:allow(iosp) — Read orchestration preserves the existing common selection pipeline for both result styles.
    fn read_text_result(
        bytes: &[u8],
        params: &ReadFileParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        if params.on_overflow == Some(harnx_structure::overflow::OverflowMode::Error) {
            return Self::strict_read_result(bytes, params, style);
        }
        let text = Self::decode_file(bytes, style);
        let all_lines = Self::split_file_lines(&text, style);

        if all_lines.is_empty() {
            let message = format!("{} (empty file, 0 lines)", params.path);
            return Ok(Self::nothing_to_read(&params.path, message, style));
        }

        let numbered_lines = Self::matching_lines(&all_lines, params.grep.as_deref())?;
        if numbered_lines.is_empty() {
            let message = "No matching lines found".to_string();
            return Ok(Self::nothing_to_read(&params.path, message, style));
        }

        let total_matching_lines = numbered_lines.len();
        let mut notices = Vec::new();

        let (numbered_lines, shown_line_start, shown_line_end) =
            Self::paginate_read_lines(params, numbered_lines, &mut notices)?;

        if style == ResultStyle::Script {
            return Ok(script_read_result(
                params,
                ReadSelection {
                    lines: numbered_lines,
                    total_lines: total_matching_lines,
                    start_line: shown_line_start,
                    end_line: shown_line_end,
                    file_bytes: bytes.len(),
                    notes: notices,
                    unterminated_line: (!text.ends_with('\n')).then_some(all_lines.len()),
                },
            ));
        }

        render_read_result(
            params,
            numbered_lines,
            total_matching_lines,
            shown_line_start,
            shown_line_end,
            bytes.len(),
            notices,
        )
    }

    pub(crate) async fn insert_impl(
        &self,
        params: InsertParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        let path = validate_write_path(&params.path, &self.allowlist).map_err(invalid_params)?;
        let repo_lock = self.repo_lock_for_path(&path);
        let _repo_guard = repo_lock.read().await;
        let file_lock = self.lock_for_path(&path);
        let _file_guard = file_lock.lock().await;

        let pending = self
            .begin_mutation(&path, "insert", Report::new(params.diff, style))
            .await;

        let content = tokio::fs::read_to_string(&path)
            .await
            .map_err(|err| internal_error(format!("failed to read '{}': {err}", params.path)))?;

        if content.len() > WRITE_MAX_BYTES {
            return tool_error(format!(
                "File too large for editing ({}, max {})",
                format_size(content.len()),
                format_size(WRITE_MAX_BYTES)
            ));
        }

        let new_content = match Self::build_insert_content(&params, &content) {
            Ok(new_content) => new_content,
            Err(err) => return tool_error(err.message),
        };

        if new_content.len() > WRITE_MAX_BYTES {
            return tool_error(format!(
                "Insertion would produce a file too large ({}, max {})",
                format_size(new_content.len()),
                format_size(WRITE_MAX_BYTES)
            ));
        }

        std::fs::write(&path, &new_content)
            .map_err(|err| internal_error(format!("failed to write '{}': {err}", params.path)))?;

        let message = format!(
            "Inserted {} bytes into {}",
            params.insert_text.len(),
            params.path
        );
        Ok(self.finish_mutation(pending, message, false).await)
    }

    pub(crate) async fn re_replace_impl(
        &self,
        params: ReReplaceParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        let path = validate_write_path(&params.path, &self.allowlist).map_err(invalid_params)?;
        let repo_lock = self.repo_lock_for_path(&path);
        let _repo_guard = repo_lock.read().await;
        let file_lock = self.lock_for_path(&path);
        let _file_guard = file_lock.lock().await;

        let pending = self
            .begin_mutation(&path, "re_replace", Report::new(params.diff, style))
            .await;

        let content = tokio::fs::read_to_string(&path)
            .await
            .map_err(|err| internal_error(format!("failed to read '{}': {err}", params.path)))?;

        if content.len() > WRITE_MAX_BYTES {
            return tool_error(format!(
                "File too large for editing ({}, max {})",
                format_size(content.len()),
                format_size(WRITE_MAX_BYTES)
            ));
        }

        let regex = Regex::new(&params.pattern).map_err(|err| {
            ErrorData::invalid_params(format!("invalid regex pattern: {err}"), None)
        })?;
        let mut count = 0usize;
        for result in regex.find_iter(&content) {
            match result {
                Ok(_) => count += 1,
                Err(err) => return tool_error(format!("regex evaluation error: {err}")),
            }
        }
        if count == 0 {
            return tool_error("pattern did not match anything in the file");
        }

        let replace_all = params.replace_all.unwrap_or(false);
        if !replace_all && count > 1 {
            return tool_error(format!(
                "Found {} matches; set replace_all=true to replace all occurrences",
                count
            ));
        }

        let limit = if replace_all { 0 } else { 1 };
        let new_content = regex
            .try_replacen(&content, limit, params.replacement.as_str())
            .map_err(|err| internal_error(format!("regex replacement error: {err}")))?
            .into_owned();

        if new_content.len() > WRITE_MAX_BYTES {
            return tool_error(format!(
                "Replacement would produce a file too large ({}, max {})",
                format_size(new_content.len()),
                format_size(WRITE_MAX_BYTES)
            ));
        }

        std::fs::write(&path, &new_content)
            .map_err(|err| internal_error(format!("failed to write '{}': {err}", params.path)))?;

        let message = format!("Replaced {} match(es) in {}", count, params.path);
        Ok(self.finish_mutation(pending, message, false).await)
    }

    pub(crate) async fn edit_file_impl(
        &self,
        params: EditFileParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        let path = validate_write_path(&params.path, &self.allowlist).map_err(invalid_params)?;
        let repo_lock = self.repo_lock_for_path(&path);
        let _repo_guard = repo_lock.read().await;
        let file_lock = self.lock_for_path(&path);
        let _file_guard = file_lock.lock().await;

        let pending = self
            .begin_mutation(&path, "edit_file", Report::new(params.diff, style))
            .await;

        let content = std::fs::read_to_string(&path)
            .map_err(|err| internal_error(format!("failed to read '{}': {err}", params.path)))?;

        if content.len() > WRITE_MAX_BYTES {
            return tool_error(format!(
                "File too large for editing ({}, max {})",
                format_size(content.len()),
                format_size(WRITE_MAX_BYTES)
            ));
        }

        if params.old_text.is_empty() {
            return tool_error("old_text must not be empty".to_string());
        }

        let replace_all = params.replace_all.unwrap_or(false);
        let match_count = content.matches(&params.old_text).count();

        if match_count == 0 {
            return tool_error(
                "old_text not found in file. Ensure the text matches exactly including whitespace and indentation."
                    .to_string(),
            );
        }

        if !replace_all && match_count > 1 {
            return tool_error(format!(
                "Found {} matches for old_text. Provide more context or set replace_all=true.",
                match_count
            ));
        }

        let replacements = if replace_all { match_count } else { 1 };
        let size_delta = replacements * params.new_text.len().saturating_sub(params.old_text.len());
        let projected_size = content.len() + size_delta;
        if projected_size > WRITE_MAX_BYTES {
            return tool_error(format!(
                "Replacement would produce a file too large ({}, max {})",
                format_size(projected_size),
                format_size(WRITE_MAX_BYTES)
            ));
        }

        let new_content = if replace_all {
            content.replace(&params.old_text, &params.new_text)
        } else {
            content.replacen(&params.old_text, &params.new_text, 1)
        };

        std::fs::write(&path, new_content)
            .map_err(|err| internal_error(format!("failed to write '{}': {err}", params.path)))?;

        let message = format!(
            "Edited {} ({} replacement{})",
            params.path,
            replacements,
            if replacements == 1 { "" } else { "s" }
        );
        Ok(self.finish_mutation(pending, message, false).await)
    }

    fn compile_search(
        params: &SearchFilesParams,
    ) -> Result<(Regex, Option<glob::Pattern>), ErrorData> {
        let pattern = if params.ignore_case.unwrap_or(false) {
            format!("(?i){}", params.pattern)
        } else {
            params.pattern.clone()
        };

        let regex = Regex::new(&pattern).map_err(|err| {
            ErrorData::invalid_params(format!("invalid regex '{}': {err}", params.pattern), None)
        })?;

        let include_glob = match params.include.as_deref() {
            Some(pattern) => Some(glob::Pattern::new(pattern).map_err(|err| {
                ErrorData::invalid_params(format!("invalid include glob '{pattern}': {err}"), None)
            })?),
            None => None,
        };

        Ok((regex, include_glob))
    }

    fn model_search_result(
        results: &[SearchLine],
        search_location: &str,
        max_results: usize,
        limit_reached: bool,
    ) -> CallToolResult {
        let match_count = results.len();
        let raw_output = results
            .iter()
            .map(SearchLine::model_text)
            .collect::<Vec<_>>()
            .join("\n");
        let raw_bytes = raw_output.len();
        let (output, byte_truncated) = apply_search_notices(raw_output, limit_reached, max_results);

        let summary = search_summary(
            search_location,
            &SearchTruncation {
                match_count,
                max_results,
                limit_reached,
                output_bytes: output.len(),
                raw_bytes,
                byte_truncated,
            },
        );
        CallToolResult::success(vec![
            ContentBlock::text(output).with_audience(vec![Role::Assistant]),
            ContentBlock::text(summary).with_audience(vec![Role::User]),
        ])
    }

    /// Sorted entries capped at the listing limit, the number scanned, and
    /// whether the cap cut anything.
    // qual:allow(iosp) — picking the walker and applying the cap need a branch and a length comparison around the calls; splitting them only moves the finding.
    fn list_entries(path: &Path, recursive: bool) -> (Vec<String>, usize, bool) {
        let mut entries = Vec::new();
        let mut scan_count = 0usize;
        if recursive {
            walk_dir_recursive(path, path, &mut entries, &mut scan_count);
        } else {
            walk_dir_flat(path, &mut entries, &mut scan_count);
        }
        entries.sort();
        let limit_reached = entries.len() > DEFAULT_LS_LIMIT;
        entries.truncate(DEFAULT_LS_LIMIT);
        (entries, scan_count, limit_reached)
    }

    pub async fn list_directory_impl(
        &self,
        params: ListDirectoryParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        let path = validate_path(&params.path, &self.allowlist).map_err(invalid_params)?;

        let metadata = std::fs::metadata(&path)
            .map_err(|err| internal_error(format!("cannot access '{}': {err}", params.path)))?;

        if !metadata.is_dir() {
            return tool_error(format!(
                "'{}' is not a directory. Use read_file for files.",
                params.path
            ));
        }

        let (entries, scan_count, limit_reached) =
            Self::list_entries(&path, params.recursive.unwrap_or(false));

        if style == ResultStyle::Script {
            let listing = LsListing {
                path: &params.path,
                entries,
                scan_count,
                limit_reached,
            };
            return Ok(script_ls(listing, DEFAULT_MAX_BYTES));
        }

        if entries.is_empty() {
            return Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "{} (empty directory)",
                params.path
            ))]));
        }

        let entry_count = entries.len();
        let mut output = entries.join("\n");
        if limit_reached {
            let _ = write!(
                output,
                "\n\n[Truncated at {} entries. Use find_files for targeted search.]",
                DEFAULT_LS_LIMIT
            );
        }
        if scan_count >= LS_SCAN_HARD_LIMIT {
            let _ = write!(
                output,
                "\n[Scan stopped at {} entries to prevent excessive I/O.]",
                LS_SCAN_HARD_LIMIT
            );
        }

        let summary = ls_summary(&params.path, entry_count, scan_count, limit_reached);
        Ok(CallToolResult::success(vec![
            ContentBlock::text(output).with_audience(vec![Role::Assistant]),
            ContentBlock::text(summary).with_audience(vec![Role::User]),
        ]))
    }

    pub(crate) async fn search_files_impl(
        &self,
        params: SearchFilesParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        let search_path = match params.path.as_deref() {
            Some(path) => validate_path(path, &self.allowlist).map_err(invalid_params)?,
            None => default_search_path(&self.allowlist)?,
        };

        let target =
            open_search_target(&search_path, params.path.as_deref().unwrap_or("workspace"))?;
        let (regex, include_glob) = Self::compile_search(&params)?;

        let context_lines = params.context_lines.unwrap_or(0);
        let max_results = params.max_results.unwrap_or(DEFAULT_GREP_LIMIT);
        let mut results = Vec::new();
        let single_file = matches!(target, SearchTarget::File(_));
        let search = GrepSearch {
            regex: &regex,
            include_glob: include_glob.as_ref(),
            context_lines,
            max_results: max_results + 1,
        };
        search.run(&search_path, target, &mut results);

        // Decided before the cap: a zero limit still found something. Rows
        // are only collected around a match, so any row means a match.
        let found_match = !results.is_empty();
        let limit_reached = results.len() > max_results;
        results.truncate(max_results);
        if style == ResultStyle::Script {
            let given = params.path.as_deref();
            let prefix = match (single_file, given) {
                (true, Some(given)) => {
                    relabel_rows(&mut results, given);
                    None
                }
                _ => path_prefix(given, &search_path),
            };
            let cut = GrepCut {
                location: params.path.as_deref().unwrap_or("workspace"),
                max_results,
                limit_reached,
                found_match,
                path_prefix: prefix.as_deref(),
            };
            return Ok(script_grep(results, cut, DEFAULT_MAX_BYTES));
        }
        if !found_match {
            return Ok(CallToolResult::success(vec![ContentBlock::text(
                "No matches found".to_string(),
            )]));
        }
        Ok(Self::model_search_result(
            &results,
            params.path.as_deref().unwrap_or("workspace"),
            max_results,
            limit_reached,
        ))
    }

    pub(crate) async fn find_files_impl(
        &self,
        params: FindFilesParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        let search_path = match params.path.as_deref() {
            Some(path) => validate_path(path, &self.allowlist).map_err(invalid_params)?,
            None => default_search_path(&self.allowlist)?,
        };

        let max_results = params.max_results.unwrap_or(DEFAULT_FIND_LIMIT);
        if params.pattern.contains("..") {
            return Err(ErrorData::invalid_params(
                "glob pattern must not contain '..' path components",
                None,
            ));
        }
        // The glob crate doesn't understand Windows verbatim prefixes (`\\?\`)
        // produced by canonicalize(), and expects '/' as the path separator on
        // every platform — normalize both before building the pattern.
        let full_pattern = Self::find_files_pattern(&search_path, &params.pattern);
        let glob_results = glob::glob(&full_pattern).map_err(|err| {
            ErrorData::invalid_params(format!("invalid glob pattern: {err}"), None)
        })?;

        let mut paths = Self::collect_found_paths(&search_path, glob_results, max_results);

        // Decided before the cap: a zero limit still found something.
        let found_any = !paths.is_empty();
        paths.sort();
        let limit_reached = paths.len() > max_results;
        paths.truncate(max_results);
        if style == ResultStyle::Script {
            strip_search_root(&mut paths, &search_path);
            let prefix = path_prefix(params.path.as_deref(), &search_path);
            return Ok(script_find(
                paths,
                max_results,
                limit_reached,
                (prefix.as_deref(), DEFAULT_MAX_BYTES),
            ));
        }
        if !found_any {
            return Ok(CallToolResult::success(vec![ContentBlock::text(
                "No files found matching pattern".to_string(),
            )]));
        }
        let path_count = paths.len();

        let mut output = paths.join("\n");
        if limit_reached {
            let _ = write!(
                output,
                "\n\n[Truncated at {} results. Use a more specific pattern.]",
                max_results
            );
        }

        let summary = find_summary(path_count, max_results, limit_reached);
        Ok(CallToolResult::success(vec![
            ContentBlock::text(output).with_audience(vec![Role::Assistant]),
            ContentBlock::text(summary).with_audience(vec![Role::User]),
        ]))
    }
}

/// A rollback failure splits in two: a preflight rejection is an expected
/// outcome the caller can recover from, anything else stays an internal
/// protocol error. Both leave the working tree and git state untouched.
fn rollback_failure(e: anyhow::Error) -> Result<CallToolResult, ErrorData> {
    // qual:allow(coupling, deh) reason: "RollbackPreflightError rides the anyhow boundary typed; the handler contract classifies it by downcast, the house pattern for typed sources on anyhow errors."
    if e.downcast_ref::<RollbackPreflightError>().is_some() {
        tool_error(format!("rollback failed: {e}"))
    } else {
        Err(ErrorData::internal_error(
            format!("rollback failed: {e}"),
            None,
        ))
    }
}

impl FsServer {
    pub(crate) async fn rollback_file_impl(
        &self,
        params: RollbackParams,
    ) -> Result<CallToolResult, ErrorData> {
        let path =
            validate_write_path(&params.repo_path, &self.allowlist).map_err(invalid_params)?;

        // Validate inputs and resolve the repository root and the snapshot id
        // *before* taking the exclusive repo lock, so invalid requests fail
        // fast without blocking concurrent edits, and so the lock is keyed on
        // the real repo root.
        let repo_dir = harnx_git_history::discover::find_repo_for_path(&path).ok_or_else(|| {
            ErrorData::invalid_params("path is not inside a git repository".to_string(), None)
        })?;
        validate_write_path(&repo_dir.to_string_lossy(), &self.allowlist)
            .map_err(invalid_params)?;

        let commit_id = harnx_git_history::resolve_commit_id(&repo_dir, &params.commit_id)
            .map_err(|e| ErrorData::invalid_params(format!("invalid commit_id: {e}"), None))?;

        let repo_lock = self.repo_lock_for_path(&repo_dir);
        let _repo_guard = repo_lock.write().await;

        // Preflight rejections (unsafe destinations, conflicts) are expected
        // outcomes, so they surface as recoverable tool errors; anything
        // else stays an internal protocol error. Both leave the working tree
        // and git state untouched.
        let new_snapshot_id = match self.history.rollback(&repo_dir, commit_id).await {
            Ok(id) => id,
            Err(e) => return rollback_failure(e),
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "Rolled back to harnx snapshot {}: restored only the paths recorded in that \
             snapshot, as working-tree changes; paths absent from the snapshot, staged \
             changes, HEAD and refs were left unchanged. New after-snapshot {} recorded \
             (a snapshot id, not a branch commit).",
            &params.commit_id[..8.min(params.commit_id.len())],
            new_snapshot_id.to_hex(),
        ))]))
    }
}

impl GrepSearch<'_> {
    fn run(&self, search_path: &Path, target: SearchTarget, results: &mut Vec<SearchLine>) {
        match target {
            // `grep PATTERN FILE` searches that file; `include` only filters
            // files found by walking a directory.
            SearchTarget::File(content) => {
                let base = search_path.parent().unwrap_or(search_path);
                search_file(self, base, search_path, &content, results);
            }
            SearchTarget::Dir(read_dir) => {
                search_recursive(self, search_path, read_dir, results);
            }
        }
    }
}

/// What a search target holds once it is open.
enum SearchTarget {
    Dir(std::fs::ReadDir),
    File(Vec<u8>),
}

/// Open the path the caller named, once, and report why it can't be searched.
///
/// Entries met while walking a directory are skipped when unreadable, too
/// large or binary, as `grep -rs` does. The path the caller named is
/// different: skipping it would return no rows, which a script reads as
/// "nothing matched" and a model as "No matches found", although nothing was
/// searched. Anything that is neither a directory nor a regular file is
/// refused unopened, since reading a FIFO blocks until a writer appears.
fn open_search_target(search_path: &Path, given: &str) -> Result<SearchTarget, ErrorData> {
    let cannot = |err: std::io::Error| internal_error(format!("cannot search '{given}': {err}"));
    let metadata = std::fs::metadata(search_path).map_err(cannot)?;
    if metadata.is_dir() {
        return std::fs::read_dir(search_path)
            .map(SearchTarget::Dir)
            .map_err(cannot);
    }
    if !metadata.is_file() {
        return Err(internal_error(format!(
            "'{given}' is not a regular file or directory"
        )));
    }
    if metadata.len() > SEARCH_FILE_MAX_BYTES {
        return Err(internal_error(format!(
            "'{given}' is too large to search ({} bytes, max {})",
            metadata.len(),
            format_size(SEARCH_FILE_MAX_BYTES as usize)
        )));
    }
    let content = std::fs::read(search_path).map_err(cannot)?;
    if is_binary_content(&content) {
        return Err(internal_error(format!(
            "'{given}' appears to be a binary file."
        )));
    }
    Ok(SearchTarget::File(content))
}

/// Name the searched file by the argument exactly as the caller gave it. The
/// rows carry the canonical file name, which differs from the argument for a
/// symlink and has other separators on Windows, so rebuilding the path from
/// parts would not name the file the caller passed.
fn relabel_rows(results: &mut [SearchLine], given: &str) {
    for line in results {
        if let SearchLine::Row { path, .. } = line {
            *path = given.to_string();
        }
    }
}
