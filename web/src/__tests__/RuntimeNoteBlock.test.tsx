import { describe, expect, it } from 'vitest';
import { fireEvent, render } from '@testing-library/react';
import '@testing-library/jest-dom';
import { RuntimeNoteBlock } from '../components/RuntimeNoteBlock';
import {
  HARNX_DISPLAY_META_KEY,
  extractLiteralMessageText,
  formatRuntimeNoteLabel,
  getHistoryRuntimeNoteLabel,
  stripHarnxDisplayFromMetadata,
} from '../runtimeNoteDisplay';

describe('formatRuntimeNoteLabel', () => {
  it('formats compact labels without duplicating Runtime note', () => {
    expect(formatRuntimeNoteLabel('')).toEqual({ prefix: 'Runtime note', suffix: '' });
    expect(formatRuntimeNoteLabel('   ')).toEqual({ prefix: 'Runtime note', suffix: '' });
    expect(formatRuntimeNoteLabel('Runtime note')).toEqual({ prefix: 'Runtime note', suffix: '' });
    expect(formatRuntimeNoteLabel('Runtime note · Timing: 1.4s')).toEqual({
      prefix: 'Runtime note',
      suffix: 'Timing: 1.4s',
    });
    expect(formatRuntimeNoteLabel('Runtime note: Sub-agent started')).toEqual({
      prefix: 'Runtime note',
      suffix: 'Sub-agent started',
    });
    expect(formatRuntimeNoteLabel('Timing: 1.4s')).toEqual({
      prefix: 'Runtime note',
      suffix: 'Timing: 1.4s',
    });
    // Do not strip when "Runtime notes..." is a distinct word.
    expect(formatRuntimeNoteLabel('Runtime notes count: 2')).toEqual({
      prefix: 'Runtime note',
      suffix: 'Runtime notes count: 2',
    });
  });
});

describe('getHistoryRuntimeNoteLabel', () => {
  it('uses own properties on user messages and normalizes empty strings', () => {
    expect(getHistoryRuntimeNoteLabel({ rn1: '' }, { id: 'rn1', role: 'user' })).toBe('Runtime note');
    expect(getHistoryRuntimeNoteLabel({ rn1: 'Timing: 1.2s' }, { id: 'rn1', role: 'user' })).toBe(
      'Timing: 1.2s',
    );
    expect(getHistoryRuntimeNoteLabel({ rn1: 'Timing: 1.2s' }, { id: 'rn1', role: 'assistant' })).toBeNull();
    expect(getHistoryRuntimeNoteLabel({ toString: 'x' }, { id: 'toString', role: 'user' })).toBe('x');
    expect(getHistoryRuntimeNoteLabel({}, { id: 'toString', role: 'user' })).toBeNull();
    expect(getHistoryRuntimeNoteLabel({}, { id: 'constructor', role: 'user' })).toBeNull();
    expect(getHistoryRuntimeNoteLabel({ rn1: 42 }, { id: 'rn1', role: 'user' })).toBeNull();
    expect(getHistoryRuntimeNoteLabel(['bad'], { id: '0', role: 'user' })).toBeNull();
    expect(getHistoryRuntimeNoteLabel(null, { id: 'rn1', role: 'user' })).toBeNull();
  });
});

describe('extractLiteralMessageText', () => {
  it('extracts raw text from strings and content part arrays without Markdown transforms', () => {
    expect(extractLiteralMessageText('raw text')).toBe('raw text');
    expect(
      extractLiteralMessageText([
        { type: 'text', text: 'first' },
        { type: 'image', image: 'cid:x' },
        { type: 'text', text: 'second' },
      ]),
    ).toBe('first\nsecond');
    expect(extractLiteralMessageText(undefined)).toBe('');
  });
});

describe('RuntimeNoteBlock', () => {
  it('starts closed as native details with first-child text-only summary and literal body', () => {
    const rawPayload =
      '<script>window.__xss=1</script> ![img](https://evil.example/x.png) [link](https://evil.example) https://evil.example/bare &lt;raw&gt;';
    const { container } = render(
      <RuntimeNoteBlock
        label="Timing: 1.4s"
        content={rawPayload}
        wireId="runtime-note-v1-1"
      />,
    );

    const details = container.querySelector('details.aui-runtime-note') as HTMLDetailsElement;
    expect(details).toBeInTheDocument();
    expect(details.open).toBe(false);
    expect(details).not.toHaveAttribute('open');
    expect(details).toHaveAttribute('data-wire-id', 'runtime-note-v1-1');

    const summary = details.firstElementChild as HTMLElement;
    expect(summary.tagName).toBe('SUMMARY');
    expect(summary).toHaveTextContent('Runtime note · Timing: 1.4s');
    expect(summary).not.toHaveAttribute('role');
    expect(summary).not.toHaveAttribute('aria-expanded');
    expect(summary.querySelector('button, a, input, select, textarea')).toBeNull();

    const chevron = summary.querySelector('.aui-runtime-note-chevron');
    expect(chevron).toHaveAttribute('aria-hidden', 'true');

    const body = details.querySelector('.aui-runtime-note-body') as HTMLElement;
    expect(body.textContent).toBe(rawPayload);
    expect(body.querySelectorAll('a, img, script')).toHaveLength(0);
  });

  it('toggles adjacent notes independently without duplicating Runtime note prefix', () => {
    const { container } = render(
      <div>
        <RuntimeNoteBlock
          label="Runtime note · Sub-agent 'coder' started (session s1)"
          content="Note 1"
          wireId="rn-1"
        />
        <RuntimeNoteBlock label="" content="Note 2" wireId="rn-2" />
      </div>,
    );

    const summaries = container.querySelectorAll('summary');
    const detailsList = container.querySelectorAll('details');
    expect(summaries[0]).toHaveTextContent("Runtime note · Sub-agent 'coder' started (session s1)");
    expect(summaries[1]).toHaveTextContent('Runtime note');
    expect(summaries[1].textContent).not.toContain('·');

    fireEvent.click(summaries[0]);
    expect((detailsList[0] as HTMLDetailsElement).open).toBe(true);
    expect((detailsList[1] as HTMLDetailsElement).open).toBe(false);

    fireEvent.click(summaries[1]);
    expect((detailsList[0] as HTMLDetailsElement).open).toBe(true);
    expect((detailsList[1] as HTMLDetailsElement).open).toBe(true);
  });
});

describe('stripHarnxDisplayFromMetadata', () => {
  it('strips nested agui.messageMetadata.__harnx_display with and without top-level key', () => {
    const clean = { agui: { messageMetadata: { role: 'user' } }, extra: 1 };
    expect(stripHarnxDisplayFromMetadata(clean)).toBe(clean);

    const nestedOnly = {
      agui: { messageMetadata: { [HARNX_DISPLAY_META_KEY]: 'Timing', custom: 'x' }, state: 2 },
      keep: true,
    };
    expect(stripHarnxDisplayFromMetadata(nestedOnly)).toEqual({
      agui: { messageMetadata: { custom: 'x' }, state: 2 },
      keep: true,
    });

    const both = {
      [HARNX_DISPLAY_META_KEY]: 'Timing',
      agui: { messageMetadata: { [HARNX_DISPLAY_META_KEY]: 'Timing', custom: 'y' } },
    };
    expect(stripHarnxDisplayFromMetadata(both)).toEqual({
      agui: { messageMetadata: { custom: 'y' } },
    });

    expect(stripHarnxDisplayFromMetadata({ [HARNX_DISPLAY_META_KEY]: 'Timing' })).toBeUndefined();
  });
});
