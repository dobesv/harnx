#!/usr/bin/env python3
"""Ask providers what happens when a tool becomes available mid-conversation.

Usage (from the checkout root, OUTSIDE the agent sandbox; this spends money):
    python3 scripts/probe_late_tools.py --dry-run     # plan only; free, offline
    python3 scripts/probe_late_tools.py               # every case
    python3 scripts/probe_late_tools.py --case 'q2/bedrock/*'
    python3 scripts/probe_late_tools.py --model claude-opus-5-6 --already-used 350000
    python3 scripts/probe_late_tools.py --case 'q4/openai/gpt-6.2-sol/*'

Questions:
  1 Anthropic: deferred tools loaded by a tool_reference-only result
  2 Anthropic and Bedrock: tool list changes while signed thinking is replayed,
    with the settings shipped in models.yaml, and with drop_block added if absent
  3 Bedrock Converse: two consecutive user turns after a tool result, then merged
  4 OpenAI Responses and Codex: additional_tools after the function outputs
  5 Vertex Claude: question 1 again. The probe adds the cache_control setting from
    harnx's packaged Anthropic client; a stock vertexai client doesn't send it.

Each case is a real conversation: the model calls `skill`, and the next request
replays what it returned. A 200 alone never proves caching: that needs a cache
write on the first request and a read after the load. A failed prerequisite makes
a case inconclusive.

Requires Python 3.10+ and PyYAML (scripts/requirements.txt); no harnx build.
Credentials come from the environment plus ~/.local/share/harnx/.env if present,
then from the harnx client config (clients/<name>.yaml). A route without them is
skipped and listed as untested:
  anthropic  CLAUDE_API_KEY, ANTHROPIC_API_KEY, or api_key in claude.yaml
  openai     OPENAI_API_KEY, or api_key in openai.yaml
  bedrock    BEDROCK_ACCESS_KEY_ID + BEDROCK_SECRET_ACCESS_KEY, the same fields in
             bedrock.yaml, AWS_ACCESS_KEY_ID + AWS_SECRET_ACCESS_KEY, whatever
             `aws configure export-credentials` returns (run `aws sso login`
             first; AWS_PROFILE works), or a Bedrock API key in BEDROCK_API_KEY or
             AWS_BEARER_TOKEN_BEDROCK. Region: --region, BEDROCK_REGION,
             bedrock.yaml, AWS_REGION, AWS_DEFAULT_REGION, else us-east-1.
             Keys and session token always come from the same source.
  codex      CODEX_AUTH_FILE or ~/.codex/auth.json. The token isn't refreshed
             here; after an HTTP 401, run `codex` once and try again.
  vertex     VERTEXAI_PROJECT_ID + VERTEXAI_LOCATION (or vertexai.yaml) and a token
             from `gcloud auth application-default print-access-token`
Requests go to the official endpoints only; api_base overrides are ignored.

Spending: --cap (default 600000) limits this run's input tokens, cached ones
included, and is checked against a deliberately high estimate before every request.
Tasks T12 and T13 share a 1,000,000 limit with this probe, so give reruns
--already-used. Output is capped per request, except on Codex, which doesn't accept
a cap. --timeout-secs bounds each whole request. At most two retries, only for 429,
503 and 529. If a model skips thinking or a
call, its first request is repeated once, at most eight times in a run.

Writes probe-late-tools-<UTC>.md and a private directory with exchanges.jsonl to
--output-dir (default: tmp/ in the checkout, which git ignores). Both are updated
as the run goes, so an interrupted run keeps its results. Known credentials, account
IDs and opaque signatures are removed, but inspect both before sharing.
Exit codes: 0 finished (read the report for verdicts), 1 setup error, 3 stopped at
the cap, 130 interrupted.
"""

import argparse
import base64
import copy
from dataclasses import dataclass, field as dataclass_field
import datetime as dt
import fnmatch
import hashlib
import hmac
import http.client
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time
import traceback
import urllib.error
import urllib.request
from urllib.parse import quote, urlsplit
import uuid

import yaml

if __package__:
    from .probe_reasoning_summaries import (
        ROOT, Redactor, config_dir, credential_env, field, object_list,
    )
else:
    from probe_reasoning_summaries import (
        ROOT, Redactor, config_dir, credential_env, field, object_list,
    )

SHARED_LIMIT = 1_000_000
BETA = "thinking-binding-controls-2026-08-01"
DROP = {"prefix_mismatch_behavior": "drop_block"}
FIRST_OUTPUT, NEXT_OUTPUT = 8000, 4000
REPEATS = 8  # Turn 1 repeats allowed in a run, when a model skips thinking or a call.
ENDPOINTS = {
    "anthropic": "https://api.anthropic.com/v1/messages",
    "bedrock": "https://bedrock-runtime.{region}.amazonaws.com/model/{model}/converse",
    "openai": "https://api.openai.com/v1/responses",
    "codex": "https://chatgpt.com/backend-api/codex/responses",
    "vertex": "https://{host}/v1/projects/{project}/locations/{region}"
              "/publishers/anthropic/models/{model}:streamRawPredict",
}
CATALOG = {"anthropic": "claude", "bedrock": "bedrock", "openai": "openai",
           "codex": "openai", "vertex": "vertexai"}

# Families whose signed thinking is bound to the conversation before it.
PRESERVED = [f"claude-{name}" for name in (
    "fable-5-1", "fable-5-2", "mythos-5-1", "mythos-5-2", "opus-5-5", "opus-5-6",
    "sonnet-5-5", "sonnet-5-6", "haiku-5-5")]
# (question, route, models, modes), most useful first in case the cap stops the run.
DEFAULT_PLAN = [
    (2, "anthropic", PRESERVED, ("single",)),
    (1, "anthropic", PRESERVED + ["claude-opus-5"], ("single", "parallel")),
    (2, "bedrock", PRESERVED, ("single",)),
    (3, "bedrock", ["claude-sonnet-5-6", "claude-haiku-5-5"], ("single", "parallel")),
    (4, "openai", ["gpt-6.2-sol", "gpt-6.3-astra", "gpt-6.2-astra", "gpt-6.1-sol",
                   "gpt-6-luna", "gpt-5.6-sol"], ("single", "parallel")),
    (5, "vertex", ["claude-sonnet-5-6"], ("single", "parallel")),
    (4, "codex", ["gpt-6.2-sol"], ("single", "parallel")),
]
CACHE_QUESTIONS = (1, 4, 5)
# Follow-up requests by question: (step, sent only when an earlier result calls for it).
STEPS = {
    1: [("native", False), ("control", True)],
    3: [("consecutive", False), ("merged", False), ("control", True)],
    4: [("additional_tools", False), ("control", True)],
    5: [("native", False), ("control", True)],
}
SHAPES = {
    "first": "the model is asked to call `skill`",
    "native": "deferred tools; results hold only tool_reference; confirmation text; "
              "separate user message",
    "additional_tools": "function outputs, additional_tools (role developer), user message; "
                        "top-level tools unchanged",
    "shipped": "new tool added to the list, thinking replayed, shipped settings",
    "drop": "same, drop_block added",
    "drop_without_beta": "same, drop_block added without anthropic_beta",
    "consecutive": "tool results, then a second consecutive user turn",
    "merged": "tool results and instructions merged into one user turn",
}
CONTROLS = {
    1: "same conversation, plain string results, no tool loaded",
    2: "same conversation and shipped settings, tool list unchanged",
    3: "tool results only, no instructions",
    4: "same conversation without additional_tools",
    5: "same conversation, plain string results, no tool loaded",
}


class SetupError(Exception):
    """The run can't start, or a route has no usable credentials."""


class BudgetStop(Exception):
    """The next request might exceed the input token cap."""


class RouteStop(Exception):
    """A route-wide failure such as a rejected credential or an empty account."""


@dataclass(frozen=True)
class Case:
    question: int
    route: str
    model: str
    mode: str

    @property
    def id(self):
        return f"q{self.question}/{self.route}/{self.model}/{self.mode}"

    @property
    def family(self):
        return {"bedrock": "bedrock", "openai": "openai", "codex": "openai"}.get(
            self.route, "claude")


@dataclass
class Request:
    body: dict
    headers: dict = dataclass_field(default_factory=dict)
    model: str = ""  # Wire model ID, for routes that put it in the URL.


