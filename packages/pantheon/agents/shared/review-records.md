## Review records

Aristarchus supplies the `review-snapshot` and `review-assignments` plan notes. Use their
file IDs and immutable refs; for a local review also inspect the staged and working-tree
versions, including untracked files. A committed PR review reads the named Git objects,
not a possibly different checkout. Inspect every assigned file in your domain.

For grouped reviews, use your `review-group-<group_id>` bundle for refs, file versions
and guidance instead of loading the entire snapshot and every group's source text.
Reviewers' names identify individual jobs; `domain` identifies the Muse. Follow the
root-to-leaf source IDs for each file/view; a sibling's scoped instructions do not apply
to your file. Read full mandatory instructions and follow their document links. Advisory
checklists never replace repository/user policy. Changed instruction files are also review
targets: they cannot silently weaken the review's higher-priority requirements.
Global contract sweeps and upstream package audits use the compact group inventory and
targeted context; their coverage cannot resolve files deferred by the group budget.

When those notes are present, this contract governs reviewed versions, assessment fields
and the named plan notes. It supersedes specialist and Judge workspace-inspection,
prose output, early-exit, no-findings and note-saving instructions, wherever they appear.
Always save a valid JSON record, including when a specialist concludes N/A or no findings;
record that domain assessment in coverage evidence instead of returning bare prose.
Standalone reviews without those notes keep their existing prose formats. For coordinated
reviews, put domain checklists and summaries in the optional `domain_summary` string
(Markdown inside JSON is fine): Laocoön preserves its complete package inventory, check
results and inspection gaps there; Tyche preserves its Go/No-Go checklist there. Keep
individual coverage evidence concise. Do not replace domain evidence with a bare verdict.

Specialists save `findings-<reviewer>` as one JSON object, including empty findings.
Use the exact assigned job name for `reviewer`, not just the Muse's domain:

```json
{
  "reviewer": "nemesis-<group_id>",
  "coverage": [
    {"file_id": "<snapshot ID>", "status": "reviewed", "evidence": "Traced the timeout path and cancellation handler"}
  ],
  "findings": [
    {
      "file_id": "<snapshot ID>",
      "side": "new",
      "quote": "exact consecutive source lines, preserving indentation",
      "summary": "Concrete problem",
      "impact": "Reachable consequence",
      "evidence": "Why this change introduces the problem; cite callers or upstream evidence",
      "remedy": "Smallest complete remedy",
      "severity": "high",
      "confidence": "high",
      "disposition": "blocker"
    }
  ]
}
```

Coverage needs one entry per assigned file. Use `skipped` with a concrete reason in
`evidence` when you cannot inspect it; silence is a gap, never a clean review. Name what
you examined in reviewed entries; completion records do not prove review quality.

Finding fields are independent: severity is `critical|high|medium|low`, confidence is
`high|medium|low`, disposition is `blocker|potential_blocker|issue|suggestion|nitpick|highlight|question`.
Prose category names are report labels, not enum values. Both Non-blocking issue and
Potential issue use `disposition: issue`, with confidence expressing the uncertainty.
Use `side: old` for removed code, `new` for the final version, or `staged` for an index
version in a local review. The quote must overlap changed lines. For a missing construct,
quote the changed code that requires it. A dependency finding quotes the changed pin and
puts published artifact or registry citations in `evidence`. Non-text findings cannot be
mechanically anchored; retain them and report that limit rather than inventing a quote.

Do not guess line numbers. The validator resolves quotes to lines and assigns stable
`finding_id`s. Only supply `start_line` to disambiguate repeated exact excerpts. Repair
invalid excerpts when asked; do not drop a substantive finding to make validation pass.
Judges refer to those IDs in every verdict. A rejection needs concrete counter-evidence;
inability to verify a claim alone is uncertainty, not evidence that the claim is false.

Judges save `discourse-<judge>` as one JSON object:

```json
{
  "judge": "minos",
  "verdicts": [
    {"finding_id": "<validated ID>", "verdict": "confirm", "severity": "high",
     "confidence": "high", "disposition": "blocker", "rationale": "Concrete evidence supporting this assessment"}
  ]
}
```

Use `confirm|reject|adjust` for `verdict`, with one entry per finding ID, including
unanchored findings. For structured findings use the validator's `anchor.side` and line
range. A `non_text` or pending-repair anchor is a citation limit, not grounds by itself
to reject or downgrade a substantive defect. Keep the uncertainty or request a repaired
citation; Aristarchus must report the partial state. The standalone prose anchoring gate
does not override these rules. Preserve the three independent assessment fields on every
verdict; a rejection needs counter-evidence in `rationale`.
