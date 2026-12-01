# SPDX-License-Identifier: MIT OR Apache-2.0
"""Deterministic review grouping and scoped guidance; no model or persistent state."""

import difflib
from collections import deque
from pathlib import PurePosixPath


PLAN_VERSION = 1
DEFAULT_MAX_FILES = 10
DEFAULT_MAX_BYTES = 64000
CHECKLISTS = {
    "rust": "Trace ownership, guard lifetimes across await, cancellation and shutdown paths. "
            "Check reachable panic/error behavior and wire/API compatibility at actual consumers. "
            "Do not duplicate rustc, Clippy or formatting checks; establish a concrete runtime consequence.",
    "python": "Trace exception scope, mutable shared/default state, and subprocess argument/environment boundaries. "
              "Verify actual inputs and callers before claiming injection or an unhandled failure. "
              "Check cleanup on errors; avoid mechanically enforced style findings.",
    "javascript": "Trace asynchronous ordering, stale results, subscription/resource cleanup and runtime input shapes. "
                  "Check changed interfaces at consumers and real error paths. "
                  "Do not duplicate type-checker or linter diagnostics without a distinct runtime consequence.",
    "agent": "Treat this as executable instruction code. Follow rendered instruction order, available tool names, "
             "schemas and cross-agent handoffs. Check early exits, error handling and conflicting instructions. "
             "Prompt-loading tests prove assembly, not live model judgment.",
    "configuration": "Check the structure and meaning consumed by the actual loader, defaults, interpolation and "
                     "rollout compatibility. Separate version-only dependency changes from other behavior. "
                     "Do not infer semantics from syntax or flag a parser/linter result without evidence.",
    "general": "Review introduced behavior against its consumers. Establish a concrete trigger and consequence "
               "before reporting a defect. Preserve inspection limits for non-text inputs; do not invent source excerpts.",
}


def checklist(path):
    name = PurePosixPath(path).name
    suffix = PurePosixPath(path).suffix.lower()
    if name in ("AGENTS.md", "CLAUDE.md") or (suffix == ".md" and "agents" in PurePosixPath(path).parts):
        return "agent"
    return {".rs": "rust", ".py": "python", ".js": "javascript", ".jsx": "javascript",
            ".ts": "javascript", ".tsx": "javascript", ".mjs": "javascript", ".cjs": "javascript",
            ".yaml": "configuration", ".yml": "configuration", ".json": "configuration",
            ".toml": "configuration"}.get(suffix, "general")


def instruction_paths(path):
    parts = PurePosixPath(path).parts[:-1]
    return [str(PurePosixPath(*parts[:depth], "AGENTS.md")) for depth in range(len(parts) + 1)]


def source_text(side, path, read_version, fingerprint):
    pending, resolved, links = deque(PurePosixPath(path).parts), [], []
    # Parent links do not make a missing candidate instruction file mandatory.
    leaf_linked = False
    while pending:
        part = pending.popleft()
        if part in ("", "."):
            continue
        if part == "..":
            if not resolved:
                raise ValueError(f"review guidance link escapes the repository: {side}:{path}")
            resolved.pop()
            continue
        if part.lower() == ".git":
            raise ValueError(f"review guidance cannot resolve into private Git metadata: {side}:{path}")
        current = str(PurePosixPath(*resolved, part))
        kind, data, _mode = read_version(side, current)
        if kind == "absent" and not leaf_linked:
            return None
        if kind == "symlink":
            if len(links) >= 8:
                raise ValueError(f"review guidance symlink cycle or excessive depth: {side}:{path}")
            target = data.decode("utf-8")
            if not target:
                raise ValueError(f"review guidance must resolve to a UTF-8 text file: {side}:{path}")
            if target.startswith("/") or "\\" in target or ":" in target:
                raise ValueError(f"review guidance link escapes the repository: {side}:{path}")
            if not pending:
                leaf_linked = True
            links.append({"path": current, "target": target, "sha256": fingerprint(data)})
            # Expand components before processing '..': a symlinked directory's
            # parent can differ from the parent of its spelling in the checkout.
            pending.extendleft(reversed(target.split("/")))
            continue
        if pending and kind == "directory":
            resolved.append(part)
            continue
        if pending and not leaf_linked:
            return None
        if not pending and kind == "text":
            return {"kind": "instructions", "path": path, "resolved_path": current,
                    "sha256": fingerprint(data), "links": links, "text": data.decode("utf-8")}
        raise ValueError(f"review guidance must resolve to a UTF-8 text file: {side}:{path}")
    raise ValueError(f"review guidance must resolve to a UTF-8 text file: {side}:{path}")


def diff_bytes(contents):
    old = contents["old"]
    before = old[1].decode("utf-8").splitlines(keepends=True) if old[0] == "text" else []
    total = 0
    for side in ("new", "staged"):
        if side not in contents or (side == "staged" and contents[side] == contents["new"]):
            continue
        version = contents[side]
        after = version[1].decode("utf-8").splitlines(keepends=True) if version[0] == "text" else []
        total += sum(len(line.encode("utf-8")) for line in difflib.unified_diff(before, after))
    return total


def positive_limit(request, key, default):
    value = request.get(key, default)
    if type(value) is not int or value < 1:
        raise ValueError(f"{key} must be a positive integer")
    return value


