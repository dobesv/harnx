#!/usr/bin/env python3
"""Offline tests for probe_late_tools. Run: python3 scripts/test_probe_late_tools.py"""

import base64
import contextlib
import copy
import datetime as dt
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import threading
import time
import unittest
from unittest import mock

if __package__:
    from . import probe_late_tools as probe
else:
    import probe_late_tools as probe



def fixed_catalog():
    """The default models with today's patch shapes, so models.yaml edits can't break tests."""
    dels = "del(.body.temperature) | del(.body.top_p) | "
    thinking = {"type": "adaptive", "display": "summarized"}
    bound = {**thinking, "block_binding": probe.DROP}
    beta = ('.headers += {"anthropic-beta":([.headers["anthropic-beta"] // empty, "%s"]'
            ' | join(","))}' % probe.BETA)
    catalog = {name: {} for name in probe.CATALOG.values()}
    for _, route, models, _ in probe.DEFAULT_PLAN:
        for model in models:
            entry = {"name": model}
            if route == "bedrock":
                entry = {"name": f"us.anthropic.{model}:thinking",
                         "real_name": f"us.anthropic.{model}"}
                patch = (".body.inferenceConfig = ((.body.inferenceConfig // {})"
                         " | del(.temperature) | del(.topP)) | .body.additionalModelRequestFields"
                         " = " + json.dumps({"thinking": thinking}))
            elif route in ("openai", "codex"):
                patch = dels + '.body.reasoning = {"summary":"auto"}'
            elif model in ("claude-opus-5-5", "claude-sonnet-5-5", "claude-opus-5"):
                patch = f"{dels}.body.thinking = {json.dumps(thinking)}"
            else:
                patch = f"{dels}.body.thinking = {json.dumps(bound)} | {beta}"
            catalog[probe.CATALOG[route]][entry["name"]] = {**entry, "patches": [patch]}
    vertex = catalog["vertexai"]
    for model in ("claude-opus-5-5", "claude-opus-5-6"):
        vertex[model] = catalog["claude"][model]
    # Like the real claude-haiku-4-5 entry: no thinking settings.
    catalog["claude"]["claude-haiku-4-5"] = {"name": "claude-haiku-4-5", "patches": []}
    return catalog


CATALOG = fixed_catalog()
OPUS = "us.anthropic.claude-opus-5-6:thinking"
SECRET = "test-secret-value-123456"
MISMATCH = "messages.1.content.0: thinking block is bound to a different conversation"


def jwt(claims):
    body = base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=")
    return f"eyJhbGciOiJub25lIn0.{body}.signature"


def digest(*parts):
    return hashlib.sha256(json.dumps(parts, sort_keys=True).encode()).hexdigest()


