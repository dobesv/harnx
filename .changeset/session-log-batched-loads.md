---
harnx: patch
---
Session logs load in batches: workers, the CLI and the TUI read long logs with a few requests instead of one per entry. When the cluster is slow to create or answer a load's consumer, the load gives up on it after 2 seconds and reads one entry at a time; a broker that refuses consumers outright, such as one at its consumer limit, is logged as a warning at most once a minute.
