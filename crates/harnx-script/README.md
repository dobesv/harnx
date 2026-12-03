# harnx-script

Run BashKit scripts in-process with a fresh virtual filesystem and caller-registered
async commands. This crate has no dependency on harnx-runtime, NATS, or agent state.

```rust
use harnx_script::{BashKitBackend, CancellationToken, ScriptBackend, ScriptLimits, ScriptRequest};

async fn example() {
    let result = BashKitBackend
        .run(ScriptRequest {
            script: "echo '{\"value\":42}' | jq '.value'",
            limits: ScriptLimits::default(),
            commands: vec![], // Arc<dyn ScriptCommand>
            python_functions: None, // Explicit Python host capabilities
            fs_mounts: vec![], // FsMount
            cancel: CancellationToken::new(),
        })
        .await;
    assert_eq!(result.stdout, "42\n");
}
```

## Execution boundary

- Each run creates a new `Bash` and `InMemoryFs`, with cwd `/tmp`. Shell variables,
  files, jobs, and the sticky BashKit cancellation flag don't cross runs.
- `set -e` is prepended to the script. Scripts may use `set +e`. The prelude counts
  against command fuel and shifts BashKit's diagnostic line numbers by one.
- Wall time defaults to 86400 seconds, overriding BashKit's 30-second default.
  `timeout_secs: 0` uses a finite 100-year limit to avoid overflowing platform
  clocks. Values above that duration are capped there too.
- Command fuel defaults to 10000. Each output stream is capped at 1 MiB. Other
  BashKit parser, memory, job, and VFS limits retain their defaults (including
  10 MB per file and 100 MB total VFS storage).
- Output truncation preserves the command's exit status and sets truncation flags
  plus `limit_hit`. Timeout reports `timed_out`/124; cancellation reports
  `cancelled`/130. Streaming capture retains emitted partial output on errors.
  Fatal command messages and errors returned by BashKit also appear in
  `ScriptRun.error`, independent of stream caps. BashKit 0.21.1 reports late
  syntax errors as ordinary stderr with exit 2; if its own stderr cap has
  discarded that diagnostic, the backend can't recover it.
- `ScriptRun.vfs_files` returns the sorted regular-file paths left in the root
  `InMemoryFs` (excluding mounts and `/dev`) when a run ends on its own (`Ok` or
  `Error`), and is empty after timeout, cancellation, host stop, or an incomplete
  walk (`src/bashkit_backend/vfs_files.rs` caps the metadata-only `read_dir` walk
  at 1,000 directories and 250 ms, yielding per directory). Walk `InMemoryFs` via
  `read_dir` and join VFS paths with `bashkit::vfs_join` rather than
  `Path::join` (VFS paths stay POSIX on Windows); avoid `InMemoryFs::snapshot` /
  `vfs_snapshot` for listing, as in BashKit 0.21.1 it takes a write lock,
  materializes lazy files, and clones all file contents.
- The `bash` tool's result carries the status, exit code and an inner call trace;
  `harnx info script-usage` aggregates them across stored sessions (see the
  [command-line guide](../../docs/command-line-guide.md)).
- BashKit is pinned to `=0.21.1`, with `jq` and `python` enabled. HTTP, SSH,
  git and host filesystems aren't enabled. `http`/`curl`/`wget` are also filtered out at
  construction. Builtins operate on virtual files, including BashKit's synthetic
  `/etc` and `/proc`, not host files.

## Embedded Python

`python3` and `python` run the same Monty interpreter, not host CPython. Both
accept `-c`, a VFS script filename, or code on stdin (`-` is optional). Interactive
mode and third-party imports aren't supported. Use quoted heredocs for multiline
code:

```bash
echo '1 2 3' > /tmp/numbers.txt
python3 - <<'EOF'
from pathlib import Path
numbers = Path('/tmp/numbers.txt').read_text().split()
print(sum(int(n) for n in numbers))
EOF
```

`open()` and `pathlib.Path` use the same VFS as Bash, including lazy reads from
full-CID `/attachments` paths. The attachment mount stays read-only. Monty's
stdlib is a subset; network and subprocesses aren't available. `re` is bundled in
the VM, with a linear-time engine for plain patterns and a backtracking cap for
backreferences and lookaround. Monty supports simple classes, but not inheritance
or metaclasses. BashKit's older "no classes" hint doesn't describe this version.

**Python has no host functions by default.** With `python_functions: None`, the
backend keeps `python_with_limits` behavior: Bash command registrations don't
become Python globals. Call tool commands in Bash and process their VFS output in
Python, or explicitly register Python host functions as described below.

