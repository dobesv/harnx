---
harnx: patch
---
`harnx prompt "text"` no longer hangs when stdin is a pipe nobody closes, as it is under agent shell tools, CI steps and `ssh`. Prompt arguments now leave stdin unread. Without arguments, harnx still reads the prompt from piped stdin, and says on stderr what it is waiting for if nothing arrives within five seconds.
