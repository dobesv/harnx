# Commits, changesets, and releases

[Documentation](../README.md) · [Contributor guide](README.md)

Write commits and changesets or maintain release automation.

## Commit Conventions

This project uses [Conventional Commits](https://www.conventionalcommits.org/):

```
<type>(<scope>): <description>
```

Common types:
- `feat` — New feature
- `fix` — Bug fix
- `docs` — Documentation only
- `style` — Formatting, whitespace (no logic changes)
- `refactor` — Code restructuring (no new features or fixes)
- `perf` — Performance improvement
- `test` — Adding or updating tests
- `chore` — Build, tooling, dependency updates

Examples from the project history:
```
feat: add harnx-plans-tools as a NATS-backed plan and todo toolset server
chore(deps): update rust crate syntect to v5.3.0
```

## Changeset Files

When making a user-visible change, create a changeset file in `.changeset/`:

```markdown
---
harnx: minor
---
Brief description of the change.
```

The YAML front matter specifies the version bump: `patch`, `minor`, or `major`.

The key on the left must be one of the packages knope versions:

- **`harnx`** — the entire Rust workspace. All `harnx-*` crates share one version
  (`version.workspace = true`), so use `harnx` even for a change scoped to a
  single crate like `harnx-proxy-auth` or `harnx-core`.
- **`pantheon`** — the `packages/pantheon` agent package.
- **`coding`** — the `packages/coding` agent package.

When a `pantheon` or `coding` change adopts a new config/front-matter key or
runtime control that older `harnx` releases lack, also bump `harnx_min_version`
in `packages/<name>/package.yaml` (see [package.yaml schema](../packages.md#packageyaml-schema)).

Keys and change types are bare words: `harnx: patch`, not `"harnx": patch`
(the quoting JavaScript's changesets tool uses) or `harnx: "patch"`. knope
(checked with 0.23.0) reports none of these mistakes:

- It reads only `.md` files directly inside `.changeset/`. A file in
  `.changesets/` or in a subdirectory is never read and never removed.
- It skips a quoted key and a key that is not one of the three packages, such
  as a crate name. A file with no usable key stays in `.changeset/` forever,
  and its change never reaches a changelog. If the file has a usable key too,
  knope consumes and deletes it, and the skipped key's entry is lost.
- It deletes a file whose change type is anything but `major`, `minor` or
  `patch` (`Patch`, `"patch"`, `patch # note`) without adding that key's
  entry.

knope does stop the release on a blank line or comment in the front matter, a
duplicate key, empty front matter, a byte-order mark or a missing front
matter block, but its error doesn't name the file.

`python3 scripts/check_changesets.py` (Python 3.11 or newer) rejects all of
these. CI runs it on every pull request, and the Prepare Release workflow runs
it before `knope release`.

knope renders a one-line description as a bullet. A description of several
lines becomes a `####` heading made from its first line, followed by the
remaining lines, so keep the first line a complete sentence and don't
hard-wrap it.

### Released changelogs

Never edit released entries in `CHANGELOG.md`, `packages/pantheon/CHANGELOG.md`,
or `packages/coding/CHANGELOG.md`. Knope generates release sections from
`.changeset/*.md`, and released entries are the historical record of what
shipped in that tag. When later work changes, removes, or corrects documented
behavior from an earlier release, record the change in a new `.changeset/` file
rather than rewriting a released section.

## GitHub Actions workflows that open pull requests

Open PRs with a token minted from the `harnx-release-bot` GitHub App
(`actions/create-github-app-token@v3` with `vars.RELEASE_BOT_APP_ID` and
`secrets.RELEASE_BOT_PRIVATE_KEY`), never the workflow's own `GITHUB_TOKEN`.
A PR opened with `GITHUB_TOKEN` gets its `pull_request` workflow runs parked as
"action required", so CI never starts and Mergify has nothing to queue until a
maintainer approves the run by hand. App-authored PRs run CI immediately.
`.github/workflows/update-models.yml` is the reference.

When attributing the bot's commits, its noreply address takes the bot *user*
id (`gh api /users/<app-slug>[bot] --jq .id`), not the installation id the
token action exposes.

### Releasing
To trigger a new release:
1. Ensure all changesets and conventional commits are merged into `main`.
2. Install [knope](https://knope.tech/installation/).
3. Run `knope release` locally (or via a GitHub Action if configured).
4. Knope will:
   - Calculate the new version based on changesets and conventional commits.
   - Update `Cargo.toml`.
   - Update `CHANGELOG.md`.
   - Create a git tag.
   - Push the tag to GitHub, which triggers the release workflow.