class Provider:
    """A small imitation of the providers' caching, binding and tool rules."""

    def __init__(self):
        self.requests, self.cache = [], set()
        self.enforced = {"claude-opus-5-6", "claude-opus-5-5"}  # Mismatch is a 400.
        self.caching = self.thinking = self.native = True
        self.end_early = False
        self.bedrock_consecutive = self.bedrock_beta = self.bedrock_drop = True
        self.fail = {}  # route: (status, body)
        self.answer = lambda route, body: None  # Returns (status, body) to override one reply.
        self.bedrock_reports = True

    def handle(self, route, path, headers, body):
        self.requests.append((route, path, headers, copy.deepcopy(body)))
        if route in self.fail:
            return self.fail[route]
        if override := self.answer(route, body):
            return override
        if route in ("openai", "codex"):
            return self.openai(route, body)
        model = body.get("model") or path.split("/")[2 if route == "bedrock" else 3].split(":")[0]
        model = model.removeprefix("us.anthropic.")
        return (self.bedrock if route == "bedrock" else self.claude)(model, headers, body)

    def cached(self, prefix, messages, visible):
        """Return (read, write) and remember this request's prefix."""
        if not self.caching:
            return 0, 0
        ends = [digest(prefix, messages[:index + 1]) for index in range(len(messages))]
        read = next((visible(index + 1) for index in reversed(range(len(ends)))
                     if ends[index] in self.cache), 0)
        self.cache.add(ends[-1])
        return read, visible(len(messages)) - read

    def binding(self, model, prefix, signature, drop):
        """Return (error, transformations) for replayed thinking."""
        if signature is None or signature == digest(prefix):
            return None, []
        if drop:
            return None, [{"type": "thinking_dropped"}]
        if model in self.enforced:
            return (400, {"error": {"type": "invalid_request_error", "message": MISMATCH}}), []
        return None, [{"type": "thinking_mismatch_allowed"}]

    def next_call(self, late, prompt):
        """Calls for turn 1, or for a follow-up when `late` lists the usable tools."""
        if late is not None:
            return [] if self.end_early or not late else [(late[0], {"ticket": "R-1"})]
        calls = [("skill", {"name": "release"})]
        if "three tool calls" in prompt:
            calls += [("skill", {"name": "announce"}), ("lookup_ticket", {"ticket": "R-1"})]
        return calls

    def claude(self, model, _headers, body):
        if "anthropic_version" in body and body.get("stream") is not False:
            return 200, "event: message_start\ndata: {}\n\n"
        plain = [item for item in body["tools"] if not item.get("defer_loading")]
        deferred = [item["name"] for item in body["tools"] if item.get("defer_loading")]
        messages, prefix = body["messages"], [plain, body["system"]]
        follow = len(messages) > 1
        late, signature = None, None
        if follow:
            blocks = messages[2]["content"]
            signature = next((item["signature"] for item in messages[1]["content"]
                              if item["type"] == "thinking"), None)
            references = [part["tool_name"] for item in blocks if item["type"] == "tool_result"
                          and isinstance(item["content"], list) for part in item["content"]]
            if references and not self.native:
                return 400, {"error": {"type": "invalid_request_error",
                                       "message": "tool_reference is not supported"}}
            assert set(references) <= set(deferred)
            late = references + [item["name"] for item in plain if item["name"] in probe.LATE]
        drop = probe.field(body, "thinking", "block_binding") == probe.DROP
        error, changes = self.binding(model, [prefix, messages[:1]], signature, drop)
        if error:
            return error
        read, write = self.cached(prefix, messages, lambda count: len(json.dumps(
            [prefix, messages[:count]])) // 4)
        content = [{"type": "thinking", "thinking": "Hm.",
                    "signature": digest([prefix, messages[:1]])}] if self.thinking else []
        content += [{"type": "tool_use", "id": f"toolu_{index}", "name": name, "input": arguments,
                     "caller": {"type": "direct"}} for index, (name, arguments)
                    in enumerate(self.next_call(late, str(messages[0]["content"])))]
        called = any(item["type"] == "tool_use" for item in content)
        reply = {"content": content, "stop_reason": "tool_use" if called else "end_turn",
                 "usage": {"input_tokens": 7 if self.caching else 2000, "cache_creation_input_tokens": write,
                           "cache_read_input_tokens": read, "output_tokens": 20}}
        if probe.BETA in _headers.get("anthropic-beta", ""):
            reply["input_transformations"] = changes
        return 200, reply

    def bedrock(self, model, headers, body):
        if not headers.get("authorization", "").startswith("AWS4-HMAC-SHA256 Credential="):
            return 403, {"message": "The security token included in the request is invalid."}
        extra = body.get("additionalModelRequestFields", {})
        drop = probe.field(extra, "thinking", "block_binding") == probe.DROP
        if "anthropic_beta" in extra and not self.bedrock_beta or drop and not self.bedrock_drop:
            return 400, {"message": "extraneous key is not permitted"}
        messages, names = body["messages"], [
            item["toolSpec"]["name"] for item in body["toolConfig"]["tools"]]
        roles = [item["role"] for item in messages]
        if ("user", "user") in zip(roles, roles[1:]) and not self.bedrock_consecutive:
            return 400, {"message": "roles must alternate"}
        prefix = [names, body["system"], messages[:1]]
        late, signature = None, None
        if len(messages) > 1:
            signature = messages[1]["content"][0]["reasoningContent"]["reasoningText"]["signature"]
            late = [name for name in names if name in probe.LATE]
        error, changes = self.binding(model, prefix, signature, drop)
        if error:
            return 400, {"message": MISMATCH}
        content = [{"reasoningContent": {"reasoningText": {
            "text": "Hm.", "signature": digest(prefix)}}}]
        content += [{"toolUse": {"toolUseId": f"t{index}", "name": name, "input": arguments}}
                    for index, (name, arguments)
                    in enumerate(self.next_call(late, str(messages[0]["content"])))]
        reply = {"output": {"message": {"role": "assistant", "content": content}},
                 "stopReason": "tool_use", "usage": {"inputTokens": 400, "outputTokens": 20}}
        if "additionalModelResponseFieldPaths" in body and self.bedrock_reports:
            reply["additionalModelResponseFields"] = {"input_transformations": changes}
        return 200, reply

    def openai(self, route, body):
        items = body["input"]
        outputs = [item for item in items if item["type"] == "function_call_output"]
        late = None
        if outputs:
            late = [item["name"] for entry in items if entry["type"] == "additional_tools"
                    for item in entry["tools"]]
        prefix = [body["tools"], body.get("instructions")]
        read, write = self.cached(prefix, items, lambda count: len(json.dumps(
            [prefix, items[:count]])) // 4)
        if route == "codex":
            read = write = 0
        output = [{"type": "reasoning", "id": "rs_1", "encrypted_content": "e" * 900}]
        prompt = next(item for item in items if item.get("role") == "user")
        output += [{"type": "function_call", "id": "fc", "call_id": f"c{index}", "name": name,
                    "arguments": json.dumps(arguments)} for index, (name, arguments)
                   in enumerate(self.next_call(late, str(prompt)))]
        response = {"status": "completed", "output": output, "usage": {
            "input_tokens": read + write + (3 if self.caching else 2000), "output_tokens": 20,
            "input_tokens_details": {"cached_tokens": read, "cache_write_tokens": write}}}
        if route == "openai":
            return 200, response
        events = [{"type": "response.output_item.done", "item": item} for item in output]
        events.append({"type": "response.completed", "response": {**response, "output": []}})
        return 200, "".join(f"event: {item['type']}\ndata: {json.dumps(item)}\n\n"
                            for item in events)


class EndToEndTests(unittest.TestCase):
    """Run main() against a local HTTP server that imitates every route."""

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.home = Path(temporary.name)
        auth = self.home / "auth.json"
        auth.write_text(json.dumps({"tokens": {
            "access_token": jwt({"exp": time.time() + 9999}), "account_id": "account-secret-1"}}))
        self.env = {
            "PATH": os.environ["PATH"], "HARNX_CONFIG_DIR": str(self.home),
            "CLAUDE_API_KEY": SECRET, "OPENAI_API_KEY": "openai-" + SECRET,
            "BEDROCK_ACCESS_KEY_ID": "AKIDTESTTEST", "BEDROCK_SECRET_ACCESS_KEY": "aws-" + SECRET,
            "BEDROCK_REGION": "us-west-2", "CODEX_AUTH_FILE": str(auth),
            "VERTEXAI_PROJECT_ID": "secret-project", "VERTEXAI_LOCATION": "global",
        }
        self.provider = provider = Provider()

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["content-length"])))
                headers = {key.lower(): value for key, value in self.headers.items()}
                status, reply = provider.handle(self.path.split("/")[1], self.path, headers, body)
                raw = (reply if isinstance(reply, str) else json.dumps(reply)).encode()
                self.send_response(status)
                self.send_header("content-length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def log_message(self, *_):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        base = f"http://127.0.0.1:{server.server_port}"
        endpoints = {"anthropic": f"{base}/anthropic", "openai": f"{base}/openai",
                     "codex": f"{base}/codex", "bedrock": base + "/bedrock/{model}/converse",
                     "vertex": base + "/vertex/{project}/{model}:streamRawPredict"}
        for patcher in (
            mock.patch.object(probe, "ENDPOINTS", endpoints),
            mock.patch.object(probe, "credential_env", lambda: dict(self.env)),
            mock.patch.object(probe, "load_catalog", lambda: CATALOG),
            mock.patch.object(probe, "command_output",
                              lambda command, env: "vertex-token-1"
                              if command[0] == "gcloud" else None),
            mock.patch.dict(os.environ, {"no_proxy": "127.0.0.1"}),
            mock.patch.object(probe.time, "sleep"),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)
        umask = os.umask(0o022)
        self.addCleanup(os.umask, umask)

    def run_probe(self, *args):
        output = self.home / f"out{time.monotonic_ns()}"
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stdout):
            self.code = probe.main([*args, "--output-dir", str(output)])
        self.stdout = stdout.getvalue()
        self.report_path = next(output.glob("*.md"))
        self.artifacts = next(path for path in output.iterdir() if path.is_dir())
        self.report = self.report_path.read_text()
        return self.report

    def spent(self):
        return int(self.report.split("- This run: ")[1].split(" of ")[0].replace(",", ""))

    def section(self, title):
        return self.report.split(f"## {title}\n", 1)[1].split("\n## ", 1)[0]

    def test_full_default_run(self):
        self.run_probe()
        self.assertEqual(self.code, 0, self.stdout)
        cases = probe.select_cases(probe.parse_args([]), CATALOG)
        for case in cases:
            self.assertIn(f"### {case.id}\n", self.report)
        self.assertNotIn("probe error", self.report)
        needs = self.section("Need `drop_block` added")
        self.assertIn("anthropic: claude-opus-5-5", needs)
        self.assertIn(f"bedrock: {OPUS}", needs)
        self.assertNotIn("anthropic: claude-opus-5-6", needs)
        self.assertIn("anthropic: claude-opus-5-6",
                      self.section("Shipped `drop_block` works"))
        self.assertIn("SigV4 with keys from the BEDROCK_* environment, region us-west-2",
                      self.section("Setup"))
        self.assertIn("A stock harnx `vertexai` client sends neither", self.section("Setup"))
        self.assertIn("only the Claude models listed here", self.section("Bedrock turn order"))
        self.assertIn("sonnet-5-5", self.section("Accepted without `drop_block` on this account"))
        native = self.section("Can use `native` (single and parallel both passed)")
        for line in ("anthropic: claude-opus-5", "openai: gpt-6.2-sol", "vertex: claude-sonnet-5-6"):
            self.assertIn(f"- {line}\n", native)
        self.assertNotIn("codex", native)
        self.assertIn("q4/codex/gpt-6.2-sol/single: inconclusive: accepted and the new tool was called",
                      self.section("Inconclusive or untested cases"))
        # Every request the run made must have been listed by the projection.
        allowed = {(case.id, step) for case in cases for step, _ in
                   [("first", 0), *probe.planned_steps(case, CATALOG[probe.CATALOG[case.route]][
                       case.model])]}
        log = [json.loads(line) for line in
               (self.artifacts / "exchanges.jsonl").read_text().splitlines()]
        self.assertEqual(len(log), len(self.provider.requests))
        self.assertLessEqual({(item["case"], item["step"]) for item in log}, allowed)

    def test_nothing_secret_is_saved_and_files_are_private(self):
        leak = f"bad key {SECRET} sk-proj-abc***xyz arn:aws:iam::123456789012:user/x a@b.co"
        for route, own in (("openai", ""), ("vertex", "vertex-token-1 secret-project"),
                           ("codex", "account-secret-1")):
            self.provider.fail[route] = (400, {"error": {"message": f"{leak} {own}"}})
        self.run_probe("--model", "claude-opus-5-6", "--model", "gpt-6.2-sol",
                       "--model", "claude-sonnet-5-6")
        log = self.artifacts / "exchanges.jsonl"
        self.assertIn("bad key", self.report)
        for text in (self.report, log.read_text(), self.stdout):
            for secret in (SECRET, "sk-proj", "AKID", "123456789012", "a@b.co", "vertex-token",
                           "account-secret", "secret-project", "eyJ", "e" * 900):
                self.assertNotIn(secret, text)
        for path, mode in ((self.report_path, 0o600), (log, 0o600), (self.artifacts, 0o700)):
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), mode)

    def test_missing_credentials_skip_only_their_route(self):
        for name in ("BEDROCK_ACCESS_KEY_ID", "CODEX_AUTH_FILE", "VERTEXAI_LOCATION"):
            self.env.pop(name)
        with mock.patch.object(probe.Path, "home", return_value=self.home):
            self.run_probe("--model", "claude-opus-5-6", "--model", "gpt-6.2-sol")
        self.assertEqual({request[0] for request in self.provider.requests},
                         {"anthropic", "openai"})
        skipped = self.section("Inconclusive or untested cases")
        for text in ("q2/bedrock", "aws sso login", "q5/vertex", "q4/codex", "codex login"):
            self.assertIn(text, skipped)

    def test_unavailable_model_skips_the_case_but_bad_key_stops_the_route(self):
        args = ("--case", "q2/anthropic/*")
        self.provider.fail["anthropic"] = (404, {"error": {
            "type": "not_found_error", "message": "model: claude-x"}})
        self.run_probe(*args)
        self.assertEqual(len(self.provider.requests), len(probe.PRESERVED))
        self.assertIn("skipped: first request failed, HTTP 404: not_found_error", self.report)
        self.provider.requests.clear()
        self.provider.fail["anthropic"] = (401, {"error": {"message": "invalid x-api-key"}})
        self.run_probe(*args)
        self.assertEqual(len(self.provider.requests), 1)
        self.assertEqual(self.report.count("skipped: anthropic stopped: HTTP 401"),
                         len(probe.PRESERVED))

    def test_cap_stops_cleanly_and_lists_the_rest(self):
        self.run_probe("--case", "q1/*", "--cap", "9000", "--already-used", "5000")
        self.assertEqual(self.code, 3)
        self.assertIn("State: stopped at the cap", self.report)
        self.assertIn("**pass**", self.report)
        self.assertIn("incomplete: stopped at the cap", self.report)
        self.assertIn("claude-opus-5/parallel: skipped: not run: stopped at the cap", self.report)
        self.assertIn(f"--already-used {5000 + self.spent()} ", self.report)

    def test_interruption_keeps_finished_cases(self):
        original, count = probe.post, 0

        def post(*args):
            nonlocal count
            count += 1
            if count == 4:
                raise KeyboardInterrupt
            return original(*args)

        with mock.patch.object(probe, "post", post):
            self.run_probe("--case", "q1/*")
        self.assertEqual(self.code, 130)
        self.assertIn("State: interrupted", self.report)
        self.assertIn("single\n\n**pass**", self.report)
        self.assertIn("incomplete: interrupted", self.report)
        self.assertIn("1 request(s) reported no usage", self.report)

    def test_retries_are_bounded(self):
        self.provider.fail["openai"] = (429, {"error": {"message": "slow down"}})
        self.run_probe("--case", "q4/openai/gpt-6.2-sol/single")
        self.assertEqual(len(self.provider.requests), 3)
        self.assertIn("inconclusive: first request failed, HTTP 429", self.report)

    def test_missing_thinking_is_repeated_once_then_inconclusive(self):
        self.provider.thinking = False
        self.run_probe("--case", "q1/anthropic/claude-opus-5-6/single")
        self.assertEqual(len(self.provider.requests), 2)
        self.assertNotEqual(*[request[3]["system"] for request in self.provider.requests])
        self.assertIn("no signed thinking or encrypted reasoning to replay, twice", self.report)
        self.assertIn("None shown", self.section(
            "Can use `native` (single and parallel both passed)"))

    def test_no_cache_activity_is_never_a_pass(self):
        self.provider.caching = False
        self.run_probe("--case", "q1/*opus-5-6*", "--case", "q4/openai/gpt-6.2-sol/*")
        self.assertNotIn("**pass**", self.report)
        self.assertIn("the first response reported no cache write", self.report)

    def test_rejected_native_form_is_a_failure_only_with_a_good_control(self):
        self.provider.native = False
        self.run_probe("--case", "q1/anthropic/claude-opus-5-6/*")
        self.assertEqual(self.report.count("**fail**: rejected, while the control"), 2)

    def test_early_end_is_recorded_and_rerun(self):
        self.provider.end_early = True
        self.run_probe("--case", "q4/openai/gpt-6.2-sol/single")
        self.assertIn("**inconclusive**: the turn ended without calling the new tool", self.report)
        self.assertIn("| no | yes | stop completed", self.report)
        self.assertIn("--case 'q4/openai/gpt-6.2-sol/single'", self.report)
        self.assertIn("None shown", self.section("`native` failures"))

    def test_bedrock_forms(self):
        case = f"q2/bedrock/{OPUS}/single"
        self.provider.bedrock_beta = False
        self.run_probe("--case", case)
        needs = self.section("Need `drop_block` added")
        self.assertIn("drop_block added (form without anthropic_beta): accepted, and the", needs)
        self.provider.bedrock_reports = False
        self.run_probe("--case", case)
        self.assertIn("the drop wasn't confirmed", self.section("Need `drop_block` added"))
        self.provider.bedrock_drop = False
        self.run_probe("--case", case)
        self.assertIn(OPUS, self.section("`drop_block` doesn't help"))
        self.provider.bedrock_consecutive = False
        self.run_probe("--case", "q3/*", "--model", "claude-opus-5-6")
        self.assertEqual(self.section("Bedrock turn order").count(
            "consecutive user turns are rejected; the merged form is accepted"), 2)

    def steps(self):
        lines = (self.artifacts / "exchanges.jsonl").read_text().splitlines()
        return [json.loads(line)["step"] for line in lines]

    def test_unanswered_bedrock_drop_is_inconclusive_and_rerun(self):
        case = f"q2/bedrock/{OPUS}/single"

        def busy(with_beta):
            def answer(_, body):
                extra = body["additionalModelRequestFields"]
                if "block_binding" in extra["thinking"] and ("anthropic_beta" in extra) == with_beta:
                    return 503, {"message": "busy"}
            return answer

        for with_beta, steps in ((True, ["first", "shipped"] + ["drop"] * 3),
                                 (False, ["first", "shipped", "drop"] + ["drop_without_beta"] * 3)):
            self.provider.bedrock_beta = with_beta
            self.provider.answer = busy(with_beta)
            self.run_probe("--case", case)
            self.assertEqual(self.steps(), steps)
            self.assertIn("**inconclusive**", self.report)
            self.assertIn(f"--case '{case}'", self.report)
            self.assertIn("None shown", self.section("`drop_block` doesn't help"))

    def test_malformed_credential_is_refused_without_showing_it(self):
        self.env["CLAUDE_API_KEY"] = f"first-half\n{SECRET}"
        self.run_probe("--case", "q1/anthropic/claude-opus-5-6/single")
        self.assertEqual(self.provider.requests, [])
        self.assertIn("the key value has a space, line break", self.report)
        for text in (self.report, self.stdout):
            self.assertNotIn("first-half", text)
            self.assertNotIn(SECRET, text)

    def test_unexpected_errors_are_shown_without_their_text(self):
        for name in ("http_request", "post"):
            with mock.patch.object(probe, name, side_effect=ValueError(repr(f"x\n{SECRET}y"))):
                self.run_probe("--case", "q1/anthropic/claude-opus-5-6/single")
            self.assertIn("ValueError", self.report)
            for text in (self.report, self.stdout):
                self.assertNotIn(SECRET, text)

    def test_unreadable_reply_is_charged_and_logged(self):
        for error, code in ((TypeError("surprise"), 0), (KeyboardInterrupt(), 130)):
            with mock.patch.object(probe, "parse_claude", side_effect=error):
                self.run_probe("--case", "q1/anthropic/claude-opus-5-6/single")
            self.assertEqual(self.code, code)
            self.assertEqual(self.steps(), ["first"])
            self.assertGreater(self.spent(), 1000)
            self.assertIn("1 request(s) reported no usage", self.report)
            self.assertIn("**inconclusive**", self.report)

    def test_cap_is_checked_before_a_retry(self):
        self.provider.fail["openai"] = (503, {"error": {"message": "busy"}})
        self.run_probe("--case", "q4/openai/gpt-6.2-sol/single", "--cap", "4000")
        self.assertEqual((self.code, len(self.provider.requests)), (3, 1))

    def test_bedrock_credentials_are_not_mixed(self):
        (self.home / "clients").mkdir()
        (self.home / "clients/bedrock.yaml").write_text(
            "access_key_id: YAMLID\nsecret_access_key: yaml-secret\nsession_token: yaml-token\n")

        def found(**env):
            redactor = probe.SafeRedactor({})
            creds = probe.Credentials({"HARNX_CONFIG_DIR": str(self.home), **env}, redactor)
            result = creds.get("bedrock")
            return result["id"], result["secret"], result["session"]

        self.assertEqual(found(BEDROCK_ACCESS_KEY_ID="e", BEDROCK_SECRET_ACCESS_KEY="s"),
                         ("e", "s", None))
        self.assertEqual(found(BEDROCK_ACCESS_KEY_ID="e", AWS_SESSION_TOKEN="t"),
                         ("YAMLID", "yaml-secret", "yaml-token"))

    def test_anthropic_environment_comes_before_config(self):
        (self.home / "clients").mkdir()
        (self.home / "clients/claude.yaml").write_text("api_key: yaml-key\n")

        def found(**env):
            env = {"HARNX_CONFIG_DIR": str(self.home), **env}
            return probe.Credentials(env, probe.SafeRedactor({})).get("anthropic")["key"]

        self.assertEqual(found(CLAUDE_API_KEY="claude-env", ANTHROPIC_API_KEY="anthropic-env"),
                         "claude-env")
        self.assertEqual(found(ANTHROPIC_API_KEY="anthropic-env"), "anthropic-env")
        self.assertEqual(found(), "yaml-key")

    def test_empty_optional_credentials_are_omitted(self):
        bedrock = probe.Credentials({"HARNX_CONFIG_DIR": str(self.home),
                                    "AWS_ACCESS_KEY_ID": "id", "AWS_SECRET_ACCESS_KEY": "secret",
                                    "AWS_SESSION_TOKEN": ""}, probe.SafeRedactor({})).get("bedrock")
        case = probe.Case(2, "bedrock", "us.anthropic.claude-opus-5-6", "single")
        _, headers, _ = probe.http_request(case, probe.Request({}, model=case.model), bedrock)
        self.assertIsNone(bedrock["session"])
        self.assertNotIn("x-amz-security-token", headers)

        (self.home / "clients").mkdir()
        (self.home / "clients/openai.yaml").write_text('organization_id: ""\n')
        openai = probe.Credentials(self.env, probe.SafeRedactor({})).get("openai")
        case = probe.Case(4, "openai", "gpt-6.2-sol", "single")
        _, headers, _ = probe.http_request(case, probe.Request({}, model=case.model), openai)
        self.assertIsNone(openai["organization"])
        self.assertNotIn("openai-organization", headers)


