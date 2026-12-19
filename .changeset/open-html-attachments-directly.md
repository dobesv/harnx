---
harnx: patch
---
Open attached HTML files directly as-is across TUI, web UI, and Plan Review so interactive HTML mockups and their own scripts run without generated wrappers, sandbox attributes, or injected CSP restrictions.

- **TUI (`harnx-tui`):** Pass original HTML attachment bytes directly to a temporary `.html` file and open it with the system default application for `.html` files (which may be an editor rather than a browser, depending on OS file associations) instead of wrapping HTML in a sandboxed `srcdoc` iframe, while keeping plan selection, navigation history, and non-HTML text viewing unchanged.
- **Web (`harnx-serve`, `web`):** Serve `?preview` and `?preview=2` HTML previews inline as original bytes without injected CSP, and emit `?preview=2` from web attachment links so cached legacy sandboxed responses do not mask the change while preserving authorization, bare download URLs, and non-HTML headers.
- **Plan Review (`harnx-review`, `review-web`):** Remove embedded HTML iframes from Plan Review and turn existing sidebar attachment items and rendered Markdown CID links for eligible `text/html` attachments into native new-tab (`target="_blank" rel="noopener noreferrer"`) links to `/api/plans/{plan}/attachment`, serving original bytes inline with no CSP and `X-Frame-Options: DENY` while preserving ineligible fallback selection, attachment cards/comments, sandboxed same-origin image previews/refresh, and local request guards.
