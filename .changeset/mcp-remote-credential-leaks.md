---
harnx: patch
---
Stop two credential leaks in `harnx-mcp-remote`. The `--mcp-stdio` proxy no longer follows HTTP redirects, which could send `--header` values and tool arguments to another host; if your upstream redirects, set `--url` to the final address. Native mode now redacts the credential in use from an upstream's input requests, and withholds a request whose link or form structure contains it.
