---
harnx: minor
pantheon: patch
coding: patch
---

Compaction summaries keep more of what tool results said, so agents have less reason to read the same files again after each compaction. The summarizer now sees the text each tool result gave the model (up to 32,000 characters per result; the oldest results are still dropped when the summarizer's own window is full) instead of the one-line summary written for the person watching, and the compaction prompts ask it to keep what those results showed. History reads no longer get "unchanged result" pointers, which nested. Agents can set a default `compress_threshold` in their front matter; a session override still wins, and the threshold stays capped at 90% of the model's input limit. Pantheon's research agents (Pytheas, Librarian, Zosimus, Oracle) and its 12 review Muses default to 800,000 tokens, and the other agents to 200,000.