def file_context(snapshot, read_version, hash_value, fingerprint):
    sources, cache, files = {}, {}, []

    def register(source, view):
        key = hash_value(source)[:16]
        if key not in sources:
            sources[key] = {**source, "source_id": key, "views": []}
        if view not in sources[key]["views"]:
            sources[key]["views"].append(view)
        return key

    for item in snapshot["files"]:
        path = item["path"]
        sides = ("old", "new", "staged") if snapshot["include_worktree"] else ("old", "new")
        contents = {side: read_version(side, path) for side in sides}
        # A matching diff byte count is a budget check, not a content identity check.
        for side, (kind, data, mode) in contents.items():
            if {"kind": kind, "sha256": fingerprint(data), "mode": mode} != item["versions"][side]:
                raise ValueError(f"{path}: {side} changed after snapshot capture; capture a new snapshot")
        by_view = {}
        for side in ("old", "new", "staged"):
            if side not in contents or (side != "new" and contents[side][0] == "absent"):
                continue
            ids = []
            for policy_path in instruction_paths(path):
                key = (side, policy_path)
                if key not in cache:
                    cache[key] = source_text(side, policy_path, read_version, fingerprint)
                if cache[key] is not None:
                    ids.append(register(cache[key], side))
            language = checklist(path)
            ids.append(register({"kind": "checklist", "path": f"builtin:{language}",
                                 "sha256": fingerprint(CHECKLISTS[language].encode()),
                                 "text": CHECKLISTS[language]}, "advisory"))
            by_view[side] = ids
        files.append({**item, "diff_bytes": diff_bytes(contents), "guidance": by_view})
    return files, list(sources.values())


def normalize_proposals(proposals, files):
    if not isinstance(proposals, list):
        raise ValueError("groups must be an array")
    by_id = {item["file_id"]: item for item in files}
    seen, normalized = set(), []
    for proposal in proposals:
        if not isinstance(proposal, dict) or not isinstance(proposal.get("file_ids"), list):
            raise ValueError("each proposed group needs a file_ids array")
        label = proposal.get("label", "proposed group")
        if not isinstance(label, str) or not label.strip():
            raise ValueError("group labels must be nonempty strings")
        ids = []
        for file_id in proposal["file_ids"]:
            if not isinstance(file_id, str) or file_id not in by_id:
                raise ValueError(f"unknown proposed file_id: {file_id}")
            if file_id not in seen:
                ids.append(file_id)
                seen.add(file_id)
        if ids:
            normalized.append({"label": label, "file_ids": ids})
    fallback = {}
    for item in files:
        if item["file_id"] not in seen:
            directory = str(PurePosixPath(item["path"]).parent)
            fallback.setdefault(directory, []).append(item["file_id"])
    normalized.extend({"label": directory, "file_ids": ids} for directory, ids in sorted(fallback.items()))
    return normalized


def build_plan(snapshot, request, read_version, hash_value, fingerprint):
    max_files = positive_limit(request, "max_files", DEFAULT_MAX_FILES)
    max_bytes = positive_limit(request, "max_context_bytes", DEFAULT_MAX_BYTES)
    files, sources = file_context(snapshot, read_version, hash_value, fingerprint)
    proposals = normalize_proposals(request.get("groups", []), files)
    by_id = {item["file_id"]: item for item in files}
    source_sizes = {source["source_id"]: len(source["text"].encode("utf-8")) for source in sources}
    groups, deferred = [], []

    def bundle(label, ids):
        rules = sorted({rule for file_id in ids for view in by_id[file_id]["guidance"].values() for rule in view})
        cost = sum(by_id[file_id]["diff_bytes"] for file_id in ids) + sum(source_sizes[rule] for rule in rules)
        return {"group_id": "group-" + hash_value(sorted(ids))[:16], "label": label,
                "file_ids": ids, "source_ids": rules, "context_bytes": cost}

    for proposal in proposals:
        pending = []
        for file_id in proposal["file_ids"]:
            single = bundle(proposal["label"], [file_id])
            if single["context_bytes"] > max_bytes:
                deferred.append({"file_id": file_id, "path": by_id[file_id]["path"],
                                 "reason": "diff and guidance exceed max_context_bytes",
                                 "context_bytes": single["context_bytes"]})
                continue
            candidate = bundle(proposal["label"], pending + [file_id])
            if pending and (len(candidate["file_ids"]) > max_files or candidate["context_bytes"] > max_bytes):
                groups.append(bundle(proposal["label"], pending))
                pending = []
            pending.append(file_id)
        if pending:
            groups.append(bundle(proposal["label"], pending))
    plan = {"plan_version": PLAN_VERSION, "input_id": snapshot["input_id"],
            "max_files": max_files, "max_context_bytes": max_bytes, "proposals": proposals,
            "files": files, "sources": sources, "groups": groups, "deferred": deferred}
    plan["plan_id"] = hash_value(plan)
    return plan


def group_payload(plan, snapshot, group_id):
    group = next((group for group in plan["groups"] if group["group_id"] == group_id), None)
    if group is None:
        raise ValueError(f"unknown review group: {group_id}")
    return {"plan_id": plan["plan_id"], "input_id": plan["input_id"],
            **{key: snapshot[key] for key in ("worktree", "base", "head", "include_worktree")},
            "group": group,
            "files": [item for item in plan["files"] if item["file_id"] in group["file_ids"]],
            "sources": [source for source in plan["sources"] if source["source_id"] in group["source_ids"]]}


def check_assignments(plan, assignments):
    groups = {group["group_id"]: set(group["file_ids"]) for group in plan["groups"]}
    for assignment in assignments:
        scope = assignment.get("scope", "group")
        domain = assignment.get("domain")
        if not isinstance(domain, str) or not domain.strip():
            raise ValueError("grouped assignments need a nonempty domain")
        if scope == "global" and domain in ("urania", "terpsichore"):
            continue
        if scope == "upstream" and domain == "laocoon":
            continue
        if scope != "group" or assignment.get("group_id") not in groups:
            raise ValueError("grouped assignments need a valid group_id; only Urania/Terpsichore are global and Laocoon upstream")
        if not set(assignment["file_ids"]) <= groups[assignment["group_id"]]:
            raise ValueError("an assignment may not span review groups")
