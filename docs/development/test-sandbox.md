# Test sandbox

[Documentation](../README.md) · [Contributor guide](README.md)

Run isolated tests and diagnose sandbox restrictions.

### Test sandbox

On Linux and macOS, every test nextest runs goes through
`scripts/nextest-sandbox`, registered as the Cargo target runner in
`.cargo/config.toml`. Each test gets a private harnx and XDG home
(`HARNX_*_DIR`, `XDG_*_HOME` and `XDG_RUNTIME_DIR` point inside it; `HOME`
itself is unchanged) and only an allowlisted part of the ambient environment:
process basics, Cargo's and nextest's variables, toolchain variables, insta's
`INSTA_*` switches, `NATS_SERVER_BIN` and `CI`. Credentials, agent and
session sockets, proxies, tmux and git context, and every `HARNX_*` variable
are dropped. On Linux the test also runs under bubblewrap with its own
network namespace (loopback only), PID namespace and `/tmp`, and your real
harnx directories are covered by empty mounts, so nothing a test starts
outlives it and no test can reach your broker or another test's. The
top-level `/tmp` entry that holds the checkout, the target directory or
`HOME` is shared with the host. No DNS server is reachable inside, so a name
resolves only through `/etc/hosts` and NSS modules: RFC 6761 `*.localhost`
names need `myhostname` in `/etc/nsswitch.conf` (`libnss-myhostname` on
Debian and Ubuntu, which CI installs). Cargo runs offline there
(`CARGO_NET_OFFLINE`), so a test that runs `cargo metadata`, as xtask's
`affected` tests do, needs every target platform's crates in the registry,
not just the host's that a build downloads; run `cargo fetch` first, as CI
does for them. On macOS the test
runs in its own process group, which is killed when the test ends, along with
any process whose command line names the test's private home, such as its
broker. A process that moved to its own group without naming the home, such
as harnx's local worker or a `ChildProcessManager` child, outlives the test.
macOS gets no masks, network namespace or private `/tmp`, and `HOME` is real
there too, so code that builds harnx paths from `HOME` instead of the
variables reaches your real directories.

nextest reports `LEAK` when a test's output pipes stay open after the runner
exits. Under bubblewrap the kernel kills everything in the sandbox, so what
holds them is the sandbox's own init process while its namespaces are torn
down, which can take over a second on a loaded machine. `leak-timeout` in
`.config/nextest.toml` allows for that. In light mode, on macOS and on Windows,
which has no sandbox, a `LEAK` means a process outlived the test.

The macOS sandbox is also Linux's light mode, `HARNX_TEST_SANDBOX=light`: a
private home, the filtered environment and a process group, without
bubblewrap. harnx's own sandbox (`harnx-sandbox-exec`, which runs the bash
tool's commands) marks what it runs with `HARNX_IN_SANDBOX=1`, and nothing
can create namespaces in there, so the runner uses light mode there by itself.
That is how an agent runs the suite from its bash tool; the tests of what only
bubblewrap gives skip there.

Claude Code's Bash sandbox gets light mode as well. It sets
`SANDBOX_RUNTIME=1` and blocks user namespaces unless
`sandbox.allowNestedUserNamespaces` is on in `~/.claude/settings.json`; when
that variable is set and bubblewrap can't start, the runner falls back to
light mode instead of failing. Claude Code doesn't document the variable, so
if it disappears, set `HARNX_TEST_SANDBOX=light` yourself. The sandbox also
makes `/tmp` read-only apart from its own `$TMPDIR`, so light mode puts the
private home under `$TMPDIR` when it can't write to `/tmp`. Its seccomp filter
refuses to create Unix sockets unless `sandbox.network.allowAllUnixSockets` is
on, so tests that need one (tmux and interrupt e2e, the llama-server mock)
skip there; gate a new one on `harnx_core::unix_sockets_blocked()`. Both
settings weaken Claude Code's sandbox, so turning them on is the user's call,
not an agent's.

Linux needs bubblewrap 0.5.0 or later (`sudo apt install bubblewrap`), and
bubblewrap needs unprivileged user namespaces. Ubuntu 24.04 restricts them
through AppArmor by default. An AppArmor profile that allows `userns` for
`/usr/bin/bwrap` lifts that for bubblewrap alone;
`sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` lifts it for
every program on the host. Either is the machine owner's decision, so an agent
asks rather than changing it. Ubuntu 26.04 ships such a profile,
`bwrap-userns-restrict`, enabled. It lets the sandbox start but takes every
capability away from what runs in it, so nothing in the sandbox can start a
sandbox of its own, as the runner's tests in `nextest_sandbox.rs` do, whatever
the sysctl says. CI lifts both on its throwaway runners:
`scripts/ci-install-bubblewrap` sets the sysctl and unloads that profile.
Containers block the namespaces too; set `HARNX_TEST_SANDBOX=light`
there, or `off` to run unsandboxed. Without bubblewrap, every test fails with an
install hint. Where an AppArmor restriction, a sysctl or a seccomp filter
blocks the namespaces, every test fails with a message pointing here, except
inside Claude Code's sandbox, described above.
This sandbox is unrelated to the bash tool's `--no-sandbox` (see [Bridged tool
servers in tests](testing.md#bridged-tool-servers-in-tests)).

Starting bubblewrap takes much longer than most unit tests, and the kernel does
the work under locks that all sandboxes share, so on a loaded machine tests
queue for it and nextest counts the wait in their duration. If trivial tests
take seconds, compare a run with `HARNX_TEST_SANDBOX=off` before looking for the
cause in the tests. Where namespaces may be blocked, the runner tries bubblewrap
before running a test in it; the first success leaves an empty
`harnx-test-sandbox-<run id>` file in `$TMPDIR`, and the run's later tests skip
the try.

`HARNX_TEST_SANDBOX=off` runs tests unsandboxed, which is the first thing to
try when a test fails only under the sandbox. The test then gets your real
environment, harnx directories and broker. On Linux, a test that needs the
outside network fails by design. A test killed by a signal shows as exit code
128+N (139 for SIGSEGV, 134 for SIGABRT) rather than as the signal. A test
that needs an ambient variable should set it itself; extend the allowlist in
the script only for variables every test legitimately needs, with a comment
saying why. `test_sandbox_canary::tests_run_inside_the_sandbox` in
`harnx-core` fails if tests stop running inside the sandbox; in light mode it
checks the private home and the environment only.