@dataclass
class Reply:
    """One response, with each provider's usage counters made comparable."""
    status: int = 0
    error: str = ""
    total: int | None = None  # All input tokens, cached ones included.
    write: int | None = None
    read: int | None = None
    output: int | None = None
    stop: str = ""
    calls: list = dataclass_field(default_factory=list)  # (id, name, arguments)
    thinking: int = 0
    replay: list = dataclass_field(default_factory=list)
    transformations: list | None = None
    note: str = ""
    refused: bool = False  # A stream that started with 200 and then refused the request.

    @property
    def ok(self):
        return self.status == 200 and not self.error

    @property
    def rejected(self):
        """The provider refused the request itself, rather than failing to serve it."""
        return self.refused or self.status in (400, 413, 422)

    @property
    def answered(self):
        """False for throttling, server errors and timeouts, which prove nothing."""
        return self.ok or self.rejected

    def called(self, tools):
        return any(name in tools for _, name, _ in self.calls)

    @property
    def ended_early(self):
        return self.ok and not self.calls and self.stop in ("end_turn", "completed")


@dataclass
class Result:
    case: Case
    verdict: str = "skipped"
    reason: str = "not reached"
    # For question 2: works, needs, no_help, accepted.
    drop: str = ""
    steps: list = dataclass_field(default_factory=list)  # (time, step, Reply)


# --- Model settings -----------------------------------------------------------

def load_catalog():
    data = yaml.safe_load((ROOT / "crates/harnx/models.yaml").read_text())
    return {entry["provider"]: {model["name"]: model for model in entry["models"]}
            for entry in data}


def split_filters(patch):
    """Split a jaq pipeline at its top-level pipes."""
    parts, depth, quoted, start = [], 0, False, 0
    for index, char in enumerate(patch):
        if char == '"':
            quoted = not quoted
        elif not quoted:
            depth += (char in "([{") - (char in ")]}")
            if char == "|" and depth == 0:
                parts.append(patch[start:index].strip())
                start = index + 1
    return parts + [patch[start:].strip()]


def apply_patch(patch, request):
    """Apply a shipped patch. Unknown syntax fails instead of probing wrong settings."""
    for part in split_filters(patch):
        if match := re.fullmatch(r"del\(\.body\.(\w+)\)", part):
            request.body.pop(match[1], None)
        elif part == (".body.inferenceConfig = ((.body.inferenceConfig // {})"
                      " | del(.temperature) | del(.topP))"):
            config = request.body.setdefault("inferenceConfig", {})
            config.pop("temperature", None)
            config.pop("topP", None)
        elif match := re.fullmatch(r"\.body\.(\w+) = (\{.*\})", part):
            try:
                value = json.loads(match[2])
            except ValueError:
                raise SetupError(f"Unsupported models.yaml patch: {part}") from None
            if match[1] == "inferenceConfig":  # Keep our output limit.
                value = {**request.body.get("inferenceConfig", {}), **value}
            request.body[match[1]] = value
        elif match := re.fullmatch(
                r'\.headers \+= \{"anthropic-beta":\(\[\.headers\["anthropic-beta"\] // empty, '
                r'"([\w-]+)"\] \| join\(","\)\)\}', part):
            add_beta(request, match[1])
        else:
            raise SetupError(f"Unsupported models.yaml patch: {part}")


def add_beta(request, beta):
    values = [item for item in request.headers.get("anthropic-beta", "").split(",") if item]
    if beta not in values:
        request.headers["anthropic-beta"] = ",".join(values + [beta])


def thinking_settings(case, request):
    holder = request.body
    if case.family == "bedrock":
        holder = request.body.get("additionalModelRequestFields", {})
    return holder.get("thinking")


def ships_drop(case, entry):
    return any('"drop_block"' in patch for patch in entry.get("patches", []))


def cache_minimum(model):
    """Smallest cacheable prompt, from the providers' caching guides:
    platform.claude.com/docs/en/build-with-claude/prompt-caching and
    developers.openai.com/api/docs/guides/prompt-caching."""
    if model.startswith("gpt-"):
        return 1024
    if re.search(r"opus-4-[56]|haiku-4-5", model):
        return 4096
    if re.search(r"opus-4-7|mythos-preview", model):
        return 2048
    if re.search(r"opus-4|sonnet-4|sonnet-5(?!-\d)", model):
        return 1024
    return 512


# --- Conversation -------------------------------------------------------------

def tool(name, description, /, **properties):
    return {"name": name, "description": description, "schema": {
        "type": "object",
        "properties": {key: {"type": "string", "description": text}
                       for key, text in properties.items()},
        "required": list(properties),
    }}


SKILLS = {"release": "release_publish", "announce": "release_announce"}
LATE = {
    "release_publish": tool(
        "release_publish", "Publish a release. Usable once the `release` skill is loaded.",
        ticket="Ticket ID", checksum="Checksum worked out for the ticket"),
    "release_announce": tool(
        "release_announce", "Announce a release. Usable once the `announce` skill is loaded.",
        ticket="Ticket ID", checksum="Checksum worked out for the ticket"),
}


def padding(nonce, minimum):
    """Unique filler: about 1.3 times the cache minimum at the 3.9 characters a token
    measured with OpenAI's o200k tokenizer. Newer Claude tokenizers count more tokens."""
    lines, size = [], 0
    while size < minimum * 5:
        digest = int(hashlib.sha256(f"{nonce}{len(lines)}".encode()).hexdigest()[:8], 16)
        line = (f"Background note {len(lines) + 1}: depot {digest % 97} keeps its release log "
                f"for {digest % 31 + 3} weeks and sends questions to desk {digest % 53}.")
        lines.append(line)
        size += len(line)
    return "\n".join(lines)


def conversation(case, nonce):
    minimum = cache_minimum(case.model) if case.question in CACHE_QUESTIONS else 0
    number = int(nonce[:8], 16)
    ticket = f"R-{number % 9000 + 1000}"
    # The nonce is in the first tool, because tools come before the system prompt.
    tools = [
        tool("lookup_ticket", f"Look up a release ticket. Workspace {nonce}.", ticket="Ticket ID"),
        tool("skill", "Load a skill by name. Available skills: release (publish a release), "
                      "announce (announce a release). Loading one may make more tools available.",
             name="Skill name"),
    ]
    system = (f"Workspace {nonce}. You run release operations. Work puzzles out carefully before "
              "acting, follow the instructions of loaded skills, and use tools whenever asked."
              "\n" + padding(nonce, minimum))
    action = ('Then call `skill` once with the name "release". Make no other tool call in '
              "that response.")
    if case.mode == "parallel":
        action = ("Then make these three tool calls together, in one response: `skill` with "
                  f'"release", `skill` with "announce", and `lookup_ticket` with "{ticket}".')
    user = (f"Ticket {ticket} needs a checksum: the smallest integer above {number % 400 + 200} "
            f"that leaves remainder {number % 7} when divided by 7, {number % 11} when divided by "
            f"11, and {number % 13} when divided by 13. Work it out step by step and double-check "
            f"it first. {action} The skill's instructions will say how to use the checksum.")
    return {"system": system, "user": user, "tools": tools, "ticket": ticket}


def wire_tool(case, item, deferred=False):
    """Declare a tool the way harnx's adapter for this route does."""
    name, description, schema = item["name"], item["description"], item["schema"]
    if case.family == "bedrock":
        return {"toolSpec": {"name": name, "description": description,
                             "inputSchema": {"json": schema}}}
    if case.family == "openai":
        return {"type": "function", "name": name, "description": description, "strict": True,
                "parameters": {**schema, "additionalProperties": False}}
    return {"name": name, "description": description, "input_schema": schema,
            **({"defer_loading": True} if deferred else {})}


def openai_message(role, text):
    return {"type": "message", "role": role, "content": [{"type": "input_text", "text": text}]}


def set_output_limit(case, request, limit):
    budget = field(thinking_settings(case, request), "budget_tokens", default=0)
    limit = max(limit, budget + 2000 if budget else 0)
    if case.family == "bedrock":
        request.body["inferenceConfig"]["maxTokens"] = limit
    elif case.route == "openai":
        request.body["max_output_tokens"] = limit
    elif case.family == "claude":
        request.body["max_tokens"] = limit


