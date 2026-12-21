---
harnx: minor
pantheon: patch
coding: patch
---
Add Claude Opus 5.6 for Claude and US Bedrock and Gemini Helium for Gemini and Vertex AI. Pantheon moves from Opus 5.5 to 5.6. Check [Anthropic’s retention requirements](https://platform.claude.com/docs/en/models/opus-5-6/migration-guide#data-retention) before upgrading. Pantheon and the coding assistant use Helium wherever they used Hydrogen. For the Gemini API, replace deprecated `gemini-4-argon` with `gemini-4-carbon` in custom configurations.
