---
harnx: patch
---
Reject model tool calls outside the completion's declared tool set before tool middleware or providers run, preventing undeclared tools and aliases from bypassing `use_tools`. Script helpers, operator permissions, and replay of already-accepted calls remain independent.

Reject captured local Bash helpers displaced by newly discovered tool aliases instead of dispatching the alias. Keep synthetic Bash reserved even when every helper is displaced.
