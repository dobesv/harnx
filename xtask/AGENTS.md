# Developer tooling guidance

- Affected-package selection, hidden test edges, CI archives, and required checks:
  [verification](../docs/development/verification.md).
- Quality baselines, finding identity, and suppressions:
  [quality gate](../docs/development/quality.md).
- Test isolation, integration layout, and capability probes:
  [testing](../docs/development/testing.md), [test sandbox](../docs/development/test-sandbox.md).

Keep `.config/affected.toml` aligned with CI path exclusions and tests that read
files or spawn binaries outside their own crate. Only xtask tests may invoke
Cargo in CI test jobs; they need fetched crates for every platform while offline.