The backend enables in-process Python with
`.env("BASHKIT_ALLOW_INPROCESS_PYTHON", "1")` on each Bash builder. It never sets
process-global environment variables. Python gets no extra host capabilities.

`python_with_limits` uses the run's `timeout_secs` and
`ScriptLimits::max_python_memory_bytes` (64 MiB by default). BashKit also clamps
Python to the remaining run time. The parent deadline includes worker queue time
and reports `timed_out`/124 plus `limit_hit`, even when Monty returns an ordinary
`TimeoutError`. Cancellation reports `cancelled`/130; busy-loop cancellation is
tested on a single-thread Tokio runtime with a one-second bound.

Monty's heap and collected print output each use the per-invocation memory
ceiling. Exceeding it returns exit 1 and a `MemoryError: memory limit exceeded`
diagnostic on stderr; BashKit doesn't expose that VM exception as a typed
`limit_hit`. `set +e` can recover from this command error. These are cooperative
VM limits, not an OS-level process/RSS limit. VFS, parser and Bash intermediate
budgets are separate. Python print output is buffered until the invocation
returns, so cancellation/timeout can lose prints from an unfinished VM slice.

The heap is charged by use, not per invocation: at BashKit 0.21.1 a script can
start Python thousands of times in one run, so there is no small cap on
invocations. Each invocation still starts a fresh interpreter, so batching
per-item work into one Python invocation is cheaper than a shell loop that
re-runs `python3`.

### Python host functions

Set `ScriptRequest.python_functions` to `Some(ScriptPythonFunctions { names,
handler, prelude })`. Both `python` and `python3` then use BashKit 0.21.1's
`python_with_external_handler` with the same Python resource limits. Names are an
allowlist; an unregistered name raises `NameError` without calling the handler.
The adapter also checks dispatch names so returned callable values can't bypass
that allowlist.

`prelude: Some(source)` runs that Python before the script's own, in the same
interpreter. Tracebacks and syntax errors still show the script's own line
numbers, and a frame inside the prelude is shown as `File "<harnx tools>"`.
Only frames of the main script are rewritten; with `python3 -c` an `exec` snippet
shares the name `<string>` and is rewritten too. BashKit parses the prelude and
the script as one module, so a script cannot start with a `from __future__`
import while a prelude is set; its failure carries a one-line hint saying so.
`prelude: None` registers the builtins exactly as above. BashKit 0.21.1 strips a
leading `#!` line only when no prelude is prepended, so callers passing shebang
Python without a prelude must rewrite `#!` to `#` to keep line 1 counted in
tracebacks.

A prelude is how a host gives Python an object built on one host function.
`harnx-runtime` registers the hidden function `_harnx_call` and a prelude from
`tools_prelude` that defines `tools`, so `tools.NAME(...)` forwards to it.
`bind_python_call` binds a call's arguments to the tool's input schema (keywords,
positional required properties, `TypeError` for a mistake) and `python_value`
turns a result into what the `bash` tool's Python returns, which is the value
`-o json` prints: the `structuredContent`, a plain object result as it is, or
else the text. A caller that doesn't use `tools_prelude` sees only the names it
registered.

Implement `ScriptPythonHandler` using `async_trait`. Its async `call` receives the
function name, positional arguments (`Vec<MontyObject>`), keyword arguments
(`Vec<(MontyObject, MontyObject)>`) and `ScriptHostContext`. It returns
`ExtFunctionResult::Return(value)` or `ExtFunctionResult::Error(exception)`.
`MontyObject`, `ExtFunctionResult`, `MontyException` and `ExcType` are re-exported
by this crate, so callers need no direct Monty dependency. Values aren't coerced
through strings or JSON. The host must validate each operation's arguments.

```rust
use std::sync::Arc;
use async_trait::async_trait;
use harnx_script::{
    BashKitBackend, CancellationToken, ExtFunctionResult, MontyObject, ScriptBackend,
    ScriptHostContext, ScriptLimits, ScriptPythonFunctions, ScriptPythonHandler,
    ScriptRequest, ScriptStatus,
};

struct Answer;

#[async_trait]
impl ScriptPythonHandler for Answer {
    async fn call(
        &self,
        _name: String,
        _args: Vec<MontyObject>,
        _kwargs: Vec<(MontyObject, MontyObject)>,
        _ctx: ScriptHostContext,
    ) -> ExtFunctionResult {
        ExtFunctionResult::Return(MontyObject::Int(42))
    }
}

async fn example() {
    let result = BashKitBackend.run(ScriptRequest {
        script: "python3 -c 'print(answer())'",
        limits: ScriptLimits::default(),
        commands: vec![],
        python_functions: Some(ScriptPythonFunctions {
            names: vec!["answer".into()],
            handler: Arc::new(Answer),
            prelude: None,
        }),
        fs_mounts: vec![],
        cancel: CancellationToken::new(),
    }).await;
    assert_eq!(result.status, ScriptStatus::Ok);
    assert_eq!(result.stdout, "42\n");
}
```