class DryRunTests(unittest.TestCase):
    def test_no_network_credentials_or_files(self):
        def forbidden(*_, **__):
            raise AssertionError("the dry run must stay offline")

        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.object(probe, "credential_env", forbidden), \
                mock.patch.object(probe, "post", forbidden), \
                mock.patch.object(probe, "load_catalog", lambda: CATALOG), \
                mock.patch("socket.socket", forbidden), \
                mock.patch.object(probe.subprocess, "run", forbidden), \
                contextlib.redirect_stdout(io.StringIO()) as stdout:
            output = Path(directory) / "out"
            self.assertEqual(probe.main(["--dry-run", "--output-dir", str(output)]), 0)
            self.assertFalse(output.exists())
        self.assertIn("q2/anthropic/claude-fable-5-1/single: first", stdout.getvalue())
        self.assertIn("Estimated input tokens", stdout.getvalue())

    def test_models_without_thinking_are_left_out_of_question_2(self):
        with mock.patch.object(probe, "load_catalog", lambda: CATALOG), \
                contextlib.redirect_stdout(io.StringIO()) as stdout:
            self.assertEqual(probe.main(["--dry-run", "--model", "claude-haiku-4-5"]), 0)
        self.assertIn("q1/anthropic/claude-haiku-4-5/single", stdout.getvalue())
        self.assertNotIn("q2/", stdout.getvalue())
        cases = probe.select_cases(probe.parse_args(["--model", "claude-haiku-4-5"]), CATALOG)
        line = next(line for line in probe.untested_models(cases, CATALOG)
                    if line.startswith("- Question 2, anthropic:"))
        self.assertIn("claude-haiku-4-5", line)

    def test_default_run_fits_even_if_everything_conditional_is_needed(self):
        args = probe.parse_args([])
        with contextlib.redirect_stdout(io.StringIO()):
            maximum = probe.print_projection(probe.select_cases(args, CATALOG), CATALOG, args.cap)
        self.assertLessEqual(maximum, args.cap)

    def test_shared_limit_bounds_the_cap(self):
        self.assertEqual(probe.parse_args(["--already-used", "700000"]).cap, 300_000)
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            probe.parse_args(["--cap", "900000", "--already-used", "200000"])


