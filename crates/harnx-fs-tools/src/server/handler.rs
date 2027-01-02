// Auto-split from server.rs for cohesion. See server/mod.rs.
use super::*;

const BUILTIN_TOOL_NAMES: &[&str] = &[
    "read",
    "write",
    "write_attachment",
    "edit",
    "insert",
    "re_replace",
    "ls",
    "grep",
    "find",
    "rollback_file",
];

fn domain_result(result: Result<CallToolResult, ErrorData>) -> Result<CallToolResult, ErrorData> {
    match result {
        Ok(result) => Ok(result),
        Err(error) => Ok(CallToolResult::error(vec![ContentBlock::text(
            error.message,
        )])),
    }
}

impl ServerHandler for FsServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "harnx-fs-tools",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "Filesystem MCP server with read (text and local images), write, edit, insert, re_replace, listing, grep, glob, and attachment tools.",
            )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let read_only = ToolAnnotations::new().read_only(true);
        let mut tools = vec![
                Tool::new("read", "Read text with line pagination, regex filtering and output limits, or view local images (PNG/JPEG/GIF/WebP, up to 5 MiB). Use view=outline to discover sections/symbols and select to read one. Prefer this tool over shell cat/sed/head/tail.", Map::new())
                    .with_input_schema::<ReadFileParams>()
                    .annotate(read_only.clone())
                    .with_meta(make_tool_meta(tool_templates::READ_CALL)),
                Tool::new("write", "Write or create a file, replacing its contents. To copy attachment bytes (including binary), use write_attachment.", Map::new())
                    .with_input_schema::<WriteFileParams>()
                    .with_meta(make_tool_meta(tool_templates::WRITE_CALL)),
                Tool::new("write_attachment", "Copy exact bytes from a cid:media: attachment, or rendered Markdown from a cid:plan: URL, to a file. Creates or overwrites destination. No text decoding.", Map::new())
                    .with_input_schema::<WriteAttachmentParams>()
                    .with_meta(make_tool_meta(tool_templates::WRITE_ATTACHMENT_CALL)),
                Tool::new("edit", "Replace exact text within an existing file.", Map::new())
                    .with_input_schema::<EditFileParams>()
                    .with_meta(make_tool_meta(tool_templates::EDIT_CALL)),
                Tool::new("insert",
                    "Insert text into a file at a specific line position.      insert_line: 0 prepends before line 1; insert_line: N inserts after line N; omit insert_line (or set N = total lines) to append to the end of the file. Optional column (1-indexed byte offset within      the line, default 1 = start of line) for mid-line insertion.      For exact-text replacement use edit; for regex replacement use re_replace.",
                    Map::new())
                    .with_input_schema::<InsertParams>()
                    .with_meta(make_tool_meta(tool_templates::INSERT_CALL)),
                Tool::new("re_replace",
                    "Replace text in a file using a regular expression.      Uses fancy_regex syntax (supports lookahead/lookbehind).      Use $0 for the full match, $1/$2 etc. for capture groups in replacement.      Errors if pattern matches nothing. If pattern matches more than once,      set replace_all=true; otherwise only the first match is replaced.      For exact-text replacement use edit instead.",
                    Map::new())
                    .with_input_schema::<ReReplaceParams>()
                    .with_meta(make_tool_meta(tool_templates::RE_REPLACE_CALL)),
                Tool::new("ls", "List directory contents, optionally recursively. Prefer this tool over running bash ls.", Map::new())
                    .with_input_schema::<ListDirectoryParams>()
                    .annotate(read_only.clone())
                    .with_meta(make_tool_meta(tool_templates::LS_CALL)),
                Tool::new("grep", GREP_DESCRIPTION, Map::new())
                    .with_input_schema::<SearchFilesParams>()
                    .annotate(read_only.clone())
                    .with_meta(make_tool_meta(tool_templates::GREP_CALL)),
                Tool::new("find", "Find files by glob pattern. Prefer this tool over running bash find.", Map::new())
                    .with_input_schema::<FindFilesParams>()
                    .annotate(read_only.clone())
                    .with_meta(make_tool_meta(tool_templates::FIND_CALL)),
                Tool::new("rollback_file", ROLLBACK_FILE_DESCRIPTION, Map::new())
                    .with_input_schema::<RollbackParams>()
                    .with_meta(make_tool_meta(tool_templates::ROLLBACK_FILE_CALL)),
            ];

        tools.extend(self.transport_dependent_tools());
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.dispatch_call_tool(request, context)
            .await
            .map(Into::into)
    }
}

impl FsServer {
    /// A sandbox pod has neither the caller's session nor NATS, so it offers
    /// the gateway's byte tools in place of `create_attachment`.
    fn transport_dependent_tools(&self) -> Vec<Tool> {
        if self.sandbox_transport_enabled() {
            return vec![
                Tool::new("write_bytes", WRITE_BYTES_DESCRIPTION, Map::new())
                    .with_input_schema::<WriteBytesParams>()
                    .with_meta(make_tool_meta(tool_templates::WRITE_BYTES_CALL)),
                Tool::new("read_bytes", READ_BYTES_DESCRIPTION, Map::new())
                    .with_input_schema::<ReadBytesParams>()
                    .annotate(ToolAnnotations::new().read_only(true))
                    .with_meta(make_tool_meta(tool_templates::READ_BYTES_CALL)),
            ];
        }
        vec![Tool::new(
            "create_attachment",
            LOCAL_STAGING.create_attachment_description(),
            Map::new(),
        )
        .with_input_schema::<CreateAttachmentParams>()
        .with_meta(make_tool_meta(tool_templates::CREATE_ATTACHMENT_CALL))]
    }

