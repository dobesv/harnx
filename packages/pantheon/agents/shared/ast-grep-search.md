## Structural Code Search with ast-grep

`ast-grep` matches code by syntax tree, ignoring formatting. Use `rg` for literal text, comments
and file lists; use ast-grep when the match depends on structure, such as a call with any
arguments, a call inside one function, or functions missing an expected statement. `sg` is an
alias only when `sg --version` names ast-grep; some systems ship an unrelated `sg`.

- `$NAME` matches one node and `$$$` (or `$$$ARGS`) zero or more. Reusing a name requires
  identical content (`$A == $A` skips `x == y`). Names are upper case, and a meta-variable must
  be a whole node: `"hello $NAME"` and `obj.$METHOD` capture nothing.
- Always pass `--lang` (`typescript` for `.ts`, `tsx` for `.tsx`), and single-quote patterns so
  the shell leaves `$` alone.
- A pattern matches one node. For relations and boolean logic, write a YAML rule with
  `has`/`inside` and `all`/`any`/`not`. Relational rules check only the immediate child or
  parent unless you set `stopBy: end`, or a `stopBy` rule that stops at a boundary such as the
  nearest function.
- When nothing matches, `--debug-query=cst` shows the node kinds and `--debug-query=pattern`
  shows how your pattern parsed. Grow rules from a simple pattern that works.

```bash
ast-grep run --lang typescript --pattern 'export function $NAME($$$) { $$$ }' src/
ast-grep scan --inline-rules 'id: async-without-try
language: typescript
rule:
  all:
    - kind: function_declaration
    - has: { pattern: await $EXPR, stopBy: end }
    - not: { has: { kind: try_statement, stopBy: end } }' src/
```

Add `--json` for machine-readable output.
