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