class RequestTests(unittest.TestCase):
    def build(self, question, route, model, mode="single", steps=()):
        name = probe.catalog_name(route, model, CATALOG)
        self.case = probe.Case(question, route, name, mode)
        entry = CATALOG[probe.CATALOG[route]][name]
        chat = probe.conversation(self.case, "ab" * 16)
        first = probe.first_request(self.case, entry, chat)
        before = copy.deepcopy(first)
        calls = [("id0", "skill", {"name": "release"})]
        if mode == "parallel":
            calls += [("id1", "lookup_ticket", {}), ("id2", "skill", {"name": "announce"})]
        reply = probe.Reply(200, calls=calls, replay=[{"replayed": True}])
        made = [probe.next_request(self.case, first, chat, reply, step) for step in steps]
        self.assertEqual(first, before)
        return first, *made

    def test_shipped_patches_match_jq(self):
        command = shutil.which("jaq") or shutil.which("jq")
        if not command:
            self.skipTest("needs jaq or jq")
        # The one test that reads the real models.yaml: the probe must understand its patches.
        patches = {patch for catalog in (CATALOG, probe.load_catalog())
                   for _, route, models, _ in probe.DEFAULT_PLAN for model in models
                   for patch in catalog[probe.CATALOG[route]][
                       probe.catalog_name(route, model, catalog)].get("patches", [])}
        for patch in patches:
            start = {"body": {"temperature": 1, "top_p": 1, "inferenceConfig": {
                "maxTokens": 5, "temperature": 1, "topP": 1}}, "headers": {}}
            done = subprocess.run([command, "-c", patch], input=json.dumps(start), text=True,
                                  capture_output=True, check=True)
            request = probe.Request(copy.deepcopy(start["body"]))
            probe.apply_patch(patch, request)
            self.assertEqual({"body": request.body, "headers": request.headers},
                             json.loads(done.stdout))

    def test_unknown_patch_syntax_is_an_error(self):
        for patch in (".body.a |= 1", '.body.a = {"b": .c}', "if . then . end"):
            with self.assertRaises(probe.SetupError):
                probe.apply_patch(patch, probe.Request({}))

    def test_claude_native(self):
        first, native, control = self.build(
            1, "anthropic", "claude-opus-5-6", "parallel", ("native", "control"))
        self.assertEqual(first.body["cache_control"], {"type": "ephemeral"})
        self.assertEqual(first.headers["anthropic-beta"], probe.BETA)
        self.assertEqual(first.body["thinking"]["block_binding"], probe.DROP)
        self.assertEqual([item.get("defer_loading") for item in first.body["tools"]],
                         [None, None, True, True])
        for later in (native, control):
            for key in ("tools", "system", "thinking", "cache_control"):
                self.assertEqual(later.body[key], first.body[key])
            self.assertEqual(later.body["messages"][0], first.body["messages"][0])
            self.assertEqual([item["role"] for item in later.body["messages"]],
                             ["user", "assistant", "user", "user"])
        results = native.body["messages"][2]["content"]
        self.assertEqual([item["type"] for item in results],
                         ["tool_result"] * 3 + ["text"] * 2)
        self.assertEqual(results[0]["content"],
                         [{"type": "tool_reference", "tool_name": "release_publish"}])
        self.assertIsInstance(results[1]["content"], str)
        self.assertNotIn("tool_reference", json.dumps(control.body))

    def test_claude_changed_tools(self):
        for model, shipped_drop in (("claude-opus-5-6", True), ("claude-opus-5-5", False)):
            first, shipped, drop, control = self.build(
                2, "anthropic", model, steps=("shipped", "drop", "control"))
            self.assertEqual(shipped.body["tools"][:-1], first.body["tools"])
            self.assertEqual(shipped.body["tools"][-1]["name"], "release_publish")
            self.assertNotIn("defer_loading", json.dumps(shipped.body))
            self.assertEqual("block_binding" in shipped.body["thinking"], shipped_drop)
            self.assertEqual(shipped.headers, first.headers)
            self.assertEqual(drop.body["thinking"]["block_binding"], probe.DROP)
            self.assertEqual(drop.headers["anthropic-beta"], probe.BETA)
            for key in ("tools", "thinking"):
                self.assertEqual(control.body[key], first.body[key])
            steps = [step for step, _ in probe.planned_steps(
                self.case, CATALOG["claude"][model])]
            self.assertEqual(steps, ["shipped", "control"] if shipped_drop
                             else ["shipped", "drop", "control"])

    def test_bedrock_changed_tools(self):
        first, shipped, drop, no_beta = self.build(
            2, "bedrock", "claude-opus-5-6", steps=("shipped", "drop", "drop_without_beta"))
        self.assertEqual(first.model, "us.anthropic.claude-opus-5-6")
        self.assertNotIn("model", first.body)
        self.assertEqual(first.body["inferenceConfig"], {"maxTokens": probe.FIRST_OUTPUT})
        fields = first.body["additionalModelRequestFields"]
        self.assertEqual(fields, {"thinking": {"type": "adaptive", "display": "summarized"}})
        self.assertEqual(shipped.body["additionalModelRequestFields"], fields)
        self.assertEqual(shipped.body["toolConfig"]["tools"][-1]["toolSpec"]["name"],
                         "release_publish")
        self.assertEqual(len(shipped.body["messages"]), 3)
        fields = drop.body["additionalModelRequestFields"]
        self.assertEqual(fields["anthropic_beta"], [probe.BETA])
        self.assertEqual(fields["thinking"]["block_binding"], probe.DROP)
        self.assertEqual(no_beta.body["additionalModelRequestFields"],
                         {"thinking": fields["thinking"]})
        for request in (drop, no_beta):
            self.assertEqual(request.body["additionalModelResponseFieldPaths"],
                             ["/input_transformations"])
        self.assertNotIn("additionalModelResponseFieldPaths", shipped.body)

    def test_bedrock_turn_order(self):
        first, consecutive, merged, control = self.build(
            3, "bedrock", "claude-opus-5-6", "parallel", ("consecutive", "merged", "control"))
        self.assertEqual([item["role"] for item in consecutive.body["messages"]],
                         ["user", "assistant", "user", "user"])
        self.assertEqual([next(iter(item)) for item in merged.body["messages"][2]["content"]],
                         ["toolResult"] * 3 + ["text"])
        self.assertEqual(len(control.body["messages"][2]["content"]), 3)
        for later in (consecutive, merged, control):
            self.assertEqual(later.body["toolConfig"], first.body["toolConfig"])

    def test_openai_and_codex(self):
        for route in ("openai", "codex"):
            first, later, control = self.build(4, route, "gpt-6.2-sol", "parallel",
                                               ("additional_tools", "control"))
            self.assertIs(first.body["store"], False)
            self.assertEqual(first.body["reasoning"], {"summary": "auto"})
            self.assertEqual(first.body["input"][0]["role"], "developer")
            self.assertNotIn("release_publish", json.dumps(first.body))
            self.assertEqual("max_output_tokens" in first.body, route == "openai")
            self.assertEqual("stream" in first.body, route == "codex")
            for key in ("tools", "include", "reasoning"):
                self.assertEqual(later.body[key], first.body[key])
            added = later.body["input"][len(first.body["input"]) + 1:]
            self.assertEqual([item["type"] for item in added],
                             ["function_call_output"] * 3 + ["additional_tools", "message"])
            self.assertEqual(added[3]["role"], "developer")
            self.assertEqual([item["name"] for item in added[3]["tools"]],
                             ["release_publish", "release_announce"])
            self.assertTrue(all(item["strict"] and not item["parameters"]["additionalProperties"]
                                for item in added[3]["tools"]))
            self.assertNotIn("additional_tools", json.dumps(control.body))
        first, = self.build(4, "openai", "gpt-5.6-sol")
        self.assertIn("Workspace", first.body["instructions"])
        self.assertEqual(len(first.body["input"]), 1)

    def test_vertex(self):
        first, native = self.build(5, "vertex", "claude-sonnet-5-6", steps=("native",))
        self.assertNotIn("model", first.body)
        self.assertIs(native.body["stream"], False)
        self.assertEqual(native.body["anthropic_version"], "vertex-2023-10-16")
        self.assertIn("tool_reference", json.dumps(native.body))
        creds = {"key": "token", "project": "p", "region": "global"}
        url, headers, _ = probe.http_request(self.case, first, creds)
        self.assertEqual(url, "https://aiplatform.googleapis.com/v1/projects/p/locations/global"
                         "/publishers/anthropic/models/claude-sonnet-5-6:streamRawPredict")
        self.assertEqual(headers["authorization"], "Bearer token")
        url, *_ = probe.http_request(self.case, first, {**creds, "region": "us-east5"})
        self.assertTrue(url.startswith("https://us-east5-aiplatform.googleapis.com/"))

    def test_prompts_are_unique_from_the_first_tool(self):
        case = probe.Case(1, "anthropic", "claude-opus-5-6", "single")
        one, two = (probe.conversation(case, nonce) for nonce in ("1" * 32, "2" * 32))
        self.assertNotEqual(one["tools"][0], two["tools"][0])
        self.assertNotEqual(one["system"][:60], two["system"][:60])

    def test_aws_signature_matches_the_published_vector(self):
        creds = {"id": "AKIDEXAMPLE", "secret": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
                 "region": "us-east-1"}
        now = dt.datetime(2015, 8, 30, 12, 36)
        headers = probe.sign_aws(creds, "POST", "https://example.amazonaws.com/", {}, b"", now,
                                 service="service")
        self.assertTrue(headers["authorization"].endswith(
            "5da7c1a2acd57cee7505fc6676e4e544621c30862966e37dddb68e92efbe5d6b"))