A `ScriptCommand` and `ScriptPythonHandler` can share an `Arc` holding the same
async host operations and run state. `ScriptHostContext` supplies the same child
cancellation token and `ScriptControl` as Bash's command context. External calls
are awaited inline, not detached. Their time counts against both the run deadline
and Python's remaining duration; a slow downstream tool needs a larger run timeout.
Host handlers should still enforce their own I/O limits.

### Known crash risks and isolation limits

The 64 MiB Python limit and the run timeout (86,400 seconds by default) are
cooperative VM checks, not hard OS-level process or memory isolation guarantees.

**The process must install `bashkit::MeteredAllocator`.** BashKit meters the VM's
heap through the global allocator, so a binary that runs scripts installs
[`VM_ALLOCATOR`](src/lib.rs) (or an allocator that wraps it, as `harnx` and
`harnx-worker` do with `HeapGuard`). Without it `python3` fails closed with
`Monty memory limits need bashkit::MeteredAllocator as the global allocator`
instead of running unmetered. A test binary that runs `python3` in-process
installs it too.

Under BashKit 0.21.1 the memory-exhaustion crashes found against 0.20.2 no longer
reproduce. Each was re-run through `BashKitBackend` with a 64 MiB Python limit and
a 1-second timeout: `json.dumps(0, indent=10**9)`, a deeply shared list graph
(`x = [x, x]` repeated 30 times), `re.split('', 'a' * 4194304)`, and
`str`/`bytes` `join` and `split` over tens of millions of items now end in a
`MemoryError` or an ordinary result, and the process stays under 80 MiB. `re` is a
supported module, so there is no import gate to bypass.

One crash remains:

- **Parser recursion:** Very long left-associative expression chains (such as
  `1+1+...` with 100,000 terms, `x.x.x...`, `f()()...`, or `a[0][0]...`) overflow
  the stack during AST construction, before execution limits can apply, and abort
  the process.

**What is affected:** A stack overflow aborts the entire host worker or host process
running script mode, not just the Python invocation or subshell.

**Configuration and guidance:** Python cannot be disabled separately in this version;
no builder- or configuration-level setting exists to toggle Monty off while script mode is active.
Use script mode with Python only in environments where a worker process crash is acceptable.
For untrusted prompts, leave `bash_tools` unset so script mode is not enabled.

See [Monty dependency audit](docs/monty-dependencies.md) for build scripts,
registry `noexec`, minimum Rust versions and licenses.

## Registered commands and mounts

Implement `ScriptCommand` using `async_trait`. `run` receives arguments without
its command name, optional stdin bytes, and `ScriptCommandContext` (env, cwd,
virtual filesystem, cancellation token). Return `ScriptCommandOutput` for normal
success or failure. Return `Err(message)` only for a fatal error that must stop
the entire script, including under `set +e` or from a background job.

Commands use `&`/`wait` and pipelines through BashKit's scheduler. Command objects
are shared `Arc`s with `Send + Sync`; calls aren't serialized by this backend.
Keep admission limits and service-specific concurrency caps in the command's
implementation.

The interpreter runs on a Tokio blocking worker so synchronous Monty execution
can't prevent the caller from polling cancellation or its wall-clock deadline.
Process-wide admission pools allow eight running or queued interpreter closures
at each nesting depth. Depth 0 is the root and `MAX_SCRIPT_NESTING` is 16 (depths
0–15), so at most 128 closures hold permits. Each pool is fair. A parent awaiting
a host operation never competes with its descendants for the same permits.
Depth 16 fails immediately with `ScriptStatus::Error` and
`script nesting depth limit exceeded (maximum 16 runs)`, rather than waiting.
Waiting for admission counts against the run deadline and observes cancellation;
queued closures retain their permits until Tokio drops them.
Cancellation sets BashKit's atomic flag (checked inside the VM) and cancels a
child token used by registered commands. Once an interpreter has started, an
explicit cancel or timeout awaits worker shutdown and drops interpreter-owned
jobs before returning. Unstarted queued work is aborted without waiting for
pool capacity. Dropping the caller future signals the same shutdown; cleanup
finishes at the next VM/async checkpoint. The command context's token is
cancelled on completion too. Prefer inline futures. A command that spawns
detached work is responsible for stopping it using this token; cancellation
cannot undo remote side effects. Completing a run never cancels its caller's
token. Joining a running worker has no hard grace-period bound: a native Monty
operation that misses VM checkpoints can delay cancellation indefinitely.
Returning after a grace period would detach interpreter-owned work, not stop it.

