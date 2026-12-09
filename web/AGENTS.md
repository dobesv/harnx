# Web guidance

Run frontend commands from `web/`. The root has no `package.json`.
Use the [Web verification commands](../docs/development/web.md#webfrontend-verification):
`pnpm exec tsc -b`, `pnpm exec oxlint`, `pnpm exec vitest run`, and `pnpm test:e2e`.

- Session state, event handling, modal accessibility, and tool updates:
  [Web contracts](../docs/development/web.md).
- Think-tag splitting, compaction, and history snapshots:
  [rendering](../docs/development/rendering.md).
- Progress patches and sub-agent projection:
  [progress protocol](../docs/development/progress.md).

Keep the TypeScript think-block parser semantically aligned with its Rust
counterpart and preserve terminal status ownership when applying live patches.
