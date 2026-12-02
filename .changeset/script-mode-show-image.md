---
harnx: minor
---

A `bash` script can now show an image to the model by printing it. When an inner tool call such as `fs_read` or `fetch_markdown` returns an image and its `[attachment: …]` marker line reaches the script's stdout, and the script exits 0, the `bash` result carries the image after the text report, as a direct `fs_read` would. Redirecting or capturing the output (`> /dev/null`, `$(…)`, `-o json`) keeps the image away from the model. Up to 8 images per run, 5 MiB each and 20 MiB in total; a failed script shows none, and the report says how many weren't shown.
