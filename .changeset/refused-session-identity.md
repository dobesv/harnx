---
harnx: patch
---
Fixed a panic when prompting a session whose agent name or session ID contains characters harnx can't use, such as a `.`, or whose session ID is shorter than 6 characters. The prompt now fails with an error that names the allowed characters or the minimum length, and a new session with such a name or ID is refused before anything is stored.
