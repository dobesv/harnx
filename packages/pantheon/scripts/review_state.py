#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Read-only review input capture, coverage accounting and excerpt anchoring.

The Bash tools pass arguments through the environment, stdin or a JSON file. No review state is written here:
plans own the records, and concurrent reviewers never mutate a shared file. The record modes take plan note
bodies and return the notes (and final artifact) for the calling script tool to save, so no model has to
copy review JSON from one tool into another.
"""

from datetime import datetime
import difflib
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys


SCHEMA_VERSION = 1
SEVERITIES = {"critical", "high", "medium", "low"}
CONFIDENCES = {"high", "medium", "low"}
DISPOSITIONS = {"blocker", "potential_blocker", "issue", "suggestion", "nitpick", "highlight", "question"}


def digest(value):
    return hashlib.sha256(value).hexdigest()


def identity(value):
    return digest(json.dumps(value, sort_keys=True, ensure_ascii=True, separators=(",", ":")).encode())


def review_inputs(snapshot):
    return {key: value for key, value in snapshot.items() if key not in ("input_id", "excluded")}


def git(repo, *args, missing=False):
    result = subprocess.run(
        ["git", "--no-pager", "-c", "core.fsmonitor=false", "-C", str(repo), *args],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        timeout=60, check=False,
    )
    if result.returncode and not missing:
        raise ValueError(f"git {args[0]} failed: {os.fsdecode(result.stderr).strip()}")
    return None if result.returncode else result.stdout


def resolve(repo, revision):
    return git(repo, "rev-parse", "--verify", "--end-of-options", revision + "^{commit}").decode().strip()


def changed_paths(repo, *revisions):
    raw = git(repo, "diff", "--no-ext-diff", "--no-textconv", "--no-renames", "--name-only", "-z", *revisions, "--")
    return {os.fsdecode(path) for path in raw.split(b"\0") if path}


def tree_version(repo, revision, path):
    if revision == ":":
        entry = git(repo, "ls-files", "--stage", "-z", "--", ":(literal)" + path)
        rows = [row for row in entry.split(b"\0") if row]
        exact = [row for row in rows if row.split(b"\t", 1)[1] == os.fsencode(path)]
        if not rows:
            return "absent", b"", "000000"
        if not exact:
            return "directory", entry, "040000"
        fields = exact[0].split(b"\t", 1)[0].split()
        if len(exact) != 1 or fields[2] != b"0":
            raise ValueError(f"unmerged index entry: {path}")
    else:
        entry = git(repo, "ls-tree", "-z", revision, "--", ":(literal)" + path)
        if not entry:
            return "absent", b"", "000000"
        fields = entry.split(b"\t", 1)[0].split()
    mode, object_id = fields[0], fields[1] if revision == ":" else fields[2]
    if mode == b"040000":
        return "directory", object_id, mode.decode()
    if mode == b"160000":
        return "gitlink", object_id, mode.decode()
    data = git(repo, "cat-file", "blob", object_id.decode())
    return ("symlink" if mode == b"120000" else text_kind(data)), data, mode.decode()


def text_kind(data):
    try:
        data.decode("utf-8")
    except UnicodeDecodeError:
        return "binary"
    return "binary" if b"\0" in data else "text"


def working_version(repo, path):
    target = repo / path
    # A directory replaced by a link must not make us read outside the checkout.
    parent = repo
    for component in Path(path).parts[:-1]:
        parent /= component
        if parent.is_symlink() or parent.is_file():
            return "absent", b"", "000000"
    try:
        mode = target.lstat().st_mode
    except (FileNotFoundError, NotADirectoryError):
        return "absent", b"", "000000"
    if stat.S_ISLNK(mode):
        return "symlink", os.fsencode(os.readlink(target)), "120000"
    if stat.S_ISDIR(mode):
        if (target / ".git").exists():
            if git(target, "status", "--porcelain", "-z", "--untracked-files=all", "--ignore-submodules=none"):
                raise ValueError(f"dirty nested Git repository requires a separate review: {path}")
            return "gitlink", resolve(target, "HEAD").encode(), "160000"
        return "directory", git(repo, "diff", "--no-ext-diff", "--no-textconv", "HEAD", "--", ":(literal)" + path), "040000"
    if not stat.S_ISREG(mode):
        raise ValueError(f"not a regular review file: {path}")
    data = target.read_bytes()
    return text_kind(data), data, "100755" if mode & stat.S_IXUSR else "100644"


def version_info(version):
    kind, data, mode = version
    return {"kind": kind, "sha256": digest(data), "mode": mode}


def versions(repo, snapshot, path):
    sides = ("old", "new", "staged") if snapshot["include_worktree"] else ("old", "new")
    return {side: read_version(repo, snapshot, side, path) for side in sides}


def read_version(repo, snapshot, side, path):
    if side == "new" and snapshot["include_worktree"]:
        return working_version(repo, path)
    revision = ":" if side == "staged" else snapshot["base" if side == "old" else "head"]
    return tree_version(repo, revision, path)


def capture(request):
    repo = Path(request["worktree"]).resolve(strict=True)
    root = Path(os.fsdecode(git(repo, "rev-parse", "--show-toplevel")).strip()).resolve()
    if root != repo:
        raise ValueError("worktree must name the Git repository root")
    head = resolve(repo, request.get("head", "HEAD"))
    base = resolve(repo, request.get("base", "origin/HEAD"))
    merge_base = git(repo, "merge-base", base, head).decode().strip()
    include_worktree = request.get("include_worktree", True)
    if not isinstance(include_worktree, bool):
        raise ValueError("include_worktree must be boolean")
    if include_worktree and resolve(repo, "HEAD") != head:
        raise ValueError("local review head must match the checked-out HEAD")
    snapshot = {"schema_version": SCHEMA_VERSION, "worktree": str(repo), "base": merge_base,
                "head": head, "include_worktree": include_worktree}
    paths = changed_paths(repo, merge_base, head)
    if include_worktree:
        paths |= changed_paths(repo, "--cached", head) | changed_paths(repo)
        for raw_path in git(repo, "ls-files", "--others", "--exclude-standard", "-z").split(b"\0"):
            if not raw_path:
                continue
            path = os.fsdecode(raw_path)
            if path.endswith("/"):
                raise ValueError(f"untracked nested Git repository requires a separate review: {path}")
            paths.add(path)
    snapshot["files"] = []
    snapshot["excluded"] = []
    for path in sorted(paths):
        if path.startswith(".agent/reviews/"):
            snapshot["excluded"].append({"path": path, "reason": "review_artifact"})
            continue
        contents = versions(repo, snapshot, path)
        snapshot["files"].append({"file_id": identity(path)[:16], "path": path,
                                  "versions": {side: version_info(v) for side, v in contents.items()}})
    snapshot["input_id"] = identity(review_inputs(snapshot))
    return snapshot


def source_lines(version):
    return version[1].decode("utf-8").splitlines() if version[0] == "text" else []


def changed_lines(old, new, side):
    lines = set()
    for tag, a, b, c, d in difflib.SequenceMatcher(None, old, new, autojunk=False).get_opcodes():
        if tag != "equal":
            start, end = (a, b) if side == "old" else (c, d)
            lines.update(range(start + 1, end + 1))
    return lines


def anchor(finding, contents):
    side = finding.get("side", "new")
    if side not in contents:
        return {"status": "invalid_side"}
    if contents[side][0] != "text":
        return {"status": "non_text"}
    quote = finding.get("quote")
    if not isinstance(quote, str) or not quote.strip():
        return {"status": "missing_quote"}
    target = source_lines(contents[side])
    excerpt = quote.splitlines()
    matches = [i + 1 for i in range(len(target) - len(excerpt) + 1) if target[i:i + len(excerpt)] == excerpt]
    hint = finding.get("start_line")
    if hint is not None:
        if type(hint) is not int or hint not in matches:
            return {"status": "invalid_line_hint"}
        matches = [hint]
    if len(matches) != 1:
        return {"status": "ambiguous" if matches else "not_found"}
    start = matches[0]
    touched = set()
    if side == "old":
        for other in ("new", "staged"):
            if other in contents:
                touched |= changed_lines(target, source_lines(contents[other]), "old")
    else:
        touched = changed_lines(source_lines(contents["old"]), target, "new")
    if not touched.intersection(range(start, start + len(excerpt))):
        return {"status": "outside_change"}
    return {"status": "anchored", "side": side, "start_line": start, "end_line": start + len(excerpt) - 1}


def checked_findings(reviewer, result, files, repo, snapshot, errors):
    findings = []
    for item in result.get("findings", []):
        finding = dict(item)
        required = ("summary", "impact", "remedy", "evidence")
        if any(not isinstance(finding.get(k), str) or not finding[k].strip() for k in required):
            errors.append(f"{reviewer}: finding needs summary, impact, remedy and evidence")
        if (finding.get("severity") not in SEVERITIES or finding.get("confidence") not in CONFIDENCES
                or finding.get("disposition") not in DISPOSITIONS):
            errors.append(f"{reviewer}: invalid severity, confidence or disposition")
        file_id = finding.get("file_id")
        if file_id not in files:
            errors.append(f"{reviewer}: finding references unknown file_id {file_id}")
            finding["anchor"] = {"status": "unknown_file"}
        else:
            path = files[file_id]["path"]
            finding["path"] = path
            finding["anchor"] = anchor(finding, versions(repo, snapshot, path))
            if finding["anchor"]["status"] != "anchored":
                errors.append(f"{reviewer}: {path}: {finding['anchor']['status']}")
        finding["reviewer"] = reviewer
        finding["finding_id"] = identity([reviewer, file_id, finding.get("side", "new"),
                                           finding["anchor"].get("start_line", finding.get("start_line")),
                                           finding.get("quote"), finding.get("summary")])[:16]
        findings.append(finding)
    return findings


def verify_snapshot(snapshot):
    if not isinstance(snapshot, dict):
        raise ValueError("snapshot must be a JSON object")
    if snapshot.get("schema_version") != SCHEMA_VERSION:
        raise ValueError("unsupported review snapshot schema")
    expected = review_inputs(snapshot)
    if identity(expected) != snapshot.get("input_id"):
        raise ValueError("snapshot input_id does not match its contents")
    current = capture({key: snapshot[key] for key in ("worktree", "base", "head", "include_worktree")})
    if review_inputs(current) != expected:
        raise ValueError("review inputs changed; capture a new snapshot and re-review affected inputs")
    return current


def prepare_plan(request):
    from review_plan import build_plan, group_payload

    snapshot = request["snapshot"]
    verify_snapshot(snapshot)
    reader = lambda side, path: read_version(Path(snapshot["worktree"]), snapshot, side, path)
    plan = build_plan(snapshot, request, reader, identity, digest)
    verify_snapshot(snapshot)
    if build_plan(snapshot, request, reader, identity, digest) != plan:
        raise ValueError("review guidance changed during planning")
    return group_payload(plan, snapshot, request["group_id"]) if "group_id" in request else plan


def verify_plan(plan, snapshot):
    from review_plan import build_plan

    # Ignored instruction files can change without changing the Git snapshot.
    # Rebuild their provenance rather than trusting the saved source list.
    request = {"groups": plan["proposals"], "max_files": plan["max_files"],
               "max_context_bytes": plan["max_context_bytes"]}
    reader = lambda side, path: read_version(Path(snapshot["worktree"]), snapshot, side, path)
    if build_plan(snapshot, request, reader, identity, digest) != plan:
        raise ValueError("review plan or scoped guidance changed; prepare a new plan")


def check_result_shape(result):
    if not isinstance(result, dict) or not isinstance(result.get("reviewer"), str):
        raise ValueError("each reviewer result needs a reviewer name")
    if not isinstance(result.get("coverage"), list) or not isinstance(result.get("findings"), list):
        raise ValueError("each reviewer result needs coverage and findings arrays")
    if "domain_summary" in result and not isinstance(result["domain_summary"], str):
        raise ValueError("domain_summary must be a string")
    for finding in result["findings"]:
        if not isinstance(finding, dict):
            raise ValueError("findings must be objects")
        # These fields are looked up in sets and dicts, where a list or object raises TypeError.
        for key in ("file_id", "side", "severity", "confidence", "disposition"):
            if finding.get(key) is not None and not isinstance(finding[key], str):
                raise ValueError(f"finding {key} must be a string")


def check_coverage(reviewer, entries, ids):
    reported = {}
    for entry in entries:
        if not isinstance(entry, dict):
            raise ValueError(f"{reviewer}: coverage entries must be objects")
        file_id = entry.get("file_id")
        if file_id not in ids or file_id in reported:
            raise ValueError(f"{reviewer}: unexpected or duplicate coverage {file_id}")
        if entry.get("status") not in ("reviewed", "skipped"):
            raise ValueError("coverage status must be reviewed or skipped")
        if not isinstance(entry.get("evidence"), str) or not entry["evidence"].strip():
            raise ValueError("coverage needs evidence (or a concrete skip reason)")
        reported[file_id] = entry
    return reported


def validate(request):
    if not isinstance(request, dict) or not isinstance(request.get("snapshot"), dict):
        raise ValueError("validation input and snapshot must be JSON objects")
    snapshot = request["snapshot"]
    current = verify_snapshot(snapshot)
    observed = review_inputs(current)
    plan = request.get("plan")
    if plan is None and any("group_id" in item or "scope" in item for item in request["assignments"]):
        raise ValueError("grouped assignments require their review plan")
    if plan is not None:
        from review_plan import check_assignments

        verify_plan(plan, snapshot)
        check_assignments(plan, request["assignments"])
    repo = Path(snapshot["worktree"])
    files = {f["file_id"]: f for f in snapshot["files"]}
    errors, coverage, findings, summaries = [], [], [], []
    assigned = set()
    reviewers = set()
    results = {}
    for result in request["results"]:
        check_result_shape(result)
        reviewer = result["reviewer"]
        if "domain_summary" in result:
            summaries.append({"reviewer": reviewer, "summary": result["domain_summary"]})
        if reviewer in results:
            raise ValueError(f"duplicate result for {reviewer}")
        results[reviewer] = result
    for assignment in request["assignments"]:
        reviewer = assignment["reviewer"]
        if not isinstance(reviewer, str) or not reviewer or reviewer in reviewers:
            raise ValueError("assignment reviewers must be nonempty and unique")
        reviewers.add(reviewer)
        ids = assignment["file_ids"]
        if not isinstance(ids, list) or not ids or len(set(ids)) != len(ids) or any(i not in files for i in ids):
            raise ValueError(f"{reviewer}: assignment needs unique snapshot file_ids")
        assigned.update(ids)
        result = results.get(reviewer, {})
        reported = check_coverage(reviewer, result.get("coverage", []), ids)
        for file_id in ids:
            entry = reported.get(file_id, {"file_id": file_id, "status": "missing", "evidence": "no coverage record"})
            row = {**entry, "reviewer": reviewer, "path": files[file_id]["path"]}
            if plan is not None:
                row.update(group_id=assignment.get("group_id"), scope=assignment.get("scope", "group"),
                           domain=assignment["domain"])
            coverage.append(row)
        scoped_files = {i: files[i] for i in ids}
        checked = checked_findings(reviewer, result, scoped_files, repo, snapshot, errors)
        if plan is not None:
            for finding in checked:
                finding.update(domain=assignment["domain"], group_id=assignment.get("group_id"))
        findings.extend(checked)
    if set(results) - reviewers:
        raise ValueError("results contain unassigned reviewers")
    finding_ids = [finding["finding_id"] for finding in findings]
    if len(set(finding_ids)) != len(finding_ids):
        errors.append("duplicate findings; submit each finding once per reviewer")
    deferred = {item["file_id"]: item for item in plan["deferred"]} if plan is not None else {}
    for file_id in (files.keys() - assigned) | deferred.keys():
        reason = deferred[file_id]["reason"] if file_id in deferred else "file has no assigned review domain"
        coverage.append({"file_id": file_id, "path": files[file_id]["path"],
                         "status": "deferred" if file_id in deferred else "missing",
                         "reviewer": None, "evidence": reason})
    complete = all(c["status"] == "reviewed" for c in coverage) and not errors
    # Catch edits made while findings were being anchored too.
    final = capture({key: snapshot[key] for key in ("worktree", "base", "head", "include_worktree")})
    if review_inputs(final) != observed:
        raise ValueError("review inputs changed during validation")
    if plan is not None:
        verify_plan(plan, snapshot)
    result = {"schema_version": SCHEMA_VERSION, "input_id": snapshot["input_id"],
              "state": "complete" if complete else "partial", "coverage": coverage,
              "findings": findings, "domain_summaries": summaries, "errors": errors, "excluded": final["excluded"]}
    if plan is not None:
        result.update(plan_id=plan["plan_id"], deferred=plan["deferred"])
    return result


SLUG_CHARS = set("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-")


def note_json(notes, name, required=True):
    """Parse a plan note that holds one JSON value, tolerating one Markdown code fence around it."""
    body = notes.get(name)
    if body is None:
        if required:
            raise ValueError(f"plan note {name} is missing")
        return None
    if not isinstance(body, str):
        raise ValueError(f"plan note {name} must be text")
    text = body.strip()
    if text.startswith("```") and text.endswith("```"):
        text = text[text.index("\n") + 1 if "\n" in text else 3:-3].strip()
    try:
        return json.loads(text)
    except json.JSONDecodeError as error:
        raise ValueError(f"plan note {name} is not valid JSON: {error}") from None


def saved(note_id, value):
    return {"id": note_id, "body": json.dumps(value, ensure_ascii=True)}


def record_plan(request):
    """Plan from saved notes; returns every note to save and a summary small enough for the coordinator."""
    from review_plan import group_payload

    notes = request["notes"]
    snapshot = note_json(notes, "review-snapshot")
    if request.get("groups") is not None:
        groups, source = request["groups"], "groups argument"
    elif "review-group-proposals" in notes:
        groups, source = note_json(notes, "review-group-proposals"), "review-group-proposals note"
    else:
        groups, source = [], "directory groups"
    limits = {key: request[key] for key in ("max_files", "max_context_bytes") if request.get(key) is not None}
    plan = prepare_plan({"snapshot": snapshot, "groups": groups, **limits})
    # The bundles come from the plan just verified, so rebuilding it per group would only repeat that work.
    bundles = [saved("review-group-" + group["group_id"], group_payload(plan, snapshot, group["group_id"]))
               for group in plan["groups"]]
    paths = {item["file_id"]: item["path"] for item in plan["files"]}
    summary = {"plan_id": plan["plan_id"], "input_id": plan["input_id"], "proposals_from": source,
               "max_files": plan["max_files"], "max_context_bytes": plan["max_context_bytes"],
               "groups": [{"group_id": group["group_id"], "label": group["label"],
                           "context_bytes": group["context_bytes"],
                           "files": [{"file_id": i, "path": paths[i]} for i in group["file_ids"]]}
                          for group in plan["groups"]],
               "deferred": plan["deferred"], "source_count": len(plan["sources"])}
    notes_out = [saved("review-plan", plan), *bundles]
    summary["notes_saved"] = [note["id"] for note in notes_out]
    return {"notes": notes_out, "files": [], "summary": summary}


def written_at(note, stamp):
    """Parse a plan note's RFC 3339 write time. Python before 3.11 reads at most six fractional digits."""
    if not isinstance(stamp, str):
        raise ValueError(f"plan note {note} has no write time")
    try:
        return datetime.fromisoformat(re.sub(r"(\.\d{6})\d+", r"\1", stamp).replace("Z", "+00:00"))
    except ValueError:
        raise ValueError(f"plan note {note} has an unreadable write time {stamp!r}") from None


