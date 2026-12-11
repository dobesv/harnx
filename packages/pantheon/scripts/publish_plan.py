#!/usr/bin/env python3
"""Publish a rendered plan snapshot to refs/plans/<branch> on the GitHub origin.

Simple internal tool for PR deliveries. Reads the plan Markdown on stdin,
scans it for secrets and email addresses, checks the destination repository's
visibility, then commits the Markdown and its linked HTML visuals on top of the remote plan
ref's tip and pushes (ordinary non-force push, small retry on a lost race).
Prints one JSON object on stdout:

    {"sha": ..., "file": ..., "ref": ..., "plan_url": ..., "reused": ...}

Usage: publish_plan.py <branch>    (run from the delivery Git worktree)

GitHub credentials: GH_TOKEN or GITHUB_TOKEN from the environment, falling
back to `gh auth token`. The token never appears in any command's argv; it
travels as a curl header line on stdin and as a Git http.extraheader env
value.
"""
import base64
import hashlib
import json
import os
import re
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

MAX_BYTES = 120_000
MAX_ATTEMPTS = 3
MESSAGE = b"Publish plan snapshot\n"
IDENTITY = {
    f"GIT_{role}_{field}": value
    for role in ("AUTHOR", "COMMITTER")
    for field, value in (("NAME", "Pantheon"), ("EMAIL", "pantheon@plan-snapshot.invalid"))
}
GITHUB_URL = re.compile(r"https://github\.com/([a-z0-9-]+)/([a-z0-9_.-]+?)(?:\.git)?/?", re.I)
FILENAME = re.compile(rb"[A-Za-z0-9][A-Za-z0-9._-]{0,127}\.md")
VISUAL_NAME = rb"visual-([a-f0-9]{64})\.html"
VISUAL_LINK = re.compile(rb"\]\((" + VISUAL_NAME + rb")\)")
MAX_VISUAL_BYTES = 5 * 1024 * 1024  # attachment_create decoded byte limit
FINDING_LIMIT = 20
PATTERNS = {
    "token": rb"\b(?:gh[pousr]_[a-z0-9]{20,}|github_pat_[a-z0-9_]{20,}|(?:AKIA|ASIA)[A-Z0-9]{16}|"
              rb"xox[baprs]-[a-z0-9-]{10,}|sk-(?:proj-|ant-)?[a-z0-9_-]{16,}|AIza[a-z0-9_-]{35})\b"
              rb"|\b(?:bearer[ \t]+|(?:api[_ -]?key|(?:access[_ -]?)?token|password|secret)[\"']?[ \t\r\n]*[:=][ \t\r\n]*[\"']?)"
              rb"[a-z0-9][a-z0-9._~+/=-]{7,}",
    "private_key": rb"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----",
    "jwt": rb"\beyJ[a-z0-9_-]+\.eyJ[a-z0-9_-]+\.[a-z0-9_-]+\b",
    # Userinfo may contain apostrophes, so everything up to the "@" counts.
    "url_credentials": rb"\b[a-z][a-z0-9+.-]*://[^\s/?#<>\"@]+@",
    "email": rb"(?<![a-z0-9.!#$%&'*+/=?^_`{|}~-])[a-z0-9.!#$%&'*+/=?^_`{|}~-]{1,64}"
              rb"@([a-z0-9-]{1,63}(?:\.[a-z0-9-]{1,63}){0,10}\.[a-z]{2,63})(?![a-z0-9-])",
}
PATTERNS = {category: re.compile(pattern, re.I) for category, pattern in PATTERNS.items()}


def fail(message):
    print(f"publish_plan: {message}", file=sys.stderr)
    sys.exit(1)


def run(command, env=None, data=None, timeout=120):
    try:
        # stderr is discarded: a subprocess may echo credentials or content.
        return subprocess.run(command, input=data if data is not None else b"",
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                              env=env, timeout=timeout, check=False)
    except FileNotFoundError:
        fail(f"{command[0]} is required but was not found")
    except subprocess.TimeoutExpired:
        fail(f"{command[0]} timed out")


def git_ok(*args, token=None, data=None):
    env = dict(os.environ)
    env.update(IDENTITY)
    if token:
        header = "Authorization: Basic " + base64.b64encode(
            f"x-access-token:{token}".encode("utf-8")).decode("ascii")
        env.update(GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="http.extraheader",
                   GIT_CONFIG_VALUE_0=header)
    return run(["git", "-c", "core.hooksPath=/dev/null", *args], env=env, data=data)


