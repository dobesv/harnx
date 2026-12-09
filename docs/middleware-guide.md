# Tool Middleware

[Documentation](README.md)

Tool middleware wraps calls with trusted in-process Bash or Python. Use configuration and scripting for the core API, then read the interaction or deployment topic your workflow needs.

| I want to… | Read |
| --- | --- |
| Configure, order, replace, and disable middleware entries | [Configuring middleware](middleware/configuration.md) |
| Read arguments, call downstream tools, save results, and handle failures | [Middleware scripts and failure policy](middleware/scripts.md) |
| Suspend a call for confirmation and resume it without duplicate effects | [Confirmation and resume](middleware/confirmation.md) |
| Build A2UI interactions or return input-required tool results | [A2UI interactions and tool-produced input](middleware/interactions.md) |
| Publish user-audience surfaces and handle actions | [Non-modal user surfaces](middleware/surfaces.md) |
| Allow specific HTTP hosts and handle fetch responses | [Controlled middleware fetch](middleware/fetch.md) |
| Understand which model, script, helper, and operator calls are wrapped | [Middleware call boundaries](middleware/call-boundaries.md) |
| Mark GitHub comments agents post, and opt out | [GitHub comment attribution footer](middleware/github-attribution.md) |
| Deploy compatible readers and writers and recover unfinished dispatches | [Middleware deployment and crash recovery](middleware/deployment.md) |

## Section index

Existing section links are kept here; each link opens the topic page.

- <a id="configure-middleware"></a>[Configure middleware](middleware/configuration.md#configure-middleware)
- <a id="script-operations"></a>[Script operations](middleware/scripts.md#script-operations)
- <a id="results-and-refs"></a>[Results and refs](middleware/scripts.md#results-and-refs)
  - <a id="error-normalization"></a>[Error normalization](middleware/scripts.md#error-normalization)
- <a id="defaults-failure-policy-and-timeouts"></a>[Defaults, failure policy and timeouts](middleware/scripts.md#defaults-failure-policy-and-timeouts)
- <a id="confirm-and-resume"></a>[Confirm and resume](middleware/confirmation.md#confirm-and-resume)
  - <a id="keep-a-downstream-result-without-running-the-tool-twice"></a>[Keep a downstream result without running the tool twice](middleware/confirmation.md#keep-a-downstream-result-without-running-the-tool-twice)
- <a id="interact-a2ui-surfaces"></a>[Interact: A2UI surfaces](middleware/interactions.md#interact-a2ui-surfaces)
  - <a id="how-an-answer-maps-into-data"></a>[How an answer maps into `data`](middleware/interactions.md#how-an-answer-maps-into-data)
  - <a id="a2a-form-answers"></a>[A2A form answers](middleware/interactions.md#a2a-form-answers)
- <a id="tool-produced-interactions-input_required"></a>[Tool-produced interactions (`input_required`)](middleware/interactions.md#tool-produced-interactions-input_required)
  - <a id="mcp-tools-input_required-over-the-bridge"></a>[MCP tools (`input_required` over the bridge)](middleware/interactions.md#mcp-tools-input_required-over-the-bridge)
- <a id="non-modal-user-audience-surfaces"></a>[Non-modal user-audience surfaces](middleware/surfaces.md#non-modal-user-audience-surfaces)
  - <a id="visibility-routing"></a>[Visibility routing](middleware/surfaces.md#visibility-routing)
  - <a id="direct-tool-vs-conversational-routing"></a>[Direct-tool vs conversational routing](middleware/surfaces.md#direct-tool-vs-conversational-routing)
  - <a id="first-wins-identity-and-retry-semantics"></a>[First-wins identity and retry semantics](middleware/surfaces.md#first-wins-identity-and-retry-semantics)
  - <a id="note-contract"></a>[Note contract](middleware/surfaces.md#note-contract)
  - <a id="obscured-text-fields-are-visual-masking-only"></a>[Obscured text fields are visual masking only](middleware/surfaces.md#obscured-text-fields-are-visual-masking-only)
  - <a id="frontend-and-protocol-support"></a>[Frontend and protocol support](middleware/surfaces.md#frontend-and-protocol-support)
- <a id="controlled-fetch"></a>[Controlled fetch](middleware/fetch.md#controlled-fetch)
- <a id="which-calls-are-wrapped"></a>[Which calls are wrapped](middleware/call-boundaries.md#which-calls-are-wrapped)
  - <a id="calling-tools-from-python"></a>[Calling tools from Python](middleware/call-boundaries.md#calling-tools-from-python)
  - <a id="helper-tool-servers-and-startup"></a>[Helper tool servers and startup](middleware/call-boundaries.md#helper-tool-servers-and-startup)
- <a id="deployment-and-crash-limits"></a>[Deployment and crash limits](middleware/deployment.md#deployment-and-crash-limits)
  - <a id="durable-suspension-and-siblings"></a>[Durable suspension and siblings](middleware/deployment.md#durable-suspension-and-siblings)
  - <a id="clearing-or-resetting-a-suspended-session"></a>[Clearing or resetting a suspended session](middleware/deployment.md#clearing-or-resetting-a-suspended-session)
  - <a id="crash-recovery-and-unknown-outcomes"></a>[Crash recovery and unknown outcomes](middleware/deployment.md#crash-recovery-and-unknown-outcomes)
  - <a id="cluster-rollout-and-rollback"></a>[Cluster rollout and rollback](middleware/deployment.md#cluster-rollout-and-rollback)
- <a id="example-tests-and-timing"></a>[Example tests and timing](middleware/deployment.md#example-tests-and-timing)
