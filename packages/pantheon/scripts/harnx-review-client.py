#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Scoped, non-consuming machine client for harnx-review. See REVIEW-CLIENT.md."""

import argparse
import json
import math
import os
from pathlib import Path
import re
import selectors
import signal
import subprocess
import sys
import tempfile
import time
from urllib.parse import quote, urlsplit

MAX_BYTES = 64 * 1024
# How long `url` keeps retrying while the service clones the repository (`503 preparing`).
# Covers the sleeps and every attempt's curl --max-time.
PREPARING_WAIT_SECONDS = 240
PREPARING_RETRY_DEFAULT = 2
PREPARING_RETRY_MAX = 30
SECRET_DIR = Path("/run/secrets/harnx-review")
SHA = re.compile(r"[0-9a-fA-F]{40}")


class ClientError(Exception):
    def __init__(self, code, message, url=""):
        self.result = {"error": code, "message": message, "url": url}


def fail(code, message, url=""):
    raise ClientError(code, message, url)


class Preparing(ClientError):
    """The service is still cloning or fetching the repository; the same request may be
    retried after `retry_after_seconds`."""

    def __init__(self, retry_after, url):
        super().__init__("review_preparing",
                         f"Repository is still being cloned; retry in {retry_after} seconds", url)
        self.retry_after = retry_after
        self.result["retry_after_seconds"] = retry_after


def retry_after(result):
    value = result.get("retry_after_seconds")
    if type(value) is not int or value <= 0:
        return PREPARING_RETRY_DEFAULT
    return min(value, PREPARING_RETRY_MAX)


def encode(value):
    return json.dumps(value, ensure_ascii=True, separators=(",", ":")).encode()


def public_base(value):
    if len(value) > 2048 or any(ord(c) <= 32 or ord(c) == 127 for c in value):
        fail("invalid_configuration", "Invalid review base URL")
    parts = urlsplit(value)
    if (parts.scheme not in ("https", "http") or not parts.hostname
            or parts.username or parts.password or parts.query or parts.fragment
            or (parts.scheme == "http" and parts.hostname not in ("localhost", "127.0.0.1", "::1"))):
        fail("invalid_configuration", "Use HTTPS (HTTP only on loopback), without URL credentials/query/fragment")
    return value.rstrip("/") + "/"


def safe_public_url(value):
    if not isinstance(value, str) or len(value) > 8192 or any(ord(c) <= 32 or ord(c) == 127 for c in value) or "\\" in value:
        return False
    parts = urlsplit(value)
    return (parts.scheme in ("http", "https") and bool(parts.hostname)
            and not parts.username and not parts.password)


def contains_secret(value, token):
    if isinstance(value, str):
        return token in value
    if isinstance(value, list):
        return any(contains_secret(item, token) for item in value)
    if isinstance(value, dict):
        return any(token in key or contains_secret(item, token) for key, item in value.items())
    return False


def token_value():
    value = os.environ.get("HARNX_REVIEW_TOKEN")
    if value is None:
        try:
            with open(os.environ.get("HARNX_REVIEW_TOKEN_FILE", SECRET_DIR / "token"), "rb") as stream:
                raw = stream.read(4097)
            value = raw.decode("utf-8").strip()
        except (OSError, UnicodeError):
            fail("invalid_configuration", "Machine bearer unavailable; configure HARNX_REVIEW_TOKEN_FILE")
    if not value or len(value) > 4096 or any(ord(c) < 33 or ord(c) > 126 for c in value):
        fail("invalid_configuration", "Invalid machine bearer")
    return value


def tls_options():
    cert = os.environ.get("HARNX_REVIEW_CLIENT_CERT")
    key = os.environ.get("HARNX_REVIEW_CLIENT_KEY")
    ca = os.environ.get("HARNX_REVIEW_CA_CERT")
    if bool(cert) != bool(key):
        fail("invalid_configuration", "Client certificate and key must be configured together")
    result = []
    for flag, path in (("--cert", cert), ("--key", key), ("--cacert", ca)):
        if path:
            if not Path(path).is_file():
                fail("invalid_configuration", "Configured TLS file unavailable")
            result += [flag, path]
    return result


