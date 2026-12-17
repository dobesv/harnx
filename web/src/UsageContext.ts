import { createContext } from 'react';
import type { ToolUpdatesState } from './toolUpdates';
import type { ToolCoalesceKeys } from './toolCoalescing';

export interface UsageData {
  input: number;
  output: number;
  cached?: number;
  session_label?: string;
  context_tokens?: number;
  max_context_tokens?: number | null;
  context_percent?: number;
}

export const UsageContext = createContext<{
  usage: UsageData | null;
  toolSummaries: Map<string, string>;
  toolUpdates: ToolUpdatesState;
  /** Coalesce keys for folding repeated tool calls; absent means no folding. */
  coalesceKeys?: ToolCoalesceKeys;
}>({
  usage: null,
  toolSummaries: new Map(),
  toolUpdates: new Map(),
});