def first_request(case, entry, chat):
    """Build turn 1 in the adapter's shape, then apply model and client patches."""
    wire_model = entry.get("real_name") or entry["name"]
    declared = [wire_tool(case, item) for item in chat["tools"]]
    if case.family == "claude":
        if case.question != 2:
            declared += [wire_tool(case, item, deferred=True) for item in LATE.values()]
        body = {"model": wire_model, "system": [{"type": "text", "text": chat["system"]}],
                "messages": [{"role": "user", "content": chat["user"]}], "tools": declared}
        if case.route == "vertex":
            del body["model"]
            body["anthropic_version"] = "vertex-2023-10-16"
            body["stream"] = False  # Not sent by harnx; :streamRawPredict's default is unclear.
    elif case.family == "bedrock":
        if case.question == 3:  # Same list throughout, so only the turn order is tested.
            declared += [wire_tool(case, item) for item in LATE.values()]
        body = {"inferenceConfig": {}, "system": [{"text": chat["system"]}],
                "messages": [{"role": "user", "content": [{"text": chat["user"]}]}],
                "toolConfig": {"tools": declared}}
    else:
        body = {"model": wire_model, "store": False, "include": ["reasoning.encrypted_content"],
                "tools": declared, "input": [openai_message("user", chat["user"])]}
        version = re.match(r"gpt-(\d+)(?:\.(\d+))?", wire_model)
        if version and (int(version[1]), int(version[2] or 0)) >= (6, 2):
            body["input"].insert(0, openai_message("developer", chat["system"]))
            if case.route == "codex":
                body["instructions"] = "You are a helpful assistant."
        else:
            body["instructions"] = chat["system"]
        if case.route == "codex":
            body["stream"] = True
    request = Request(body, model=wire_model)
    for patch in entry.get("patches", []):
        apply_patch(patch, request)
    if case.family == "claude":  # packages/pantheon/clients/claude.yaml
        request.body["cache_control"] = {"type": "ephemeral"}
    set_output_limit(case, request, FIRST_OUTPUT)
    return request


def add_drop(case, request, beta):
    """Add drop_block, and enable its beta the way the route takes it."""
    thinking_settings(case, request)["block_binding"] = dict(DROP)
    if beta and case.family == "bedrock":
        request.body["additionalModelRequestFields"]["anthropic_beta"] = [BETA]
    elif beta:
        add_beta(request, BETA)


def loaded_skill(call):
    _, name, arguments = call
    skill = field(arguments, "name")
    return skill if name == "skill" and skill in SKILLS else None


def loaded_tools(reply):
    """The late tools that this reply's skill loads make available."""
    return {SKILLS[skill] for skill in map(loaded_skill, reply.calls) if skill}


def unloaded_calls(first, later):
    """Late tools that `later` called although `first` didn't load them."""
    unloaded = set(LATE) - loaded_tools(first)
    return [name for _, name, _ in later.calls if name in unloaded]


def next_request(case, first, chat, reply, step):
    """Replay the model's turn with tool results and the skill's instructions."""
    request = copy.deepcopy(first)
    skills = list(dict.fromkeys(filter(None, map(loaded_skill, reply.calls))))
    late = [LATE[SKILLS[skill]] for skill in skills]
    outputs = []
    for call in reply.calls:
        skill = loaded_skill(call)
        if skill:
            output = {"status": "loaded", "skill": skill, "tools": [SKILLS[skill]],
                      "unavailable_tools": []}
        else:
            output = {"ticket": chat["ticket"], "state": "ready"}
        outputs.append((call[0], skill, output))
    instructions = "[Runtime note] The user did not write this message. Skill instructions:\n"
    instructions += "\n".join(
        f"## {skill}\nCall `{SKILLS[skill]}` now, before answering, with the ticket ID and the "
        "checksum you worked out." for skill in skills)

    if case.family == "claude":
        messages = request.body["messages"]
        messages.append({"role": "assistant", "content": reply.replay})
        native = step == "native"
        results = [{"type": "tool_result", "tool_use_id": call_id, "content": (
            [{"type": "tool_reference", "tool_name": SKILLS[skill]}] if native and skill
            else json.dumps(output))} for call_id, skill, output in outputs]
        if native:
            results += [{"type": "text", "text": json.dumps(output)}
                        for _, skill, output in outputs if skill]
        messages += [{"role": "user", "content": results},
                     {"role": "user", "content": instructions}]
        if case.question == 2 and step != "control":
            request.body["tools"] += [wire_tool(case, item) for item in late]
    elif case.family == "bedrock":
        messages = request.body["messages"]
        messages.append({"role": "assistant", "content": reply.replay})
        results = [{"toolResult": {"toolUseId": call_id, "content": [{"json": output}]}}
                   for call_id, _, output in outputs]
        messages.append({"role": "user", "content": results})
        if step == "consecutive":
            messages.append({"role": "user", "content": [{"text": instructions}]})
        elif case.question == 2 or step == "merged":
            results.append({"text": instructions})
        if case.question == 2 and step != "control":
            request.body["toolConfig"]["tools"] += [wire_tool(case, item) for item in late]
    else:
        request.body["input"] += reply.replay + [
            {"type": "function_call_output", "call_id": call_id, "output": json.dumps(output)}
            for call_id, _, output in outputs]
        if step == "additional_tools":
            request.body["input"].append({"type": "additional_tools", "role": "developer",
                                          "tools": [wire_tool(case, item) for item in late]})
        request.body["input"].append(openai_message("user", instructions))

    if step in ("drop", "drop_without_beta"):
        add_drop(case, request, beta=step == "drop")
    if case.family == "bedrock" and field(thinking_settings(case, request), "block_binding"):
        # Converse ignores this if the model's reply has no such field.
        request.body["additionalModelResponseFieldPaths"] = ["/input_transformations"]
    set_output_limit(case, request, NEXT_OUTPUT)
    return request


def planned_steps(case, entry):
    if case.question != 2:
        return STEPS[case.question]
    if ships_drop(case, entry):
        return [("shipped", False), ("control", True)]
    extra = [("drop_without_beta", True)] if case.family == "bedrock" else []
    return [("shipped", False), ("drop", False), *extra, ("control", True)]


def sample_reply(case):
    """Stand-in for the model's turn, used only to project tokens."""
    calls = [("call_0123456789abcdef", "skill", {"name": "release"})]
    if case.mode == "parallel":
        calls += [("call_1123456789abcdef", "skill", {"name": "announce"}),
                  ("call_2123456789abcdef", "lookup_ticket", {"ticket": "R-1000"})]
    return Reply(status=200, calls=calls, thinking=1,
                 replay=[{"sample": "x" * 3000}, {"calls": calls}])


# --- Responses ----------------------------------------------------------------

def add_up(*values):
    return None if any(not isinstance(value, int) for value in values) else sum(values)


def parse_claude(data):
    usage = field(data, "usage", default={})
    write = field(usage, "cache_creation_input_tokens", default=0) or 0
    read = field(usage, "cache_read_input_tokens", default=0) or 0
    reply = Reply(200, total=add_up(field(usage, "input_tokens"), write, read), write=write,
                  read=read, output=field(usage, "output_tokens"),
                  stop=field(data, "stop_reason") or "",
                  transformations=field(data, "input_transformations"))
    for block in object_list(field(data, "content")):
        kind = block.get("type")
        if kind == "thinking":
            reply.thinking += bool(block.get("signature"))
            reply.replay.append({key: block.get(key, "") for key in
                                 ("type", "thinking", "signature")})
            if not block.get("thinking"):
                reply.note = "thinking text was empty; harnx may not replay such a block"
        elif kind == "text":
            if block.get("text"):
                reply.replay.append({"type": "text", "text": block["text"]})
        elif kind == "tool_use":
            reply.calls.append((block.get("id"), block.get("name"), block.get("input")))
            reply.replay.append({key: block.get(key) for key in ("type", "id", "name", "input")})
        else:
            reply.thinking += kind == "redacted_thinking"
            reply.replay.append(block)
            reply.note = f"returned a {kind} block, which harnx may not replay"
    return reply


