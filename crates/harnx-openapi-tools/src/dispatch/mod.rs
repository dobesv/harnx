//! Fixed-destination OpenAPI request construction and authenticated execution.
//! The normalized catalog drives discovery and execution. Construction never
//! resolves a host, creates an HTTP client, or reads a secret file.

mod body;
mod config;
mod error;
mod headers;
mod identity;
mod limits;
mod output;
mod params;
mod patches;
mod response;
mod transport;

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use harnx_toolset::{ToolInvocation, ToolInvokeError, ToolSpec, Toolset};
use harnx_toolset_server::result_limits::ResultLimits;
use reqwest::{
    header::{HeaderName, HeaderValue, CONTENT_TYPE},
    Method, Request,
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber;

use crate::{Catalog, NormalizedOperation};

pub use crate::destination::DestinationPermissions;
pub use config::DispatchConfig;
pub use error::DispatchConfigError;
pub use limits::DispatchLimits;

use self::{
    error::{DispatchError, DispatchResult},
    headers::{canonicalize_headers, check_header_budget, shape_schema, HeaderPolicy},
    identity::{trusted_identity, InvocationIdentity},
    output::owning_session,
    patches::ResultPatches,
    transport::{HttpDispatch, INVOCATION_TIMEOUT},
};

/// Prepared native Toolset and HTTP dispatcher. Use [`Toolset::tools`] for
/// discovery, including configured header extensions. Normalization and
/// hosted invocation use the same schema and request encoders.
pub struct Dispatcher {
    name: String,
    operations: Vec<DispatchOperation>,
    names: HashMap<String, usize>,
    headers: HeaderPolicy,
    protected_queries: Vec<String>,
    http: HttpDispatch,
    limits: DispatchLimits,
    result_patches: ResultPatches,
    results: ResultLimits,
    invocation_timeout: Duration,
}

struct DispatchOperation {
    operation: NormalizedOperation,
    tool: ToolSpec,
    validator: jsonschema::Validator,
    header_names: HashMap<HeaderName, String>,
}

impl Dispatcher {
    /// Compile configured tool inputs and validate the operator configuration.
    /// No DNS, API/IdP requests, secret file access, or TLS file access.
    pub fn new(mut catalog: Catalog, config: DispatchConfig) -> Result<Self, DispatchConfigError> {
        let result_patches = ResultPatches::compile(&config.result_patches)?;
        let headers = HeaderPolicy::from_config(
            &config,
            std::mem::take(&mut catalog.credential_header_names),
        )?;
        let endpoints = config.endpoints(&headers)?;
        let tools = catalog.tool_specs();
        let operations = catalog
            .operations
            .into_iter()
            .zip(tools)
            .map(|(operation, tool)| DispatchOperation::compile(operation, tool, &headers))
            .collect::<Result<Vec<_>, _>>()?;
        let names = operations
            .iter()
            .enumerate()
            .map(|(index, operation)| (operation.tool.name.clone(), index))
            .collect();
        let results = ResultLimits::from_policies(
            config
                .output_policies
                .clone()
                .clamp_max_bytes(config.limits.reply_limit()),
        );
        Ok(Self {
            name: catalog.server_name,
            operations,
            names,
            headers,
            protected_queries: catalog.credential_query_names,
            limits: config.limits,
            result_patches,
            results,
            http: HttpDispatch::lazy(endpoints, config),
            invocation_timeout: INVOCATION_TIMEOUT,
        })
    }

    /// Narrow test seam for the overall invocation deadline. Production
    /// callers keep the 60-second default from `new`; only dispatcher
    /// stop/deadline regression tests shorten it, so a deadline expiry can be
    /// exercised without sleeping through the production window.
    // qual:test_helper — only the dispatcher stop/deadline regression tests
    // shorten the deadline; every production caller keeps the default.
    #[doc(hidden)]
    pub fn set_invocation_timeout_for_tests(&mut self, timeout: Duration) {
        self.invocation_timeout = timeout;
    }

    /// Validate model input and construct the actual resource request without
    /// I/O. The only missing header is the lazy OAuth token, when configured.
    /// Contains any configured static headers; treat it as sensitive.
    /// Never carries invocation identity: identity rides only the
    /// context-aware hosting path.
    pub fn prepare_request(&self, name: &str, args: &Value) -> Result<Request, ToolInvokeError> {
        self.prepare(name, args, InvocationIdentity::default())
            .map_err(Into::into)
    }

    fn prepare(
        &self,
        name: &str,
        args: &Value,
        identity: InvocationIdentity,
    ) -> DispatchResult<Request> {
        let operation = self
            .names
            .get(name)
            .and_then(|&index| self.operations.get(index))
            .ok_or_else(|| DispatchError::invalid("unknown API tool"))?;
        let api =
            self.http.api.as_ref().ok_or_else(|| {
                DispatchError::transport("operator must configure an API base URL")
            })?;
        self.limits.check_args(args)?;
        let args = operation.validated_args(args)?;
        let op = &operation.operation;
        let method = Method::from_bytes(op.wire_method().as_bytes())
            .map_err(|_| DispatchError::invalid("unsupported HTTP method"))?;
        let mut url = params::route(
            &api.url,
            &op.path,
            &op.path_params,
            args.get("path").and_then(Value::as_object),
        )?;
        params::query(
            &mut url,
            &op.query_params,
            args.get("query").and_then(Value::as_object),
            &self.protected_queries,
        )?;
        let mut request = Request::new(method, url);
        *request.headers_mut() = self
            .headers
            .request_headers(op, args.get("headers").and_then(Value::as_object))?;
        // Identity is inserted before the TRACE and budget checks, so TRACE
        // policy sees the configuration and the budget counts the value.
        self.headers
            .identity
            .apply(request.headers_mut(), &identity);
        check_trace_policy(
            request.method(),
            !request.headers().is_empty(),
            self.http.has_oauth(),
            op.body.as_ref().zip(args.get("body")).is_some(),
            self.headers.identity.configured(),
        )?;
        set_body(&mut request, op, &args)?;
        check_header_budget(request.headers())?;
        Ok(request)
    }
}

impl DispatchOperation {
    fn compile(
        operation: NormalizedOperation,
        mut tool: ToolSpec,
        headers: &HeaderPolicy,
    ) -> Result<Self, DispatchConfigError> {
        let header_names = headers.operation_headers(&operation)?;
        shape_schema(&mut tool.input_schema, &header_names);
        let validator = jsonschema::options()
            .with_retriever(OfflineSchema)
            .build(&tool.input_schema)
            .map_err(|_| {
                DispatchConfigError::new(format!(
                    "cannot compile input schema for API tool {}",
                    tool.name
                ))
            })?;
        // Allow the dispatcher to send its own timeout error before the host's
        // outer call deadline expires.
        const DISPATCH_DEADLINE_GRACE_SECS: u64 = 5;
        tool.timeout_secs = Some(INVOCATION_TIMEOUT.as_secs() + DISPATCH_DEADLINE_GRACE_SECS);
        Ok(Self {
            operation,
            tool,
            validator,
            header_names,
        })
    }

    fn validated_args(&self, value: &Value) -> DispatchResult<Value> {
        let mut args = value.clone();
        canonicalize_headers(&mut args, &self.header_names)?;
        if !self.validator.is_valid(&args) {
            return Err(DispatchError::invalid(
                "tool arguments do not match this operation's input schema",
            ));
        }
        Ok(args)
    }
}

struct OfflineSchema;

impl jsonschema::Retrieve for OfflineSchema {
    fn retrieve(
        &self,
        _: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err("external schema resolution is disabled".into())
    }
}

fn check_trace_policy(
    method: &Method,
    has_headers: bool,
    has_oauth: bool,
    has_body: bool,
    identity_configured: bool,
) -> DispatchResult<()> {
    // Checked before the header-presence predicates: an identity flag blocks
    // TRACE even for a call whose context carries no identity values.
    if method == Method::TRACE && identity_configured {
        return Err(DispatchError::invalid("TRACE cannot send identity headers"));
    }
    if method == Method::TRACE && (has_headers || has_oauth) {
        return Err(DispatchError::invalid(
            "TRACE cannot send credentialed or caller-supplied headers",
        ));
    }
    if method == Method::TRACE && has_body {
        return Err(DispatchError::invalid("TRACE cannot send a request body"));
    }
    Ok(())
}

fn set_body(request: &mut Request, op: &NormalizedOperation, args: &Value) -> DispatchResult<()> {
    if let (Some(spec), Some(input)) = (&op.body, args.get("body")) {
        let body = body::encode_body(spec, input)?;
        let content_type = HeaderValue::from_str(&body.content_type)
            .map_err(|_| DispatchError::invalid("invalid body content type"))?;
        request.headers_mut().insert(CONTENT_TYPE, content_type);
        *request.body_mut() = Some(body.bytes.into());
    }
    Ok(())
}

#[async_trait]
impl Toolset for Dispatcher {
    fn name(&self) -> &str {
        &self.name
    }

    /// MCP Streamable HTTP default port: 3011, the next free port after
    /// `harnx-mcp-server`'s 3010 in the workspace sequence.
    fn default_mcp_http_port(&self) -> u16 {
        3011
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.operations
            .iter()
            .map(|operation| operation.tool.clone())
            .collect()
    }

    fn can_replay(&self, _tool: &str) -> bool {
        // No resends after a lost or ambiguous exchange. The one explicit
        // 401 replay is internal and generation-fenced.
        false
    }

    async fn invoke(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        // Plain invoke shares the context-aware path; without a context the
        // identity slots stay empty and the headers are omitted.
        self.run(tool, args, cancel, InvocationIdentity::default(), None)
            .await
    }

    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Value, ToolInvokeError> {
        let identity = trusted_identity(&invocation.context);
        let session = owning_session(&invocation.context);
        let ToolInvocation {
            tool, args, cancel, ..
        } = invocation;
        self.run(&tool, args, cancel, identity, session.as_ref())
            .await
    }
}

impl Dispatcher {
    async fn execute(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
        identity: InvocationIdentity,
    ) -> Result<Value, ToolInvokeError> {
        if cancel.is_cancelled() {
            return Err(DispatchError::transport("API invocation cancelled").into());
        }
        let request = self
            .prepare(tool, &args, identity)
            .map_err(ToolInvokeError::from)?;
        let patch = self.result_patches.for_tool(tool);
        // The transport can trace upstream-controlled and credentialed traffic.
        // Keep wire-level diagnostics out of the host subscriber.
        let run = self
            .http
            .execute(request, &self.headers, self.limits, patch)
            .with_subscriber(tracing::subscriber::NoSubscriber::default());
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(DispatchError::transport("API invocation cancelled").into()),
            completed = tokio::time::timeout(self.invocation_timeout, run) => {
                completed
                    .map_err(|_| DispatchError::transport("API invocation timed out"))?
                    .inspect_err(|error| error.warn_if_patch_failed(&self.name))
                    .map_err(Into::into)
            }
        }
    }
}

#[cfg(test)]
mod stop_policy_tests {
    use harnx_toolset::Toolset;

    use super::{Catalog, DispatchConfig, Dispatcher};
    use crate::SpecDocument;

    /// The published tool deadline is the 60 s production invocation default
    /// plus the host grace, so moving the default must move this observable
    /// `Dispatcher::new` output. The per-instance override stays test-only.
    #[test]
    fn compiled_tool_deadline_pins_the_sixty_second_production_default() {
        let document = serde_json::json!({
            "openapi": "3.0.3",
            "paths": {"/ping": {"get": {"operationId": "ping", "responses": {}}}}
        });
        let catalog = Catalog::build(&SpecDocument::from_value(document).unwrap(), "stopapi")
            .expect("minimal catalog compiles");
        let dispatcher =
            Dispatcher::new(catalog, DispatchConfig::default()).expect("offline config compiles");
        assert_eq!(
            dispatcher
                .tools()
                .first()
                .expect("one published tool")
                .timeout_secs,
            Some(65)
        );
    }
}
