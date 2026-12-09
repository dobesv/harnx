# SPDX-License-Identifier: MIT OR Apache-2.0
"""Behavioral tests using real Git repositories; invoked by the Rust CI suite."""

import copy
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location("review_state", Path(__file__).with_name("review_state.py"))
review = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(review)


class ReviewStateTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.repo = Path(self.temp.name).resolve()
        self.git("init", "-q")
        self.git("config", "user.name", "Review test")
        self.git("config", "user.email", "review@example.invalid")
        self.write("code.py", "def run():\n    return 1\n")
        self.git("add", ".")
        self.git("commit", "-qm", "base")
        self.base = self.git("rev-parse", "HEAD").strip()

    def git(self, *args):
        result = subprocess.run(["git", "-C", str(self.repo), *args], check=True,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                env={**os.environ, "GIT_CONFIG_GLOBAL": os.devnull,
                                     "GIT_CONFIG_NOSYSTEM": "1"})
        return result.stdout.decode()

    def write(self, path, text):
        target = self.repo / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(text.encode("utf-8"))

    def snapshot(self, **overrides):
        return review.capture({"worktree": str(self.repo), "base": self.base, **overrides})

    def data(self, snapshot=None):
        snapshot = snapshot or self.snapshot()
        ids = [f["file_id"] for f in snapshot["files"]]
        return {"snapshot": snapshot, "assignments": [{"reviewer": "nemesis", "file_ids": ids}],
                "results": [{"reviewer": "nemesis", "coverage": [
                    {"file_id": i, "status": "reviewed", "evidence": "traced run and its caller"} for i in ids
                ], "findings": []}]}

    def finding(self, data, **overrides):
        finding = {"file_id": data["snapshot"]["files"][0]["file_id"], "side": "new",
                   "quote": "    return 2", "summary": "Wrong return value", "impact": "Caller receives two",
                   "remedy": "Keep the original value", "evidence": "The caller requires one",
                   "severity": "high", "confidence": "high", "disposition": "blocker", **overrides}
        data["results"][0]["findings"].append(finding)

    def plan(self, snapshot=None, **options):
        return review.prepare_plan({"snapshot": snapshot or self.snapshot(), **options})

    def planned_data(self, plan=None, **options):
        data = self.data()
        data["plan"] = plan or self.plan(data["snapshot"], **options)
        data["assignments"] = []
        data["results"] = []
        for group in data["plan"]["groups"]:
            name = "nemesis-" + group["group_id"]
            data["assignments"].append({"reviewer": name, "domain": "nemesis", "group_id": group["group_id"],
                                        "file_ids": list(group["file_ids"])})
            data["results"].append({"reviewer": name, "coverage": [
                {"file_id": i, "status": "reviewed", "evidence": "traced error paths"} for i in group["file_ids"]
            ], "findings": []})
        return data

    def test_planner_repairs_duplicate_and_missing_proposals_and_bounds_groups(self):
        for n in range(7):
            self.write(f"module/file{n}.py", "changed\n")
        snapshot = self.snapshot()
        ids = [item["file_id"] for item in snapshot["files"]]
        plan = self.plan(snapshot, max_files=2, groups=[{"label": "feature", "file_ids": [ids[0], ids[0], ids[1]]}])
        grouped = [i for group in plan["groups"] for i in group["file_ids"]]
        self.assertEqual(set(grouped), set(ids))
        self.assertEqual(len(grouped), len(set(grouped)))
        self.assertTrue(all(len(group["file_ids"]) <= 2 for group in plan["groups"]))
        self.assertEqual(review.validate(self.planned_data(plan))["state"], "complete")
        payload = self.plan(snapshot, groups=plan["proposals"], max_files=plan["max_files"],
                            max_context_bytes=plan["max_context_bytes"], group_id=plan["groups"][0]["group_id"])
        self.assertEqual(payload["plan_id"], plan["plan_id"])
        self.assertEqual(payload["group"], plan["groups"][0])

    def test_scoped_guidance_is_ordered_and_keeps_project_policy_separate_from_advice(self):
        self.write("AGENTS.md", "Root policy.\n")
        self.write("module/AGENTS.md", "Module policy.\n")
        self.write("module/code.py", "changed\n")
        plan = self.plan()
        item = next(item for item in plan["files"] if item["path"] == "module/code.py")
        sources = {source["source_id"]: source for source in plan["sources"]}
        selected = [sources[i] for i in item["guidance"]["new"]]
        self.assertEqual([source["path"] for source in selected], ["AGENTS.md", "module/AGENTS.md", "builtin:python"])
        self.assertEqual([source["text"] for source in selected[:2]], ["Root policy.\n", "Module policy.\n"])
        self.assertEqual(selected[-1]["kind"], "checklist")

    def test_group_budget_deduplicates_shared_guidance_and_keeps_oversize_files_visible(self):
        self.write("AGENTS.md", "Policy.\n" * 10)
        self.write("a.py", "small\n")
        self.write("b.py", "small\n")
        plan = self.plan()
        group = plan["groups"][0]
        policy_bytes = sum(len(source["text"].encode()) for source in plan["sources"])
        self.assertEqual(group["context_bytes"], policy_bytes + sum(item["diff_bytes"] for item in plan["files"]))
        self.write("large.py", "large\n" * 1000)
        data = self.planned_data(max_context_bytes=1000)
        deferred = data["plan"]["deferred"]
        self.assertEqual([item["path"] for item in deferred], ["large.py"])
        result = review.validate(data)
        self.assertEqual(result["state"], "partial")
        self.assertEqual([row["path"] for row in result["coverage"] if row["status"] == "deferred"], ["large.py"])

    def test_byte_budget_splits_groups_without_losing_files(self):
        for n in range(4):
            self.write(f"file{n}.py", "data\n" * 90)
        plan = self.plan(max_context_bytes=1300)
        self.assertGreater(len(plan["groups"]), 1)
        self.assertFalse(plan["deferred"])
        self.assertTrue(all(group["context_bytes"] <= 1300 for group in plan["groups"]))
        self.assertEqual(sum(len(group["file_ids"]) for group in plan["groups"]), 4)

    def test_committed_guidance_comes_from_named_head_and_staged_guidance_keeps_its_version(self):
        self.write("AGENTS.md", "committed policy\n")
        self.git("add", ".")
        self.git("commit", "-qm", "policy")
        self.write("code.py", "changed\n")
        self.write("AGENTS.md", "staged policy\n")
        self.git("add", ".")
        self.write("AGENTS.md", "working policy\n")
        plan = self.plan()
        policy = [source for source in plan["sources"] if source["path"] == "AGENTS.md"]
        self.assertEqual({source["text"] for source in policy}, {"staged policy\n", "working policy\n"})
        committed = self.plan(self.snapshot(include_worktree=False))
        self.assertEqual([source["text"] for source in committed["sources"] if source["path"] == "AGENTS.md"], ["committed policy\n"])

    def test_changed_ignored_guidance_invalidates_plan_even_when_code_snapshot_is_unchanged(self):
        self.write(".gitignore", "AGENTS.md\n")
        self.write("AGENTS.md", "policy\n")
        self.write("code.py", "changed\n")
        data = self.planned_data()
        self.write("AGENTS.md", "different policy\n")
        with self.assertRaisesRegex(ValueError, "guidance changed"):
            review.validate(data)

    def test_final_plan_check_rejects_same_size_edits_after_the_last_capture(self):
        for side in ("new", "staged"):
            self.write("code.py", "def run():\n    return 2\n")
            self.git("add", "code.py")
            self.write("code.py", "def run():\n    return 4\n")
            data = self.planned_data()
            capture = review.capture
            captures = 0

            def capture_then_edit(request):
                nonlocal captures
                result = capture(request)
                captures += 1
                if captures == 2:
                    self.write("code.py", "def run():\n    return 3\n")
                    if side == "staged":
                        self.git("add", "code.py")
                        self.write("code.py", "def run():\n    return 4\n")
                return result

            with self.subTest(side=side), patch.object(review, "capture", side_effect=capture_then_edit):
                with self.assertRaisesRegex(ValueError, "changed after snapshot capture"):
                    review.validate(data)

    def test_plan_reads_must_match_every_snapshotted_version_field(self):
        from review_plan import build_plan

        self.write("code.py", "changed\n")
        snapshot = self.snapshot()
        for side in ("old", "new", "staged"):
            for field in ("kind", "content", "mode"):
                def reader(view, path):
                    kind, contents, mode = review.read_version(self.repo, snapshot, view, path)
                    if view == side and path == "code.py":
                        kind = "binary" if field == "kind" else kind
                        contents = contents + b"x" if field == "content" else contents
                        mode = "100755" if field == "mode" else mode
                    return kind, contents, mode

                with self.subTest(side=side, field=field), self.assertRaisesRegex(ValueError, "changed after snapshot capture"):
                    build_plan(snapshot, {}, reader, review.identity, review.digest)

    def test_group_assignments_cannot_cross_boundaries_or_bypass_deferred_work(self):
        self.write("a.py", "first\n")
        self.write("b.py", "second\n")
        data = self.planned_data(max_files=1)
        data["assignments"][0]["file_ids"].append(data["assignments"][1]["file_ids"][0])
        with self.assertRaisesRegex(ValueError, "may not span"):
            review.validate(data)
        data = self.planned_data(max_context_bytes=1)
        data["assignments"] = [{"reviewer": "terpsichore", "domain": "terpsichore", "scope": "global",
                                "file_ids": [item["file_id"] for item in data["snapshot"]["files"]]}]
        data["results"] = [{"reviewer": "terpsichore", "coverage": [
            {"file_id": i, "status": "reviewed", "evidence": "contract sweep"} for i in data["assignments"][0]["file_ids"]
        ], "findings": []}]
        self.assertEqual(review.validate(data)["state"], "partial")

    def test_plan_tampering_and_invalid_limits_or_ids_are_rejected(self):
        self.write("code.py", "changed\n")
        for value in (0, -1, True, "10"):
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, "positive integer"):
                self.plan(max_files=value)
        with self.assertRaisesRegex(ValueError, "unknown proposed"):
            self.plan(groups=[{"file_ids": ["invented"]}])
        data = self.planned_data()
        data["plan"]["groups"][0]["file_ids"] = []
        with self.assertRaisesRegex(ValueError, "plan or scoped guidance changed"):
            review.validate(data)
        data = self.planned_data()
        del data["plan"]
        with self.assertRaisesRegex(ValueError, "require their review plan"):
            review.validate(data)

    def test_group_payload_contains_only_its_files_and_applicable_guidance(self):
        self.write("a/AGENTS.md", "A policy\n")
        self.write("b/AGENTS.md", "B policy\n")
        self.write("a/code.py", "new\n")
        self.write("b/code.py", "new\n")
        snapshot = self.snapshot()
        plan = self.plan(snapshot)
        group = next(group for group in plan["groups"] if group["label"] == "a")
        payload = self.plan(snapshot, group_id=group["group_id"])
        self.assertEqual(payload["plan_id"], plan["plan_id"])
        self.assertTrue(all(item["path"].startswith("a/") for item in payload["files"]))
        self.assertNotIn("B policy\n", [source["text"] for source in payload["sources"]])

    def test_deleted_files_keep_their_historical_scoped_guidance(self):
        self.write("module/AGENTS.md", "Module policy\n")
        self.write("module/old.py", "old\n")
        self.git("add", ".")
        self.git("commit", "-qm", "module")
        base = self.git("rev-parse", "HEAD").strip()
        (self.repo / "module/AGENTS.md").unlink()
        (self.repo / "module/old.py").unlink()
        plan = self.plan(self.snapshot(base=base))
        item = next(item for item in plan["files"] if item["path"] == "module/old.py")
        by_id = {source["source_id"]: source for source in plan["sources"]}
        self.assertIn("module/AGENTS.md", [by_id[i]["path"] for i in item["guidance"]["old"]])
        self.assertNotIn("module/AGENTS.md", [by_id[i]["path"] for i in item["guidance"]["new"]])

    def test_absent_guidance_below_a_directory_replaced_by_a_file_is_optional(self):
        self.write("module/AGENTS.md", "old policy\n")
        self.write("module/code.py", "old\n")
        self.git("add", ".")
        self.git("commit", "-qm", "module")
        base = self.git("rev-parse", "HEAD").strip()
        (self.repo / "module/AGENTS.md").unlink()
        (self.repo / "module/code.py").unlink()
        (self.repo / "module").rmdir()
        self.write("module", "replacement\n")
        plan = self.plan(self.snapshot(base=base))
        item = next(item for item in plan["files"] if item["path"] == "module/code.py")
        sources = {source["source_id"]: source for source in plan["sources"]}
        self.assertFalse(any(sources[i]["kind"] == "instructions" for i in item["guidance"]["new"]))
        self.assertTrue(any(sources[i]["text"] == "old policy\n" for i in item["guidance"]["old"]))

    @unittest.skipUnless(os.name == "posix", "Unix symlinks")
    def test_absent_guidance_below_a_directory_link_is_optional(self):
        self.write("module/AGENTS.md", "old policy\n")
        self.write("module/code.py", "old\n")
        self.write("other/note.txt", "no scoped instructions here\n")
        self.git("add", ".")
        self.git("commit", "-qm", "module")
        base = self.git("rev-parse", "HEAD").strip()
        (self.repo / "module/AGENTS.md").unlink()
        (self.repo / "module/code.py").unlink()
        (self.repo / "module").rmdir()
        (self.repo / "module").symlink_to("other", target_is_directory=True)
        plan = self.plan(self.snapshot(base=base))
        item = next(item for item in plan["files"] if item["path"] == "module/code.py")
        sources = {source["source_id"]: source for source in plan["sources"]}
        self.assertFalse(any(sources[i]["kind"] == "instructions" for i in item["guidance"]["new"]))
        self.assertTrue(any(sources[i]["text"] == "old policy\n" for i in item["guidance"]["old"]))

    @unittest.skipUnless(os.name == "posix", "Unix symlinks")
    def test_guidance_resolves_parent_links_in_each_selected_view(self):
        for name in ("policies", "staged-policies", "working-policies"):
            self.write(f"{name}/rules.md", name + "\n")
        (self.repo / "AGENTS.md").symlink_to("policy-link/rules.md")
        (self.repo / "policy-link").symlink_to("policies", target_is_directory=True)
        self.git("add", ".")
        self.git("commit", "-qm", "linked guidance")
        base = self.git("rev-parse", "HEAD").strip()
        (self.repo / "policy-link").unlink()
        (self.repo / "policy-link").symlink_to("staged-policies", target_is_directory=True)
        self.git("add", "policy-link")
        (self.repo / "policy-link").unlink()
        (self.repo / "policy-link").symlink_to("working-policies", target_is_directory=True)
        self.write("code.py", "changed\n")
        plan = self.plan(self.snapshot(base=base))
        item = next(item for item in plan["files"] if item["path"] == "code.py")
        sources = {source["source_id"]: source for source in plan["sources"]}
        for side, directory in (("old", "policies"), ("staged", "staged-policies"), ("new", "working-policies")):
            source = next(sources[i] for i in item["guidance"][side] if sources[i]["path"] == "AGENTS.md")
            self.assertEqual(source["text"], directory + "\n")
            self.assertEqual(source["resolved_path"], directory + "/rules.md")
            self.assertEqual([link["path"] for link in source["links"]], ["AGENTS.md", "policy-link"])
        committed = self.plan(self.snapshot(include_worktree=False))
        source = next(source for source in committed["sources"] if source["path"] == "AGENTS.md")
        self.assertEqual(source["text"], "policies\n")

    @unittest.skipUnless(os.name == "posix", "Unix symlinks")
    def test_guidance_parent_links_keep_boundaries_cycles_and_parent_semantics(self):
        self.write("code.py", "changed\n")
        (self.repo / "AGENTS.md").symlink_to("policy-link/rules.md")
        for target, message in (("../outside", "escapes"), (".git", "private Git metadata"),
                                ("policy-link", "symlink cycle")):
            link = self.repo / "policy-link"
            if link.is_symlink():
                link.unlink()
            link.symlink_to(target, target_is_directory=True)
            with self.subTest(target=target), self.assertRaisesRegex(ValueError, message):
                self.plan()
        (self.repo / "policy-link").unlink()
        (self.repo / "policies/nested").mkdir(parents=True)
        self.write("policies/rules.md", "actual policy\n")
        self.write("rules.md", "decoy policy\n")
        (self.repo / "policy-link").symlink_to("policies/nested", target_is_directory=True)
        (self.repo / "AGENTS.md").unlink()
        (self.repo / "AGENTS.md").symlink_to("policy-link/../rules.md")
        plan = self.plan()
        source = next(source for source in plan["sources"] if source["path"] == "AGENTS.md")
        self.assertEqual(source["resolved_path"], "policies/rules.md")
        self.assertEqual(source["text"], "actual policy\n")
        (self.repo / "AGENTS.md").unlink()
        (self.repo / "AGENTS.md").symlink_to("policies/rules.md/.")
        with self.assertRaisesRegex(ValueError, "UTF-8 text file"):
            self.plan()
        (self.repo / "AGENTS.md").unlink()
        (self.repo / "AGENTS.md").symlink_to("policies/missing.md")
        with self.assertRaisesRegex(ValueError, "UTF-8 text file"):
            self.plan()

    @unittest.skipUnless(os.name == "posix", "Unix symlinks")
    def test_guidance_follows_only_internal_links_and_rejects_cycles_and_external_targets(self):
        self.write("POLICY.md", "linked policy\n")
        self.write("code.py", "changed\n")
        (self.repo / "AGENTS.md").symlink_to("POLICY.md")
        plan = self.plan()
        source = next(source for source in plan["sources"] if source["path"] == "AGENTS.md")
        self.assertEqual(source["resolved_path"], "POLICY.md")
        self.assertEqual(source["text"], "linked policy\n")
        (self.repo / "AGENTS.md").unlink()
        (self.repo / "AGENTS.md").symlink_to("../outside")
        with self.assertRaisesRegex(ValueError, "escapes"):
            self.plan()
        (self.repo / "AGENTS.md").unlink()
        (self.repo / "AGENTS.md").symlink_to("AGENTS.md")
        with self.assertRaisesRegex(ValueError, "symlink cycle"):
            self.plan()
        (self.repo / "AGENTS.md").unlink()
        (self.repo / "AGENTS.md").symlink_to(".git/config")
        with self.assertRaisesRegex(ValueError, "private Git metadata"):
            self.plan()

    def test_scope_includes_commits_index_worktree_untracked_deletions_and_unusual_names(self):
        self.write("committed.py", "committed\n")
        self.git("add", ".")
        self.git("commit", "-qm", "feature")
        self.write("staged.py", "staged\n")
        self.git("add", "staged.py")
        self.write("code.py", "dirty\n")
        # Windows rejects control characters in file names; retain spaces and quotes there.
        unusual = "space\nand quote'.py" if os.name == "posix" else "space and quote'.py"
        self.write(unusual, "new\n")
        snapshot = self.snapshot()
        self.assertEqual({f["path"] for f in snapshot["files"]},
                         {"committed.py", "staged.py", "code.py", unusual})
        (self.repo / "code.py").unlink()
        deleted = next(f for f in self.snapshot()["files"] if f["path"] == "code.py")
        self.assertEqual(deleted["versions"]["new"]["kind"], "absent")

    def test_staged_change_reverted_in_worktree_is_still_selected_and_anchorable(self):
        self.write("code.py", "def run():\n    return 2\n")
        self.git("add", ".")
        self.write("code.py", "def run():\n    return 1\n")
        data = self.data()
        self.finding(data, side="staged")
        result = review.validate(data)
        self.assertEqual(result["state"], "complete")
        self.assertEqual(result["findings"][0]["anchor"]["start_line"], 2)

    def test_findings_get_stable_ids_and_checked_locations(self):
        self.write("code.py", "def run():\n    return 2\n")
        data = self.data()
        self.finding(data)
        result = review.validate(data)
        self.assertEqual(result["state"], "complete")
        self.assertEqual(result["findings"][0]["anchor"],
                         {"status": "anchored", "side": "new", "start_line": 2, "end_line": 2})
        self.assertEqual(result["findings"][0]["finding_id"], review.validate(data)["findings"][0]["finding_id"])

    def test_missing_domain_results_and_skips_are_partial_even_without_findings(self):
        self.write("code.py", "changed\n")
        data = self.data()
        data["assignments"].append({"reviewer": "thalia", "file_ids": data["assignments"][0]["file_ids"]})
        result = review.validate(data)
        self.assertEqual(result["state"], "partial")
        self.assertEqual(result["coverage"][-1]["status"], "missing")
        data["assignments"].pop()
        data["results"][0]["coverage"][0].update(status="skipped", evidence="binary requires manual inspection")
        self.assertEqual(review.validate(data)["state"], "partial")

    def test_unassigned_file_is_a_coverage_gap(self):
        self.write("code.py", "changed\n")
        data = self.data()
        data["assignments"] = []
        data["results"] = []
        self.assertEqual(review.validate(data)["coverage"][0]["status"], "missing")

    def test_domain_checklists_and_package_inventory_survive_validation(self):
        self.write("code.py", "changed\n")
        data = self.data()
        summary = "| Package | Checks | Not inspected |\n| lib | publisher checked | native binary |"
        data["results"][0]["domain_summary"] = summary
        self.assertEqual(review.validate(data)["domain_summaries"], [{"reviewer": "nemesis", "summary": summary}])

    def test_invalid_quotes_are_preserved_and_prevent_complete_status(self):
        self.write("code.py", "def run():\n    return 2\n")
        for quote, status in [("imagined code", "not_found"), ("def run():", "outside_change")]:
            with self.subTest(quote=quote):
                data = self.data()
                self.finding(data, quote=quote)
                result = review.validate(data)
                self.assertEqual(result["state"], "partial")
                self.assertEqual(len(result["findings"]), 1)
                self.assertEqual(result["findings"][0]["anchor"]["status"], status)

    def test_ambiguous_quotes_require_a_valid_line_hint(self):
        self.write("code.py", "changed\nchanged\n")
        data = self.data()
        self.finding(data, quote="changed")
        self.assertEqual(review.validate(data)["findings"][0]["anchor"]["status"], "ambiguous")
        data["results"][0]["findings"][0]["start_line"] = 2
        self.assertEqual(review.validate(data)["findings"][0]["anchor"]["start_line"], 2)

    def test_identical_findings_at_distinct_locations_have_distinct_ids(self):
        self.write("code.py", "changed\nchanged\n")
        data = self.data()
        self.finding(data, quote="changed", start_line=1)
        self.finding(data, quote="changed", start_line=2)
        result = review.validate(data)
        self.assertEqual(result["state"], "complete")
        ids = [finding["finding_id"] for finding in result["findings"]]
        self.assertEqual(len(set(ids)), 2)
        data["results"][0]["findings"].reverse()
        self.assertEqual([f["finding_id"] for f in review.validate(data)["findings"]], list(reversed(ids)))

    def test_deleted_code_anchors_to_old_side(self):
        (self.repo / "code.py").unlink()
        data = self.data()
        self.finding(data, side="old", quote="    return 1")
        self.assertEqual(review.validate(data)["findings"][0]["anchor"]["side"], "old")

    def test_worktree_index_and_untracked_mutations_invalidate_snapshot(self):
        self.write("code.py", "changed\n")
        data = self.data()
        for mutate in [lambda: self.write("code.py", "changed again\n"),
                       lambda: self.git("add", "."), lambda: self.write("another.py", "new\n")]:
            with self.subTest(mutate=mutate):
                data = self.data()
                mutate()
                with self.assertRaisesRegex(ValueError, "inputs changed"):
                    review.validate(data)

    def test_committed_review_ignores_dirty_checkout_and_reads_named_head(self):
        self.write("code.py", "def run():\n    return 2\n")
        self.git("add", ".")
        self.git("commit", "-qm", "feature")
        data = self.data(self.snapshot(include_worktree=False))
        self.write("code.py", "other\n")
        self.finding(data)
        self.assertEqual(review.validate(data)["state"], "complete")

    def test_review_artifacts_are_explicit_exclusions_and_do_not_stale_input(self):
        self.write("code.py", "changed\n")
        data = self.data()
        self.write(".agent/reviews/report.json", "{}\n")
        result = review.validate(data)
        self.assertEqual(result["state"], "complete")
        self.assertEqual(result["excluded"][0]["reason"], "review_artifact")

    @unittest.skipUnless(os.name == "posix", "symlinks and Unix executable modes")
    def test_links_are_not_followed_and_executable_mode_is_part_of_snapshot(self):
        outside = Path(self.temp.name).with_name(Path(self.temp.name).name + "-outside")
        self.addCleanup(lambda: outside.unlink(missing_ok=True))
        outside.write_text("do not read\n")
        (self.repo / "linked.py").symlink_to(outside)
        snapshot = self.snapshot()
        linked = next(f for f in snapshot["files"] if f["path"] == "linked.py")
        self.assertEqual(linked["versions"]["new"]["kind"], "symlink")
        self.assertEqual(linked["versions"]["new"]["sha256"], review.digest(os.fsencode(str(outside))))
        data = self.data()
        (self.repo / "code.py").chmod(0o755)
        with self.assertRaisesRegex(ValueError, "inputs changed"):
            review.validate(data)

    def test_corrupt_manifest_and_duplicate_or_unassigned_results_are_rejected(self):
        self.write("code.py", "changed\n")
        data = self.data()
        broken = copy.deepcopy(data)
        broken["snapshot"]["files"] = []
        with self.assertRaisesRegex(ValueError, "input_id"):
            review.validate(broken)
        broken = copy.deepcopy(data)
        broken["results"] *= 2
        with self.assertRaisesRegex(ValueError, "duplicate result"):
            review.validate(broken)
        broken = copy.deepcopy(data)
        broken["results"][0]["coverage"] *= 2
        with self.assertRaisesRegex(ValueError, "duplicate coverage"):
            review.validate(broken)

    def test_cli_uses_json_stdin_without_interpreting_shell_content(self):
        self.write("code.py", "changed\n")
        data = self.data()
        data["results"][0]["coverage"][0]["evidence"] = "$(touch unwanted) `false` ' \""
        process = subprocess.run([sys.executable, str(Path(review.__file__)), "validate"],
                                 input=json.dumps(data), text=True, capture_output=True, check=True)
        self.assertEqual(json.loads(process.stdout)["state"], "complete")
        self.assertFalse((self.repo / "unwanted").exists())

    def test_file_input_supports_large_review_records(self):
        self.write("code.py", "changed\n")
        data = self.data()
        data["results"][0]["coverage"][0]["evidence"] = "review context " * 12000
        path = self.repo / ".agent/reviews/input.json"
        self.write(".agent/reviews/input.json", json.dumps(data))
        process = subprocess.run([sys.executable, str(Path(review.__file__)), "validate-file", str(path)],
                                 text=True, capture_output=True, check=True)
        self.assertEqual(json.loads(process.stdout)["state"], "complete")

    def record_notes(self, data):
        notes = {"review-snapshot": json.dumps(data["snapshot"]),
                 "review-assignments": json.dumps(data["assignments"])}
        if "plan" in data:
            notes["review-plan"] = json.dumps(data["plan"])
        for result in data["results"]:
            notes["findings-" + result["reviewer"]] = json.dumps(result)
        return notes

    def test_record_plan_returns_the_plan_and_every_group_bundle_as_notes(self):
        for n in range(3):
            self.write(f"module/file{n}.py", "changed\n")
        snapshot = self.snapshot()
        ids = [item["file_id"] for item in snapshot["files"]]
        proposals = [{"label": "feature", "file_ids": ids[:2]}]
        # Models often wrap a JSON note in a code fence; the fence is not part of the record.
        notes = {"review-snapshot": "```json\n" + json.dumps(snapshot) + "\n```",
                 "review-group-proposals": json.dumps(proposals)}
        recorded = review.record_plan({"notes": notes, "max_files": 1})
        plan = self.plan(snapshot, groups=proposals, max_files=1)
        saved = {note["id"]: json.loads(note["body"]) for note in recorded["notes"]}
        self.assertEqual(saved.pop("review-plan"), plan)
        self.assertEqual(set(saved), {"review-group-" + group["group_id"] for group in plan["groups"]})
        for group in plan["groups"]:
            expected = self.plan(snapshot, groups=proposals, max_files=1, group_id=group["group_id"])
            self.assertEqual(saved["review-group-" + group["group_id"]], expected)
        summary = recorded["summary"]
        self.assertEqual(summary["plan_id"], plan["plan_id"])
        self.assertEqual(summary["proposals_from"], "review-group-proposals note")
        self.assertEqual(sorted(f["path"] for g in summary["groups"] for f in g["files"]),
                         sorted(item["path"] for item in snapshot["files"]))
        self.assertNotIn("sources", json.dumps(summary["groups"]))
        override = review.record_plan({"notes": notes, "groups": []})
        self.assertEqual(override["summary"]["proposals_from"], "groups argument")
        with self.assertRaisesRegex(ValueError, "review-group-proposals is not valid JSON"):
            review.record_plan({"notes": {**notes, "review-group-proposals": "feature: a, b"}})
        with self.assertRaisesRegex(ValueError, "review-snapshot is missing"):
            review.record_plan({"notes": {}})

    def test_record_validate_keeps_unusable_records_visible_and_out_of_validation(self):
        self.write("module/a.py", "changed\n")
        self.write("other/b.py", "changed\n")
        data = self.planned_data()
        self.assertGreaterEqual(len(data["results"]), 2)
        notes = self.record_notes(data)
        broken, absent = data["results"][0]["reviewer"], data["results"][1]["reviewer"]
        notes["findings-" + broken] = json.dumps({"reviewer": broken, "coverage": "all good"})
        del notes["findings-" + absent]
        recorded = review.record_validate({"notes": notes})
        saved = {note["id"]: json.loads(note["body"]) for note in recorded["notes"]}
        self.assertEqual(set(saved), {"compiled-findings", "invalid-results"})
        self.assertEqual([item["reviewer"] for item in saved["invalid-results"]], [broken])
        self.assertEqual(saved["compiled-findings"]["state"], "partial")
        summary = recorded["summary"]
        self.assertEqual(summary["missing_results"], [absent])
        self.assertEqual({gap["reviewer"] for gap in summary["gaps"]}, {broken, absent})
        self.assertIsNone(summary["artifact"])
        final = review.record_validate({"notes": notes, "final": True, "slug": "partial"})
        [kept] = json.loads(final["files"][0]["content"])["invalid_results"]
        self.assertEqual(kept["body"], notes["findings-" + broken])
        self.assertNotIn("body", final["summary"]["invalid_results"][0])
        notes["findings-" + broken] = json.dumps({"reviewer": "nemesis", "coverage": [], "findings": []})
        problem = review.record_validate({"notes": notes})["summary"]["invalid_results"][0]["problem"]
        self.assertIn("expected", problem)
        # A list where a string belongs would raise TypeError in the set lookups validation does.
        notes["findings-" + broken] = json.dumps({"reviewer": broken, "coverage": [],
                                                  "findings": [{"file_id": ["a"], "summary": "x"}]})
        [invalid] = review.record_validate({"notes": notes})["summary"]["invalid_results"]
        self.assertEqual(invalid["reviewer"], broken)
        self.assertIn("file_id must be a string", invalid["problem"])
        with self.assertRaisesRegex(ValueError, "reviewer name"):
            review.validate({**data, "results": [{"coverage": [], "findings": []}]})

    def test_record_validate_rejects_findings_saved_before_the_current_snapshot(self):
        self.write("module/a.py", "changed\n")
        self.write("other/b.py", "changed\n")
        data = self.planned_data()
        stale, fresh = data["results"][0]["reviewer"], data["results"][1]["reviewer"]
        notes = self.record_notes(data)
        # The plans server writes RFC 3339 with up to nine fractional digits.
        written = {"review-snapshot": "2026-12-06T20:00:00.000000005+00:00",
                   "findings-" + stale: "2026-12-06T19:59:59.999999999+00:00",
                   "findings-" + fresh: "2026-12-06T20:00:01Z"}
        summary = review.record_validate({"notes": notes, "written": written})["summary"]
        [invalid] = summary["invalid_results"]
        self.assertEqual(invalid["reviewer"], stale)
        self.assertIn("written before the current review-snapshot", invalid["problem"])
        self.assertEqual(summary["state"], "partial")
        self.assertIn(stale, {gap["reviewer"] for gap in summary["gaps"]})
        self.assertNotIn(fresh, {gap["reviewer"] for gap in summary["gaps"]})
        written["findings-" + stale] = "2026-12-06T20:05:00+00:00"
        self.assertEqual(review.record_validate({"notes": notes, "written": written})["summary"]["state"],
                         "complete")
        with self.assertRaisesRegex(ValueError, "unreadable write time"):
            review.record_validate({"notes": notes, "written": {**written, "review-snapshot": "yesterday"}})

    def test_final_record_returns_the_review_artifact_with_judge_verdicts(self):
        self.write("code.py", "def run():\n    return 2\n")
        data = self.data()
        self.finding(data)
        notes = {**self.record_notes(data), "discourse-minos": '{"verdicts": []}',
                 "discourse-aeacus": "Markdown, not JSON"}
        recorded = review.record_validate({"notes": notes, "final": True, "slug": "fix-run"})
        self.assertEqual([note["id"] for note in recorded["notes"]], ["final-validation", "invalid-results"])
        [artifact] = recorded["files"]
        self.assertEqual(artifact["path"], str(self.repo / ".agent/reviews/fix-run.json"))
        content = json.loads(artifact["content"])
        self.assertEqual(content["judge_verdicts"], {"minos": {"verdicts": []}, "aeacus": "Markdown, not JSON"})
        self.assertEqual(content["validation"], json.loads(recorded["notes"][0]["body"]))
        [finding] = recorded["summary"]["findings"]
        self.assertEqual(finding["location"], "code.py:2-2 (new)")
        self.assertEqual(finding["disposition"], "blocker")
        for slug in (None, "", "../escape", "a/b", ".hidden"):
            with self.subTest(slug=slug), self.assertRaisesRegex(ValueError, "slug"):
                review.record_validate({"notes": notes, "final": True, "slug": slug})

    def test_record_cli_reads_note_bodies_from_a_file(self):
        self.write("code.py", "changed\n")
        notes = self.record_notes(self.data())
        path = self.repo / ".agent/reviews/record.json"
        self.write(".agent/reviews/record.json", json.dumps({"notes": notes}))
        command = [sys.executable, str(Path(review.__file__))]
        process = subprocess.run(command + ["record-validate-file", str(path)],
                                 text=True, capture_output=True, check=True)
        self.assertEqual(json.loads(process.stdout)["summary"]["state"], "complete")
        self.write(".agent/reviews/record.json", "[]")
        process = subprocess.run(command + ["record-plan-file", str(path)], text=True, capture_output=True)
        self.assertNotEqual(process.returncode, 0)
        self.assertIn("must be a JSON object", process.stderr)

    def test_binary_findings_are_retained_with_an_explicit_anchor_limit(self):
        (self.repo / "image.bin").write_bytes(b"\x00\xff")
        data = self.data()
        self.finding(data, quote="unavailable")
        result = review.validate(data)
        self.assertEqual(result["state"], "partial")
        self.assertEqual(result["findings"][0]["anchor"]["status"], "non_text")

    def test_file_directory_transitions_are_reviewable_in_both_directions(self):
        (self.repo / "code.py").unlink()
        self.write("code.py/first.py", "first\n")
        self.write("code.py/second.py", "second\n")
        self.git("add", "-A")
        data = self.data()
        self.assertEqual(review.validate(data)["state"], "complete")
        self.git("commit", "-qm", "directory")
        base = self.git("rev-parse", "HEAD").strip()
        (self.repo / "code.py/first.py").unlink()
        (self.repo / "code.py/second.py").unlink()
        (self.repo / "code.py").rmdir()
        self.write("code.py", "replacement\n")
        self.git("add", "-A")
        data = self.data(self.snapshot(base=base))
        self.assertEqual(review.validate(data)["state"], "complete")
        self.git("commit", "-qm", "file")
        self.assertEqual(review.validate(self.data(self.snapshot(base=base, include_worktree=False)))["state"], "complete")

    @unittest.skipUnless(os.name == "posix", "Unix symlinks")
    def test_directory_replaced_with_symlink_does_not_follow_its_descendants(self):
        self.write("directory/child.py", "old\n")
        self.git("add", ".")
        self.git("commit", "-qm", "directory")
        base = self.git("rev-parse", "HEAD").strip()
        (self.repo / "directory/child.py").unlink()
        (self.repo / "directory").rmdir()
        (self.repo / "directory").symlink_to(self.repo)
        self.assertEqual(review.validate(self.data(self.snapshot(base=base)))["state"], "complete")

    def test_artifacts_created_while_anchoring_do_not_stale_the_review(self):
        self.write("code.py", "def run():\n    return 2\n")
        data = self.data()
        self.finding(data)
        original = review.anchor

        def with_artifact(finding, contents):
            self.write(".agent/reviews/during.json", "{}\n")
            self.git("add", ".agent/reviews/during.json")
            return original(finding, contents)

        with patch.object(review, "anchor", side_effect=with_artifact):
            self.assertEqual(review.validate(data)["state"], "complete")

    def test_cli_rejects_unknown_commands_invalid_booleans_and_nonobject_inputs(self):
        command = [sys.executable, str(Path(review.__file__))]
        for args, payload in [([], ""), (["typo"], "{}"), (["validate"], '{"snapshot": []}')]:
            with self.subTest(args=args):
                process = subprocess.run(command + args, input=payload, text=True, capture_output=True)
                self.assertNotEqual(process.returncode, 0)
                self.assertNotIn("Traceback", process.stderr)
        process = subprocess.run(command + ["snapshot"], capture_output=True,
                                 env={**os.environ, "INCLUDE_WORKTREE": "typo"})
        self.assertNotEqual(process.returncode, 0)
        self.assertIn(b"must be true or false", process.stderr)

    def test_untracked_nested_repositories_require_separate_review(self):
        nested = self.repo / "nested"
        nested.mkdir()
        subprocess.run(["git", "-C", str(nested), "init", "-q"], check=True)
        self.write("nested/new.py", "new\n")
        with self.assertRaisesRegex(ValueError, "nested Git repository requires a separate review"):
            self.snapshot()

    def test_clean_submodule_pins_are_captured_but_dirty_contents_require_separate_review(self):
        with tempfile.TemporaryDirectory() as source:
            for args in [("init", "-q"), ("config", "user.name", "Review test"),
                         ("config", "user.email", "review@example.invalid")]:
                subprocess.run(["git", "-C", source, *args], check=True)
            Path(source, "value.py").write_text("old\n")
            subprocess.run(["git", "-C", source, "add", "."], check=True)
            subprocess.run(["git", "-C", source, "commit", "-qm", "source"], check=True)
            self.git("-c", "protocol.file.allow=always", "submodule", "add", source, "module")
            data = self.data()
            module = next(f for f in data["snapshot"]["files"] if f["path"] == "module")
            self.assertEqual(module["versions"]["new"]["kind"], "gitlink")
            self.assertEqual(review.validate(data)["state"], "complete")
            self.write("module/value.py", "dirty\n")
            with self.assertRaisesRegex(ValueError, "dirty nested Git repository requires a separate review"):
                review.validate(data)


if __name__ == "__main__":
    unittest.main()