class AccountingTests(unittest.TestCase):
    def test_totals_include_cached_tokens(self):
        claude = probe.parse_claude({"usage": {
            "input_tokens": 5, "cache_creation_input_tokens": 10,
            "cache_read_input_tokens": 100, "output_tokens": 1}})
        bedrock = probe.parse_bedrock({"usage": {
            "inputTokens": 5, "cacheWriteInputTokens": 10, "cacheReadInputTokens": 100}})
        openai = probe.parse_openai({"status": "completed", "usage": {
            "input_tokens": 115, "input_tokens_details": {
                "cached_tokens": 100, "cache_write_tokens": 10}}})
        for reply in (claude, bedrock, openai):
            self.assertEqual((reply.total, reply.write, reply.read), (115, 10, 100))
        self.assertIsNone(probe.parse_claude({"content": []}).total)

    def test_budget(self):
        budget = probe.Budget(1000)
        budget.record(100, probe.Reply(200, total=300))  # Estimates were three times too low.
        with self.assertRaises(probe.BudgetStop):
            budget.check(250)
        budget.record(100, probe.Reply(400, error="no"))
        self.assertEqual((budget.spent, budget.guessed), (300, 0))
        budget.record(100, probe.Reply(0, error="timeout"))
        self.assertEqual((budget.spent, budget.guessed), (600, 1))

    def test_codex_stream_errors(self):
        case = probe.Case(4, "codex", "gpt-6.2-sol", "single")
        bad = {"type": "invalid_request_error", "message": "nope"}
        quota = {"code": "insufficient_quota", "message": "pay up"}
        for event, header, text, rejected, stops in (
            ({"type": "response.failed", "response": {"status": "failed", "error": bad}}, "",
             "invalid_request_error: nope", True, False),
            ({"type": "error", "error": quota}, "", "insufficient_quota: pay up", False, True),
            ({"type": "error", **{**bad, "type": "error"}}, "", "nope", False, False),
            ({"error": bad}, "response.error", "invalid_request_error: nope", True, False),
            ({"type": "response.incomplete", "response": {
                "status": "incomplete", "incomplete_details": {"reason": "content_filter"}}}, "",
             "content_filter", False, False),
            ({"type": "response.created"}, "", "without a final response", False, False),
        ):
            reply, _ = probe.parse_reply(case, 200, f"event: {header}\ndata: {json.dumps(event)}\n\n")
            with self.subTest(text=text, header=header):
                self.assertFalse(reply.ok)
                self.assertIn(text, reply.error)
                self.assertEqual((reply.rejected, probe.route_failure(reply)), (rejected, stops))

    def test_timeout_covers_a_stream_that_keeps_sending(self):
        class Dribble(BaseHTTPRequestHandler):
            def do_POST(self):
                self.send_response(200)
                self.end_headers()
                with contextlib.suppress(OSError):
                    for _ in range(100):
                        self.wfile.write(b"data: {}\n")
                        time.sleep(0.05)

            def log_message(self, *_):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Dribble)
        server.daemon_threads = True
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        began = time.monotonic()
        status, _, text = probe.post(f"http://127.0.0.1:{server.server_port}/", {}, b"{}", 0.5)
        self.assertEqual((status, text), (0, "TimeoutError"))
        self.assertLess(time.monotonic() - began, 3)

    def test_failure_patterns(self):
        def reply(status, error):
            return probe.Reply(status, error=error)

        for status, text in ((401, ""), (403, "The security token included in the request is expired"),
                             (400, "ExpiredTokenException"), (429, "insufficient_quota: pay"),
                             (400, "Your credit balance is too low")):
            self.assertTrue(probe.route_failure(reply(status, text)), text)
        for status, text in ((400, "the cache entry expired"), (503, "billing service is down"),
                             (0, "TimeoutError")):
            self.assertFalse(probe.route_failure(reply(status, text)), text)
        for status, text in ((404, ""), (403, ""), (400, "The provided model identifier is invalid."),
                             (400, "The model `gpt-x` does not exist or you do not have access to it"),
                             (400, "The 'gpt-x' model is not supported when using Codex")):
            self.assertTrue(probe.unavailable(reply(status, text)), text)
        for status, text in ((503, "model: x is not available"),
                             (400, "tool_reference for this model is not supported"),
                             (400, "thinking.type: this field does not exist")):
            self.assertFalse(probe.unavailable(reply(status, text)), text)

    def test_redactor_keeps_ordinary_text(self):
        redactor = probe.SafeRedactor({"MAX_TOKENS": "4000000000", "API_KEY": SECRET})
        text = "user-provided 4000000000 claude-opus-5-6 [Runtime note]"
        self.assertEqual(redactor.text(text), text)
        self.assertNotIn("4f9", redactor.text("org-4f9abcDEF01 is out of quota"))


