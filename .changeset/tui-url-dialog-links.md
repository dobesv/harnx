---
harnx: patch
---
Links in the TUI's URL confirmation dialog keep their full target when only part of the link is redrawn. URLs with non-ASCII characters now link to their encoded ASCII form, which OSC 8 requires; the dialog still shows the URL as given. A URL over 2,083 bytes, as given or once encoded, is no longer a link. Neither is one that contains invisible characters or spaces, or one that isn't completely on screen, because it could open a different address than the dialog appears to show. The URL also stays plain text if any part of it can't be drawn inside the dialog's width.

The URL dialog now grows up to the height of the screen to show the whole URL, also over an open read view. If the content still doesn't fit, scroll it with PgUp/PgDn or the mouse wheel; the URL becomes a link once all of it is in view. In this dialog and in the other interaction and surface action dialogs, PgUp/PgDn no longer skip rows when the dialog is short, the mouse wheel scrolls the dialog under it, and the border shows when there is more above or below.