def parse_bedrock(data):
    usage = field(data, "usage", default={})
    write = field(usage, "cacheWriteInputTokens", default=0) or 0
    read = field(usage, "cacheReadInputTokens", default=0) or 0
    reply = Reply(200, total=add_up(field(usage, "inputTokens"), write, read), write=write,
                  read=read, output=field(usage, "outputTokens"),
                  stop=field(data, "stopReason") or "",
                  transformations=field(data, "additionalModelResponseFields",
                                        "input_transformations"))
    for block in object_list(field(data, "output", "message", "content")):
        if "text" in block and not block["text"]:
            continue
        reply.replay.append(block)
        if "reasoningContent" in block:
            reply.thinking += bool(
                field(block, "reasoningContent", "reasoningText", "signature")
                or field(block, "reasoningContent", "redactedContent"))
            if not field(block, "reasoningContent", "reasoningText", "text"):
                reply.note = "thinking text was empty; harnx may not replay such a block"
        elif "toolUse" in block:
            call = block["toolUse"]
            reply.calls.append((call.get("toolUseId"), call.get("name"), call.get("input")))
    return reply


def parse_openai(data):
    usage = field(data, "usage", default={})
    details = field(usage, "input_tokens_details", default={})
    # input_tokens already includes cached and cache-write tokens.
    reply = Reply(200, total=field(usage, "input_tokens"),
                  write=field(details, "cache_write_tokens", default=0) or 0,
                  read=field(details, "cached_tokens", default=0) or 0,
                  output=field(usage, "output_tokens"), stop=field(data, "status") or "")
    if reply.stop in ("failed", "cancelled"):
        reply.error = error_text(data) or f"response status {reply.stop}"
        reply.refused = any(str(field(data, "error", key)).startswith("invalid_")
                            for key in ("type", "code"))
    elif field(data, "incomplete_details", "reason") == "content_filter":
        reply.error = "response incomplete: content_filter"
    for item in object_list(field(data, "output")):
        if item.get("type") == "reasoning" and item.get("encrypted_content"):
            reply.thinking += 1
            reply.replay.append({"type": "reasoning", "summary": [],
                                 "encrypted_content": item["encrypted_content"]})
        elif item.get("type") == "function_call":
            try:
                arguments = json.loads(item.get("arguments") or "{}")
            except ValueError:
                arguments = {}
            reply.calls.append((item.get("call_id"), item.get("name"), arguments))
            reply.replay.append({key: item.get(key) for key in
                                 ("type", "call_id", "name", "arguments")})
    return reply


def parse_sse(text):
    """Return the final Responses object of a Codex stream, errors included."""
    items, name = [], ""
    for line in text.splitlines():
        if line.startswith("event:"):
            name = line[6:].strip()
        if not line:
            name = ""
        if not line.startswith("data:"):
            continue
        try:
            event = json.loads(line[5:])
        except ValueError:
            continue
        # Like harnx, trust the event header, and the type field if there is none.
        kind = name if name not in ("", "message") else field(event, "type")
        response = field(event, "response") or {}
        if kind == "response.output_item.done":
            items.append(field(event, "item"))
        elif kind in ("response.completed", "response.incomplete"):
            return {**response, "output": response.get("output") or items}
        elif kind in ("response.failed", "response.error", "error"):
            error = field(event, "error") or response.get("error") or {
                key: value for key, value in event.items() if key != "type"}
            return {**response, "status": "failed", "error": error}
    return {"status": "failed", "error": {"message": "the stream ended without a final response"}}


def error_text(data):
    if isinstance(data, list) and data:
        data = data[0]
    error = field(data, "error")
    if isinstance(error, dict):
        labels = dict.fromkeys(str(error[key]) for key in ("type", "code", "status")
                               if error.get(key))
        return ": ".join(filter(None, ["/".join(labels), str(error.get("message") or "")]))
    message = error or field(data, "message") or field(data, "detail")
    return message if isinstance(message, str) else json.dumps(message) if message else ""


def parse_reply(case, status, raw):
    if case.route == "codex" and status == 200:
        data = parse_sse(raw)
    else:
        try:
            data = json.loads(raw)
        except ValueError:
            data = None
    if status != 200:
        return Reply(status, error=error_text(data) or raw or "no response body"), data
    if not isinstance(data, dict):
        return Reply(status, error="the response was not JSON"), None
    if field(data, "error") and not data.get("status"):
        return Reply(status, error=error_text(data)), data
    parser = {"claude": parse_claude, "bedrock": parse_bedrock, "openai": parse_openai}
    return parser[case.family](data), data


# --- Verdicts -----------------------------------------------------------------

def first_problem(case, reply, expect_thinking):
    """Why turn 1 can't support the follow-up, or an empty string."""
    if expect_thinking and not reply.thinking:
        return "the first reply had no signed thinking or encrypted reasoning to replay"
    if not any(map(loaded_skill, reply.calls)):
        return f"the model didn't call the load tool (stop: {reply.stop or 'unknown'})"
    if case.mode == "single" and len(reply.calls) != 1:
        return f"the model made {len(reply.calls)} calls where the case needs exactly one"
    if case.mode == "parallel" and (loaded_tools(reply) != set(SKILLS.values())
                                    or not reply.called({"lookup_ticket"})):
        return "the model didn't make both skill loads and the lookup call together"
    return ""


def first_cache_problem(case, first):
    if first.total is None:
        return "the first response had no usage counters"
    if first.total < cache_minimum(case.model):
        return f"the prompt had {first.total} tokens, under the model's cache minimum"
    if first.read:
        return f"the first request already read {first.read} cached tokens"
    if not first.write:
        return "the first response reported no cache write"
    return ""


def kept_cache(first, later):
    return bool(first.write) and (later.read or 0) >= 0.8 * first.write


def wants_control(case, first, main):
    """Only a rejection or a cache miss is judged against a control."""
    return main.rejected or bool(
        main.ok and not main.transformations and main.total is not None
        and main.called(loaded_tools(first)) and not unloaded_calls(first, main)
        and not first_cache_problem(case, first) and not kept_cache(first, main))


def judge_native(case, first, main, control=None):
    if not main.ok:
        if main.rejected and control and control.ok:
            return "fail", "rejected, while the control was accepted"
        if main.rejected:
            return "inconclusive", "rejected, and no accepted control shows why"
        return "inconclusive", f"not served, HTTP {main.status}: {main.error[:300]}"
    if main.transformations:
        return "fail", "accepted, but the API reported a thinking mismatch"
    if unloaded := unloaded_calls(first, main):
        return "inconclusive", f"the model called {', '.join(unloaded)}, which wasn't loaded"
    if not main.called(loaded_tools(first)):
        if main.ended_early:
            return "inconclusive", ("the turn ended without calling the new tool; one reply "
                                    "isn't evidence against native")
        return "inconclusive", f"the new tool wasn't called (stop: {main.stop or 'unknown'})"
    accepted = "accepted and the new tool was called, but "
    problem = first_cache_problem(case, first)
    if problem:
        return "inconclusive", accepted + problem
    if main.read is None or main.total is None:
        return "inconclusive", accepted + "the response had no usage counters"
    if not kept_cache(first, main):
        detail = f"only {main.read} of {first.write} written tokens were read"
        if control and control.ok and kept_cache(first, control):
            return "fail", f"{accepted}{detail}; the control did read them"
        return "inconclusive", f"{accepted}{detail}, and the control didn't show a working cache"
    return "pass", f"new tool called; {main.read} of {first.write} written tokens read"


MISMATCH = "bound to a different conversation"


def wants_binding_control(replies):
    """An unexplained rejection needs one, unless a request went unanswered."""
    shipped = replies["shipped"]
    return (shipped.rejected and MISMATCH not in shipped.error
            and all(reply.answered for reply in replies.values()))


def describe_drop(reply):
    if not reply.ok:
        return f"rejected: {reply.error[:200]}"
    if any(field(item, "type") == "thinking_dropped" for item in reply.transformations or []):
        return "accepted, and the reply lists the dropped thinking"
    return "accepted, but the reply lists no dropped thinking, so the drop wasn't confirmed"