def collect_results(notes, assignments, written=None):
    """Split assigned specialist records into usable, unusable and absent ones.

    With note write times, a record older than review-snapshot is unusable: it reviewed an earlier
    snapshot, and its coverage would otherwise count for files that have changed since.
    """
    written = written or {}
    since = written_at("review-snapshot", written["review-snapshot"]) if "review-snapshot" in written else None
    results, invalid, missing = [], [], []
    for assignment in assignments:
        reviewer = assignment.get("reviewer") if isinstance(assignment, dict) else None
        if not isinstance(reviewer, str) or not reviewer:
            raise ValueError("review-assignments entries need reviewer names")
        name = "findings-" + reviewer
        if name not in notes:
            missing.append(reviewer)
            continue
        try:
            if since is not None and name in written and written_at(name, written[name]) < since:
                raise ValueError("written before the current review-snapshot; the reviewer must review again")
            result = note_json(notes, name)
            check_result_shape(result)
            if result["reviewer"] != reviewer:
                raise ValueError(f"record names reviewer {result['reviewer']!r}, expected {reviewer!r}")
            ids = assignment.get("file_ids") if isinstance(assignment.get("file_ids"), list) else []
            check_coverage(reviewer, result["coverage"], ids)
        except ValueError as error:
            invalid.append({"reviewer": reviewer, "note": name, "problem": str(error)})
            continue
        results.append(result)
    return results, invalid, missing