def bounded_curl(command, header, body, timeout, url, token):
    # JSON body is a separate private file: stdin carries only the bearer header.
    with tempfile.TemporaryFile() as payload:
        if body is not None:
            payload.write(encode(body))
            payload.seek(0)
            command += ["--data-binary", f"@/dev/fd/{payload.fileno()}"]
        child_env = {k: v for k, v in os.environ.items() if k != "HARNX_REVIEW_TOKEN"}
        try:
            with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, env=child_env,
                                  pass_fds=(payload.fileno(),)) as child:
                try:
                    child.stdin.write(header)
                    child.stdin.close()
                    return capture_response(child, timeout, url, token)
                finally:
                    if child.poll() is None:
                        child.kill()
                    child.wait()
        except OSError:
            fail("review_transport_error", "Could not execute curl", url)


# TLS library reason text from curl's stderr, e.g. "tlsv1 alert decode error" in
# "error:1404B41A:SSL routines:ST_CONNECT:tlsv1 alert decode error" (OpenSSL and
# LibreSSL) or "SSL certificate problem: unable to get local issuer certificate".
# Only this fixed library vocabulary is reported; the rest of stderr can echo
# request details, so it is never copied.
TLS_REASON = re.compile(rb"(?:SSL routines:[A-Za-z0-9_]*:|SSL certificate problem: )([a-z0-9 ]{3,80})\r?$", re.M)
STDERR_LIMIT = 4096


def tls_reason(stderr, token):
    match = TLS_REASON.search(stderr)
    if not match:
        return ""
    reason = match.group(1).decode("ascii").strip()
    return "" if not reason or token in reason else reason


def capture_response(child, timeout, url, token):
    deadline = time.monotonic() + timeout
    chunks = bytearray()
    errors = bytearray()
    with selectors.DefaultSelector() as selector:
        selector.register(child.stdout, selectors.EVENT_READ, chunks)
        selector.register(child.stderr, selectors.EVENT_READ, errors)
        while selector.get_map():
            remaining = deadline - time.monotonic()
            events = selector.select(remaining) if remaining > 0 else []
            if not events:
                fail("review_transport_error", "Review request deadline exceeded", url)
            for key, _ in events:
                chunk = os.read(key.fd, 8192)
                if not chunk:
                    selector.unregister(key.fileobj)
                elif key.data is errors:
                    # Keep draining so curl never blocks on a full pipe; keep only a prefix.
                    errors.extend(chunk[:max(0, STDERR_LIMIT - len(errors))])
                else:
                    chunks.extend(chunk)
                    if len(chunks) > MAX_BYTES + 4:
                        fail("review_output_too_large", "Response exceeds 64 KiB; open review URL", url)
    try:
        status = child.wait(timeout=max(0.001, deadline - time.monotonic()))
    except subprocess.TimeoutExpired:
        fail("review_transport_error", "Review request deadline exceeded", url)
    if status:
        # curl's exit code (35 handshake, 58 client cert, 60 peer verify, ...) plus
        # the TLS library's reason, when stderr carries one.
        reason = tls_reason(bytes(errors), token)
        detail = f"curl exit {status}: {reason}" if reason else f"curl exit {status}"
        fail("review_transport_error", f"Review TLS/network request failed ({detail})", url)
    try:
        body, code = bytes(chunks).rsplit(b"\n", 1)
        return body, int(code)
    except ValueError:
        fail("invalid_response", "Missing HTTP status", url)


def request(args, path, method="GET", body=None, deadline=None):
    base = public_base(args.base_url)
    token = token_value()
    url = fallback_url(args, base)
    if token in url:
        fail("invalid_configuration", "Review URL contains credential material")
    timeout = args.request_timeout_seconds
    if not math.isfinite(timeout) or timeout <= 0 or timeout > 180:
        fail("invalid_configuration", "Request timeout must be >0 and <=180 seconds", url)
    if deadline is not None:
        timeout = min(timeout, deadline - time.monotonic())
        if timeout <= 0:
            raise Preparing(PREPARING_RETRY_DEFAULT, url)
    command = ["curl", "--disable", "--silent", "--show-error", "--noproxy", "*",
               "--proto", "=http,https", "--max-redirs", "0", "--connect-timeout", str(min(10, timeout)),
               "--max-time", str(timeout), "--request", method, "--header", "@-",
               "--header", "Accept: application/json", "--header", "Content-Type: application/json",
               "--write-out", "\n%{http_code}"] + tls_options() + [base + path]
    raw, status = bounded_curl(command, f"Authorization: Bearer {token}\n".encode(), body, timeout, url, token)
    if len(raw) > MAX_BYTES:
        fail("review_output_too_large", "Response exceeds 64 KiB; open review URL", url)
    # Never echo upstream HTML, diagnostic text, headers or reflected credentials.
    if token.encode() in raw:
        fail("invalid_response", "Response contains credential material", url)
    if 300 <= status < 400:
        fail("review_auth_redirect", "Review API redirected; configure unattended private ingress", url)
    try:
        result = json.loads(raw)
    except (ValueError, UnicodeError, RecursionError):
        fail("invalid_response", "Review API did not return JSON", url)
    if not isinstance(result, dict):
        fail("invalid_response", "Review API did not return an object", url)
    if contains_secret(result, token):
        fail("invalid_response", "Response contains credential material", url)
    recovery = result.get("url")
    if safe_public_url(recovery):
        url = recovery
    if status == 503 and result.get("error") == "preparing":
        raise Preparing(retry_after(result), url)
    if status != 200:
        code = result.get("error", "")
        if code not in ("review_output_too_large", "review_conflict", "review_expired", "review_unavailable", "comment_not_submitted"):
            code = "review_http_error"
        message = ("Feedback exceeds 64 KiB; open review URL" if code == "review_output_too_large"
                   else f"Review API returned HTTP {status}; refetch before retrying mutations")
        fail(code, message, url)
    validate_result(args, result, url)
    if len(encode(result)) > MAX_BYTES:
        fail("review_output_too_large", "Rendered response exceeds 64 KiB; open review URL", url)
    return result


