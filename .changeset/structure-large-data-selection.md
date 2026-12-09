---
harnx: minor
---
Data past the 10,000-entry outline budget still gets a structural outline instead of a head/tail excerpt: a 600 KB array of 4,800 records shows `array[4800] 602.5 KiB` with its first rows, and NDJSON streams and mixed prose/JSON text with more than 10,000 values stay outlined. `select` now resolves any JSON Pointer in JSON, NDJSON and mixed text, including records and fields with no outline row (`/4799/name`). Large data trees are no longer capped at 200,000 syntax nodes; the two-second parse budget bounds them instead.
