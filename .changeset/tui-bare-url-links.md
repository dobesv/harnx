---
harnx: patch
---

The TUI Markdown renderer now treats bare `http://` and `https://` URLs as links. They're styled like other links and listed as selectable links after the Markdown block, so arrow keys and Enter can open them. Wrapping no longer splits a URL at `/`, `?` or `-` when it fits on a row, and a URL wider than the screen continues from column 0 instead of picking up list indentation, so copying it or letting the terminal detect it no longer inserts spaces. Trailing sentence punctuation and unbalanced closing parentheses aren't part of the URL.