### Host stops

Bash commands and Python handlers can call `ctx.control.stop()`. It marks a
host-only stop and cancels interpreter-owned work. The run returns
`ScriptStatus::Stopped` (serialized `stopped`) and exit code 130, distinct from
`Error`, `Cancelled` and `TimedOut`. Never infer a host stop from stdout or exit
130: a script can produce either without stopping host-side control flow. Python
`try`/`except`, Bash `set +e` and background jobs can't catch a host stop.

For suspension or fatal/cancel propagation, store the original typed outcome in
caller-owned state **before** calling `stop()`, then inspect that state after the
backend returns `Stopped`. This crate doesn't serialize that payload or depend
on runtime-specific outcome types. The host-stop marker takes precedence over a
simultaneous interpreter error or deadline. Stop cancels the run's child token,
not the caller's token, and uses the same worker/job cleanup as cancellation.

Ordinary Python host errors remain catchable `ExtFunctionResult::Error` values.
Bash `ScriptCommand::run` returning `Err(message)` still reports `Error`, not
`Stopped`; use the control handle when the caller must propagate a typed outcome.

### Nesting across host awaits

A task-local depth is restored inside each blocking interpreter worker and
propagates through Bash command and Python handler awaits, including BashKit's
inline-polled pipelines and jobs. Prefer inline host futures. Tokio doesn't
inherit task locals when spawning a new task. If host dispatch must spawn, clone
its `ScriptControl` and call `control.scope(future).await` **inside** that task,
then join it before the host operation returns. This also applies when passing
work through a host queue to another task. Without that explicit scope, a
separately spawned task looks like a new root and loses nesting protection.

The pools bound interpreter closures, not arbitrary host tasks or remote effects.
The Tokio blocking pool must have room for nested workers (Tokio's default 512
threads exceeds the 128-closure admission bound). Embedders that lower its limit
or occupy it with unrelated blocking work must leave capacity for descendants.
Timeout and cancellation still observe queued-worker waits.

### Mounts

`FsMount` accepts a trusted virtual `FileSystem` mounted at an absolute path.
Mounted filesystem paths start at `/`. For read-only mounts, wrap the filesystem
in `ReadOnlyFs`. Caller-supplied mounts and commands are capabilities: only pass
implementations whose host access is intended. `BashKitBackend::builtin_names()`
lists the compiled-in commands, excluding caller registrations.

## Read-only attachments

`fs_attachments::AttachmentFs::new(Arc<dyn AttachmentFetcher>).mount()` supplies
an `FsMount` at `/attachments`. Create a fresh filesystem for each script run;
`BashProvider` does this automatically. The fetcher stays runtime-owned, so this
crate has no NATS dependency. Its async `fetch(cid, max_bytes)` validates media CID
syntax, enforces the caller's access rules and bounds the download before allocating
the full body. The filesystem also checks the returned length.

Paths contain the **full media CID**, without an extra encoding layer:
`/attachments/cid:media:<encoded-agent>/<session-id>/<sha256>`. BashKit accepts the
colons and slashes. Keep the CID's existing agent encoding (`pantheon%2Fatlas`,
for example) unchanged; don't decode `%2F` into another directory. Given a media
CID in `cid`, `base64 -w0 "/attachments/$cid" | wc -c` counts its base64 bytes.
`fs_attachments::attachment_path(cid)` builds this path and checks its path shape;
the fetcher remains responsible for CID validation and authorization. Plan CIDs
aren't mounted.

- Files load on the first read or file metadata lookup. Successful bytes are
  cached for that invocation; errors aren't cached, so a later read can retry.
  Stat and `test -f` probes are metadata-only and do not download content or consume
  cache budget.
  Concurrent misses serialize to avoid duplicate downloads and unbounded pending
  buffers. When the cache is full, subsequent reads fail fast before downloading
  any content. Dropping a run drops pending fetch futures, with no detached tasks.
- Directory listings are always empty, even after successful reads. The root and
  CID parent paths are virtual directories, not a view of object-store keys.
  Scripts must already know the complete CID; globs cannot discover attachments.
- Mutations fail with `EROFS: attachment filesystem is read-only`. Copying bytes
  into `/tmp` is allowed. Missing CIDs report `attachment not found: <cid>`.
- Default limits match BashKit: 10,000,000 bytes per attachment, 100,000,000 cached
  bytes and 10,000 cached files, plus its path limits. Oversized files fail; they
  aren't truncated. When total cached bytes reach the limit, downloads fail with
  `attachment cache is full (<limit> byte limit)`. `AttachmentFs::with_limits`
  changes these limits for an embedder. This is a separate mount budget from the
  writable root VFS budget.