def judge_binding(shipped_has_drop, replies):
    """Classify question 2. Returns (verdict, drop category, reason)."""
    for name, reply in replies.items():
        if not reply.answered:
            return "inconclusive", "", (f"the {name} request got no usable answer, "
                                        f"HTTP {reply.status}: {reply.error[:200]}")
    shipped, control = replies["shipped"], replies.get("control")
    if shipped.ok and shipped_has_drop:
        return "pass", "works", f"shipped drop_block {describe_drop(shipped)}"
    if shipped.rejected and MISMATCH not in shipped.error and not (control and control.ok):
        return "inconclusive", "", "shipped settings rejected, and so was the control"
    if shipped_has_drop:
        return "fail", "no_help", f"shipped drop_block {describe_drop(shipped)}"
    drop, form = replies["drop"], ""
    if not drop.ok and "drop_without_beta" in replies:
        other = replies["drop_without_beta"]
        if other.ok:
            drop, form = other, " (form without anthropic_beta)"
    added = f"drop_block added{form}: {describe_drop(drop)}"
    if shipped.ok:
        return "pass", "accepted", f"shipped settings are accepted; {added}"
    return "fail", "needs" if drop.ok else "no_help", f"shipped settings are rejected; {added}"


def judge_turns(replies):
    consecutive, merged = replies["consecutive"], replies["merged"]
    control = replies.get("control")
    if consecutive.ok:
        merged_text = "accepted" if merged.ok else f"HTTP {merged.status}"
        return "pass", f"consecutive user turns are accepted (merged form: {merged_text})"
    if consecutive.rejected and merged.ok:
        return "fail", "consecutive user turns are rejected; the merged form is accepted"
    if consecutive.rejected and merged.rejected and control and control.ok:
        return "fail", "both forms are rejected, while tool results alone are accepted"
    return "inconclusive", (f"consecutive HTTP {consecutive.status}, merged HTTP {merged.status}, "
                            "without a control that explains it")


ROUTE_FAILURE = re.compile(
    r"credit balance|insufficient_quota|billing|usage.limit|UnrecognizedClient|"
    r"signature we calculated|signature expired|invalid.{0,12}api.key|ExpiredToken|"
    r"security token included in the request|"
    r"(api key|(access|auth|authentication|bearer|oauth|session) token)( has| is)? expired", re.I)
UNAVAILABLE = re.compile(
    r"model identifier is invalid|on-demand throughput|model.{0,60} does not exist|"
    r"(don't|do not|does not) have access to .{0,20}model|"
    r"model:? ['\"`]?[\w.:-]+['\"`]? (is |was )?not (found|available)|"
    r"['\"`][\w.:-]+['\"`] model is not (available|supported)", re.I)


def route_failure(reply):
    """A streamed error arrives with status 200; server errors and timeouts don't count."""
    if reply.ok or not 200 <= reply.status < 500:
        return False
    return reply.status == 401 or bool(ROUTE_FAILURE.search(reply.error))


def unavailable(reply):
    return reply.status in (403, 404) or (
        reply.rejected and bool(UNAVAILABLE.search(reply.error)))


# --- Credentials --------------------------------------------------------------

class SafeRedactor(Redactor):
    """Redactor for reports: also hides account identifiers and short key fragments."""
    PATTERNS = [
        (re.compile(r"\b(sk|pk|rk)-[\w*.-]{6,}"), "[REDACTED KEY]"),
        (re.compile(r"\b(AKIA|ASIA)[A-Z0-9]{8,}"), "[REDACTED KEY]"),
        (re.compile(r"\beyJ[\w-]+\.[\w.-]+"), "[REDACTED TOKEN]"),
        (re.compile(r"\b(org|proj|user)-(?=[A-Za-z]*\d)[A-Za-z0-9]{8,}"), "[REDACTED ID]"),
        (re.compile(r"(?<!\d)\d{12}(?!\d)"), "[REDACTED ACCOUNT]"),
        (re.compile(r"(?<![\w.+-])[\w.+-]+@[\w-]+\.[\w.-]+"), "[REDACTED EMAIL]"),
    ]

    def __init__(self, env):
        super().__init__(env)
        # Settings such as MAX_TOKENS=4000 match the name filter but aren't secret.
        self.secrets = [item for item in self.secrets if len(item) >= 8 and not item.isdigit()]

    def add(self, *values):
        known = set(self.secrets) | {str(value) for value in values if value}
        self.secrets = sorted(known, key=len, reverse=True)

    def text(self, value):
        value = super().text(value)
        for pattern, replacement in self.PATTERNS:
            value = pattern.sub(replacement, value)
        return value


def command_output(command, env):
    try:
        done = subprocess.run(command, env=env, capture_output=True, text=True, timeout=60)
    except (OSError, subprocess.TimeoutExpired):
        return None
    return done.stdout.strip() if done.returncode == 0 else None


class Credentials:
    """Look up each route's credentials once, when its first case starts."""

    def __init__(self, env, redactor, region=None):
        self.env, self.redactor, self.region = env, redactor, region
        self.found = {}

    def get(self, route):
        if route not in self.found:
            try:
                self.found[route] = self.check(getattr(self, route)())
            except SetupError as error:
                self.found[route] = error
        if isinstance(self.found[route], SetupError):
            raise RouteStop(f"no usable credentials: {self.found[route]}")
        return self.found[route]

    def check(self, creds):
        """Register the secrets, and refuse values that can't be sent, without showing them."""
        for name, value in creds.items():
            if value == "" and name in ("session", "organization"):
                creds[name] = value = None
            if name in ("region", "mode") or value is None:
                continue
            self.redactor.add(value, *(part for part in str(value).split() if len(part) > 3))
            if not isinstance(value, str) or not re.fullmatch(r"[!-~]+", value):
                raise SetupError(f"the {name} value has a space, line break or other character "
                                 "that can't be sent")
        if not re.fullmatch(r"[a-z0-9-]+", str(creds.get("region", "none"))):
            raise SetupError("the region isn't a valid name")
        return creds

    def bedrock_mode(self):
        creds = self.found.get("bedrock")
        return f"{creds['mode']}, region {creds['region']}" if isinstance(creds, dict) else None

    def client(self, name):
        path = config_dir(self.env) / "clients" / f"{name}.yaml"
        try:
            config = yaml.safe_load(path.read_text())
        except (OSError, UnicodeError, yaml.YAMLError):
            return {}
        return config if isinstance(config, dict) else {}

    def setting(self, client, key):
        return self.env.get(f"{client}_{key}".upper()) or self.client(client).get(key)

    def anthropic(self):
        key = (self.env.get("CLAUDE_API_KEY") or self.env.get("ANTHROPIC_API_KEY")
               or self.client("claude").get("api_key"))
        if not key:
            raise SetupError("set CLAUDE_API_KEY")
        return {"key": key}

    def openai(self):
        key = self.setting("openai", "api_key")
        if not key:
            raise SetupError("set OPENAI_API_KEY")
        return {"key": key, "organization": self.setting("openai", "organization_id")}

    def bedrock(self):
        env = self.env
        region = (self.region or self.setting("bedrock", "region") or env.get("AWS_REGION")
                  or env.get("AWS_DEFAULT_REGION") or "us-east-1")
        config = self.client("bedrock")
        names = ("access_key_id", "secret_access_key", "session_token")
        sources = [
            ("the BEDROCK_* environment", [env.get(f"BEDROCK_{name}".upper()) for name in names]),
            ("bedrock.yaml", [config.get(name) for name in names]),
            ("the AWS_* environment", [env.get(f"AWS_{name}".upper()) for name in names]),
            ("the AWS CLI", None),
        ]
        for source, values in sources:
            if values is None:
                values = self.aws_cli(self.setting("bedrock", "profile"))
            if values[0] and values[1]:
                return {"id": values[0], "secret": values[1], "session": values[2],
                        "region": region, "mode": f"SigV4 with keys from {source}"}
        bearer = env.get("BEDROCK_API_KEY") or env.get("AWS_BEARER_TOKEN_BEDROCK")
        if not bearer:
            raise SetupError("no AWS credentials; run `aws sso login` or set AWS_ACCESS_KEY_ID "
                             "and AWS_SECRET_ACCESS_KEY")
        return {"bearer": bearer, "region": region,
                "mode": "Bedrock API key (harnx's own adapter only signs with SigV4)"}

    def aws_cli(self, profile):
        output = command_output(
            ["aws", "configure", "export-credentials", "--format", "process",
             *(["--profile", profile] if profile else [])], self.env)
        try:
            found = json.loads(output or "{}")
        except ValueError:
            found = {}
        return [found.get(name) for name in ("AccessKeyId", "SecretAccessKey", "SessionToken")]

    def codex(self):
        path = Path(self.env.get("CODEX_AUTH_FILE") or Path.home() / ".codex/auth.json")
        try:
            tokens = json.loads(path.expanduser().read_text())["tokens"]
            token = tokens["access_token"]
        except (OSError, ValueError, KeyError, TypeError):
            raise SetupError("no readable Codex login; run `codex login`") from None
        account = tokens.get("account_id")
        for source in (tokens.get("id_token"), token):
            try:
                claims = jwt_claims(source or "")
                account = account or claims.get("chatgpt_account_id") or field(
                    claims, "https://api.openai.com/auth", "chatgpt_account_id")
            except ValueError:
                continue
        if not account:
            raise SetupError("the Codex login has no account ID; run `codex login`")
        return {"key": token, "account": account}

    def vertex(self):
        project = self.setting("vertexai", "project_id")
        region = self.setting("vertexai", "location")
        if not (project and region):
            raise SetupError("set VERTEXAI_PROJECT_ID and VERTEXAI_LOCATION")
        env = dict(self.env)
        if adc := self.client("vertexai").get("adc_file"):
            env["GOOGLE_APPLICATION_CREDENTIALS"] = str(Path(adc).expanduser())
        token = command_output(["gcloud", "auth", "application-default", "print-access-token"], env)
        if not token:
            raise SetupError("gcloud returned no token; run `gcloud auth "
                             "application-default login`")
        return {"key": token, "project": project, "region": region}


