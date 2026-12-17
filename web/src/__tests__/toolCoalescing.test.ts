import { describe, expect, it } from 'vitest';
import {
  EMPTY_TOOL_COALESCE_KEYS,
  foldThreadToolCalls,
  isMessageFullyFolded,
  lookupCoalesceKey,
  withHistoryCoalesce,
  withLiveCoalesceKey,
  type FoldMessage,
  type FoldPart,
} from '../toolCoalescing';

const RUNNING = { type: 'running' };
const DONE = { type: 'complete' };

function call(id: string, result: unknown = 'ok', toolName = 'pytheas_session_wait'): FoldPart {
  return { type: 'tool-call', toolCallId: id, toolName, args: {}, argsText: '{}', result };
}

function pending(id: string, toolName = 'pytheas_session_wait'): FoldPart {
  return { type: 'tool-call', toolCallId: id, toolName, args: {}, argsText: '{}' };
}

function assistant(id: string, ...content: FoldPart[]): FoldMessage {
  return { id, role: 'assistant', content, status: DONE };
}

function user(id: string, text: string): FoldMessage {
  return { id, role: 'user', content: [{ type: 'text', text }] };
}

const text = (value: string): FoldPart => ({ type: 'text', text: value });
const reasoning = (value: string): FoldPart => ({ type: 'reasoning', text: value });

function keys(map: Record<string, string>) {
  return (id: string) => map[id];
}

/** Visible rows: hidden calls drop out, the latest member of a group shows ×N. */
function visibleRows(messages: FoldMessage[], keyFor: (id: string) => string | undefined) {
  const fold = foldThreadToolCalls(messages, keyFor);
  const rows: string[] = [];
  for (const message of messages) {
    for (const part of message.content) {
      if (part.type === 'tool-call') {
        const id = part.toolCallId as string;
        if (fold.hidden.has(id)) continue;
        const group = fold.groupsByLatest.get(id);
        rows.push(group ? `${id}×${group.members.length}` : id);
      } else if (part.type === 'text' && part.text?.replace(/<think>[\s\S]*?<\/think>/g, '').trim()) {
        rows.push(`text:${part.text}`);
      } else if (part.type === 'reasoning') {
        rows.push('reasoning');
      }
    }
  }
  return { fold, rows };
}

function members(fold: ReturnType<typeof foldThreadToolCalls>) {
  return [...fold.groupsByLatest.values()].map((group) =>
    group.members.map((member) => member.callId),
  );
}

// The shared example list from the plan's grouping rule.
describe('foldThreadToolCalls examples', () => {
  it('folds three same-key waits into one ×3 row', () => {
    const { fold, rows } = visibleRows(
      [assistant('m1', call('w1')), assistant('m2', call('w2')), assistant('m3', call('w3'))],
      keys({ w1: 'x', w2: 'x', w3: 'x' }),
    );
    expect(rows).toEqual(['w3×3']);
    expect(members(fold)).toEqual([['w1', 'w2', 'w3']]);
  });

  it('splits on assistant text between waits', () => {
    const { fold, rows } = visibleRows(
      [assistant('m1', call('w1')), assistant('m2', text('checking'), call('w2'))],
      keys({ w1: 'x', w2: 'x' }),
    );
    expect(rows).toEqual(['w1', 'text:checking', 'w2']);
    expect(members(fold)).toEqual([]);
  });

  it('splits on a runtime note (a non-assistant message)', () => {
    const { rows } = visibleRows(
      [assistant('m1', call('w1')), user('n1', '[Runtime note] context large'), assistant('m2', call('w2'))],
      keys({ w1: 'x', w2: 'x' }),
    );
    expect(rows).toEqual(['w1', 'text:[Runtime note] context large', 'w2']);
  });

  it('keeps A(x), B(y), A(x) as three rows', () => {
    const { rows } = visibleRows(
      [assistant('m1', call('a1')), assistant('m2', call('b1')), assistant('m3', call('a2'))],
      keys({ a1: 'x', b1: 'y', a2: 'x' }),
    );
    expect(rows).toEqual(['a1', 'b1', 'a2']);
  });

  it('does not split on reasoning or think-only text', () => {
    const { fold, rows } = visibleRows(
      [
        assistant('m1', call('w1')),
        assistant('m2', reasoning('still waiting'), text('<think>hmm</think>'), call('w2')),
      ],
      keys({ w1: 'x', w2: 'x' }),
    );
    expect(rows).toEqual(['reasoning', 'w2×2']);
    expect(members(fold)).toEqual([['w1', 'w2']]);
  });

  it('folds B and C but leaves A alone in the mixed-key parallel round', () => {
    // A(x) and B(y) are issued together; A's result arrives late; then C(y).
    const { fold, rows } = visibleRows(
      [assistant('m1', pending('a', 'bash_wait'), call('b')), assistant('m2', call('c'))],
      keys({ a: 'x', b: 'y', c: 'y' }),
    );
    expect(rows).toEqual(['a', 'c×2']);
    expect(members(fold)).toEqual([['b', 'c']]);
    expect(fold.hidden).toEqual(new Set(['b']));
  });

  it('splits on a call refused before it started (orphan result, no key)', () => {
    // assistant-ui turns a tool result without a call part into a synthetic
    // unkeyed call part on a `<id>:assistant` message.
    const { rows } = visibleRows(
      [
        assistant('m1', call('w1')),
        assistant('r:assistant', { type: 'tool-call', toolCallId: 'r', toolName: 'tool', args: {}, result: 'refused' }),
        assistant('m2', call('w2')),
      ],
      keys({ w1: 'x', w2: 'x' }),
    );
    expect(rows).toEqual(['w1', 'r', 'w2']);
  });

  it('keeps bash_status and bash_wait on the same process apart', () => {
    const { rows } = visibleRows(
      [assistant('m1', call('s', 'ok', 'bash_status')), assistant('m2', call('w', 'ok', 'bash_wait'))],
      keys({ s: 'bash_status:X', w: 'bash_wait:X' }),
    );
    expect(rows).toEqual(['s', 'w']);
  });

  it('folds same-key calls issued in one parallel round', () => {
    const { rows } = visibleRows(
      [assistant('m1', call('w1'), call('w2'))],
      keys({ w1: 'x', w2: 'x' }),
    );
    expect(rows).toEqual(['w2×2']);
  });

  it('treats a repeated call ID as a boundary', () => {
    const { rows } = visibleRows(
      [assistant('m1', call('w1')), assistant('m2', call('w1')), assistant('m3', call('w2'))],
      keys({ w1: 'x', w2: 'x' }),
    );
    expect(rows).toEqual(['w1', 'w1', 'w2']);
  });

  it('treats only an empty key as unkeyed and compares other keys exactly, like the Rust fold', () => {
    const calls = [assistant('m1', call('w1')), assistant('m2', call('w2')), assistant('m3', call('w3'))];
    expect(visibleRows(calls, keys({ w1: '', w2: '', w3: '' })).rows).toEqual(['w1', 'w2', 'w3']);
    expect(visibleRows(calls, keys({ w1: ' ', w2: ' ', w3: 'x ' })).rows).toEqual(['w2×2', 'w3']);
  });

  it('returns an empty fold when nothing is keyed', () => {
    const fold = foldThreadToolCalls([assistant('m1', call('w1')), assistant('m2', call('w2'))], () => undefined);
    expect(fold.groupsByLatest.size).toBe(0);
    expect(fold.hidden.size).toBe(0);
  });
});

