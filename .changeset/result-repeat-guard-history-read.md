---
harnx: patch
---
Track repeated `harnx_agent_session_history_read` content across compactions, withholding repeated reads with a note instead of a pointer and counting them toward the repeated-results stop; `harnx dump session --check-loop-detection` reports withheld history reads.