- Runtime reads use the same broker connection/credentials as the round's tools,
  without creating buckets. Access matches current `attachment_read`: canonical,
  explicit media CIDs may refer to another session. The CID owner determines its
  storage key, **not** a same-session ACL. The mount doesn't enumerate storage or
  add a bypass around broker permissions. If the round has no NATS connection,
  listings still work and reads report that attachment storage is unavailable.

### Inner tool media

Runtime externalizes inline images, audio and embedded resource bodies before
returning an inner result to a script. It uses the round's NATS connection and
parent agent/session identity. Uploads finish before the command returns, so the
next command can read the exact bytes through `/attachments` without waiting for
round-end session synchronization. Inner media doesn't create nested transcript
rows. An image reaches the model only when the script prints its marker line,
as described under "Showing images to the model" below.

Text output contains `[attachment: cid:media:… (mime, size)] path=/attachments/<full-cid>`.
In `-o json` output, each inline media block becomes a text block with `text`,
`uri`, `mimeType`, decoded `size` and `path` fields. For an MCP image result:

```bash
path=$(screenshot -o json | jq -r '.content[0].path')
wc -c < "$path"
```

The runtime also replaces inline media in `structuredContent`, recoverable partial
results and JSON text mirrors of structured results. Output format selection
can't bypass externalization. Existing non-inline links aren't downloaded while
the script runs (the one exception is an image link selected for the model,
below), and ordinary non-media values keep their shape. Scripts can still print base64
explicitly with `base64 -w0 "$path"`; externalization removes automatic inline
payloads, not deliberately generated script output.

Malformed media and files over the 10,000,000-byte attachment limit are inner
errors. Storage failures (including missing NATS or a missing session identity) stop
the script, even under `set +e`; they never fall back to returning inline bytes.
Media upload remains inside the inner-call concurrency cap. Cancellation drops
pending upload futures, but it can't undo an upload already accepted by NATS.

#### Showing images to the model

Stdout is how a script shows an image to the model, as it would be in a
terminal. An inner call's image prints as a marker line: an inline image that
the run stored becomes `[attachment: cid:media:… (image/png, 48.0KB)] path=/attachments/<cid>`,
and a `cid:media:` image link the tool returned becomes
`[attachment: cid:media:… image/png]`. When a complete line of the script's
captured stdout equals one of these markers, and the script ends with status
`ok` and exit code 0, the `bash` result gets a `resource_link` block for that
image after the text report in `content[0]`. The engine hydrates it like the
image from a direct `fs_read` call. The session log stores only the
`cid:media:` reference.

```bash
fs_read --path docs/screenshot.png            # shown to the model
python3 -c 'print(tools.fs_read(path="a.png"))'  # shown: the printed line is the marker
```

To read an image without showing it, keep its marker off stdout:

```bash
fs_read --path a.png > /dev/null                  # not shown
x=$(fs_read --path b.png)                         # not shown
fs_read --path c.png -o json | jq -r '.content[0].path'  # not shown
```

Rules (`crates/harnx-runtime/src/bash_provider/images.rs`):

- Only images (`image/*`) that an inner call in this run returned to the
  script are eligible. Audio, PDFs and other resources, user-audience media,
  markers from earlier runs and files that exist only in the script's
  filesystem are never shown.
- The match is exact and per line. A marker inside other text, a bare CID or
  path, a JSON string, and stderr don't count. Any command that prints the
  exact line counts, including `cat` of a saved log, `tee` or
  `jq -r '.content[0].text'`. A run records at most 256 eligible markers.
