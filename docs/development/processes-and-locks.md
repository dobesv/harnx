# Processes, stacks, futures, and locks

[Documentation](../README.md) · [Contributor guide](README.md)

Manage child processes and avoid stack overflows or config-lock deadlocks.

### Binaries that run scripts install the script VM's allocator

`python3` in script mode refuses to run unless `bashkit::MeteredAllocator` is the
process's global allocator, because that is how BashKit enforces the VM's memory
limit. A process has one global allocator, and `harnx` and `harnx-worker` already
install `harnx_core::alloc_guard::HeapGuard`, so `HeapGuard` wraps another
allocator and both binaries hand it `harnx_script::VM_ALLOCATOR`:
`HeapGuard::wrapping(harnx_script::VM_ALLOCATOR)`. A new binary that runs scripts
in its own process does the same. A test binary that runs `python3` in-process
installs `VM_ALLOCATOR` directly, under `#[cfg(test)]` in a library's unit tests
(`harnx-script`, `harnx-runtime`) or in `tests/it/main.rs`. Frontends such as
`harnx-serve` hand turns to `harnx-worker` instead of running them.
`python_scripts_run_under_the_workers_global_allocator` in `harnx-worker` and the
`python3` case in `call_bash_e2e_selection_purity_and_failures` fail if either
binary stops installing it.

### CLI binaries need an 8 MiB stack on Windows

Windows executables start with a 1 MiB stack. Deep debug-build async dispatch frames
(NATS poll loops, reservation handle state machines) overflow that in unoptimized builds.
`harnx` and `harnx-worker` both use `run_with_worker_stack`/`main_runtime::run` to spawn
a named 8 MiB OS thread, build the Tokio runtime there, and `block_on` a boxed async
future. The same bootstrap runs on every platform so Linux tests exercise the Windows
code path.

Precedent: `crates/harnx-worker/src/main.rs:134–166` and
`crates/harnx/src/main_runtime.rs`. New binaries that construct deep async state must
follow this pattern instead of `#[tokio::main]`.

Tests that reproduce the Windows stack limit on Linux use `pre_exec` to set
`RLIMIT_STACK` to 1 MiB (`crates/harnx/tests/it/tool_cli.rs`, Linux-only). Those
tests verify the same bootstrap path that Windows executes unchanged.

### Future size and type erasure in harnx-runtime

harnx-runtime's async chains are deep enough that large futures fail in three
distinct ways, and the three need different fixes:

- **Test stack overflows.** Nextest's test processes use the default 8 MiB
  stack, and a large inline future (tool discovery, tool-context construction)
  counts toward the *caller's* stack frame while it is awaited. Growth anywhere
  in the chain can tip razor-edge tests into SIGSEGV before any of the new code
  runs (`nats_worker::operator_tools::admission_tests::real_subagent_operator_roots_and_inherited_deadlines`
  failed this way; commit `361687041` fixed it). Fix: `Box::pin` the big future
  at its builder entry point so its state lives on the heap while the caller
  waits on network I/O — `execute_tool_round`,
  `build_tool_eval_context`/`build_tool_eval_context_with_provider` and
  `run_reserved_tool_command`'s `reserved_eval_context` all do this.
  In an unoptimized build, `Box::pin(call())` still leaves the unboxed future's
  place in the caller's own frame, and a function that awaits several large
  futures pays for each of them. Where the caller itself is on a deep chain,
  start the future in a function that returns before the first poll, as
  `off_stack` does in harnx-a2a-server (`handler.rs`) and in the session log
  (`nats_session_log/by_layout.rs`). To see how much stack a path needs, run its
  test binary with `RUST_MIN_STACK=<bytes>`, which sets the stack of Tokio
  workers whose runtime doesn't choose one, and lower it until the test overflows.
- **E0275 in dependent crates.** rustc's auto-trait evaluation recurses through
  the concrete future *type*, and `Pin<Box<impl Future>>` doesn't shorten that
  chain: the compiler still walks every nested future inside the box. A concrete
  future reaching the async-nats/rustls connect chain overflows the trait-solver
  recursion budget in crates that merely call harnx-runtime (harnx-serve).
  Fix: type-erase to `Pin<Box<dyn Future<Output = …> + Send>>`, as
  `Config::nats_client` (`config/nats_split.rs`),
  `NatsToolProvider::open_discovery_transport` and `round_nats_provider`
  (`tool.rs`) do. A plain `Box::pin` there is not enough.