def git(*args, token=None, data=None):
    result = git_ok(*args, token=token, data=data)
    if result.returncode:
        fail(f"git {' '.join(args[:2])} failed (exit {result.returncode})")
    return result.stdout


def destination():
    url = os.fsdecode(git("remote", "get-url", "origin")).strip()
    match = GITHUB_URL.fullmatch(url)
    if not match or match[2] in (".", ".."):
        fail("origin must be a GitHub HTTPS URL")
    repo = f"{match[1]}/{match[2]}".lower()
    push_urls = os.fsdecode(git("remote", "get-url", "--push", "--all", "origin")).splitlines()
    for push_url in push_urls:
        push_match = GITHUB_URL.fullmatch(push_url.strip())
        if (not push_match or push_match[2] in (".", "..")
                or f"{push_match[1]}/{push_match[2]}".lower() != repo):
            fail("origin push URL must resolve to the same GitHub repository")
    return repo


def example_email(match):
    domain = match[1].lower()
    return domain.endswith((b".example", b".invalid", b".test")) or domain in (
        b"example.com", b"example.net", b"example.org",
    )


def scan(data):
    findings = []
    for category, pattern in PATTERNS.items():
        for match in pattern.finditer(data):
            if category == "email" and example_email(match):
                continue
            line_start = max(data.rfind(b"\n", 0, match.start()),
                             data.rfind(b"\r", 0, match.start())) + 1
            number = len(re.findall(rb"\r\n|\r|\n", data[:match.start()])) + 1
            column = match.start() - line_start + 1
            findings.append(f"{category} at line {number}, byte column {column}")
            if len(findings) >= FINDING_LIMIT:
                return findings + ["additional findings omitted"]
    return findings


def require_token(token, source):
    # The token reaches an HTTP header line and a Git config value; control
    # bytes would let a malformed credential inject headers, so refuse it.
    if re.search(r"[\x00-\x1f\x7f]", token):
        fail(f"the GitHub token from {source} contains control bytes")
    return token


def gh_token():
    for name in ("GH_TOKEN", "GITHUB_TOKEN"):
        value = os.environ.get(name, "")
        if value:
            return require_token(value, name)
    result = run(["gh", "auth", "token", "--hostname", "github.com"], timeout=30)
    if result.returncode == 0:
        token = require_token(result.stdout.decode("utf-8", "replace").strip(), "gh auth token")
        if token:
            return token
    fail("a GitHub token is required: set GH_TOKEN or GITHUB_TOKEN, or run gh auth login")


def api_request(repo, token=None):
    # The anonymous probe runs with a fresh environment: no proxy, credentials
    # or CA overrides can turn it into an authenticated request. The token
    # rides a stdin header line, never argv.
    headers = ["--header", "Accept: application/vnd.github+json"]
    data = None
    if token is None:
        env = {"PATH": os.environ.get("PATH", os.defpath), "LC_ALL": "C"}
        route = ["--proxy", "", "--noproxy", "*"]
    else:
        env = dict(os.environ)
        route = []
        headers.extend(["--header", "@-"])
        data = f"Authorization: Bearer {token}\r\n".encode("ascii")
    result = run(["curl", "-q", "--silent", "--connect-timeout", "10", "--max-time", "30",
                  "--write-out", "\n%{http_code}", *route, "--url",
                  f"https://api.github.com/repos/{repo}", *headers], env=env, data=data,
                 timeout=35)
    if result.returncode:
        fail("GitHub visibility check failed (curl exit %d)" % result.returncode)
    body, _, status = result.stdout.rpartition(b"\n")
    return status, body


def require_visibility(repo, token):
    status, body = api_request(repo)
    private = False
    if status == b"404":
        status, body = api_request(repo, token)
        private = True
    if status != b"200":
        fail(f"GitHub visibility is unknown (HTTP {status.decode('ascii', 'replace')})")
    try:
        metadata = json.loads(body)
    except ValueError:
        fail("GitHub returned invalid repository metadata")
    if not isinstance(metadata, dict) or metadata.get("private") is not private:
        fail("GitHub returned inconsistent repository visibility")


def ls_remote_tip(token, ref):
    result = git_ok("ls-remote", "--exit-code", "origin", ref, token=token)
    if result.returncode == 2:
        return None
    if result.returncode:
        fail("could not look up the remote plan ref; check the token and repository access")
    tip = result.stdout.split(b"\t", 1)[0].strip().decode("ascii")
    if not re.fullmatch(r"[a-f0-9]{40}", tip):
        fail("Git returned an invalid object ID for the remote plan ref")
    return tip