- Images are shown in the order their markers first appear, each once.
- A stored inline image is shown as stored. A `cid:media:` link is read only
  when its marker matched in a successful run: at most 5 MiB + 1 byte is
  read, the stored MIME type (not the link's) must be `image/*`, the real
  size counts (not the link's `size`), and the bytes are stored again under
  this session, so the shown CID can differ from the printed one. A missing,
  non-image, oversized or unreadable link is dropped, and so is any link when
  the run has no attachment fetcher or store. All of a run's link lookups
  share one 30-second deadline, counted from when lookups start: a link still
  being read or stored when it passes is dropped, later links are dropped
  without a lookup, stored images are still shown, and the text result
  returns.
- Limits per run: 8 images, 5 MiB each, 20 MiB in total, and 16 link
  lookups. Every link that is looked up uses one of the 16 lookups, even when
  it turns out missing or not an image; stored images use none, and with no
  attachment fetcher or store links are dropped without using any. A link
  whose CID was already shown in this run, as a stored image or as a link, is
  skipped without a lookup. Otherwise the link is looked up, and if its copy
  would get the CID of an image already shown (the store names a blob by the
  digest of its type and base64 bytes), it is skipped as a repeat without
  being stored. Invalid images and repeats don't count toward the 8 images
  or 20 MiB, so a later valid image can still take the slot. A link is
  checked against the limits with its real size before its copy is stored,
  so a dropped link writes nothing. The report gets one line per kind of
  drop with its count, for example
  `[2 image(s) not shown to the model: over the limit of 8 images, 5 MiB each, 20 MiB in total]`
  or
  `[3 image(s) not shown to the model: attachment-link lookups ran past their 30-second limit]`.
- Stdout capture is limited (1 MiB by default), so a marker past the cap is
  lost; when stdout was cut, an unfinished last line is ignored.
- A script that fails (non-zero exit, timeout, execution limit) shows nothing
  and reads no links. If markers matched, the report says how many, for
  example `[3 image marker(s) on stdout not shown to the model because the script failed]`.
  A parent abort during a link read ends the call as aborted.
- Only a model round's `bash` shows images. An operator command
  (`harnx call bash`, `.call bash`) reads no links and adds no link blocks,
  since nothing passes its output to a model.
- The link blocks count against the `bash` result's `max_output_bytes`: the
  report is built as before with the cap reduced by the links' serialized
  size, then the links are appended. Selection reads captured stdout, not the
  trimmed report, so an image can be shown even when `head_lines`,
  `tail_lines` or an outline cut its marker out of the visible report.
- A model without vision support is handled as for a direct `fs_read` image:
  the engine's image guard moves the request to the next fallback model, or
  the turn fails with `does not support images`.

## Schema-derived arguments and help

`cli_map::parse_args(schema, argv, stdin) -> Result<Value, UsageError>` takes
already-tokenized shell arguments (without the command name). Flag names are
kebab-case; returned JSON keeps the schema's original property names. For example,
`filePath` becomes `--file-path`, but the result still contains `"filePath"`.

| Schema property | CLI form |
| --- | --- |
| string, number, integer | `--key value` or `--key=value` |
| boolean | `--key` / `--no-key` (no value) |
| array of scalars | repeat `--key value`; boolean items use `true` / `false` |
| array (or nullable array) of objects whose only properties are `name` and `value`, both required strings | repeat `--key NAME=value`, split at the first `=`. A value without `=`, or an empty name, is a usage error; repeated names are passed to the tool. Help shows `[--key <name=value>]...` |
| nullable scalar, scalar array or `{name, value}` array (`type: [T, "null"]`, `nullable: true`, `anyOf` of one type and null) | same as the non-null type; `null` only through `--json` |
| object, complex array, reference, union of two or more non-null types, untyped | `--key '<json>'` |

`--json '<object>'` supplies a base object using original property names.
`--json -` (also `--json=-`) reads that object from stdin. Stdin is otherwise
ignored. Flags override the base regardless of ordering. Repeated array flags
(including `NAME=value` flags) replace a base array, then append in argument order. Last scalar flag and last
`--json` win. Overrides replace whole values, not nested keys.

The `NAME=value` rule looks only at the item's declared properties and
`required` list. It ignores `additionalProperties`, so an open item schema with
just `name` and `value` gets the shorthand too; use `--json` to send extra
fields. An item with any third property, a non-string field or an optional
`value` keeps the `--key '<json>'` form.

Numbers use JSON numeric syntax, including decimal points and exponents. Integers
must fit signed or unsigned 64-bit storage and have no decimal point or exponent
(`1.0` and `1e3` are usage errors). Invalid types, invalid JSON, enum mismatches,
missing required fields, and unknown flags return `UsageError`; unknown flags
suggest nearby spellings. Defaults are shown in help but aren't inserted. Simple
types and enums are checked after merging; full JSON Schema validation, including
reference resolution, union branches, nested object constraints, ranges and
formats, remains the tool provider's job.

`--` ends options. No positional arguments are supported, so only a final `--` is
accepted. Values beginning with `--` must use `--key=VALUE`. Ambiguous kebab-case
names (including boolean negation collisions) require the `--json` escape hatch.
A property named `json` or with an empty flag spelling is also supplied through
`--json`.

Command wrappers call `cli_map::split_output_args(schema, argv)` **before**
`parse_args`. It returns `(tool_argv, Option<OutputFormat>)`, removing the reserved
`-o json|text` / `-o=json|text` rendering option (last wins). It stops at `--` and
respects schema value boundaries: `--path -o` keeps the literal path `-o`, while
`--enabled -o json` extracts the rendering option when `enabled` is boolean.
`--output` and `--o` aren't reserved. Calling `parse_args` directly with a rendering
option returns a usage error. Wrappers also own `<tool> --help`; the parser itself
doesn't handle help requests.

`help::synopsis(name, schema, description)` returns one line with required flags
first and the description's first sentence. `help::help(name, schema, description)`
returns NAME, SYNOPSIS, DESCRIPTION and OPTIONS sections with type, default and
enum metadata. Both use the parser's flag/type classification, including JSON
fallbacks for real MCP schemas with `$ref`, `anyOf` or unions of several types.

## Shell-style tool output

A tool can declare how its structured result reads as a command. It sets
`harnx_toolset::ToolSpec::with_script_output(ScriptOutput { .. })`, which stores the
mapping in the tool's `_meta` under `harnx:script_output`. The mapping has these keys:

| Key | Meaning |
| --- | --- |
| `stdout` | `structuredContent` field printed on stdout. A string is printed as is, an array of strings one item per line, an array of objects through `row`. |
| `row` | Format for an object item of `stdout`, such as `{path}:{line}:{text}`. |
| `stderr_text` | String field printed on stderr exactly as stored, before the notes, with no prefix. For a command's own stderr. A newline is added before the first note only when the text is non-empty, doesn't end in a newline and a note follows. |
| `stderr` | Field holding notes (string or array of strings). Each note is printed as `<tool>: <note>`. |
| `stderr_after` | String field printed on stderr exactly as stored, after the notes, with no prefix. For text meant for the reader, such as a diff. A newline is added before it only when what precedes it is non-empty and doesn't end in a newline. |
| `exit_code` | Integer field used as the exit status. A value outside 0 to 255 is reported as 255. |
| `error_exit_code` | Exit status when the tool returns an error. Default 1. |
| `summary` | One line shown in the OUTPUT section of `help <tool>`. |

The `bash` tool's inner calls send the request capability
`harnx:structured_result` (`harnx_toolset::CAPABILITY_STRUCTURED_RESULT`), so
the tool returns script-style fields. Direct model calls don't send it and keep
their results. So do the `bash` tool's Python calls, which read the same
structured result as `-o json`. A [script tool](../../docs/script-tools.md)'s
Bash body sends it too, but its Python body doesn't, and neither does a
middleware or hook calling a tool from Python. Over MCP the request travels in the call's `_meta` as
`"harnx:structured_result": true`, and the mapping stays in the tool listing, so
a tool behind `harnx-mcp-bridge` or in the k8s sandbox gets its shell form too.
A middleware or hook that wraps a `bash` script's inner call does see the
script-shaped result, so one that scans `content` text for the data won't find
it. The mapping applies only when the result has an object `structuredContent`
and is not an error; otherwise the command renders as described above.

```bash
fs_grep --pattern TODO --path src | head -3   # src/lib.rs:12:// TODO tidy
fs_grep --pattern no-such-text --path src || true   # prints nothing, exits 1; set -e would end the script without `|| true`
fs_find --pattern '*.rs' --path src | head -1       # src/lib.rs, usable as fs_read --path
fs_grep --pattern TODO --path src -o json | jq -r '.matches[0].path'
```

`-o json` prints the whole `structuredContent` on one line. `-o text` prints the
mapping's `stdout` field, or the whole JSON again when the mapping has no
`stdout` field, as for the plans tools that return a document or list page.
Stderr and the exit status are the same in every format. A mapped tool
exits with its `exit_code` field on success. `help <tool>` shows an OUTPUT
section built from the mapping.

A tool with a shell form also declares its result fields with
`ToolSpec::with_output_schema(schema)`, stored under `harnx:output_schema`. The
schema is a JSON Schema object; `help <tool>` lists its top-level properties
under `FIELDS (-o json)` with their types and the first line of each
description, so a script author knows what `jq` can select. A tool crate keeps
the schema honest with a test that builds a real script-style result and checks
its keys against the schema. A third-party MCP tool needs no mapping for this:
`harnx-mcp-bridge` and `harnx-mcp-remote` (shared and native modes) store a summary of its
`outputSchema` (the top-level fields only: type and first description line) in
the same key unless the server already set one. A field's type is its own
`type`, else the type a local `$ref` (such as `#/$defs/Id`) points at, else the
member types of an `anyOf` or `oneOf`; a field whose type can't be read that
way is listed as `any`.

## Generated `bash` description

`description::bash_tool_description(tools, concurrent_cap, call_cap)` builds the
model-facing guide from the resolved `ToolSpec` catalog. Builtins come from
`BashKitBackend::builtin_names` (already filtered to exclude `http`/`curl`/`wget`);
sorted tool synopses use the same generator as `tools` and `--help`. Runtime
supplies admission caps; execution and filesystem defaults come from their limit
types. The guide includes quoting patterns, Monty restrictions and one pipeline
using a compatible file-reader tool, or an explicitly labeled generic example.

The PNG attachment idiom appears only for an `attachment_create`-suffixed tool
whose string flags accept `mime-type`, `encoding=base64` and `content`, with no
other required arguments. Tools without an `encoding` property don't advertise
binary creation. Snapshot tests log a rough characters/4 token estimate; execution
tests run the quoting patterns and generated commands against BashKit.

## Tool command catalog

`commands::tool_commands(Vec<ToolSpec>, Arc<dyn InnerExecutor>)` returns the
`Vec<Arc<dyn ScriptCommand>>` passed to `ScriptBackend::run`. `ToolSpec` holds
`name`, `description` and `schema: serde_json::Value`. Names are identical to direct
tool names. Duplicate names and discovery-reserved `tools` / `help` are registration
errors. Tool names may replace interpreter builtins (including `python` and
`python3`, which shadows Monty for `python3` heredocs too); schemas don't grant
access to tools not admitted by the executor.

Implement async `InnerExecutor::call(name, args, cancel) -> CallOutcome` in the
embedder. Share one executor across all commands in a script so background jobs
and pipelines use the same concurrency and call-budget limits. `CallOutcome::Ok`
contains the raw provider payload, not a serialized `ToolResult` envelope. Other
outcomes distinguish tool errors (with optional partial output), approval,
blocking, rejection and fatal failure. The crate has no runtime dependency.

Catalogs add `tools [pattern]` (sorted synopses, quoted glob filter),
`help <tool> [tool ...]`, and `<tool> --help`. Discovery never dispatches a tool or
runs its hooks. A standalone `--help` requests help; tool properties named `help`
can still be set with `--help=VALUE` or `--json`. Unknown commands use BashKit's
last-chance `CommandResolver` to return exit 127 with nearby-name suggestions.
This resolver only reports errors; it never dispatches an unknown tool.

Without a declared mapping, output defaults to JSON from MCP `structuredContent` when present, otherwise
concatenated MCP text blocks. Plain non-MCP strings are text; other raw values
are JSON. Nonempty output ends with a newline. `-o text` selects content text
instead of structured content, falling back to structured JSON if there's no
content text. `-o json` selects structured content or, without it, the provider
payload as a JSON document. It doesn't try to parse arbitrary text blocks as JSON.

Text output leaves out content blocks whose `annotations.audience` is an array
that doesn't include `assistant`, such as one-line summaries meant only for the
person watching. An error message applies the same filter but falls back to all
the text when nothing else is left. `-o json` on a result without
`structuredContent` still prints every block.

MCP image, audio, resource-link and embedded-resource blocks become
`[attachment: <uri> <mime>]` markers instead of inline data. Without a URI the
marker uses `inline`; no attachment CID is fabricated. JSON mode replaces these
blocks with text-marker blocks, keeping valid JSON without base64 data. Structured
content takes precedence over content blocks, keeping pipelines valid JSON.
Canonical MCP `content` envelopes with `isError: true` produce exit 1 even when
the transport succeeded; raw business JSON `is_error` keys aren't status flags.

| Outcome | Exit | Streams |
| --- | --- | --- |
| success | 0, or the mapping's `exit_code` field (`fs_grep` exits 1 when nothing matched) | rendered stdout |
| tool error | 1, or the mapping's `error_exit_code` | error on stderr; available partial output on stdout |
| usage error | 2 | diagnostic on stderr, no dispatch |
| approval required | 126 | `needs approval: <tool>; call it directly instead of from bash` |
| blocked | 126 | `blocked: <reason>` on stderr |
| rejected | 126 | `rejected: <reason>` on stderr |
| unknown command | 127 | reason and suggestion on stderr |
| fatal | abort run | error on stderr, even under `set +e` or in a background job |

Runtime integration uses `harnx_runtime::bash_inner::ScriptInnerExecutor::new(
Arc<InnerCallRun>, AbortSignal)`. Create the run from the real outer eval context
at invocation time and retain its Arc for the final trace. The adapter passes the
abort signal through unchanged and drops pending call futures on command-token
cancellation. It doesn't mutate the caller's abort signal or run detached tasks.
Outer provider wiring must still bridge whole-script abort/deadline and handle
remote-request cleanup when the interpreter drops a command future.

## Verify

```sh
cargo nextest run -p harnx-script
cargo nextest run -p harnx-script -E 'test(cancel_) | test(background_wait_) | test(dropping_run_) | test(timeout_reports_)' --stress-count=20
cargo clippy -p harnx-script --all-targets -- -D warnings
```
