# SPDX-License-Identifier: MIT OR Apache-2.0
"""Exercise snapshot publication against a local bare origin."""
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import publish_plan as publisher


class PublishPlanTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.repo = self.root / "work"
        self.remote = self.root / "origin.git"
        subprocess.run(["git", "init", "-q", "--bare", self.remote], check=True)
        subprocess.run(["git", "init", "-q", self.repo], check=True)
        subprocess.run(["git", "-C", self.repo, "remote", "add", "origin", self.remote], check=True)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(self.repo)

    def publish(self, markdown):
        result = io.StringIO()
        with patch.object(sys, "argv", ["publish_plan.py", "topic"]), \
             patch.object(sys, "stdin", io.TextIOWrapper(io.BytesIO(markdown.encode()))), \
             patch.dict(os.environ, {"VISUALS_DIR": str(self.root)}), \
             patch.object(publisher, "gh_token", return_value=None), \
             patch.object(publisher, "destination", return_value="owner/repo"), \
             patch.object(publisher, "require_visibility"), contextlib.redirect_stdout(result):
            publisher.main()
        return json.loads(result.getvalue())

    def stage(self, data):
        name = f"visual-{hashlib.sha256(data).hexdigest()}.html"
        (self.root / name).write_bytes(data)
        return name

    def test_snapshot_upgrades_reuses_and_removes_visuals(self):
        original = self.publish("# Plan")
        data = b"<!doctype html><h1>Design</h1>\r\n"
        name = self.stage(data)
        self.stage(b"<p>Unlinked</p>")
        markdown = f"[Mockup]({name})\n[Again]({name})"
        updated = self.publish(markdown)
        sha = updated["sha"]
        self.assertEqual(original["file"], updated["file"])
        self.assertEqual(original["sha"], publisher.git("rev-parse", sha + "^").decode().strip())
        self.assertEqual(set(publisher.git("ls-tree", "--name-only", sha).decode().splitlines()),
                         {updated["file"], name})
        self.assertEqual(publisher.git("show", sha + ":" + name), data)
        self.assertEqual(publisher.git("show", sha + ":" + updated["file"]), markdown.encode())
        repeat = self.publish(markdown)
        self.assertTrue(repeat["reused"])
        self.assertEqual(sha, repeat["sha"])
        removed = self.publish("# Plan")
        self.assertEqual(publisher.git("ls-tree", "--name-only", removed["sha"]).decode().strip(),
                         updated["file"])

    def test_invalid_visual_leaves_previous_snapshot_intact(self):
        original = self.publish("# Plan")
        name = self.stage(b"<p>staff@private.company</p>")
        for expected, contents in [("potentially sensitive", None), ("hash", b"changed")]:
            if contents:
                (self.root / name).write_bytes(contents)
            errors = io.StringIO()
            with self.assertRaises(SystemExit), contextlib.redirect_stderr(errors):
                self.publish(f"[Mockup]({name})")
            self.assertIn(expected, errors.getvalue())
            self.assertNotIn("staff@", errors.getvalue())
            self.assertEqual(publisher.ls_remote_tip(None, original["ref"]), original["sha"])


if __name__ == "__main__":
    unittest.main()