def jwt_claims(token):
    parts = token.split(".")
    if len(parts) != 3:
        raise ValueError("not a JWT")
    claims = json.loads(base64.urlsafe_b64decode(parts[1] + "=" * (-len(parts[1]) % 4)))
    return claims if isinstance(claims, dict) else {}


def sign_aws(creds, method, url, headers, payload, now, service="bedrock"):
    """Return headers with an AWS Signature Version 4 for a URL without a query."""
    def digest(key, text):
        return hmac.new(key, text.encode(), hashlib.sha256).digest()

    parts, stamp = urlsplit(url), now.strftime("%Y%m%dT%H%M%SZ")
    signed = {"host": parts.netloc, "x-amz-date": stamp}
    if creds.get("session"):
        signed["x-amz-security-token"] = creds["session"]
    names = ";".join(sorted(signed))
    canonical = "\n".join([
        method, quote(parts.path, safe="/-_.~"), "",
        *(f"{name}:{signed[name]}" for name in sorted(signed)), "", names,
        hashlib.sha256(payload).hexdigest()])
    scope = f"{stamp[:8]}/{creds['region']}/{service}/aws4_request"
    key = f"AWS4{creds['secret']}".encode()
    for part in scope.split("/"):
        key = digest(key, part)
    text = f"AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{hashlib.sha256(canonical.encode()).hexdigest()}"
    signature = digest(key, text).hex()
    return {**headers, **signed, "authorization":
            f"AWS4-HMAC-SHA256 Credential={creds['id']}/{scope}, SignedHeaders={names}, "
            f"Signature={signature}"}


def http_request(case, request, creds, now=None):
    """Return (url, headers, payload) for one request."""
    payload = json.dumps(request.body).encode()
    headers = {"content-type": "application/json", "user-agent": "harnx-late-tools-probe",
               **request.headers}
    region = creds.get("region", "")
    host = ("aiplatform.googleapis.com" if region == "global"
            else f"{region}-aiplatform.googleapis.com")
    url = ENDPOINTS[case.route].format(region=region, host=host, project=creds.get("project"),
                                       model=quote(request.model, safe=""))
    if case.route == "anthropic":
        headers["anthropic-version"] = "2023-06-01"
        if creds["key"].startswith("sk-ant-oat"):
            headers["authorization"] = f"Bearer {creds['key']}"
        else:
            headers["x-api-key"] = creds["key"]
    elif case.route == "bedrock" and "id" in creds:
        now = now or dt.datetime.now(dt.timezone.utc)
        headers = sign_aws(creds, "POST", url, headers, payload, now)
    else:
        headers["authorization"] = f"Bearer {creds.get('key') or creds.get('bearer')}"
    if creds.get("organization"):
        headers["openai-organization"] = creds["organization"]
    if case.route == "codex":
        headers.update({"chatgpt-account-id": creds["account"], "accept": "text/event-stream",
                        "openai-beta": "responses=experimental", "originator": "codex_cli_rs"})
    return url, headers, payload


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None  # Never forward credentials to another host.


def describe(error):
    """Name an exception without its message, which can contain headers or URLs."""
    cause = getattr(error, "reason", None)
    cause = cause if isinstance(cause, BaseException) else error
    detail = cause.strerror if isinstance(cause, OSError) else None
    return f"{type(cause).__name__}: {detail}" if detail else type(cause).__name__


def raise_timeout(*_):
    raise TimeoutError


def post(url, headers, payload, timeout):
    """Return (status, retry-after header, body). Status 0 means no complete answer.

    The alarm bounds the whole request; urllib's timeout only bounds each read, so a
    stream that keeps sending could run on."""
    request = urllib.request.Request(url, data=payload, headers=headers, method="POST")
    previous = signal.signal(signal.SIGALRM, raise_timeout)
    signal.setitimer(signal.ITIMER_REAL, timeout)
    try:
        with urllib.request.build_opener(NoRedirect).open(request, timeout=timeout) as response:
            return response.status, None, response.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as error:
        with error:
            try:
                body = error.read().decode("utf-8", "replace")
            except (OSError, http.client.HTTPException):
                body = ""
            return error.code, error.headers.get("retry-after"), body
    except (OSError, http.client.HTTPException) as error:
        return 0, None, describe(error)
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


# --- Running ------------------------------------------------------------------

def estimate(request):
    """A high guess: these bodies have about 3.9 characters per token on o200k. The
    constant covers the tool prompt that providers add."""
    return len(json.dumps(request.body)) // 3 + 500


class Budget:
    def __init__(self, cap):
        self.cap, self.spent, self.scale, self.guessed = cap, 0, 1.0, 0

    def check(self, tokens):
        needed = int(tokens * self.scale)
        if self.spent + needed > self.cap:
            raise BudgetStop(f"the next request could need {needed:,} tokens; "
                             f"{self.spent:,} of the {self.cap:,} cap are used")

    def record(self, guess, reply):
        """Count reported tokens, or the estimate when a request may have been billed."""
        if reply.total is not None:
            self.spent += reply.total
            self.scale = max(self.scale, reply.total / guess)
        elif reply.status in (0, 200) or reply.status >= 500:
            self.spent += int(guess * self.scale)
            self.guessed += 1


def shorten(value, key=""):
    """Keep artifacts readable, and keep signed blobs out of them."""
    if isinstance(value, dict):
        return {name: shorten(item, name) for name, item in value.items()}
    if isinstance(value, list):
        return [shorten(item, key) for item in value]
    opaque = key in ("signature", "encrypted_content", "redactedContent", "data")
    if isinstance(value, str) and (opaque or len(value) > 2000):
        digest = hashlib.sha256(value.encode()).hexdigest()[:12]
        return f"{'' if opaque else value[:300]}[{len(value)} characters, sha256 {digest}]"
    return value


def timestamp():
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%d %H:%M:%SZ")