    fn tool_enabled(&self, tool: &str) -> bool {
        if matches!(tool, "write_bytes" | "read_bytes") {
            return self.sandbox_transport_enabled();
        }
        if tool == "create_attachment" {
            return !self.sandbox_transport_enabled();
        }
        BUILTIN_TOOL_NAMES.contains(&tool)
    }

    /// The tool dispatch, which always finishes in a single step.
    ///
    /// `call_tool` must return `CallToolResponse`, whose other variants cover
    /// elicitation and long-running tasks that this server does not use.
    /// Dispatching separately keeps every arm returning a plain
    /// `CallToolResult`.
    async fn dispatch_call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let enabled = request_wants_execution_context(&request)
            || context.meta.contains_key(EXECUTION_CONTEXT_NAMESPACE);
        let tool_name = request.name.to_string();
        let presentation = harnx_toolset_server::listing_presentation::PresentationSlot::default();
        let result = presentation
            .scope(async {
                match tool_name.as_str() {
                    tool if self.tool_enabled(tool) => domain_result(
                        self.invoke_tool_value_presented(
                            tool,
                            Value::Object(request.arguments.unwrap_or_default()),
                            ResultStyle::Model,
                            &context.ct,
                        )
                        .await,
                    ),
                    other => Err(ErrorData::invalid_params(
                        format!("unknown tool: {other}"),
                        None,
                    )),
                }
            })
            .await?;
        let mut result =
            finalize_direct_mcp_context(result, enabled, &tool_name, format!("{:?}", context.id));
        if let Some(presenter) = presentation.take() {
            if context
                .protocol_version()
                .is_some_and(|version| version < rmcp::model::ProtocolVersion::V_2026_07_28)
            {
                result.result_type = None;
            }
            harnx_toolset_server::listing_presentation::present(presenter, &mut result)
                .map_err(|message| ErrorData::internal_error(message, None))?;
        }
        Ok(result)
    }
}

impl FsServer {
    pub(crate) async fn invoke_tool_value_presented(
        &self,
        tool: &str,
        args: Value,
        style: ResultStyle,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let ranked = tool == "grep" && args.get("mode").and_then(Value::as_str) == Some("ranked");
        let call = self.present(tool, args, style);
        if ranked {
            return cancel
                .run_until_cancelled(call)
                .await
                .ok_or_else(|| internal_error("ranked search cancelled"))?;
        }
        call.await
    }

    // qual:allow(iosp) — Raw callers need local completion; transport scopes defer it until after attestation.
    async fn present(
        &self,
        tool: &str,
        args: Value,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        use harnx_toolset_server::listing_presentation::{self, PresentationSlot};
        if listing_presentation::is_scoped() {
            return self.invoke_tool_value(tool, args, style).await;
        }
        let slot = PresentationSlot::default();
        let mut result = slot
            .scope(self.invoke_tool_value(tool, args, style))
            .await?;
        if let Some(presenter) = slot.take() {
            listing_presentation::present(presenter, &mut result)
                .map_err(|message| ErrorData::internal_error(message, None))?;
        }
        Ok(result)
    }

    async fn invoke_byte_tool(
        &self,
        tool: &str,
        arguments: Option<serde_json::Map<String, Value>>,
    ) -> Result<CallToolResult, ErrorData> {
        if tool == "read_bytes" {
            let params = parse_arguments::<ReadBytesParams>(arguments)?;
            return self.read_base64_impl(params).await;
        }
        let params = parse_arguments::<WriteBytesParams>(arguments)?;
        self.write_base64_impl(params).await
    }

    pub(super) async fn invoke_tool_value(
        &self,
        tool: &str,
        args: Value,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        let observation_args = location_args(&args);
        let arguments = match args {
            Value::Object(arguments) => Some(arguments),
            _ => None,
        };
        let mut result = match tool {
            "read" => {
                let params = parse_arguments::<ReadFileParams>(arguments)?;
                self.read_file_impl(params, style).await
            }
            "write" => {
                let params = parse_arguments::<WriteFileParams>(arguments)?;
                self.write_file_impl(params, style).await
            }
            "write_bytes" | "read_bytes" if self.sandbox_transport_enabled() => {
                self.invoke_byte_tool(tool, arguments).await
            }
            "write_attachment" | "create_attachment" => {
                self.invoke_attachment_tool(tool, arguments, style).await
            }
            "edit" => {
                let params = parse_arguments::<EditFileParams>(arguments)?;
                self.edit_file_impl(params, style).await
            }
            "insert" => {
                let params = parse_arguments::<InsertParams>(arguments)?;
                self.insert_impl(params, style).await
            }
            "re_replace" => {
                let params = parse_arguments::<ReReplaceParams>(arguments)?;
                self.re_replace_impl(params, style).await
            }
            "ls" => {
                let params = parse_arguments::<ListDirectoryParams>(arguments)?;
                self.list_directory_impl(params, style).await
            }
            "grep" => {
                let params = parse_arguments::<SearchFilesParams>(arguments)?;
                self.search_files_impl(params, style).await
            }
            "find" => {
                let params = parse_arguments::<FindFilesParams>(arguments)?;
                self.find_files_impl(params, style).await
            }
            "rollback_file" => {
                let params = parse_arguments::<RollbackParams>(arguments)?;
                self.rollback_file_impl(params).await
            }
            other => Err(ErrorData::invalid_params(
                format!("unknown tool: {other}"),
                None,
            )),
        }?;
        if let Some(observation) = self.observation_for_args(tool, &observation_args).await {
            result.meta.get_or_insert_with(MetaObject::new).0.insert(
                EXECUTION_CONTEXT_NAMESPACE.to_string(),
                serde_json::to_value(observation).expect("execution context serializes"),
            );
        }
        Ok(result)
    }
}
