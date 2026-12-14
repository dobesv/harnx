---
harnx: patch
---
`harnx dump session --check-loop-detection` now counts a withheld history read's "bytes left out" as the size of the output the live run replaced, not the size of the normalized history content it compared. The replay also treats a result from an ordinary tool that happens to carry `"loop_guard": "withheld"` as that tool's output, as the live guard does, so a fifth identical call with that result is reported as refused.