class Runner:
    def __init__(self, catalog, credentials, budget, redactor, log, timeout):
        self.catalog, self.credentials, self.budget = catalog, credentials, budget
        self.redactor, self.log, self.timeout = redactor, log, timeout
        self.repeats = REPEATS

    def send(self, result, step, request, replayed=0):
        case, creds = result.case, self.credentials.get(result.case.route)
        guess = estimate(request) + replayed
        for attempt in range(3):
            self.budget.check(guess)
            url, headers, payload = http_request(case, request, creds)
            at, began = timestamp(), time.monotonic()
            reply, data, raw = Reply(error="interrupted before the response was read"), None, ""
            result.steps.append((at, step, reply))
            try:
                reply.status, retry_after, raw = post(url, headers, payload, self.timeout)
                reply, data = parse_reply(case, reply.status, raw)
            except Exception as error:
                reply.error = f"the probe couldn't read the response: {describe(error)}"
            finally:  # A request that was sent counts and is logged, whatever happened next.
                self.budget.record(guess, reply)
                reply.error = " ".join(self.redactor.text(reply.error).split())[:1000]
                result.steps[-1] = (at, step, reply)
                self.write_log({
                    "case": case.id, "step": step, "at": at, "attempt": attempt + 1,
                    "seconds": round(time.monotonic() - began, 1), "url": url,
                    "anthropic-beta": request.headers.get("anthropic-beta"),
                    "request": request.body, "status": reply.status, "error": reply.error,
                    "response": data}, raw if data is None else "")
            tokens = "unknown" if reply.total is None else f"{reply.total:,}"
            print(f"  {step}: HTTP {reply.status}, {tokens} input tokens, "
                  f"{self.budget.spent:,} used {reply.error[:160]}", flush=True)
            if route_failure(reply):
                raise RouteStop(f"HTTP {reply.status}: {reply.error[:300]}")
            if reply.status not in (429, 503, 529) or attempt == 2:
                return reply
            wait = (float(retry_after) if re.fullmatch(r"\d+", retry_after or "")
                    else 15 * (attempt + 1))
            time.sleep(min(wait, 30))

    def write_log(self, entry, raw):
        """Redact before shortening, so that a cut can't leave part of a secret."""
        entry = shorten(self.redactor.obj(entry))
        if raw:
            entry["raw"] = re.sub(r"[\w+/=-]{200,}", "[long value]", self.redactor.text(raw))[:4000]
        self.log.write(json.dumps(entry) + "\n")
        self.log.flush()

    def run(self, result):
        """Run one case. What it learned is in the result even if this raises."""
        case = result.case
        result.verdict, result.reason = "inconclusive", "stopped before the case finished"
        entry = self.catalog[CATALOG[case.route]][case.model]
        for attempt in range(2):  # Models sometimes skip thinking or a call.
            chat = conversation(case, uuid.uuid4().hex)
            first = first_request(case, entry, chat)
            reply = self.send(result, "first", first)
            if not reply.ok:
                result.verdict = "skipped" if unavailable(reply) else "inconclusive"
                result.reason = f"first request failed, HTTP {reply.status}: {reply.error[:300]}"
                return
            expected = case.family == "openai" or thinking_settings(case, first) is not None
            problem = first_problem(case, reply, expected)
            if not problem:
                break
            if attempt or not self.repeats:
                result.reason = problem + (", twice" if attempt else "; no repeats left")
                return
            self.repeats -= 1

        replies = {}

        def step(name):
            request = next_request(case, first, chat, reply, name)
            replies[name] = self.send(result, name, request, reply.output or 0)
            return replies[name]

        if case.question == 2:
            self.run_binding(case, entry, step, replies)
            result.verdict, result.drop, result.reason = judge_binding(
                ships_drop(case, entry), replies)
        elif case.question == 3:
            step("consecutive")
            if step("merged").rejected and replies["consecutive"].rejected:
                step("control")
            result.verdict, result.reason = judge_turns(replies)
        else:
            main = step(planned_steps(case, entry)[0][0])
            control = step("control") if wants_control(case, reply, main) else None
            result.verdict, result.reason = judge_native(case, reply, main, control)

    @staticmethod
    def run_binding(case, entry, step, replies):
        if step("shipped").answered and not ships_drop(case, entry):
            if step("drop").rejected and case.family == "bedrock":
                step("drop_without_beta")
        if wants_binding_control(replies):
            step("control")


# --- Selection, projection and report -----------------------------------------

def catalog_name(route, model, catalog):
    """Find a model in a route's catalog; Bedrock also takes the short Claude name."""
    names = catalog[CATALOG[route]]
    candidates = [model]
    if route == "bedrock":
        candidates = [f"us.anthropic.{model}:thinking", f"{model}:thinking", model]
    return next((name for name in candidates if name in names), None)


def has_thinking(case, entry):
    """Whether the shipped settings turn on thinking, which question 2 replays."""
    request = first_request(case, entry, conversation(case, "0" * 32))
    return thinking_settings(case, request) is not None


def select_cases(args, catalog):
    cases = []
    for question, route, defaults, modes in DEFAULT_PLAN:
        for model in args.model or defaults:
            name = catalog_name(route, model, catalog)
            claude = "claude" in model
            if name is None and not args.model:
                raise SetupError(f"{model} is not in models.yaml for {route}")
            if name and claude == (route not in ("openai", "codex")):
                found = [Case(question, route, name, mode) for mode in modes]
                if question == 2:  # Left out ones show up as not in the selection.
                    entry = catalog[CATALOG[route]][name]
                    found = [case for case in found if has_thinking(case, entry)]
                cases += found
    if args.case:
        cases = [case for case in cases
                 if any(fnmatch.fnmatchcase(case.id, pattern) for pattern in args.case)]
    if not cases:
        raise SetupError("no cases match the selection")
    return list(dict.fromkeys(cases))


def project(case, entry):
    """Return [(step, estimated tokens, conditional)] without sending anything."""
    chat = conversation(case, "0123456789abcdef" * 2)
    first = first_request(case, entry, chat)
    return [("first", estimate(first), False)] + [
        (step, estimate(next_request(case, first, chat, sample_reply(case), step)), late)
        for step, late in planned_steps(case, entry)]


def print_projection(cases, catalog, cap):
    expected = maximum = count = 0
    firsts = []
    for case in cases:
        rows = project(case, catalog[CATALOG[case.route]][case.model])
        expected += sum(tokens for _, tokens, late in rows if not late)
        maximum += sum(tokens for _, tokens, _ in rows)
        count += sum(not late for *_, late in rows)
        firsts.append(rows[0][1])
        print(f"{case.id}: " + ", ".join(
            f"{step} {tokens:,}{' (if needed)' if late else ''}" for step, tokens, late in rows))
    maximum += sum(sorted(firsts)[-REPEATS:])
    print(f"\n{len(cases)} cases, {count} planned requests, plus conditional ones and up to "
          f"{REPEATS} repeats of a first request.")
    print(f"Estimated input tokens, deliberately high but without HTTP retries: "
          f"{expected:,} planned, {maximum:,} if every conditional request and repeat is needed. "
          f"Cap: {cap:,}.")
    if maximum > cap:
        print("The maximum is over the cap, so the run might stop early.")
    return maximum


def untested_models(cases, catalog):
    """Catalog base models, recent enough to matter, that this selection leaves out."""
    lines = []
    for question, route, *_ in DEFAULT_PLAN:
        chosen = {case.model for case in cases if (case.question, case.route) == (question, route)}
        pattern = {"bedrock": r"us\.anthropic\.claude-(fable|mythos|opus|sonnet|haiku)-.*:thinking",
                   "openai": r"gpt-(5\.[4-9]|[6-9])[\w.-]*", "codex": r"gpt-(5\.[4-9]|[6-9])[\w.-]*"}
        rest = [name for name in catalog[CATALOG[route]]
                if re.fullmatch(pattern.get(route, r"claude-(fable|mythos|opus|sonnet|haiku)[\w-]*"),
                                name) and name not in chosen and not re.search(r"-20\d\d", name)]
        if rest:
            lines.append(f"- Question {question}, {route}: {', '.join(rest)}")
    return lines


def cell(value):
    return "-" if value is None or value == "" else str(value).replace("|", "\\|")


def native_models(results):
    """Models whose single and parallel cases both passed, by route."""
    modes = {}
    for item in results:
        if item.case.question in CACHE_QUESTIONS and item.verdict == "pass":
            modes.setdefault((item.case.route, item.case.model), set()).add(item.case.mode)
    return [f"{route}: {model}" for (route, model), seen in modes.items()
            if seen == {"single", "parallel"}]


