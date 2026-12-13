#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Actual CLI/YAML/built-in routes, offline fixtures; Rust supplies built binaries."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import selectors
import shutil
import ssl
import subprocess
import tempfile
import time
import unittest

import test_harnx_review_client as contract_fixtures
from test_harnx_review_client import SCRIPTS, SHA, TOKEN, fake_gh, server

PACKAGE = SCRIPTS.parent
BINARY = os.environ.get("HARNX_REVIEW_BASH_TOOLS_BIN", str(PACKAGE.parents[1] / "target/debug/harnx-bash-tools"))
SANDBOX = str(Path(BINARY).parent / "harnx-sandbox-exec")
ENV_NAMES = ["HARNX_PACKAGE_DIR", "HARNX_REVIEW_BASE_URL", "HARNX_REVIEW_TOKEN_FILE",
             "HARNX_WAIT_PR_POLL_SECONDS", "HARNX_WAIT_PR_SETTLE_SECONDS", "HARNX_WAIT_PR_STALL_SECONDS"]


class MCP:
    def __init__(self, command, env):
        self.child = subprocess.Popen(command, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      stderr=subprocess.DEVNULL, bufsize=0)
        self.buffer = bytearray()
        self.send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "review-fixture", "version": "1"}}})
        self.read(1)
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def send(self, message):
        self.child.stdin.write(json.dumps(message).encode() + b"\n")
        self.child.stdin.flush()

    def read(self, expected):
        deadline = time.monotonic() + 25
        with selectors.DefaultSelector() as selector:
            selector.register(self.child.stdout, selectors.EVENT_READ)
            while time.monotonic() < deadline:
                while b"\n" in self.buffer:
                    line, _, self.buffer = self.buffer.partition(b"\n")
                    value = json.loads(line)
                    if value.get("id") == expected:
                        if "error" in value:
                            raise AssertionError(value)
                        return value["result"]
                if not selector.select(max(0.001, deadline - time.monotonic())):
                    break
                raw = os.read(self.child.stdout.fileno(), 8192)
                if not raw:
                    raise AssertionError("MCP server exited before response")
                self.buffer.extend(raw)
        raise AssertionError("MCP response deadline exceeded")

    def call(self, name, arguments):
        self.send({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": name, "arguments": arguments}})
        result = self.read(2)
        text = result["content"][0]["text"]
        if TOKEN in text:
            raise AssertionError("Credential leaked into final captured tool response")
        return text

    def close(self):
        self.child.terminate()
        try:
            self.child.wait(5)
        except subprocess.TimeoutExpired:
            self.child.kill()
            self.child.wait()
        self.child.stdin.close()
        self.child.stdout.close()


SYSTEM_EXEC = ("/usr/bin", "/bin", "/usr/local/bin", "/lib", "/lib64", "/usr/lib", "/usr/local/lib", "/dev", "/proc")


def python_prefixes(path, private_root):
    """Extra exec grants for the PATH python3 when it lives outside SYSTEM_EXEC.

    Distro Pythons need nothing more, but macOS CI runs Homebrew's
    /opt/homebrew/bin/python3, whose framework and dylibs live under
    /opt/homebrew. Seatbelt denies exec outside granted paths, so grant the
    PATH entry's install prefix (bin/..) and the resolved binary's prefix.
    Skip any prefix that is /, contains fixture secrets, or is a parent of a
    system grant (Intel Homebrew's /usr/local): that grant would be far broader
    than Python, so only the resolved keg is granted there.
    """
    found = shutil.which("python3", path=path)
    if not found:
        return []
    real = Path(found).resolve()
    if any(real.is_relative_to(granted) for granted in SYSTEM_EXEC):
        return []
    private = private_root.resolve()
    prefixes = []
    for candidate in (Path(found).parent.parent.resolve(), real.parent.parent):
        if (candidate == Path("/") or private.is_relative_to(candidate)
                or any(Path(granted).is_relative_to(candidate) for granted in SYSTEM_EXEC)
                or any(candidate.is_relative_to(prefix) for prefix in prefixes)):
            continue
        prefixes.append(candidate)
    return prefixes


class Routes(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.work = self.root / "workspace"
        self.work.mkdir()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.secret_dir = self.root / "run/secrets/harnx-review"
        self.secret_dir.mkdir(parents=True)
        self.token = self.secret_dir / "token"
        self.token.write_text(TOKEN)
        fake_gh(self.bin, "exit 91\n")

    def tearDown(self):
        self.temporary.cleanup()

    @contextmanager
    def route(self, fixture, sandbox=False, grant=True, passthrough=False, prefix=None, tls_env=None):
        env = {k: v for k, v in os.environ.items() if not k.startswith("HARNX_REVIEW_")
               and k not in ("GH_TOKEN", "GITHUB_TOKEN", "HARNX_BASH_ENV_PASSTHROUGH")}
        env.update(HARNX_BASH_ENV_FILE=str(self.root / "empty.env.bash"),
                   HARNX_PACKAGE_DIR=str(PACKAGE), HARNX_REVIEW_BASE_URL=fixture.url,
                   HARNX_REVIEW_TOKEN_FILE=str(self.token), HARNX_WAIT_PR_POLL_SECONDS="0.01",
                   HARNX_WAIT_PR_STALL_SECONDS="999", HARNX_WAIT_PR_SETTLE_SECONDS="0",
                   TMPDIR=str(self.work), PATH=str(self.bin) + os.pathsep + os.environ["PATH"])
        env.update(tls_env or {})
        command = [BINARY, "--mcp-stdio", "--allow-rwx", str(self.work), "--allow-exec", str(self.bin)]
        # Avoid /tmp grants: otherwise fixture credentials there would be ambiently readable.
        for path in SYSTEM_EXEC + tuple(map(str, python_prefixes(env["PATH"], self.root))):
            command += ["--allow-exec", path]
        command += ["--allow-read", "/etc"]
        if grant:
            command += ["--allow-read", str(self.secret_dir)]
        if not sandbox:
            command += ["--no-sandbox"]
        # Only the explicit built-in executable recipe opts into review config.
        # Authenticated YAML templates inherit their own env_passthrough names.
        for name in (ENV_NAMES + list(tls_env or {})) if passthrough else []:
            command += ["--env", name]
        if prefix:
            command = prefix + command
        client = MCP(command, env)
        try:
            yield client
        finally:
            client.close()

    def args(self):
        return {"repo": "owner/repo", "branch": "feature/name", "expected_sha": SHA,
                "max_wait_seconds": 5, "timeout_secs": 10}

    def test_actual_yaml_no_sandbox_env_and_final_captured_64k(self):
        with server() as fixture:
            fixture.response["comments"] = ["x" * 64000 + "END_OF_FEEDBACK"]
            with self.route(fixture) as client:
                text = client.call("wait_for_pr_stable", self.args())
                self.assertIn("exit_code: 0", text)
                self.assertIn("reason=review_submitted", text)
                self.assertIn("END_OF_FEEDBACK", text)
                self.assertNotIn("truncated", text)
                self.assertIn("x" * 64000, text)
                self.assertNotIn("<!-- start stdout -->", text, "JSONL progress is not captured result")
                smaller = client.call("wait_for_pr_stable", dict(self.args(), max_output_bytes=1024))
                self.assertIn("truncated", smaller)
                repeated = client.call("wait_for_pr_stable", self.args())
                self.assertIn("END_OF_FEEDBACK", repeated, "Read must not consume despite smaller caller cap")

    def test_actual_yaml_no_sandbox_with_independent_mtls_secret_files(self):
        tls_fixture = contract_fixtures.MutualTLS
        tls_fixture.setUpClass()
        try:
            for name in ("client.pem", "client.key", "ca.pem"):
                shutil.copyfile(tls_fixture.root / name, self.secret_dir / name)
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(tls_fixture.root / "server.pem", tls_fixture.root / "server.key")
            context.load_verify_locations(self.secret_dir / "ca.pem")
            context.verify_mode = ssl.CERT_REQUIRED
            contract_fixtures.limit_client_sigalgs(context)
            tls_env = {"HARNX_REVIEW_CLIENT_CERT": str(self.secret_dir / "client.pem"),
                       "HARNX_REVIEW_CLIENT_KEY": str(self.secret_dir / "client.key"),
                       "HARNX_REVIEW_CA_CERT": str(self.secret_dir / "ca.pem")}
            with server(context) as fixture, self.route(fixture, tls_env=tls_env) as client:
                text = client.call("wait_for_pr_stable", self.args())
                self.assertIn("exit_code: 0", text)
                self.assertIn("reason=review_submitted", text)
                self.assertEqual(fixture.calls[0][2]["Authorization"], "Bearer " + TOKEN)
                self.assertNotIn("Cookie", fixture.calls[0][2])
        finally:
            tls_fixture.tearDownClass()

    def test_actual_yaml_machine_wrappers(self):
        with server() as fixture, self.route(fixture) as client:
            text = client.call("review_url", {"repo": "owner/repo", "head": "feature/name", "base": "stack/parent"})
            self.assertIn('"head_sha":"' + SHA + '"', text)
            target = {"repo_id": 42, "head_sha": SHA}
            self.assertIn('"ready":true', client.call("review_comments", target))
            fixture.response = {"ok": True}
            thread = dict(target, comment_id="comment", generation="gen", version=1)
            self.assertIn('"ok":true', client.call("review_reply", dict(thread, body="reply $(false)\nquoted")))
            self.assertEqual(json.loads(fixture.calls[-1][3])["body"], "reply $(false)\nquoted")
            self.assertIn('"ok":true', client.call("review_resolve", dict(thread, completed=False)))
            self.assertFalse(json.loads(fixture.calls[-1][3])["completed"])

    def assert_ordinary_commands_have_no_ambient_tokens(self, client):
        script = "#!/usr/bin/env python3\nimport os,json\nprint(json.dumps({k:os.environ.get(k) for k in ['GH_TOKEN','GITHUB_TOKEN','HARNX_REVIEW_TOKEN']}))"
        for tool in ("exec", "spawn"):
            arguments = {"command": script, "working_dir": str(self.work), "diff": "none"}
            if tool == "spawn":
                arguments["wait"] = {"seconds": 10}
            text = client.call(tool, arguments)
            self.assertIn("exit_code: 0", text)
            for name in ("GH_TOKEN", "GITHUB_TOKEN", "HARNX_REVIEW_TOKEN"):
                self.assertIn('"' + name + '": null', text)
            self.assertNotIn("fixture-github-secret", text)

    def test_no_sandbox_scoped_raw_token_auth_does_not_enroll_ordinary_commands(self):
        secrets = {"GH_TOKEN": "fixture-github-secret", "GITHUB_TOKEN": "fixture-github-secret", "HARNX_REVIEW_TOKEN": TOKEN}
        with server() as fixture, self.route(fixture, tls_env=secrets) as client:
            self.assert_ordinary_commands_have_no_ambient_tokens(client)
            text = client.call("review_comments", {"repo_id": 42, "head_sha": SHA})
            self.assertIn('"ready":true', text)
            self.assertEqual(fixture.calls[-1][2]["Authorization"], "Bearer " + TOKEN)
            self.assert_ordinary_commands_have_no_ambient_tokens(client)

    def assert_scoped_waiter_github_and_machine_auth(self, sandbox):
        # SHA inference must use authenticated gh, not an ambient shell grant.
        fake_gh(self.bin, '[[ "$GH_TOKEN" == fixture-gh-secret && "$GITHUB_TOKEN" == fixture-github-secret ]] || exit 92\n'
                + '[[ "$1" == api && "$2" == repos/owner/repo/commits/feature%2Fname ]] || exit 93\n'
                + f"printf '%s\\n' {SHA}\n")
        secrets = {"GH_TOKEN": "fixture-gh-secret", "GITHUB_TOKEN": "fixture-github-secret", "HARNX_REVIEW_TOKEN": TOKEN}
        with server() as fixture, self.route(fixture, sandbox=sandbox, tls_env=secrets) as client:
            self.assert_ordinary_commands_have_no_ambient_tokens(client)
            args = self.args()
            del args["expected_sha"]
            text = client.call("wait_for_pr_stable", args)
            self.assertIn("reason=review_submitted", text)
            self.assertEqual(fixture.calls[-1][2]["Authorization"], "Bearer " + TOKEN)
            self.assert_ordinary_commands_have_no_ambient_tokens(client)

    def test_no_sandbox_waiter_scoped_github_and_machine_auth(self):
        self.assert_scoped_waiter_github_and_machine_auth(sandbox=False)

    def test_sandbox_waiter_scoped_github_and_machine_auth(self):
        self.sandbox_available()
        self.assert_scoped_waiter_github_and_machine_auth(sandbox=True)

    def test_builtin_exec_installed_representative_route(self):
        installed = self.root / "opt/harnx-review-client"
        installed.mkdir(parents=True)
        for name in ("harnx-review-client.py", "wait-for-pr-stable.sh", "wait-review-channel.sh"):
            shutil.copyfile(SCRIPTS / name, installed / name)
            (installed / name).chmod(0o755)
        with server() as fixture, self.route(fixture, passthrough=True) as client:
            command = (f"{installed}/wait-for-pr-stable.sh --max-wait-seconds 5 "
                       f"--repo owner/repo --branch feature/name --expected-sha {SHA} "
                       f"--review-base-url {fixture.url}")
            text = client.call("exec", {"command": command, "working_dir": str(self.work), "timeout_secs": 10,
                                        "on_overflow": "head_tail", "diff": "none"})
            self.assertIn("exit_code: 0", text)
            self.assertIn("source=harnx-review", text)
            self.assertIn("<!-- start stdout -->", text, "Built-in exec is plain, not JSONL progress")

    def sandbox_available(self):
        # Grant the workspace as route() does: on Linux the sandbox root holds
        # only granted paths, so an ungranted --working-dir doesn't exist there.
        command = [SANDBOX, "--write", str(self.work), "--env", "PATH=/usr/bin:/bin"]
        for path in ("/usr/bin", "/bin", "/lib", "/lib64", "/usr/lib", "/dev", "/proc"):
            command += ["--exec", path]
        command += ["--working-dir", str(self.work), "--", "bash", "-c", 'pwd -P; [[ -w . ]]']
        output = subprocess.run(command, capture_output=True, timeout=10)
        text = output.stderr.decode(errors="replace")
        if output.returncode:
            # Skip only when the helper can't create the sandbox at all, as inside
            # another sandbox that forbids namespaces; any later failure is a bug.
            unavailable = text.startswith("sandbox-exec: failed to spawn process:") and (
                "Permission denied" in text or "Operation not permitted" in text)
            if unavailable:
                self.skipTest("Sandbox capability unavailable: " + text.strip())
            self.fail("Sandbox probe failed unexpectedly: " + text)
        self.assertEqual(output.stdout.decode().strip(), str(self.work.resolve()),
                         "Sandboxed command must start in the granted workspace: " + text)

    def test_actual_yaml_sandbox_env_and_secret_read_permissions(self):
        self.sandbox_available()
        with server() as fixture:
            with self.route(fixture, sandbox=True, passthrough=False) as client:
                text = client.call("wait_for_pr_stable", self.args())
                self.assertIn("exit_code: 0", text)
                self.assertIn("review_submitted", text)
            fixture.calls.clear()
            with self.route(fixture, sandbox=True, grant=False, passthrough=False) as client:
                text = client.call("review_comments", {"repo_id": 42, "head_sha": SHA})
                self.assertIn("invalid_configuration", text)
                self.assertEqual(fixture.calls, [], "Unreadable bearer must never reach network")

    @unittest.skipUnless(os.name == "posix" and shutil.which("bwrap"), "Linux bubblewrap mount fixture")
    def test_builtin_exec_exact_cloud_mount_paths(self):
        # New production paths are deployment choices, not claims about current images.
        probe = subprocess.run(["bwrap", "--unshare-user", "--ro-bind", "/", "/", "--", "true"],
                               capture_output=True, timeout=10)
        if probe.returncode:
            text = probe.stderr.decode(errors="replace")
            if "Permission denied" in text or "Operation not permitted" in text:
                self.skipTest("Mount namespace capability unavailable: " + text.strip())
            self.fail("Mount fixture probe failed: " + text)
        installed = self.root / "installed"
        installed.mkdir()
        for name in ("harnx-review-client.py", "wait-for-pr-stable.sh", "wait-review-channel.sh"):
            shutil.copyfile(SCRIPTS / name, installed / name)
            (installed / name).chmod(0o755)
        self.token.chmod(0o400)
        # Only command scratch/TMPDIR is writable; scripts and credentials stay read-only.
        # Keep other /tmp paths visible for fixture inputs, without granting writes to them.
        prefix = ["bwrap", "--unshare-user", "--ro-bind", "/", "/", "--dev-bind", "/dev", "/dev", "--proc", "/proc",
                  "--bind", str(self.work), str(self.work),
                  "--tmpfs", "/opt", "--dir", "/opt/harnx-review-client", "--ro-bind", str(installed), "/opt/harnx-review-client",
                  "--tmpfs", "/run", "--dir", "/run/secrets", "--dir", "/run/secrets/harnx-review",
                  "--ro-bind", str(self.secret_dir), "/run/secrets/harnx-review", "--"]
        with server() as fixture, self.route(fixture, prefix=prefix, passthrough=True) as client:
            mount_check = client.call("exec", {
                "command": "#!/usr/bin/env python3\n"
                           "import os, pathlib, stat, tempfile\n"
                           "work = pathlib.Path.cwd()\n"
                           "assert pathlib.Path(tempfile.gettempdir()) == work\n"
                           "with tempfile.TemporaryFile(dir=work) as scratch:\n"
                           "    scratch.write(b'writable scratch')\n"
                           "    scratch.flush()\n"
                           "for path in ['/opt/harnx-review-client', '/run/secrets/harnx-review']:\n"
                           "    assert os.statvfs(path).f_flag & os.ST_RDONLY, path\n"
                           "assert stat.S_IMODE(os.stat('/run/secrets/harnx-review/token').st_mode) == 0o400\n"
                           "print('cloud mount permissions verified')\n",
                "working_dir": str(self.work), "timeout_secs": 10, "diff": "none"})
            self.assertIn("exit_code: 0", mount_check)
            self.assertIn("cloud mount permissions verified", mount_check)
            command = ("HARNX_REVIEW_TOKEN_FILE=/run/secrets/harnx-review/token "
                       "/opt/harnx-review-client/wait-for-pr-stable.sh --max-wait-seconds 5 "
                       f"--repo owner/repo --branch feature/name --expected-sha {SHA} --review-base-url {fixture.url}")
            text = client.call("exec", {"command": command, "working_dir": str(self.work), "timeout_secs": 10, "diff": "none"})
            self.assertIn("exit_code: 0", text)
            self.assertIn("reason=review_submitted", text)
            self.assertEqual(fixture.calls[-1][2]["Authorization"], "Bearer " + TOKEN)


if __name__ == "__main__":
    unittest.main()
