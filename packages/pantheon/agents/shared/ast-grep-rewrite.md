## Structural Code Rewrite with ast-grep

Prefer ast-grep for edits selected by code structure: one call inside a named function, a
repeated API migration, or a change that must keep arguments or bodies intact. Try it before
`fs_re_replace`, a replacement script or a large `fs_edit`. Use `fs_edit` for prose, literal
text, unsupported languages or edits clearer as a small patch. If ast-grep isn't installed, make
a targeted file edit instead.

Replacements are text: ast-grep doesn't check syntax, types, imports or which symbol a name
refers to. Read the matched code first, and finish with the repository's formatter, build and
relevant tests.

- When the target and expected matches are understood, apply and inspect in one `bash_exec`
  call: `... --update-all && git diff -- <paths>`. For broad or uncertain rules, preview first
  by omitting `--update-all`. Never use `--interactive`.
- Scope to explicit files or a narrow directory, and widen only after checking a sample. Zero or
  unexpected matches mean fix the rule, not widen it.
- `git diff` also shows edits that were there before yours. Note the diff before you apply, and
  undo only your own hunks; never `git restore` or `git reset` someone else's work.

```bash
# Positional arguments to an options object, keeping each argument's source text.
ast-grep run --lang typescript --pattern 'createUser($NAME, $EMAIL)' \
  --rewrite 'createUser({ name: $NAME, email: $EMAIL })' src/users.ts --update-all &&
git diff -- src/users.ts

# Rewrite every console.log directly inside saveUser, not in nested functions or other functions.
ast-grep scan --inline-rules 'id: save-user-logging
language: typescript
rule:
  pattern: console.log($$$ARGS)
  inside:
    kind: function_declaration
    has: { field: name, regex: ^saveUser$ }
    stopBy:
      any:
        - kind: function_declaration
        - kind: function_expression
        - kind: arrow_function
        - kind: method_definition
        - kind: generator_function
        - kind: generator_function_declaration
fix: logger.info($$$ARGS)' src/users.ts --update-all &&
git diff -- src/users.ts
```

Match the call and constrain its context; don't replace a whole function body to change one
statement. `has` with `field: name` checks the function's own name. In Rust, the function kind
is `function_item` (bound it at `closure_expression` too), and a call rewrite such as
`old_api($$$ARGS)` → `new_api($$$ARGS)` is not a symbol rename: definitions and differently
qualified calls need their own edits.
