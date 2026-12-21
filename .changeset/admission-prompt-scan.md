---
harnx: patch
---
Sending a prompt to a long session is faster. Before appending a prompt, serve checked every earlier prompt's admission one read at a time, two reads per prompt; it now reads one record per earlier prompt, many at once.