def remote_tip(token, ref):
    # Accept original single-file snapshots and snapshots with adjacent visual blobs.
    tip = ls_remote_tip(token, ref)
    if tip is None:
        return None, None, None
    git("fetch", "--no-tags", "origin", tip, token=token)
    filename = None
    for entry in git("ls-tree", "-z", tip).split(b"\0")[:-1]:
        metadata, name = entry.split(b"\t", 1)
        if metadata.split()[:2] != [b"100644", b"blob"]:
            fail("unexpected entry in plan history")
        if FILENAME.fullmatch(name) and filename is None:
            filename = name.decode("ascii")
        elif not re.fullmatch(VISUAL_NAME, name):
            fail("unexpected filename in plan history")
    if filename is None:
        fail("plan history is missing its Markdown file")
    return tip, git("rev-parse", f"{tip}^{{tree}}").decode("ascii").strip(), filename


def check_text(data, label):
    try:
        data.decode("utf-8")
    except UnicodeDecodeError:
        fail(f"{label} must be UTF-8")
    if b"\0" in data:
        fail(f"{label} must not contain NUL bytes")
    findings = scan(data)
    if findings:
        fail(f"{label} contains potentially sensitive content: " + "; ".join(findings))


def linked_visuals(markdown, directory):
    files = {}
    for name, digest in VISUAL_LINK.findall(markdown):
        if name in files:
            continue
        if not directory:
            fail("linked HTML visual requires visuals_dir")
        path = Path(directory) / name.decode("ascii")
        try:
            with path.open("rb") as source:
                data = source.read(MAX_VISUAL_BYTES + 1)
        except OSError:
            fail("linked HTML visual could not be read")
        if len(data) > MAX_VISUAL_BYTES:
            fail("linked HTML visual exceeds the attachment size limit")
        if hashlib.sha256(data).hexdigest().encode("ascii") != digest:
            fail("linked HTML visual does not match its attachment hash")
        check_text(data, name.decode("ascii"))
        files[name] = data
    return files


def blob_entry(name, data):
    blob = git("hash-object", "-t", "blob", "-w", "--no-filters", "--stdin", data=data).strip()
    return b"100644 blob " + blob + b"\t" + name + b"\n"


def report(sha, filename, ref, url, reused):
    print(json.dumps({"sha": sha, "file": filename, "ref": ref,
                      "plan_url": f"{url}/blob/{sha}/{filename}", "reused": reused}))


def main():
    if len(sys.argv) != 2 or not sys.argv[1]:
        fail("usage: publish_plan.py <branch> (plan Markdown on stdin)")
    branch = sys.argv[1]
    ref = f"refs/plans/{branch}"
    if git_ok("check-ref-format", ref).returncode or branch.startswith("-"):
        fail("invalid delivery branch")

    data = sys.stdin.buffer.read()
    if not data or len(data) > MAX_BYTES:
        fail(f"plan must be between 1 byte and {MAX_BYTES} bytes")
    check_text(data, "plan")
    visuals = linked_visuals(data, os.environ.get("VISUALS_DIR"))
    token = gh_token()
    repo = destination()
    require_visibility(repo, token)
    url = f"https://github.com/{repo}"
    entries = b"".join(blob_entry(name, html) for name, html in visuals.items())
    slug = re.sub(r"[^a-z0-9]+", "-", branch.lower(), flags=re.ASCII).strip("-")[:64].rstrip("-") or "plan"
    default = f"{datetime.now(timezone.utc):%Y-%m-%d}-{slug}.md"

    for attempt in range(MAX_ATTEMPTS):
        tip, old_tree, filename = remote_tip(token, ref)
        filename = filename or default
        listing = entries + blob_entry(filename.encode("ascii"), data)
        tree = git("mktree", data=listing).decode("ascii").strip()
        if old_tree == tree:
            report(tip, filename, ref, url, reused=True)
            return
        args = ["commit-tree", tree]
        if tip is not None:
            args += ["-p", tip]
        commit = os.fsdecode(git(*args, data=MESSAGE)).strip()
        if git_ok("push", "origin", f"{commit}:{ref}", token=token).returncode == 0:
            report(commit, filename, ref, url, reused=False)
            return
        # Only retry when someone else advanced the remote ref (lost race);
        # otherwise the same push would fail the same way again.
        if attempt + 1 == MAX_ATTEMPTS or ls_remote_tip(token, ref) == tip:
            fail("plan push failed; check the token and remote ref permissions")
    fail("plan push failed; the remote changed too often, retry with the same content")


if __name__ == "__main__":
    main()
