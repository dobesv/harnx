---
harnx: minor
---

Pasting an image into the TUI from Orca attaches it to your next message. Orca pastes a clipboard image as the path of a temporary file, which agents often couldn't read. The TUI now attaches the image whenever a paste contains only absolute paths of existing PNG, JPEG, WebP or GIF files.