def while_preparing(send):
    """Repeats `send` while the service answers `preparing`, sleeping as it asks, until
    `PREPARING_WAIT_SECONDS` have passed. An attempt cut off by that deadline after a
    `preparing` answer reports `review_preparing`, not a transport error."""
    deadline = time.monotonic() + PREPARING_WAIT_SECONDS
    last = None
    while True:
        try:
            return send(deadline)
        except Preparing as error:
            last = error
        except ClientError as error:
            # curl starts its --max-time after the deadline arithmetic, so an attempt the
            # deadline cut off ends at or just after it; earlier failures are real.
            if last is None or error.result["error"] != "review_transport_error" or time.monotonic() < deadline - 1:
                raise
            raise last from error
        remaining = deadline - time.monotonic()
        if remaining <= last.retry_after:
            raise last
        time.sleep(last.retry_after)


def fallback_url(args, base):
    if args.operation == "url":
        owner, name = args.repo.split("/")
        spec = (quote(args.base, safe="") + "..." if args.base else "") + quote(args.head, safe="")
        return base + quote(owner, safe="") + "/" + quote(name, safe="") + "/compare/" + spec
    if args.review_url:
        if not safe_public_url(args.review_url):
            fail("invalid_argument", "Invalid recovery review URL")
        return args.review_url
    return base


def validate_result(args, result, url):
    if args.operation in ("reply", "resolve"):
        valid = set(result) == {"ok"} and result["ok"] is True
    else:
        repo = result.get("repo", {})
        valid = (isinstance(repo, dict) and type(repo.get("id")) is int and repo["id"] > 0
                 and isinstance(repo.get("name"), dict)
                 and all(isinstance(repo["name"].get(k), str) and re.fullmatch(r"[A-Za-z0-9_.-]+", repo["name"][k]) for k in ("owner", "name"))
                 and isinstance(result.get("head_sha"), str) and SHA.fullmatch(result["head_sha"])
                 and safe_public_url(result.get("url")))
        if args.operation == "comments":
            valid = (valid and repo["id"] == args.repo_id and result["head_sha"].lower() == args.head_sha.lower()
                     and type(result.get("ready")) is bool and type(result.get("review_exists")) is bool
                     and isinstance(result.get("comments"), list) and isinstance(result.get("reviewers"), list))
        elif args.repo_id is not None:
            valid = valid and repo["id"] == args.repo_id
        if valid and args.operation == "url" and SHA.fullmatch(args.head):
            valid = result["head_sha"].lower() == args.head.lower()
    if not valid:
        fail("invalid_response", "Incomplete or mismatched machine response", url)


class ClientParser(argparse.ArgumentParser):
    def error(self, _message):
        fail("invalid_argument", "Invalid client arguments; use --help")