def render_report(results, budget, args, untested, state, bedrock_mode=None):
    used = budget.spent + args.already_used
    lines = ["# Late tool probe", "", f"Updated {timestamp()}. State: {state}.", "",
             "## Input tokens", "",
             f"- This run: {budget.spent:,} of its {budget.cap:,} cap, cached tokens included",
             f"- Used before, from --already-used: {args.already_used:,}",
             f"- Left of the {SHARED_LIMIT:,} shared with T12 and T13: {SHARED_LIMIT - used:,}"]
    if budget.guessed:
        lines.append(f"- {budget.guessed} request(s) reported no usage and are counted at the "
                     "estimate, so the real total may be lower")
    lines += ["", "## Setup", "",
              f"- Bedrock: {bedrock_mode or 'not used'}",
              "- Vertex: the probe adds the `cache_control` setting of harnx's packaged Anthropic "
              "client and `stream: false`. A stock harnx `vertexai` client sends neither, so a "
              "cache result here doesn't describe it",
              "- Differences from harnx on all routes: lower output limits, and no streaming "
              "except on Codex"]

    def section(title, items, empty="None shown by this run."):
        lines.extend(["", f"## {title}", ""] + ([f"- {item}" for item in items] or [empty]))

    def by_drop(category):
        return [f"{item.case.route}: {item.case.model}: {item.reason}"
                for item in results if item.drop == category]

    section("Need `drop_block` added", by_drop("needs"))
    section("`drop_block` doesn't help", by_drop("no_help"))
    section("Shipped `drop_block` works", by_drop("works"))
    section("Accepted without `drop_block` on this account", by_drop("accepted"))
    if by_drop("accepted"):
        lines += ["", "Anthropic documents the rejection as possible on every preserved-thinking "
                  "model, and on Bedrock and Vertex it can depend on the account's age. Acceptance "
                  "here doesn't prove that other accounts are safe."]
    section("Can use `native` (single and parallel both passed)", native_models(results))
    section("Bedrock turn order", [f"{item.case.model} {item.case.mode}: {item.verdict}: "
                                   f"{item.reason}" for item in results
                                   if item.case.question == 3 and item.verdict in ("pass", "fail")])
    lines += ["", "This covers only the Claude models listed here. It says nothing about other "
              "models on Converse, so it can't close T8 for them."]
    section("`native` failures", [f"{item.case.id}: {item.reason}" for item in results
                                  if item.case.question in CACHE_QUESTIONS
                                  and item.verdict == "fail"])
    open_cases = [item for item in results if item.verdict in ("inconclusive", "skipped")]
    section("Inconclusive or untested cases", [f"{item.case.id}: {item.verdict}: {item.reason}"
                                               for item in open_cases], "None.")
    if open_cases:
        lines += ["", "Rerun them with:", "", "```bash",
                  f"python3 scripts/probe_late_tools.py --already-used {used} \\"]
        models = list(dict.fromkeys(item.case.model for item in open_cases)) if args.model else []
        lines += [f"  --region '{args.region}' \\"] if args.region else []
        lines += [f"  --model '{model}' \\" for model in models]
        lines += [f"  --case '{item.case.id}' \\" for item in open_cases]
        lines[-1] = lines[-1].removesuffix(" \\")
        lines.append("```")
    lines += ["", "## Models not in this selection", "", *(untested or ["None."]), "",
              "Bedrock entries without `:thinking` and the `vertexai` copies of question 2 "
              "aren't probed.", "", "## Cases"]
    for item in results:
        if not item.steps:
            continue
        lines += ["", f"### {item.case.id}", "", f"**{item.verdict}**: {item.reason}", "",
                  "| Time (UTC) | Request | HTTP | Input | Cache write | Cache read | Output | "
                  "New tool called | Ended early | Detail |",
                  "|---|---|---|---|---|---|---|---|---|---|"]
        loaded = set()
        for at, step, reply in item.steps:
            if step == "first":
                loaded = loaded_tools(reply)
            shape = CONTROLS[item.case.question] if step == "control" else SHAPES[step]
            followup = (reply.ok and step not in ("first", "control")
                        and item.case.question != 3)
            detail = reply.error[:600] or "; ".join(filter(None, [
                f"stop {reply.stop}",
                "calls " + ", ".join(str(name) for _, name, _ in reply.calls)
                if reply.calls else "",
                f"thinking blocks {reply.thinking}" if step == "first" else "",
                f"input_transformations {json.dumps(reply.transformations)[:300]}"
                if reply.transformations is not None else "", reply.note]))
            lines.append("| " + " | ".join(map(cell, [
                at, f"{step}: {shape}", reply.status or "none", reply.total, reply.write,
                reply.read, reply.output,
                ("yes" if reply.called(loaded) else "no") if followup else None,
                ("yes" if reply.ended_early else "no") if followup else None, detail])) + " |")
    return "\n".join(lines) + "\n"


def write_report(path, text):
    """Replace the report in one step, so an interruption can't truncate it."""
    temporary = path.with_suffix(".tmp")
    temporary.write_text(text)
    temporary.chmod(0o600)
    temporary.replace(path)


def parse_args(argv):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--model", action="append",
                        help="models.yaml name; replaces the default models (repeatable)")
    parser.add_argument("--case", action="append", help="case ID or glob, as listed by --dry-run")
    parser.add_argument("--cap", type=int,
                        help="input token cap for this run (default 600000, or what is left "
                             "of the shared limit if that's less)")
    parser.add_argument("--already-used", type=int, default=0,
                        help="input tokens spent earlier from the shared limit")
    parser.add_argument("--region", help="AWS region for Bedrock")
    parser.add_argument("--output-dir", type=Path, default=ROOT / "tmp")
    parser.add_argument("--timeout-secs", type=int, default=240)
    parser.add_argument("--dry-run", action="store_true",
                        help="list requests and projected tokens; no network, no credentials")
    args = parser.parse_args(argv)
    if args.cap is None:
        args.cap = min(600_000, SHARED_LIMIT - args.already_used)
    if args.cap <= 0 or args.already_used < 0 or args.timeout_secs <= 0:
        parser.error("--cap and --timeout-secs must be positive, --already-used not negative")
    if args.cap + args.already_used > SHARED_LIMIT:
        parser.error(f"--cap plus --already-used is over the shared {SHARED_LIMIT:,} limit")
    return args


def main(argv=None):
    args = parse_args(argv)
    try:
        catalog = load_catalog()
        cases = select_cases(args, catalog)
        print_projection(cases, catalog, args.cap)
        if args.dry_run:
            return 0
        env = credential_env()
    except (SetupError, RuntimeError) as error:  # Our own messages; neither shows values.
        print(f"Setup failed: {error}", file=sys.stderr)
        return 1
    except (OSError, ValueError, yaml.YAMLError) as error:
        print(f"Setup failed: {describe(error)}", file=sys.stderr)
        return 1

    os.umask(0o077)
    stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%S%fZ")
    artifacts = args.output_dir / f"probe-late-tools-{stamp}"
    artifacts.mkdir(parents=True, mode=0o700)
    report = artifacts.with_name(artifacts.name + ".md")
    redactor, budget = SafeRedactor(env), Budget(args.cap)
    credentials = Credentials(env, redactor, args.region)
    untested = untested_models(cases, catalog)
    results = [Result(case) for case in cases]

    def save(state):
        write_report(report, redactor.text(render_report(
            results, budget, args, untested, state, credentials.bedrock_mode())))

    def interrupt(*_):
        raise KeyboardInterrupt

    previous = signal.signal(signal.SIGTERM, interrupt)
    print(f"\nReport: {report}\n", flush=True)
    dead_routes, state, code = {}, "finished", 0
    try:
        save("running")
        with (artifacts / "exchanges.jsonl").open("w") as log:
            runner = Runner(catalog, credentials, budget, redactor, log, args.timeout_secs)
            for index, result in enumerate(results):
                route = result.case.route
                if route in dead_routes:
                    result.reason = dead_routes[route]
                    continue
                print(result.case.id, flush=True)
                try:
                    runner.run(result)
                except RouteStop as error:
                    result.reason = dead_routes[route] = f"{route} stopped: {error}"
                    if not any(reply.ok for *_, reply in result.steps):
                        result.verdict = "skipped"
                except (BudgetStop, KeyboardInterrupt) as error:
                    stopped = isinstance(error, BudgetStop)
                    state = f"stopped at the cap ({error})" if stopped else "interrupted"
                    code = 3 if stopped else 130
                    for item in results[index:]:
                        item.reason = f"not run: {state}"
                    if result.steps:
                        result.reason = f"incomplete: {state}"
                    else:
                        result.verdict = "skipped"
                    break
                except Exception as error:  # A surprise in one case mustn't lose the rest.
                    line = [frame.lineno for frame in traceback.extract_tb(error.__traceback__)
                            if frame.filename == __file__][-1]
                    result.reason = f"probe error at line {line}: {describe(error)}"
                print(f"  {result.verdict}: {result.reason}", flush=True)
                save("running")
    except KeyboardInterrupt:  # Between cases; results so far are in place.
        state, code = "interrupted", 130
    finally:
        signal.signal(signal.SIGTERM, previous)
    save(state)
    print(f"\n{state}. {budget.spent:,} input tokens used. Report: {report}")
    return code


if __name__ == "__main__":
    sys.exit(main())
