#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Offline HTTP/TLS and executable contracts; invoked from nextest as well."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import unittest

SCRIPTS = Path(__file__).resolve().parent
CLIENT = SCRIPTS / "harnx-review-client.py"
WAITER = SCRIPTS / "wait-for-pr-stable.sh"
SHA = "a" * 40
NEXT = "b" * 40
TOKEN = "fixture-machine-secret-not-in-argv"


def submitted(ready=True):
    return {"repo": {"id": 42, "name": {"owner": "owner", "name": "renamed"}},
            "head_sha": SHA, "review_exists": True, "ready": ready, "reviewers": [],
            "comments": [], "url": "http://localhost/review/owner/renamed/compare/" + SHA,
            "generation": "generation"}


class Server(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, tls=None):
        super().__init__(("127.0.0.1", 0), Handler)
        self.calls = []
        self.response = submitted()
        self.status = 200
        self.statuses = []
        self.raw = None
        self.raws = []
        self.hold = False
        # Hold every request after this many calls.
        self.hold_from = None
        self.received = threading.Event()
        self.release = threading.Event()
        self.disconnected = threading.Event()
        if tls:
            self.socket = tls.wrap_socket(self.socket, server_side=True)
        self.url = f"{'https' if tls else 'http'}://127.0.0.1:{self.server_port}/review/"
        self.thread = threading.Thread(target=self.serve_forever, daemon=True)
        self.thread.start()

    def close(self):
        self.release.set()
        self.shutdown()
        self.server_close()
        self.thread.join()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_GET(self):
        self.respond()

    def do_POST(self):
        self.respond()

    def do_PUT(self):
        self.respond()

    def respond(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.server.calls.append((self.command, self.path, dict(self.headers), body))
        self.server.received.set()
        if self.server.hold or (self.server.hold_from is not None and len(self.server.calls) > self.server.hold_from):
            # Wait for peer EOF, rather than sleeping and calling it a timeout test.
            self.connection.settimeout(8)
            try:
                self.server.disconnected.set() if self.connection.recv(1) == b"" else None
            except (OSError, TimeoutError):
                pass
            return
        response = self.server.response
        status = self.server.statuses.pop(0) if self.server.statuses else self.server.status
        if self.path == "/review/api/machine/url" and status == 200 and self.server.raw is None:
            response = dict(response)
            response["url"] = self.server.url + "owner/renamed/compare/" + SHA
        raw = self.server.raws.pop(0) if self.server.raws else self.server.raw
        raw = raw if raw is not None else json.dumps(response).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        if 300 <= status < 400:
            self.send_header("Location", self.server.url + "auth/login")
        self.end_headers()
        try:
            self.wfile.write(raw)
        except (BrokenPipeError, ConnectionResetError):
            pass


@contextmanager
def server(tls=None):
    fixture = Server(tls)
    try:
        yield fixture
    finally:
        fixture.close()


def invoke(fixture, *args, env=None, body=None):
    child_env = dict(os.environ, HARNX_REVIEW_BASE_URL=fixture.url, HARNX_REVIEW_TOKEN=TOKEN,
                     PYTHONDONTWRITEBYTECODE="1")
    for key in ("HARNX_REVIEW_CLIENT_CERT", "HARNX_REVIEW_CLIENT_KEY", "HARNX_REVIEW_CA_CERT"):
        child_env.pop(key, None)
    for key, value in (env or {}).items():
        # None unsets an inherited variable.
        if value is None:
            child_env.pop(key, None)
        else:
            child_env[key] = value
    return subprocess.run([sys.executable, str(CLIENT), *args], env=child_env,
                          input=body, capture_output=True, timeout=15)


def load_client_module():
    import importlib.util
    spec = importlib.util.spec_from_file_location("review_client", CLIENT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


PREPARING = json.dumps({"error": "preparing", "message": "cloning repository; retry shortly",
                        "retry_after_seconds": 1}).encode()


def preparing(fixture, count):
    fixture.statuses = [503] * count
    fixture.raws = [PREPARING] * count


def url_in_process(fixture, wait_seconds):
    """Runs the `url` operation in this process with a short preparing deadline."""
    from unittest.mock import patch
    module = load_client_module()
    module.PREPARING_WAIT_SECONDS = wait_seconds
    args = module.parser().parse_args(["--base-url", fixture.url, "url", "--repo", "owner/repo", "--head", "feature/name"])
    with patch.dict(os.environ, HARNX_REVIEW_TOKEN=TOKEN):
        try:
            return module.operation(args)
        except module.ClientError as error:
            return error.result


def comments(fixture, *args, **kwargs):
    return invoke(fixture, *args, "comments", "--repo-id", "42", "--head-sha", SHA, **kwargs)


def fake_gh(directory, content):
    path = directory / "gh"
    path.write_text("#!/usr/bin/env bash\nset -eu\n" + content)
    path.chmod(0o755)


def waiter(fixture, directory, *args, env=None):
    child_env = dict(os.environ, HARNX_REVIEW_BASE_URL=fixture.url, HARNX_REVIEW_TOKEN=TOKEN,
                     REPO="owner/repo", BRANCH="feature/name", EXPECTED_SHA=SHA,
                     HARNX_WAIT_PR_POLL_SECONDS="0", HARNX_WAIT_PR_SETTLE_SECONDS="0",
                     HARNX_WAIT_PR_STALL_SECONDS="999", PATH=str(directory) + os.pathsep + os.environ["PATH"])
    child_env.update(env or {})
    return subprocess.run(["bash", str(WAITER), *args], env=child_env, capture_output=True, timeout=15)


class ClientContracts(unittest.TestCase):
    def result(self, output, success=True):
        self.assertEqual(output.returncode == 0, success, output.stdout + output.stderr)
        self.assertNotIn(TOKEN.encode(), output.stdout + output.stderr)
        return json.loads(output.stdout)

    def test_url_canonical_identity_and_slash_labels(self):
        with server() as fixture:
            result = self.result(invoke(fixture, "url", "--repo", "owner/old", "--head", "feature/name", "--base", "stack/parent"))
            self.assertEqual(result["repo"]["name"]["name"], "renamed")
            self.assertEqual(result["head_sha"], SHA)
            method, path, headers, raw = fixture.calls[0]
            self.assertEqual((method, path), ("POST", "/review/api/machine/url"))
            self.assertEqual(json.loads(raw)["head"], "feature/name")
            self.assertEqual(json.loads(raw)["base"], "stack/parent")
            self.assertEqual(headers["Authorization"], "Bearer " + TOKEN)
            self.assertNotIn("Cookie", headers)

    def test_url_retries_preparing_then_succeeds(self):
        with server() as fixture:
            preparing(fixture, 2)
            start = time.monotonic()
            result = self.result(invoke(fixture, "url", "--repo", "owner/repo", "--head", "feature/name"))
            self.assertEqual(result["head_sha"], SHA)
            self.assertEqual(len(fixture.calls), 3)
            # Slept retry_after_seconds (1s) from the body before each retry.
            self.assertGreaterEqual(time.monotonic() - start, 2)

    def test_url_preparing_past_the_deadline_returns_review_preparing(self):
        with server() as fixture:
            preparing(fixture, 100)
            start = time.monotonic()
            result = url_in_process(fixture, 2.5)
            self.assertLess(time.monotonic() - start, 3)
            self.assertEqual(result["error"], "review_preparing")
            self.assertEqual(result["retry_after_seconds"], 1)
            # Attempts at about 0s, 1s and 2s; no sleep may run past the deadline.
            self.assertEqual(len(fixture.calls), 3)

    def test_url_preparing_then_stalled_attempt_returns_review_preparing_within_deadline(self):
        with server() as fixture:
            preparing(fixture, 1)
            fixture.hold_from = 1
            start = time.monotonic()
            result = url_in_process(fixture, 3)
            self.assertLess(time.monotonic() - start, 4.5)
            self.assertEqual(result["error"], "review_preparing", result)
            self.assertEqual(len(fixture.calls), 2)
            self.assertTrue(fixture.disconnected.wait(2), "Client must close the held attempt")

    def test_reply_resolve_and_comments_do_not_retry_preparing(self):
        with server() as fixture:
            flags = ("--repo-id", "42", "--head-sha", SHA, "--comment-id", "id", "--generation", "gen", "--version", "7")
            for output in (lambda: invoke(fixture, "reply", *flags, body=b"reply"),
                           lambda: invoke(fixture, "resolve", *flags),
                           lambda: comments(fixture)):
                preparing(fixture, 1)
                calls = len(fixture.calls)
                result = self.result(output(), False)
                self.assertEqual(result["error"], "review_preparing")
                self.assertEqual(len(fixture.calls), calls + 1)

    def test_missing_review_200_and_repeated_reads(self):
        with server() as fixture:
            fixture.response.update(review_exists=False, ready=False, generation=None)
            first = self.result(comments(fixture))
            self.assertEqual(first, self.result(comments(fixture)))
            self.assertFalse(first["ready"])
            self.assertEqual(fixture.calls[0][1], "/review/api/machine/reviews/42/" + SHA)

    def test_mutations_version_and_stdin(self):
        with server() as fixture:
            fixture.response = {"ok": True}
            flags = ("--repo-id", "42", "--head-sha", SHA, "--comment-id", "id/with slash", "--generation", "gen", "--version", "7")
            self.result(invoke(fixture, "reply", *flags, body=b"bot reply\n"))
            self.result(invoke(fixture, "resolve", *flags, "--completed", "false"))
            self.assertEqual(fixture.calls[0][1].split("/comments/")[1], "id%2Fwith%20slash/replies")
            self.assertEqual(json.loads(fixture.calls[0][3]), {"generation": "gen", "version": 7, "body": "bot reply\n"})
            self.assertEqual(json.loads(fixture.calls[1][3])["completed"], False)

    def test_http_errors_redirects_and_non_json_are_explicit(self):
        with server() as fixture:
            for status, raw, expected in [(302, b"login", "review_auth_redirect"), (401, b'{"error":"denied"}', "review_http_error"),
                                           (200, b"<html>login</html>", "invalid_response"), (200, b"[]", "invalid_response"),
                                           (409, b'{"error":"review_conflict"}', "review_conflict")]:
                fixture.status, fixture.raw = status, raw
                self.assertEqual(self.result(comments(fixture), False)["error"], expected)
            self.assertEqual(len(fixture.calls), 5, "No auth redirects followed")

    def test_identity_mismatch_and_non_boolean_ready_fail(self):
        with server() as fixture:
            for key, value in [("head_sha", NEXT), ("repo", {"id": 43}), ("ready", "false")]:
                fixture.response = submitted()
                fixture.response[key] = value
                self.assertEqual(self.result(comments(fixture), False)["error"], "invalid_response")

    def test_caps_wire_and_rendered_json(self):
        with server() as fixture:
            fixture.raw = b"x" * 65537
            self.assertEqual(self.result(comments(fixture), False)["error"], "review_output_too_large")
            fixture.raw = None
            fixture.response["comments"] = ["\u2603" * 15000]
            self.assertEqual(self.result(comments(fixture), False)["error"], "review_output_too_large")
            fixture.response = submitted()
            fixture.response["comments"] = ["x" * 64000]
            result = self.result(comments(fixture))
            self.assertEqual(len(result["comments"][0]), 64000)

    def test_reflected_secret_is_never_logged(self):
        with server() as fixture:
            fixture.response["comments"] = [TOKEN]
            self.assertEqual(self.result(comments(fixture), False)["error"], "invalid_response")

    def test_actual_held_request_deadline_closes_connection(self):
        with server() as fixture:
            fixture.hold = True
            start = time.monotonic()
            result = self.result(comments(fixture, "--request-timeout-seconds", "0.3"), False)
            self.assertTrue(fixture.received.is_set())
            self.assertTrue(fixture.disconnected.wait(2), "Client must close held connection")
            self.assertLess(time.monotonic() - start, 2)
            self.assertEqual(result["error"], "review_transport_error")

    def test_token_file_and_invalid_tls_pair(self):
        with server() as fixture, tempfile.TemporaryDirectory() as root:
            token = Path(root) / "token"
            token.write_text(TOKEN + "\n")
            env = dict(os.environ, HARNX_REVIEW_BASE_URL=fixture.url, HARNX_REVIEW_TOKEN_FILE=str(token))
            env.pop("HARNX_REVIEW_TOKEN", None)
            out = subprocess.run([sys.executable, str(CLIENT), "comments", "--repo-id", "42", "--head-sha", SHA], env=env, capture_output=True, timeout=10)
            self.result(out)
            result = self.result(comments(fixture, env={"HARNX_REVIEW_CLIENT_CERT": str(token)}), False)
            self.assertEqual(result["error"], "invalid_configuration")

    def test_bearer_header_uses_stdin_not_argv(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            curl = root / "curl"
            curl.write_text("#!/usr/bin/env python3\nimport json,sys,os\nfrom pathlib import Path\nPath(os.environ['CAPTURE']).write_text(json.dumps({'argv':sys.argv,'stdin':sys.stdin.read(),'token_env':'HARNX_REVIEW_TOKEN' in os.environ}))\nprint('{}\\n200',end='')\n")
            curl.chmod(0o755)
            with server() as fixture:
                invoke(fixture, "comments", "--repo-id", "42", "--head-sha", SHA,
                       env={"PATH": str(root) + os.pathsep + os.environ["PATH"], "CAPTURE": str(root / "capture")})
            captured = json.loads((root / "capture").read_text())
            self.assertNotIn(TOKEN, str(captured["argv"]))
            self.assertEqual(captured["stdin"], "Authorization: Bearer " + TOKEN + "\n")
            self.assertFalse(captured["token_env"])
            self.assertEqual(captured["argv"][1], "--disable")
            self.assertNotIn("--location", captured["argv"])

    def fake_curl_run(self, root, script, env):
        curl = root / "curl"
        curl.write_text("#!/usr/bin/env python3\nimport json,sys,os\nfrom pathlib import Path\n" + script)
        curl.chmod(0o755)
        child_env = {"PATH": str(root) + os.pathsep + os.environ["PATH"], "CAPTURE": str(root / "capture"), **env}
        with server() as fixture:
            return comments(fixture, env=child_env)

    def test_transport_error_reports_curl_exit_without_stderr(self):
        secret = "curl-stderr-secret-7f3a"
        with tempfile.TemporaryDirectory() as directory:
            output = self.fake_curl_run(Path(directory), f"sys.stderr.write({secret!r} + '\\n')\nsys.exit(58)\n", {})
        result = self.result(output, False)
        self.assertEqual(result["error"], "review_transport_error")
        self.assertIn("curl exit 58", result["message"])
        self.assertNotIn(secret.encode(), output.stdout + output.stderr)

    def test_transport_error_reports_only_tls_library_reason(self):
        secret = "curl-stderr-secret-7f3a"
        cases = (
            # LibreSSL (macOS /usr/bin/curl) and OpenSSL 3 reason formats.
            ("curl: (35) LibreSSL/3.3.6: error:1404B41A:SSL routines:ST_CONNECT:tlsv1 alert decode error", 35,
             "curl exit 35: tlsv1 alert decode error"),
            ("curl: (35) OpenSSL/3.0.13: error:0A000410:SSL routines::sslv3 alert handshake failure", 35,
             "curl exit 35: sslv3 alert handshake failure"),
            ("curl: (60) SSL certificate problem: unable to get local issuer certificate", 60,
             "curl exit 60: unable to get local issuer certificate"),
            # Anything outside the fixed lowercase vocabulary is dropped whole.
            (f"curl: (35) error:0A000410:SSL routines::{secret}", 35, "curl exit 35)"),
            (f"curl: (35) Authorization: Bearer {TOKEN}", 35, "curl exit 35)"),
        )
        for line, code, expected in cases:
            with self.subTest(line=line), tempfile.TemporaryDirectory() as directory:
                output = self.fake_curl_run(Path(directory), f"sys.stderr.write({line!r} + '\\n')\nsys.exit({code})\n", {})
                result = self.result(output, False)
                self.assertEqual(result["error"], "review_transport_error")
                self.assertIn(expected, result["message"])
                self.assertNotIn(secret.encode(), output.stdout + output.stderr)
                self.assertNotIn(TOKEN.encode(), output.stdout + output.stderr)

    def test_reason_containing_bearer_is_dropped(self):
        module = load_client_module()
        token = "decode error"
        stderr = b"error:1404B41A:SSL routines:ST_CONNECT:tlsv1 alert decode error\n"
        self.assertEqual(module.tls_reason(stderr, token), "")
        self.assertEqual(module.tls_reason(stderr, "other-token"), "tlsv1 alert decode error")


class WaiterContracts(unittest.TestCase):
    def test_waiters_avoid_here_documents(self):
        # macOS bash 3.2 writes here-strings and here-documents to temp files that
        # ignore TMPDIR, and the review sandbox denies those writes.
        for name in ("wait-review-channel.sh", "wait-for-pr-stable.sh"):
            for number, line in enumerate((SCRIPTS / name).read_text().splitlines(), 1):
                code = line.split("#", 1)[0] if line.lstrip().startswith("#") else line
                self.assertNotIn("<<", code, f"{name}:{number}")

    def test_no_pr_feedback_and_repeat_approval(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fake_gh(root, 'echo "GitHub must not be needed for explicit SHA feedback" >&2; exit 91\n')
            for _ in range(2):
                output = waiter(fixture, root)
                self.assertEqual(output.returncode, 0, output.stderr)
                self.assertIn(b"reason=review_submitted", output.stdout)
                self.assertIn(b"source=harnx-review", output.stdout)
                self.assertNotIn(b"PR_STABLE", output.stdout)
            self.assertEqual(len(fixture.calls), 4)

    def test_unsubmitted_does_not_wake_and_exact_sha_does_not_move(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            fixture.response = submitted(False)
            root = Path(directory)
            fake_gh(root, '[[ "$1 $2" == "pr list" ]] || exit 91\n')
            output = waiter(fixture, root, "--max-wait-seconds", "0.7")
            self.assertEqual(output.returncode, 2, output.stderr)
            self.assertIn(b"PR_PENDING", output.stdout)
            self.assertNotIn(b"PR_STABLE", output.stdout)
            self.assertNotIn(b"REVIEW_SUBMITTED", output.stdout)
            self.assertTrue(all(path.endswith(SHA) or path.endswith("/url") for _, path, _, _ in fixture.calls))

    def test_branch_resolved_once_with_encoded_slash(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            fixture.response = submitted(False)
            root = Path(directory)
            fake_gh(root, f'''if [[ "$1" == api ]]; then
  printf '%s\\n' "$2" >> '{root}/calls'
  printf '%s\\n' '{SHA}'
else
  [[ "$1 $2" == "pr list" ]] || exit 91
fi
''')
            output = waiter(fixture, root, "--max-wait-seconds", "0.8", env={"EXPECTED_SHA": ""})
            self.assertEqual(output.returncode, 2, output.stderr)
            self.assertEqual((root / "calls").read_text().splitlines(), ["repos/owner/repo/commits/feature%2Fname"])

    def test_direct_pr_inference_and_pinned_review_separate_from_gh_head(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            fixture.response = submitted(False)
            root = Path(directory)
            fake_gh(root, f'''case "$1 $2" in
  "api repos/owner/repo/pulls/42") printf 'owner/repo\\t42\\towner/repo\\tfeature/name\\t{SHA}\\tmain\\n' ;;
  "pr view") printf 'MERGED\\thttps://github.com/owner/repo/pull/42\\t{NEXT}\\tupdated\\tcomments\\treviews\\n' ;;
  *) exit 91 ;;
esac
''')
            output = waiter(fixture, root, env={"PR_URL": "https://github.com/owner/repo/pull/42", "REPO": "", "BRANCH": "", "EXPECTED_SHA": ""})
            self.assertEqual(output.returncode, 0, output.stderr)
            self.assertIn(("head=" + NEXT).encode(), output.stdout)
            self.assertIn(("Review target pinned: owner/repo@" + SHA).encode(), output.stdout)
            self.assertEqual(fixture.calls[1][1], "/review/api/machine/reviews/42/" + SHA)

    def test_configured_cross_repo_pr_and_branch_are_explicit(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fake_gh(root, f"printf 'owner/repo\\t42\\tfork/repo\\tfeature/name\\t{SHA}\\tmain\\n'\n")
            for env in ({"PR_URL": "https://github.com/owner/repo/pull/42"}, {"HEAD_OWNER": "fork"}):
                out = waiter(fixture, root, env=env)
                self.assertNotEqual(out.returncode, 0)
                self.assertIn(b"review_channel_cross_repo_unsupported", out.stdout)
            self.assertEqual(fixture.calls, [])

    def test_later_discovered_fork_is_rejected_without_switching_review_sha(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            fixture.response = submitted(False)
            root = Path(directory)
            fake_gh(root, f'''case "$1 $2" in
  "pr list") printf 'fork\\thttps://github.com/owner/repo/pull/42\\n' ;;
  "api repos/owner/repo/pulls/42") printf 'owner/repo\\t42\\tfork/repo\\tfeature/name\\t{NEXT}\\tmain\\n' ;;
  *) exit 91 ;;
esac
''')
            out = waiter(fixture, root)
            self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
            self.assertIn(b"review_channel_cross_repo_unsupported", out.stdout)
            self.assertNotIn(b"PR_STABLE", out.stdout)
            self.assertEqual(fixture.calls[1][1], "/review/api/machine/reviews/42/" + SHA)
            self.assertEqual(len(fixture.calls), 2)

    def test_three_failures_override_github_terminal_state(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fake_gh(root, f'''case "$1 $2" in
  "api repos/owner/repo/pulls/42") printf 'owner/repo\\t42\\towner/repo\\tfeature/name\\t{SHA}\\tmain\\n' ;;
  "pr view") printf 'CLOSED\\thttps://github.com/owner/repo/pull/42\\t{NEXT}\\tupdated\\tcomments\\treviews\\n' ;;
  *) exit 91 ;;
esac
''')
            fixture.status, fixture.raw = 401, b'{"error":"denied"}'
            out = waiter(fixture, root, env={"PR_URL": "https://github.com/owner/repo/pull/42"})
            self.assertEqual(out.returncode, 1, out.stderr)
            self.assertIn(b"reason=review_channel_unavailable", out.stdout)
            self.assertIn(b"last_github_state=CLOSED", out.stdout)
            self.assertIn(b"attempt 3/3", out.stderr)
            self.assertNotIn(b"PR_STABLE", out.stdout)
            self.assertEqual(len(fixture.calls), 3)

    def test_transient_review_failure_recovers_without_github_terminal_success(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fixture.statuses = [503]
            fake_gh(root, '[[ "$1 $2" == "pr list" ]] || exit 91\n')
            out = waiter(fixture, root)
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertIn(b"attempt 1/3", out.stderr)
            self.assertIn(b"reason=review_submitted", out.stdout)
            self.assertEqual(len(fixture.calls), 3)

    def test_overall_deadline_kills_held_http_and_gh_connections(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fixture.hold = True
            fake_gh(root, 'exit 91\n')
            start = time.monotonic()
            out = waiter(fixture, root, "--max-wait-seconds", "0.5")
            self.assertEqual(out.returncode, 2, out.stderr)
            self.assertTrue(fixture.received.is_set())
            self.assertTrue(fixture.disconnected.wait(2))
            self.assertLess(time.monotonic() - start, 2)
            # A real gh subprocess holds an accepted TCP connection across expiry too.
            fixture.hold = True
            fixture.received.clear()
            fixture.disconnected.clear()
            fake_gh(root, f'''exec python3 -c 'import socket,time; s=socket.create_connection(("127.0.0.1",{fixture.server_port})); s.sendall(b"GET /held-gh HTTP/1.0\\r\\n\\r\\n"); time.sleep(10)'
''')
            out = waiter(fixture, root, "--max-wait-seconds", "0.5", env={"HARNX_REVIEW_BASE_URL": ""})
            self.assertEqual(out.returncode, 2, out.stderr)
            self.assertTrue(fixture.received.is_set())
            self.assertTrue(fixture.disconnected.wait(2), "Deadline must kill gh child holding connection")
            self.assertNotIn(b"PR_STABLE", out.stdout)


class HardenedResponses(unittest.TestCase):
    def test_escaped_credential_and_unsafe_result_fields_fail_closed(self):
        with server() as fixture:
            token = 'machine-"quoted"-back\\slash'
            fixture.response["comments"] = [token]
            out = comments(fixture, env={"HARNX_REVIEW_TOKEN": token})
            self.assertNotEqual(out.returncode, 0)
            self.assertIn(b'"error":"invalid_response"', out.stdout)
            self.assertNotIn(token.encode(), out.stdout + out.stderr)
            for value in ("javascript:alert(1)", "https://host/review/\nnext", "https://user:password@host/review/"):
                fixture.response = submitted()
                fixture.response["url"] = value
                out = comments(fixture)
                self.assertNotEqual(out.returncode, 0)
                self.assertIn(b'"error":"invalid_response"', out.stdout)
            fixture.response = submitted()
            fixture.response["repo"]["name"]["owner"] = "owner\tother"
            out = comments(fixture)
            self.assertIn(b'"error":"invalid_response"', out.stdout)

    def test_413_preserves_server_permalink_and_waiter_explicit_size_error(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            fixture.status = 413
            fixture.response = {"error": "review_output_too_large", "url": fixture.url + "owner/repo/compare/" + SHA}
            result = json.loads(comments(fixture).stdout)
            self.assertEqual(result["error"], "review_output_too_large")
            self.assertEqual(result["url"], fixture.response["url"])
            root = Path(directory)
            fake_gh(root, "exit 91\n")
            out = waiter(fixture, root)
            self.assertEqual(out.returncode, 1)
            self.assertIn(b"reason=review_output_too_large", out.stdout)
            self.assertIn(fixture.response["url"].encode(), out.stdout)
            self.assertNotIn(b"review_channel_unavailable", out.stdout)
            self.assertEqual(len(fixture.calls), 2, "Oversize isn't a transient channel failure")

    def test_non_boolean_mutation_success_and_invalid_argument_are_structured(self):
        with server() as fixture:
            fixture.response = {"ok": 1}
            out = invoke(fixture, "resolve", "--repo-id", "42", "--head-sha", SHA,
                         "--comment-id", "comment", "--generation", "gen", "--version", "1")
            self.assertIn(b'"error":"invalid_response"', out.stdout)
            out = comments(fixture, env={"HARNX_REVIEW_REQUEST_TIMEOUT_SECONDS": "not-a-number"})
            self.assertIn(b'"error":"invalid_argument"', out.stdout)
            self.assertNotIn(b"Traceback", out.stderr)

    def test_target_inference_retries_discard_failed_stdout_and_redact_stderr(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fake_gh(root, f'''count=0
[[ ! -f '{root}/count' ]] || read -r count < '{root}/count'
count=$((count + 1))
printf '%s\\n' "$count" > '{root}/count'
if ((count < 3)); then
  printf '{{"message":"failed API output"}}\\n'
  printf '{TOKEN}\\n' >&2
  exit 1
fi
printf '{SHA}\\n'
''')
            out = waiter(fixture, root, env={"EXPECTED_SHA": ""})
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertIn(b"reason=review_submitted", out.stdout)
            self.assertIn(b"attempt 1/3", out.stderr)
            self.assertIn(b"attempt 2/3", out.stderr)
            self.assertNotIn(TOKEN.encode(), out.stdout + out.stderr)
            self.assertEqual((root / "count").read_text().strip(), "3")

    def test_same_owner_case_is_not_cross_repository(self):
        with server() as fixture, tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fake_gh(root, "exit 91\n")
            out = waiter(fixture, root, env={"REPO": "Owner/repo", "HEAD_OWNER": "OWNER"})
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertIn(b"reason=review_submitted", out.stdout)

    def test_deadline_exit_race_still_returns_pending(self):
        import io
        from contextlib import redirect_stdout
        from unittest.mock import Mock, patch
        module = load_client_module()
        child = Mock(pid=12345)
        child.wait.side_effect = [subprocess.TimeoutExpired("waiter", 0.1), 0]
        output = io.StringIO()
        with patch.object(module.subprocess, "Popen", return_value=child), patch.object(module.os, "killpg", side_effect=ProcessLookupError), patch.object(module.signal, "signal"), redirect_stdout(output):
            self.assertEqual(module.run_deadline(["0.1", "waiter"]), 2)
        self.assertIn("PR_PENDING", output.getvalue())


def limit_client_sigalgs(context):
    """Keep the TLS 1.3 CertificateRequest signature list within 32 entries.

    OpenSSL 4 servers offer 40+ signature algorithms by default (ML-DSA, SLH-DSA,
    SM2). LibreSSL 3.3.6, which macOS /usr/bin/curl uses, rejects a CertificateRequest
    signature_algorithms extension longer than 64 bytes with a decode_error alert
    (curl exit 35), so mTLS against such a server fails before any certificate is
    checked. Private ingress needs the same limit for macOS clients; see
    REVIEW-CLIENT.md. Python builds without set_client_sigalgs (before 3.15) link
    OpenSSL versions whose defaults already fit.
    """
    if hasattr(context, "set_client_sigalgs"):
        context.set_client_sigalgs("rsa_pss_rsae_sha256:rsa_pss_rsae_sha384:rsa_pss_rsae_sha512:"
                                   "ecdsa_secp256r1_sha256:ecdsa_secp384r1_sha384:ed25519:"
                                   "rsa_pkcs1_sha256:rsa_pkcs1_sha384")


class MutualTLS(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.directory = tempfile.TemporaryDirectory()
        cls.root = Path(cls.directory.name)
        def openssl(*args):
            subprocess.run(["openssl", *args], cwd=cls.root, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-days", "1", "-subj", "/CN=fixture-ca")
        for name in ("server", "client"):
            openssl("req", "-newkey", "rsa:2048", "-nodes", "-keyout", name + ".key", "-out", name + ".csr", "-subj", "/CN=" + name)
            (cls.root / "extensions").write_text("subjectAltName=IP:127.0.0.1\nextendedKeyUsage=" + ("serverAuth" if name == "server" else "clientAuth") + "\n")
            openssl("x509", "-req", "-in", name + ".csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-out", name + ".pem", "-days", "1", "-extfile", "extensions")

    @classmethod
    def tearDownClass(cls):
        cls.directory.cleanup()

    def test_independent_mtls_and_bearer_no_cookies_or_redirects(self):
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(self.root / "server.pem", self.root / "server.key")
        context.load_verify_locations(self.root / "ca.pem")
        context.verify_mode = ssl.CERT_REQUIRED
        limit_client_sigalgs(context)
        with server(context) as fixture:
            env = {"HARNX_REVIEW_CA_CERT": str(self.root / "ca.pem")}
            self.assertNotEqual(comments(fixture, env=env).returncode, 0, "CA alone does not supply client identity")
            env.update(HARNX_REVIEW_CLIENT_CERT=str(self.root / "client.pem"), HARNX_REVIEW_CLIENT_KEY=str(self.root / "client.key"))
            out = comments(fixture, env=env)
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertEqual(fixture.calls[0][2]["Authorization"], "Bearer " + TOKEN)
            self.assertNotIn("Cookie", fixture.calls[0][2])
            fixture.status = 302
            out = comments(fixture, env=env)
            self.assertIn(b"review_auth_redirect", out.stdout)
            self.assertEqual(len(fixture.calls), 2)


if __name__ == "__main__":
    unittest.main()