def record_validate(request):
    """Validate from saved notes. Unusable specialist records are left out and listed, never dropped silently."""
    notes = request["notes"]
    final = request.get("final", False)
    if not isinstance(final, bool):
        raise ValueError("final must be boolean")
    snapshot = note_json(notes, "review-snapshot")
    plan = note_json(notes, "review-plan", required=False)
    assignments = note_json(notes, "review-assignments")
    if not isinstance(assignments, list):
        raise ValueError("review-assignments must be a JSON array")
    written = request.get("written") or {}
    if not isinstance(written, dict):
        raise ValueError("written must map note names to write times")
    results, invalid, missing = collect_results(notes, assignments, written)
    data = {"snapshot": snapshot, "assignments": assignments, "results": results}
    if plan is not None:
        data["plan"] = plan
    validation = validate(data)
    note_id = "final-validation" if final else "compiled-findings"
    notes_out = [saved(note_id, validation), saved("invalid-results", invalid)]
    files = []
    if final:
        slug = request.get("slug")
        if not isinstance(slug, str) or not slug or set(slug) - SLUG_CHARS or slug.startswith("."):
            raise ValueError("a final validation needs the review plan's slug")
        verdicts = {}
        for name in sorted(notes):
            if name.startswith("discourse-"):
                try:
                    verdicts[name[len("discourse-"):]] = note_json(notes, name)
                except ValueError:
                    verdicts[name[len("discourse-"):]] = notes[name]
        # The artifact keeps each unusable record's body so its concerns survive; the summary stays compact.
        unusable = [{**item, "body": notes[item["note"]]} for item in invalid]
        artifact = {"schema_version": SCHEMA_VERSION, "snapshot": snapshot, "plan": plan,
                    "assignments": assignments, "results": results, "invalid_results": unusable,
                    "missing_results": missing, "validation": validation, "judge_verdicts": verdicts}
        files.append({"path": str(Path(snapshot["worktree"]) / ".agent" / "reviews" / (slug + ".json")),
                      "content": json.dumps(artifact, ensure_ascii=True, indent=1)})
    summary = {
        "state": validation["state"], "input_id": validation["input_id"], "plan_id": validation.get("plan_id"),
        "notes_saved": [note["id"] for note in notes_out], "artifact": files[0]["path"] if files else None,
        "errors": validation["errors"], "missing_results": missing, "invalid_results": invalid,
        "gaps": [{key: row.get(key) for key in ("reviewer", "path", "status", "evidence")}
                 for row in validation["coverage"] if row["status"] != "reviewed"],
        "domain_summaries_from": [item["reviewer"] for item in validation["domain_summaries"]],
        "findings": [compact_finding(finding) for finding in validation["findings"]],
    }
    return {"notes": notes_out, "files": files, "summary": summary}


