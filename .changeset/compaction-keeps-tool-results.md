---
harnx: minor
pantheon: patch
coding: patch
---

Stop agents from re-reading the same files after every compaction. The summarizer now sees the text each tool result gave the model (up to 32,000 characters) instead of the one-line summary written for the person watching, and the compaction prompts ask it to keep what those results showed. History reads no longer get "unchanged result" pointers, which nested. Agents can set `compress_threshold` in their front matter; Pantheon's research agents (Pytheas, Librarian, Zosimus, Oracle) and its 12 review Muses compact at 800,000 tokens, and the other agents at 200,000.