- **Query-depth overflow on layout (harnx-tui).** rustc lays out one `async fn`'s
  future as a single cumulative walk through every nested future across its
  `.await` chains, so one wide event loop can overflow even when auto-trait
  evaluation is fine — harnx-tui's `run_loop_inner` failed Windows CI with
  `queries overflow the depth limit` (PR #2835) while Linux still built.
  Fix: `Pin<Box<dyn Future>>` seams between the loop and its deep subchains
  (`*_erased` wrappers; no `Send` — the futures borrow `!Sync` `Tui` state),
  documented on `run_loop_inner` (`harnx-tui/src/lifecycle.rs`). Not a
  `recursion_limit` bump.

### The config lock and blocking NATS calls

Never hold a `GlobalConfig` guard across a NATS round trip. Persistence
reaches NATS from synchronous code through `block_in_place` plus
`Handle::block_on`, and the reply is read only while some Tokio worker polls
the I/O driver. The multi-thread runtime lets one parked worker poll it at a
time. If that worker wakes, runs a task that then blocks on the config lock,
and the lock holder is waiting for a NATS reply, nothing reads the reply.
Both sides stay parked at zero CPU, `/healthz` stops answering and the
broker eventually drops the connections. Staging workers hung this way when
a title write held the per-session write guard while
`wait_for_post_turn_maintenance` blocked on `config.read()`.

Take what you need under a short guard, drop it, do the round trip, then
take the guard again to apply the result. `session::record_title` and
`CompactionLog` (`config/session.rs`) re-check that the session id still
matches before applying. `persist_active_session_override` and
`Config::switch_model` don't, and rely on front-end commands running one at a
time. Keep the sequence free of `.await` when a dropped future must not
leave it half done, as compaction does. A loop that polls session state uses
`try_read` and treats a held lock as still busy
(`Config::session_maintenance_pending`).

Two safeguards cover what is left:

- `ConfigLock` is a `YieldingRwLock` (`config/lock.rs`). A contended
  acquisition on a multi-thread runtime waits inside `block_in_place`, so the
  worker hands its core on and the driver keeps being polled. It is a backstop,
  not permission to hold the lock across I/O.
- The agent loop's transcript appends (`before_chat_completion`,
  `append_session_tool_calls`, `prepare_session_tool_results`,
  `prepare_after_chat_completion`) still append under `config.write()`. They
  depend on it to keep the in-memory transcript in log order, and they rely
  on the yielding lock to stay deadlock-free.

`config::lock::tests::contended_waiter_keeps_the_io_driver_polled`
reproduces the hang: with a plain `parking_lot::RwLock` it deadlocks on every
run. `config/tests/lock_free_persistence.rs` checks each persistence path
with a sink that fails if the lock is still held.

### Spawning long-lived child processes

Spawn any child that must not outlive harnx through
`harnx_core::child_process::ChildProcessManager`, not `Command::spawn` directly.

`kill_on_drop(true)` alone is not process-exit cleanup. It fires only when the
`Child` value is dropped, so a handle reachable from a `static` — a process-wide
registry, a cache, a `OnceLock` — is never killed at all: Rust does not run
destructors on statics at process exit, and the child reparents to PID 1. The
llama-server registry in `crates/harnx-client/src/llama_server/process.rs` relied
on this and stranded a live `llama-server` on every exit, which accumulated into
thousands of orphaned mock servers across test runs.

`ChildProcessManager` has the kernel enforce it instead (`setpgid` +
`PR_SET_PDEATHSIG`), which also covers panic, abort, and SIGKILL. It spawns from
one stable OS thread because Linux binds `PR_SET_PDEATHSIG` to the *thread* that
forked: spawning straight from a Tokio worker lets `block_in_place` hand that
worker to the blocking pool, whose idle threads retire and take healthy children
down with them.

On Windows the manager's thread holds a job object with
`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and puts each child in it. Windows closes
that handle however the process ends, which kills the children. As on Linux,
only direct children are covered: what they spawn breaks away from the job, so
a child that starts its own long-lived processes needs its own manager. The
kill is immediate, with no counterpart to Linux's `SIGTERM`.

macOS has no equivalent, so there a child held by a `static` still outlives its
parent: the manager only puts it in its own process group. Gate tests that
assert parent-death on `any(target_os = "linux", windows)`, as `harnx-core`'s
own child-process tests do. Anything that must be cleaned up on macOS needs an
explicit shutdown path instead.

Keep `kill_on_drop(true)` as well — it retires the child promptly when its
manager is dropped while the process keeps running.

Test helpers that spawn a broker need the same guarantee for a narrower reason:
a failing assertion unwinds past the helper's own `kill`/`wait`, and
`std::process::Child` does not reap on drop. The stranded `nats-server` then
competes with every later broker test in that nextest run, and `retries = 3`
turns one flake into several. `spawn_test_nats` returns `TestNatsServer`
(`crates/harnx-runtime/src/nats_worker/tests.rs`) and the integration harness
returns `NatsServerHandle` (`crates/harnx-runtime/tests/it/common/mod.rs`); both
reap in `Drop`. Keep new broker helpers in that shape.