def compact_finding(finding):
    anchor = finding.get("anchor", {})
    where = finding.get("path")
    if anchor.get("status") == "anchored":
        where = f"{where}:{anchor['start_line']}-{anchor['end_line']} ({anchor['side']})"
    return {"finding_id": finding["finding_id"], "reviewer": finding["reviewer"], "location": where,
            "anchor": anchor.get("status"),
            **{key: finding.get(key) for key in ("severity", "confidence", "disposition", "summary")}}


FILE_COMMANDS = {"plan-file": prepare_plan, "validate-file": validate,
                 "record-plan-file": record_plan, "record-validate-file": record_validate}


def main():
    try:
        command = sys.argv[1] if len(sys.argv) >= 2 else None
        if command == "snapshot" and len(sys.argv) == 2:
            include = os.environ.get("INCLUDE_WORKTREE", "true").lower()
            if include not in ("true", "false"):
                raise ValueError("INCLUDE_WORKTREE must be true or false")
            request = {"worktree": os.environ["WORKTREE"], "base": os.environ.get("BASE") or "origin/HEAD",
                       "head": os.environ.get("HEAD") or "HEAD", "include_worktree": include == "true"}
            result = capture(request)
        elif command in FILE_COMMANDS and len(sys.argv) == 3:
            path = Path(sys.argv[2])
            if not path.is_absolute():
                raise ValueError("data_file must be an absolute path")
            request = json.loads(path.read_text(encoding="utf-8"))
            if not isinstance(request, dict):
                raise ValueError("input must be a JSON object")
            result = FILE_COMMANDS[command](request)
        elif command in ("validate", "plan") and len(sys.argv) == 2:
            request = json.load(sys.stdin)
            result = prepare_plan(request) if command == "plan" else validate(request)
        else:
            raise ValueError("usage: review_state.py snapshot | validate | plan | "
                             "validate-file/plan-file/record-plan-file/record-validate-file <absolute path>")
        print(json.dumps(result, ensure_ascii=True))
    except (ValueError, KeyError, TypeError, AttributeError, OSError, subprocess.TimeoutExpired) as error:
        print(f"review_state: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
