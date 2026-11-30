# Provider client guidance

- Read [provider implementation](../../docs/development/providers.md) before
  changing client registration, reasoning replay, TLS, or tool schemas.
- Preserve the [think-tag rendering contract](../../docs/development/rendering.md#think-tag-rendering-contract-issues-2437-2488-2858)
  and [output loop guard](../../docs/development/runtime.md#output-guard).
- Use the [model catalog maintenance guide](../../docs/development/model-catalog.md)
  when changing `models.yaml` or model variants.
- Managed local model processes follow [child-process lifecycle rules](../../docs/development/processes-and-locks.md#spawning-long-lived-child-processes).

Check each provider's request builder and replay tests; reasoning signatures
belong to their producing protocol and, where required, model.