def parser():
    root = ClientParser(description=__doc__)
    root.add_argument("--base-url", default=os.environ.get("HARNX_REVIEW_BASE_URL", ""))
    root.add_argument("--request-timeout-seconds", type=float,
                      default=os.environ.get("HARNX_REVIEW_REQUEST_TIMEOUT_SECONDS") or "15")
    operations = root.add_subparsers(dest="operation", required=True)
    url = operations.add_parser("url", help="Resolve pushed comparison to canonical repository id/SHA/URL")
    url.add_argument("--repo", default=os.environ.get("REPO"), required="REPO" not in os.environ)
    url.add_argument("--head", default=os.environ.get("HEAD"), required="HEAD" not in os.environ)
    url.add_argument("--base", default=os.environ.get("BASE"))
    url.add_argument("--head-label", default=os.environ.get("BRANCH"))
    url.add_argument("--repo-id", type=int, default=None)
    for operation in ("comments", "reply", "resolve"):
        sub = operations.add_parser(operation)
        sub.add_argument("--repo-id", type=int, default=os.environ.get("REPO_ID"), required="REPO_ID" not in os.environ)
        sub.add_argument("--review-url", default=os.environ.get("REVIEW_URL"), help="Canonical recovery URL from url operation")
        sub.add_argument("--head-sha", default=os.environ.get("HEAD_SHA"), required="HEAD_SHA" not in os.environ)
        if operation != "comments":
            sub.add_argument("--comment-id", default=os.environ.get("COMMENT_ID"), required="COMMENT_ID" not in os.environ)
            sub.add_argument("--generation", default=os.environ.get("GENERATION"), required="GENERATION" not in os.environ)
            sub.add_argument("--version", type=int, default=os.environ.get("VERSION"), required="VERSION" not in os.environ)
        if operation == "resolve":
            sub.add_argument("--completed", choices=("true", "false"), default=os.environ.get("COMPLETED", "true"))
    return root


def operation(args):
    if args.operation == "url":
        if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", args.repo):
            fail("invalid_argument", "Repository must be owner/name")
        if not args.head or len(args.head) > 255 or (args.base is not None and (not args.base or len(args.base) > 255)):
            fail("invalid_argument", "Comparison refs must contain 1..255 characters")
        owner, name = args.repo.split("/")
        body = {"repo": {"owner": owner, "name": name}, "head": args.head,
                "base": args.base, "head_label": args.head_label, "repo_id": args.repo_id}
        return while_preparing(lambda deadline: request(args, "api/machine/url", "POST", body, deadline))
    if args.repo_id <= 0 or not SHA.fullmatch(args.head_sha):
        fail("invalid_argument", "Positive immutable repository id and full pushed SHA required")
    path = f"api/machine/reviews/{args.repo_id}/{args.head_sha.lower()}"
    if args.operation == "comments":
        return request(args, path)
    if args.version <= 0 or not args.comment_id or len(args.comment_id) > 128 or not args.generation or len(args.generation) > 128:
        fail("invalid_argument", "Current generation, comment id and positive thread version required")
    body = {"generation": args.generation, "version": args.version}
    path += "/comments/" + quote(args.comment_id, safe="")
    if args.operation == "reply":
        raw = sys.stdin.buffer.read(16385)
        if not raw or len(raw) > 16384:
            fail("invalid_argument", "Reply stdin must contain 1..16384 UTF-8 bytes")
        try:
            body["body"] = raw.decode("utf-8")
        except UnicodeError:
            fail("invalid_argument", "Reply must be UTF-8")
        return request(args, path + "/replies", "POST", body)
    body["completed"] = args.completed == "true"
    return request(args, path + "/completed", "PUT", body)


def run_deadline(argv):
    seconds = float(argv[0])
    if not math.isfinite(seconds) or seconds <= 0:
        fail("invalid_argument", "max-wait-seconds must be positive")
    child = subprocess.Popen(argv[1:], start_new_session=True)

    def kill_group():
        try:
            os.killpg(child.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        child.wait()

    def stop(signum, _frame):
        kill_group()
        sys.exit(128 + signum)

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    try:
        return child.wait(timeout=seconds)
    except subprocess.TimeoutExpired:
        # Includes held HTTP/GitHub requests and descendants retaining output pipes.
        kill_group()
        stream = sys.stderr if os.environ.get("HARNX_TOOL_PROTOCOL") == "jsonl" else sys.stdout
        print('PR_PENDING\nreason=max_wait_exceeded\nstate=pending', file=stream, flush=True)
        return 2


def main():
    try:
        if sys.argv[1:2] == ["_deadline"]:
            return run_deadline(sys.argv[2:])
        args = parser().parse_args()
        print(encode(operation(args)).decode(), flush=True)
        return 0
    except ClientError as error:
        print(encode(error.result).decode(), flush=True)
        return 1
    except RecursionError:
        print('{"error":"invalid_response","message":"Review JSON nesting too deep","url":""}')
        return 1
    except (ValueError, OSError):
        print('{"error":"invalid_configuration","message":"Invalid client configuration","url":""}')
        return 1


if __name__ == "__main__":
    sys.exit(main())
