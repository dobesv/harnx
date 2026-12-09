# Appends the harnx attribution footer to the `body` of a GitHub MCP comment,
# reply or review tool call. The visible line says a coding agent posted it;
# the trailing HTML comment is a versioned, machine-readable record of who did.
# Calls without a usable body (reaction-only calls, review methods that carry
# no body), bodies that already end with a marker, and bodies the footer would
# push over GitHub's length limit pass through untouched.
#
# The footer format is a contract shared with the package `github-attribution`
# middleware (packages/pantheon/middleware/github-attribution.py); both scripts
# run the same test-case table in
# crates/harnx-runtime/tests/it/middleware/github_attribution.rs.
import json

MARKER = "<!-- coding-agent:v1 "
# GitHub rejects comment bodies longer than this many characters.
MAX_BODY = 65536


def known(value):
    return value if isinstance(value, str) and value != "" else None


def visible(value):
    return value.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def already_footed(text):
    # Any terminal lookalike counts, even with broken JSON, so retries and
    # edits never stack footers.
    start = text.rfind(MARKER)
    if start < 0 or not text.endswith("-->"):
        return False
    inner = text[start + len(MARKER) : len(text) - 3]
    return "-->" not in inner


def footer(identity):
    record = {"harness": "harnx"}
    parts = ["harnx"]
    for key in ["agent", "model", "session_id"]:
        value = identity[key]
        if value is None:
            continue
        record[key] = value
        if key != "session_id":
            parts.append(visible(value))
    # Escape what could end the HTML comment early; the result is still JSON.
    encoded = (
        json.dumps(record, separators=(",", ":"))
        .replace("<", "\\u003c")
        .replace(">", "\\u003e")
        .replace("--", "-\\u002d")
    )
    return (
        "\n\n---\n\n<sub>Posted by a coding agent · "
        + " · ".join(parts)
        + "</sub>\n\n"
        + MARKER
        + encoded
        + " -->"
    )


request = tool_input()
args = request["arguments"]
body = args.get("body") if isinstance(args, dict) else None
if not isinstance(body, str) or body.strip() == "" or already_footed(body.rstrip()):
    respond(call_next())
else:
    agent = known(request.get("agent"))
    if agent == "%%":
        agent = None
    identity = {
        "agent": agent,
        "model": known(request.get("model")),
        "session_id": known(request.get("session_id")),
    }
    footed = body.rstrip() + footer(identity)
    if len(footed) > MAX_BODY:
        # The footer would push the body over GitHub's limit and the post
        # would fail. Post it unattributed instead.
        respond(call_next())
    else:
        args["body"] = footed
        respond(call_next(args))