describe('member status and fully folded messages', () => {
  it('reports complete for finished members and the message status otherwise', () => {
    const running: FoldMessage = { id: 'm2', role: 'assistant', content: [pending('w2')], status: RUNNING };
    const fold = foldThreadToolCalls([assistant('m1', call('w1')), running], keys({ w1: 'x', w2: 'x' }));
    const group = fold.groupsByLatest.get('w2');
    expect(group?.members.map((member) => member.status)).toEqual([DONE, RUNNING]);
    expect(group?.members.map((member) => member.messageId)).toEqual(['m1', 'm2']);
  });

  it('marks a message whose only visible content is folded away', () => {
    const m1 = assistant('m1', call('w1'), text('  '));
    const m2 = assistant('m2', reasoning('r'), call('w2'));
    const m3 = assistant('m3', call('w3'));
    const fold = foldThreadToolCalls([m1, m2, m3], keys({ w1: 'x', w2: 'x', w3: 'x' }));
    expect(isMessageFullyFolded(m1, fold)).toBe(true);
    // Reasoning still renders, so the message stays.
    expect(isMessageFullyFolded(m2, fold)).toBe(false);
    expect(isMessageFullyFolded(m3, fold)).toBe(false);
  });
});

describe('coalesce key layers', () => {
  it('uses live keys for calls without a result in the latest snapshot', () => {
    let state = withLiveCoalesceKey(EMPTY_TOOL_COALESCE_KEYS, 'live-only', 'x');
    state = withHistoryCoalesce(state, new Map([['done', 'y']]), new Set(['done']));
    expect(lookupCoalesceKey(state, 'live-only')).toBe('x');
    expect(lookupCoalesceKey(state, 'done')).toBe('y');
  });

  it('drops a live key once the snapshot stores the result without one', () => {
    let state = withLiveCoalesceKey(EMPTY_TOOL_COALESCE_KEYS, 'c1', 'x');
    expect(lookupCoalesceKey(state, 'c1')).toBe('x');
    state = withHistoryCoalesce(state, new Map(), new Set(['c1']));
    expect(lookupCoalesceKey(state, 'c1')).toBeUndefined();
  });

  it('replaces the history layer wholesale', () => {
    let state = withHistoryCoalesce(EMPTY_TOOL_COALESCE_KEYS, new Map([['a', 'x']]), new Set(['a']));
    state = withHistoryCoalesce(state, new Map([['b', 'x']]), new Set(['b']));
    expect(lookupCoalesceKey(state, 'a')).toBeUndefined();
    expect(lookupCoalesceKey(state, 'b')).toBe('x');
  });

  it('returns the same object when a live key is unchanged', () => {
    const state = withLiveCoalesceKey(EMPTY_TOOL_COALESCE_KEYS, 'c1', 'x');
    expect(withLiveCoalesceKey(state, 'c1', 'x')).toBe(state);
  });
});
