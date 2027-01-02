---
harnx: patch
---

Agent front matter now ends only at a line made up of `---`. Before, a `---` inside a value or comment ended it there, so the settings after it were dropped and sent to the model as prompt text. Extra hyphens and trailing whitespace on the closing line still work, but the line can't be indented or hold other text.