class VerdictTests(unittest.TestCase):
    case = probe.Case(1, "anthropic", "claude-opus-5-6", "single")
    load = ("l", "skill", {"name": "release"})
    first = probe.Reply(200, total=1000, write=900, read=0, calls=[load])
    used = [("a", "release_publish", {})]

    def native(self, main, control=None, first=None):
        return probe.judge_native(self.case, first or self.first, main, control)

    def later(self, **changes):
        return probe.Reply(**{"status": 200, "total": 1200, "write": 200, "read": 900,
                              "calls": self.used, "stop": "tool_use", **changes})

    def test_pass(self):
        self.assertEqual(self.native(self.later())[0], "pass")

    def test_only_tools_loaded_by_the_first_reply_count(self):
        other = ("b", "release_announce", {})
        for calls in ([other], [*self.used, other]):
            main = self.later(calls=calls)
            verdict, reason = self.native(main)
            self.assertEqual(verdict, "inconclusive")
            self.assertIn("release_announce, which wasn't loaded", reason)
            self.assertFalse(probe.wants_control(self.case, self.first, self.later(
                calls=calls, read=0)))
        both = probe.Reply(**{**vars(self.first), "calls": [
            self.load, ("m", "skill", {"name": "announce"})]})
        self.assertEqual(self.native(self.later(calls=[other]), first=both)[0], "pass")
        result = probe.Result(self.case, "inconclusive", steps=[
            ("t", "first", self.first), ("t", "native", self.later(calls=[other]))])
        report = probe.render_report(
            [result], probe.Budget(1), probe.parse_args([]), [], "finished")
        row = next(line for line in report.splitlines() if "| native:" in line)
        self.assertEqual(row.split(" | ")[7], "no")

    def test_false_cache_claims_are_inconclusive(self):
        for changes, reason in (
            ({"write": 0}, "no cache write"), ({"read": 900}, "already read"),
            ({"total": 300}, "under the model's cache minimum"), ({"total": None}, "no usage"),
        ):
            first = probe.Reply(**{**vars(self.first), **changes})
            verdict, text = self.native(self.later(), first=first)
            self.assertEqual(verdict, "inconclusive")
            self.assertIn(reason, text)

    def test_cache_miss_needs_a_control_to_blame_the_provider(self):
        miss = self.later(read=100)
        self.assertTrue(probe.wants_control(self.case, self.first, miss))
        for main, first in ((self.later(), self.first), (self.later(read=0, calls=[]), self.first),
                            (miss, probe.Reply(**{**vars(self.first), "read": 900})),
                            (probe.Reply(503, error="busy"), self.first),
                            (self.later(read=0, total=None), self.first)):
            self.assertFalse(probe.wants_control(self.case, first, main))
        self.assertEqual(self.native(self.later(total=None))[0], "inconclusive")
        self.assertEqual(self.native(miss, self.later())[0], "fail")
        self.assertEqual(self.native(miss, self.later(read=0))[0], "inconclusive")
        self.assertEqual(self.native(miss)[0], "inconclusive")

    def test_rejection_needs_a_control_to_blame_the_provider(self):
        rejected = probe.Reply(400, error="no")
        self.assertEqual(self.native(rejected, self.later())[0], "fail")
        self.assertEqual(self.native(rejected, rejected)[0], "inconclusive")
        self.assertEqual(self.native(probe.Reply(529, error="busy"))[0], "inconclusive")

    def test_turn_endings(self):
        self.assertEqual(self.native(self.later(calls=[], stop="end_turn"))[0], "inconclusive")
        self.assertEqual(self.native(self.later(calls=[], stop="max_tokens"))[0], "inconclusive")
        self.assertEqual(self.native(self.later(transformations=[{"type": "x"}]))[0], "fail")

    def test_first_turn_prerequisites(self):
        load = ("a", "skill", {"name": "release"})
        check = probe.first_problem
        self.assertEqual(check(self.case, probe.Reply(200, thinking=1, calls=[load]), True), "")
        for reply in (probe.Reply(200, calls=[load]), probe.Reply(200, thinking=1),
                      probe.Reply(200, thinking=1, calls=[("a", "skill", {"name": "other"})]),
                      probe.Reply(200, thinking=1, calls=[load, load])):
            self.assertTrue(check(self.case, reply, True))
        parallel = probe.Case(1, "anthropic", "claude-opus-5-6", "parallel")
        announce = ("b", "skill", {"name": "announce"})
        lookup = ("c", "lookup_ticket", {})
        for calls, complete in (
            ([load, announce, lookup], True), ([load], False), ([load, announce], False),
            ([load, lookup], False), ([load, load, lookup], False),
        ):
            reply = probe.Reply(200, thinking=1, calls=calls)
            self.assertEqual(not check(parallel, reply, True), complete, calls)

    def test_binding(self):
        good, bad, busy = probe.Reply(200), probe.Reply(400, error="nope"), probe.Reply(503)
        bound = probe.Reply(400, error=MISMATCH)
        dropped = probe.Reply(200, transformations=[{"type": "thinking_dropped"}])
        for shipped_drop, replies, expected, text in (
            (True, {"shipped": dropped}, "works", "lists the dropped"),
            (True, {"shipped": good}, "works", "wasn't confirmed"),
            (True, {"shipped": bound}, "no_help", "rejected"),
            (True, {"shipped": bad, "control": good}, "no_help", "nope"),
            (True, {"shipped": bad, "control": bad}, "", "control"),
            (True, {"shipped": bad, "control": busy}, "", "control request got no"),
            (True, {"shipped": busy}, "", "shipped request got no"),
            (False, {"shipped": bound, "drop": dropped}, "needs", "lists the dropped"),
            (False, {"shipped": bound, "drop": good}, "needs", "wasn't confirmed"),
            (False, {"shipped": bound, "drop": bad, "drop_without_beta": good}, "needs", "form"),
            (False, {"shipped": bad, "drop": good, "control": bad}, "", "control"),
            (False, {"shipped": bound, "drop": bad}, "no_help", "nope"),
            (False, {"shipped": bound, "drop": busy}, "", "drop request got no"),
            (False, {"shipped": bound, "drop": bad, "drop_without_beta": busy}, "",
             "drop_without_beta request got no"),
            (False, {"shipped": good, "drop": dropped}, "accepted", "lists the dropped"),
            (False, {"shipped": good, "drop": bad}, "accepted", "rejected: nope"),
        ):
            verdict, category, reason = probe.judge_binding(shipped_drop, replies)
            with self.subTest(reason=reason):
                self.assertEqual(category, expected)
                self.assertIn(text, reason)
                self.assertEqual(verdict == "inconclusive", not expected)

    def test_binding_control_is_sent_only_for_an_unexplained_rejection(self):
        good, bad = probe.Reply(200), probe.Reply(400, error="nope")
        for replies, wanted in (
            ({"shipped": bad}, True), ({"shipped": good, "drop": bad}, False),
            ({"shipped": probe.Reply(400, error=MISMATCH)}, False),
            ({"shipped": bad, "drop": probe.Reply(503)}, False),
        ):
            self.assertEqual(probe.wants_binding_control(replies), wanted)

    def test_turn_order(self):
        good, bad = probe.Reply(200), probe.Reply(400, error="no")
        for consecutive, merged, control, expected in (
            (good, good, None, "pass"), (bad, good, None, "fail"), (bad, bad, good, "fail"),
            (bad, bad, bad, "inconclusive"), (bad, probe.Reply(503), None, "inconclusive"),
            (probe.Reply(500), good, None, "inconclusive"),
        ):
            replies = {"consecutive": consecutive, "merged": merged, "control": control}
            self.assertEqual(probe.judge_turns(replies)[0], expected)

    def test_native_list_needs_both_modes(self):
        single = probe.Result(self.case, "pass")
        parallel = probe.Result(probe.Case(1, "anthropic", self.case.model, "parallel"), "pass")
        self.assertEqual(probe.native_models([single]), [])
        self.assertEqual(probe.native_models([single, parallel]), ["anthropic: claude-opus-5-6"])


if __name__ == "__main__":
    unittest.main()
