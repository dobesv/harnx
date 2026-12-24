import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import '@testing-library/jest-dom';

import { ArchivedHistoryViewer } from '../ArchivedHistoryViewer';
import { ArchivedHistoryProvider } from '../ArchivedHistoryProvider';
import { CompactionMarker } from '../CompactionMarker';
import { CompactionMetadataContext } from '../CompactionMetadataContext';
import * as api from '../api';
import type * as aui from '@assistant-ui/react';
import type { SessionHistoryResult } from '../types';

vi.mock('@assistant-ui/react', async (importOriginal) => {
  const actual = await importOriginal<typeof aui>();
  return {
    ...actual,
    MessagePrimitive: {
      Root: ({ className, children, ...props }: any) => (
        <div className={className} {...props}>
          {children}
        </div>
      ),
      Content: () => null,
    },
  };
});

vi.mock('../api', async (importOriginal) => {
  const actual = await importOriginal<typeof api>();
  return {
    ...actual,
    getSessionHistory: vi.fn(),
  };
});

// React shows a loaded page before it runs the effect that recovers focus, so
// seeing the page's text doesn't mean focus has moved yet.
async function expectFocusRecoveredToContent(dialog: HTMLElement) {
  await waitFor(() => {
    expect(document.activeElement).toHaveClass('archived-history-content');
  });
  expect(dialog.contains(document.activeElement)).toBe(true);
}

describe('ArchivedHistoryViewer (D4 browse-back)', () => {
  const mockGetSessionHistory = vi.mocked(api.getSessionHistory);

  beforeEach(() => {
    vi.resetAllMocks();
  });

  // Fixture response shapes matching note dee8b997
  const window15Page1 = {
    history_snapshot: [
      {
        role: 'assistant',
        id: 'a0b1fe9f-c77c-568a-8ffc-7272dd4a5cc3',
        content: 'The session log stores tool calls and results separately. No messages were kept.',
      },
      {
        role: 'user',
        id: '3e3bc161-3752-5646-a160-c7da8062e7c0',
        content: 'Implement the shared transcript view and verify paging.',
      },
    ],
    compaction: {
      message_id: 'a0b1fe9f-c77c-568a-8ffc-7272dd4a5cc3',
      compaction_seq: 5,
      summary: 'The session log stores tool calls and results separately. No messages were kept.',
      from_seq: 1,
      to_seq: 4,
      kept_count: 0,
    },
    next_cursor: 'cursor-page-2',
    prev_cursor: null,
    earlier_compaction: 5,
  };

  const window15Page2 = {
    history_snapshot: [
      {
        role: 'assistant',
        id: 'retained-reply-id',
        content: 'The shared view is implemented. Paging tests passed.',
      },
    ],
    next_cursor: null,
    prev_cursor: 'cursor-page-1',
    earlier_compaction: 5,
  };

  const window5Page1 = {
    history_snapshot: [
      {
        role: 'user',
        id: 'f184b0f4-5008-5705-8979-31bf8cc66c05',
        content: 'Inspect the session log format.',
      },
      {
        role: 'assistant',
        id: 'ac5ec19d-b65e-5eca-92af-74349ef65e1f',
        content: 'Tool calls and results are separate log entries.',
      },
    ],
    next_cursor: null,
    prev_cursor: null,
    earlier_compaction: null,
  };

  it('loads and renders archived history for a compaction window', async () => {
    mockGetSessionHistory.mockResolvedValueOnce(window15Page1);

    render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={() => {}}
      />,
    );

    expect(screen.getByText('Loading archived history…')).toBeInTheDocument();

    // The title already shows while the page loads, so wait for the page itself.
    // Its messages: synthetic compaction marker in earlier window + user message.
    expect(await screen.findByTestId('archived-compaction-marker')).toBeInTheDocument();
    expect(screen.getByText('History before compaction 15')).toBeInTheDocument();

    expect(mockGetSessionHistory).toHaveBeenCalledWith(
      'coder',
      's-1',
      {
        before_compaction: 15,
      },
      expect.objectContaining({ signal: expect.any(AbortSignal) }),
    );
    expect(
      screen.getByText('Implement the shared transcript view and verify paging.'),
    ).toBeInTheDocument();
  });

  it('pages via next_cursor and prev_cursor', async () => {
    mockGetSessionHistory
      .mockResolvedValueOnce(window15Page1)
      .mockResolvedValueOnce(window15Page2)
      .mockResolvedValueOnce(window15Page1);

    render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={() => {}}
      />,
    );

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Next page' })).toBeEnabled();
    });

    expect(screen.getByRole('button', { name: 'Previous page' })).toBeDisabled();

    // Click Next
    fireEvent.click(screen.getByRole('button', { name: 'Next page' }));

    await waitFor(() => {
      expect(
        screen.getByText('The shared view is implemented. Paging tests passed.'),
      ).toBeInTheDocument();
    });

    expect(mockGetSessionHistory).toHaveBeenCalledWith(
      'coder',
      's-1',
      {
        cursor: 'cursor-page-2',
      },
      expect.objectContaining({ signal: expect.any(AbortSignal) }),
    );
    expect(screen.getByRole('button', { name: 'Next page' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Previous page' })).toBeEnabled();

    // Click Previous
    fireEvent.click(screen.getByRole('button', { name: 'Previous page' }));

    await waitFor(() => {
      expect(
        screen.getByText('Implement the shared transcript view and verify paging.'),
      ).toBeInTheDocument();
    });

    expect(mockGetSessionHistory).toHaveBeenCalledWith(
      'coder',
      's-1',
      {
        cursor: 'cursor-page-1',
      },
      expect.objectContaining({ signal: expect.any(AbortSignal) }),
    );
  });

  it('keeps focus inside the dialog after next/prev page loads rather than dropping to body', async () => {
    mockGetSessionHistory
      .mockResolvedValueOnce(window15Page1)
      .mockResolvedValueOnce(window15Page2)
      .mockResolvedValueOnce(window15Page1);

    render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={() => {}}
      />,
    );

    const dialog = await screen.findByRole('dialog');
    const nextBtn = await screen.findByRole('button', { name: 'Next page' });

    // Focus next page button and click it
    nextBtn.focus();
    expect(document.activeElement).toBe(nextBtn);
    fireEvent.click(nextBtn);

    // Wait for page 2 to load
    await waitFor(() => {
      expect(
        screen.getByText('The shared view is implemented. Paging tests passed.'),
      ).toBeInTheDocument();
    });

    // Active element must not be document.body, and must be the content container with class archived-history-content
    await expectFocusRecoveredToContent(dialog);

    // Now click Previous page
    const prevBtn = screen.getByRole('button', { name: 'Previous page' });
    prevBtn.focus();
    expect(document.activeElement).toBe(prevBtn);
    fireEvent.click(prevBtn);

    // Wait for page 1 to load
    await waitFor(() => {
      expect(
        screen.getByText('Implement the shared transcript view and verify paging.'),
      ).toBeInTheDocument();
    });

    // Active element must remain inside the dialog on the content container
    await expectFocusRecoveredToContent(dialog);
  });

  it('recovers focus to the content container when paging fails with an error', async () => {
    mockGetSessionHistory
      .mockResolvedValueOnce(window15Page1)
      .mockRejectedValueOnce(new Error('Network error on page 2'));

    render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={() => {}}
      />,
    );

    const dialog = await screen.findByRole('dialog');
    const nextBtn = await screen.findByRole('button', { name: 'Next page' });

    nextBtn.focus();
    expect(document.activeElement).toBe(nextBtn);
    fireEvent.click(nextBtn);

    await waitFor(() => {
      expect(screen.getByText('Network error on page 2')).toBeInTheDocument();
    });

    // Focus must not drop to body; it must recover to archived-history-content
    await expectFocusRecoveredToContent(dialog);
  });

  it('walks back through 2 compactions to the first message (nested compaction walk) and goes back', async () => {
    mockGetSessionHistory
      .mockResolvedValueOnce(window15Page1) // before_compaction: 15
      .mockResolvedValueOnce(window5Page1); // before_compaction: 5

    render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={() => {}}
      />,
    );

    // Initial window before 15 loaded
    await waitFor(() => {
      expect(screen.getByTestId('archived-earlier-history-btn')).toBeInTheDocument();
    });

    const backBtn = screen.getByRole('button', { name: 'Back to more recent archived history' });
    expect(backBtn).toBeDisabled();

    // Click "Show earlier history" on earlier marker inside the viewer
    fireEvent.click(screen.getByTestId('archived-earlier-history-btn'));

    // Loads window before 5. The title changes before the page has loaded, so
    // wait for the first prompt from the fixture.
    expect(await screen.findByText('Inspect the session log format.')).toBeInTheDocument();
    expect(screen.getByText('History before compaction 5')).toBeInTheDocument();

    expect(mockGetSessionHistory).toHaveBeenCalledWith(
      'coder',
      's-1',
      {
        before_compaction: 5,
      },
      expect.objectContaining({ signal: expect.any(AbortSignal) }),
    );

    // Contains the first reply from the fixture too
    expect(
      screen.getByText('Tool calls and results are separate log entries.'),
    ).toBeInTheDocument();

    // Now back button is enabled
    expect(backBtn).toBeEnabled();

    // Click Back to return to window 15
    mockGetSessionHistory.mockResolvedValueOnce(window15Page1);
    fireEvent.click(backBtn);

    await waitFor(() => {
      expect(screen.getByText('History before compaction 15')).toBeInTheDocument();
    });
  });

  it('renders error state when session/history fails', async () => {
    mockGetSessionHistory.mockRejectedValueOnce(new Error('RPC Error: invalid sequence'));

    render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 99,
        }}
        onClose={() => {}}
      />,
    );

    await waitFor(() => {
      expect(screen.getByRole('alert')).toBeInTheDocument();
      expect(screen.getByText('RPC Error: invalid sequence')).toBeInTheDocument();
    });
  });

  it('closes on Escape key and on close button click', async () => {
    mockGetSessionHistory.mockResolvedValueOnce(window15Page1);
    const onClose = vi.fn();

    render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={onClose}
      />,
    );

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Close archived history viewer' })).toBeInTheDocument();
    });

    // Press Escape
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);

    // Click close button
    fireEvent.click(screen.getByRole('button', { name: 'Close archived history viewer' }));
    expect(onClose).toHaveBeenCalledTimes(2);
  });
  it('traps focus within the dialog on Tab and Shift+Tab and restores focus on close', async () => {
    mockGetSessionHistory.mockResolvedValueOnce(window15Page1);
    const triggerBtn = document.createElement('button');
    triggerBtn.textContent = 'Trigger';
    document.body.appendChild(triggerBtn);
    triggerBtn.focus();
    expect(document.activeElement).toBe(triggerBtn);

    const { unmount } = render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={() => {}}
      />,
    );

    const closeBtn = await screen.findByRole('button', {
      name: 'Close archived history viewer',
    });
    // Initial focus lands on close button
    expect(document.activeElement).toBe(closeBtn);

    // The dialog opens before its page has loaded.
    const nextPageBtn = await screen.findByRole('button', { name: 'Next page' });

    // Focus last focusable element in dialog (next page button)
    nextPageBtn.focus();
    expect(document.activeElement).toBe(nextPageBtn);

    // Tab from last focusable wraps to first focusable (close button, since back is disabled)
    fireEvent.keyDown(window, { key: 'Tab' });
    expect(document.activeElement).toBe(closeBtn);

    // Shift+Tab from first focusable wraps to last focusable (nextPageBtn)
    fireEvent.keyDown(window, { key: 'Tab', shiftKey: true });
    expect(document.activeElement).toBe(nextPageBtn);

    // Unmount restores focus to triggerBtn
    unmount();
    expect(document.activeElement).toBe(triggerBtn);
    document.body.removeChild(triggerBtn);
  });

  it('marks .app-container inert and locks body scroll while open', async () => {
    mockGetSessionHistory.mockResolvedValueOnce(window15Page1);

    const appContainer = document.createElement('div');
    appContainer.className = 'app-container';
    document.body.appendChild(appContainer);

    expect(appContainer.getAttribute('inert')).toBeNull();
    expect(document.body.style.overflow).toBe('');

    const { unmount } = render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={() => {}}
      />,
    );

    await screen.findByRole('button', { name: 'Close archived history viewer' });

    expect(appContainer.getAttribute('inert')).toBe('');
    expect(appContainer.getAttribute('aria-hidden')).toBe('true');
    expect(document.body.style.overflow).toBe('hidden');

    unmount();

    expect(appContainer.getAttribute('inert')).toBeNull();
    expect(appContainer.getAttribute('aria-hidden')).toBeNull();
    expect(document.body.style.overflow).toBe('');
    document.body.removeChild(appContainer);
  });

  it('restores focus to opener only after inert is removed from app container', async () => {
    mockGetSessionHistory.mockResolvedValueOnce(window15Page1);

    const appContainer = document.createElement('div');
    appContainer.className = 'app-container';
    const openerBtn = document.createElement('button');
    openerBtn.textContent = 'Open history';
    appContainer.appendChild(openerBtn);
    document.body.appendChild(appContainer);

    openerBtn.focus();
    expect(document.activeElement).toBe(openerBtn);

    let inertStateWhenOpenerFocused: string | null = 'not-called';
    const originalFocus = openerBtn.focus.bind(openerBtn);
    vi.spyOn(openerBtn, 'focus').mockImplementation(() => {
      inertStateWhenOpenerFocused = appContainer.getAttribute('inert');
      originalFocus();
    });

    const { unmount } = render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={() => {}}
      />,
    );

    await screen.findByRole('button', { name: 'Close archived history viewer' });
    expect(appContainer.getAttribute('inert')).toBe('');

    unmount();

    expect(inertStateWhenOpenerFocused).toBeNull();
    expect(document.activeElement).toBe(openerBtn);

    document.body.removeChild(appContainer);
  });

  it('does not attempt to focus opener if it was removed from DOM', async () => {
    mockGetSessionHistory.mockResolvedValueOnce(window15Page1);

    const appContainer = document.createElement('div');
    appContainer.className = 'app-container';
    const openerBtn = document.createElement('button');
    openerBtn.textContent = 'Ephemeral opener';
    appContainer.appendChild(openerBtn);
    document.body.appendChild(appContainer);

    openerBtn.focus();
    const focusSpy = vi.spyOn(openerBtn, 'focus');

    const { unmount } = render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={() => {}}
      />,
    );

    await screen.findByRole('button', { name: 'Close archived history viewer' });

    // Remove opener from DOM before viewer unmounts
    appContainer.removeChild(openerBtn);
    expect(openerBtn.isConnected).toBe(false);
    focusSpy.mockClear();

    expect(() => unmount()).not.toThrow();
    expect(focusSpy).not.toHaveBeenCalled();

    document.body.removeChild(appContainer);
  });

  it('aborts stale in-flight requests and avoids race conditions', async () => {
    let resolveFirst: ((val: SessionHistoryResult) => void) | null = null;
    const firstPromise = new Promise<SessionHistoryResult>((resolve) => {
      resolveFirst = resolve;
    });

    mockGetSessionHistory.mockReturnValueOnce(firstPromise);

    const { rerender } = render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={() => {}}
      />,
    );

    // Fast target change / rerender before first resolves
    mockGetSessionHistory.mockResolvedValueOnce(window5Page1);

    rerender(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 5,
        }}
        onClose={() => {}}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText('History before compaction 5')).toBeInTheDocument();
    });

    // Now late first promise resolves
    resolveFirst!(window15Page1);

    // Stale resolution should NOT overwrite the current target
    await new Promise((r) => setTimeout(r, 50));
    expect(screen.getByText('History before compaction 5')).toBeInTheDocument();
    expect(screen.queryByText('History before compaction 15')).not.toBeInTheDocument();
  });

  it('allows retrying after a load error', async () => {
    mockGetSessionHistory.mockRejectedValueOnce(new Error('Network offline'));

    render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'coder',
          session: 's-1',
          beforeCompaction: 15,
        }}
        onClose={() => {}}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText('Network offline')).toBeInTheDocument();
    });

    const retryBtn = screen.getByRole('button', { name: 'Retry' });
    expect(retryBtn).toBeInTheDocument();

    mockGetSessionHistory.mockResolvedValueOnce(window15Page1);
    fireEvent.click(retryBtn);

    await waitFor(() => {
      expect(screen.getByText('History before compaction 15')).toBeInTheDocument();
    });
  });
});

describe('CompactionMarker action integration with ArchivedHistoryProvider', () => {
  const mockGetSessionHistory = vi.mocked(api.getSessionHistory);

  beforeEach(() => {
    vi.resetAllMocks();
  });

  it('clicking "Show earlier history" on the compaction marker opens the viewer', async () => {
    mockGetSessionHistory.mockResolvedValueOnce({
      history_snapshot: [],
      next_cursor: null,
      prev_cursor: null,
      earlier_compaction: null,
    });

    const metadata = {
      message_id: 'bbdf1d00-eab3-5347-91b7-d9d60d285b7f',
      compaction_seq: 15,
      summary: 'Earlier log inspection is archived.',
      from_seq: 6,
      to_seq: 14,
      earlier_compaction: 5,
    };

    render(
      <ArchivedHistoryProvider>
        <CompactionMetadataContext.Provider
          value={{
            metadata,
            agent: 'test-agent',
            session: 'test-session',
          }}
        >
          <CompactionMarker metadata={metadata} />
        </CompactionMetadataContext.Provider>
      </ArchivedHistoryProvider>,
    );

    const btn = screen.getByTestId('show-earlier-history-btn');
    expect(btn).toBeInTheDocument();
    expect(screen.queryByTestId('archived-history-viewer')).not.toBeInTheDocument();

    fireEvent.click(btn);

    await waitFor(() => {
      expect(screen.getByTestId('archived-history-viewer')).toBeInTheDocument();
    });

    expect(mockGetSessionHistory).toHaveBeenCalledWith(
      'test-agent',
      'test-session',
      {
        before_compaction: 15,
      },
      expect.objectContaining({ signal: expect.any(AbortSignal) }),
    );
  });

  it('renders thinking blocks for assistant messages with think tags in archived history (legacy fallback)', async () => {
    mockGetSessionHistory.mockResolvedValueOnce({
      history_snapshot: [
        {
          role: 'assistant',
          id: 'msg-with-think',
          content: '<think>\nAnalyzed past logs\n</think>\n\nResult summary',
        },
      ],
      next_cursor: null,
      prev_cursor: null,
      earlier_compaction: null,
    });

    render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'test-agent',
          session: 'test-session',
          beforeCompaction: 15,
        }}
        onClose={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText('Thinking')).toBeInTheDocument();
    });

    expect(screen.getByText('Analyzed past logs')).toBeInTheDocument();
    expect(screen.getByText('Result summary')).toBeInTheDocument();
    expect(screen.queryByText('<think>')).not.toBeInTheDocument();
    expect(screen.queryByText('</think>')).not.toBeInTheDocument();
  });

  it('renders collapsed thinking blocks from history_reasoning alongside answer-only assistant rows', async () => {
    mockGetSessionHistory.mockResolvedValueOnce({
      history_snapshot: [
        {
          role: 'user',
          id: 'user-literal-think',
          content: 'Please ignore <think>user literal</think> tags',
        },
        {
          role: 'assistant',
          id: 'msg-with-reasoning',
          content: 'Result summary',
        },
        {
          role: 'assistant',
          id: 'msg-thought-only',
          content: '',
        },
      ],
      history_reasoning: {
        'msg-with-reasoning': ['First thought', 'Second thought'],
        'msg-thought-only': ['Thought-only trace'],
      },
      next_cursor: null,
      prev_cursor: null,
      earlier_compaction: null,
    });

    const { container } = render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'test-agent',
          session: 'test-session',
          beforeCompaction: 15,
        }}
        onClose={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText('Result summary')).toBeInTheDocument();
    });

    const blocks = container.querySelectorAll('.aui-thinking-block');
    expect(blocks).toHaveLength(3);
    blocks.forEach((block) => {
      expect(block).not.toHaveAttribute('open');
    });

    expect(screen.getByText('First thought')).toBeInTheDocument();
    expect(screen.getByText('Second thought')).toBeInTheDocument();
    expect(screen.getByText('Thought-only trace')).toBeInTheDocument();
    // User row with literal <think> tags is never segmented into a ThinkingBlock.
    const userRow = screen.getByTestId('archived-msg-user');
    expect(userRow.querySelector('.aui-thinking-block')).toBeNull();
    expect(userRow).toHaveTextContent('<think>user literal</think>');
  });

  it('does not strip inline think tags on assistant rows when history_reasoning map is present', async () => {
    mockGetSessionHistory.mockResolvedValueOnce({
      history_snapshot: [
        {
          role: 'assistant',
          id: 'msg-literal-think',
          content: 'Literal <think>example</think> in answer',
        },
      ],
      history_reasoning: {},
      next_cursor: null,
      prev_cursor: null,
      earlier_compaction: null,
    });

    const { container } = render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'test-agent',
          session: 'test-session',
          beforeCompaction: 15,
        }}
        onClose={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId('archived-msg-assistant')).toBeInTheDocument();
    });

    expect(container.querySelectorAll('.aui-thinking-block')).toHaveLength(0);
    expect(screen.getByTestId('archived-msg-assistant')).toHaveTextContent(
      'Literal <think>example</think> in answer',
    );
  });

  it('renders archived runtime notes outside user-bubble chrome, handles malformed maps safely, and preserves lookalike user rows', async () => {
    mockGetSessionHistory.mockResolvedValueOnce({
      history_snapshot: [
        {
          role: 'user',
          id: 'arch-rn-1',
          content: '[Runtime note] Context size: about 190,000 tokens in use\n<script>bad()</script>',
        },
        {
          role: 'user',
          id: 'arch-rn-empty',
          content: '[Runtime note] Generic note content',
        },
        {
          role: 'user',
          id: 'arch-lookalike',
          content: '[Runtime note] User typed lookalike',
        },
        {
          role: 'assistant',
          id: 'arch-assistant-ignored',
          content: 'Assistant text',
        },
        {
          role: 'user',
          id: 'toString',
          content: 'User row matching prototype key',
        },
      ],
      history_runtime_notes: {
        'arch-rn-1': 'Runtime note · Context ~190,000 tokens · 1× notice threshold',
        'arch-rn-empty': '',
        'arch-assistant-ignored': 'Should be ignored for non-user',
        'arch-bad-type': 123 as unknown as string,
      },
      next_cursor: null,
      prev_cursor: null,
      earlier_compaction: null,
    });

    const { container } = render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'test-agent',
          session: 'test-session',
          beforeCompaction: 15,
        }}
        onClose={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getAllByTestId('archived-runtime-note')).toHaveLength(2);
    });

    const noteRows = screen.getAllByTestId('archived-runtime-note');
    expect(noteRows[0]).not.toHaveClass('user');
    expect(noteRows[0].querySelector('.archived-history-message-role')).toBeNull();
    const summary0 = noteRows[0].querySelector('summary') as HTMLElement;
    expect(summary0).toHaveTextContent('Runtime note · Context ~190,000 tokens · 1× notice threshold');
    expect(summary0.textContent).not.toContain('Runtime note · Runtime note');
    const body0 = noteRows[0].querySelector('.aui-runtime-note-body') as HTMLElement;
    expect(body0.textContent).toBe('[Runtime note] Context size: about 190,000 tokens in use\n<script>bad()</script>');
    expect(body0.querySelectorAll('script, a, img')).toHaveLength(0);

    const summary1 = noteRows[1].querySelector('summary') as HTMLElement;
    expect(summary1.textContent?.trim()).toBe('Runtime note');

    // Lookalike and prototype-key user rows remain ordinary user bubbles.
    const userRows = screen.getAllByTestId('archived-msg-user');
    expect(userRows).toHaveLength(2);
    expect(userRows[0]).toHaveTextContent('[Runtime note] User typed lookalike');
    expect(userRows[1]).toHaveTextContent('User row matching prototype key');

    // Assistant row ignored even though its ID was in history_runtime_notes.
    expect(screen.getByTestId('archived-msg-assistant')).toHaveTextContent('Assistant text');
    expect(container.querySelectorAll('details.aui-runtime-note')).toHaveLength(2);
  });

  it('traps Tab and Shift+Tab across visible runtime-note summaries in a notes-only archive with disabled Back', async () => {
    mockGetSessionHistory.mockResolvedValueOnce({
      history_snapshot: [
        {
          role: 'user',
          id: 'notes-only-1',
          content: '[Runtime note] First note',
        },
        {
          role: 'user',
          id: 'notes-only-2',
          content: '[Runtime note] Second note',
        },
      ],
      history_runtime_notes: {
        'notes-only-1': 'Timing: 0.4s',
        'notes-only-2': 'Timing: 0.8s',
      },
      next_cursor: null,
      prev_cursor: null,
      earlier_compaction: null,
    });

    const opener = document.createElement('button');
    opener.textContent = 'Open Archive';
    document.body.appendChild(opener);
    opener.focus();

    const onClose = vi.fn();
    render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'test-agent',
          session: 'notes-only',
          beforeCompaction: 10,
        }}
        onClose={onClose}
      />,
    );

    const closeBtn = await screen.findByRole('button', { name: 'Close archived history viewer' });
    await waitFor(() => {
      expect(screen.getAllByTestId('archived-runtime-note')).toHaveLength(2);
    });

    const backBtn = screen.getByRole('button', { name: 'Back to more recent archived history' });
    expect(backBtn).toBeDisabled();
    expect(document.activeElement).toBe(closeBtn);

    const noteSummaries = screen
      .getAllByTestId('archived-runtime-note')
      .map((el) => el.querySelector('summary') as HTMLElement);
    expect(noteSummaries).toHaveLength(2);

    // Shift+Tab from Close wraps to the last runtime-note summary when no pagination exists.
    fireEvent.keyDown(window, { key: 'Tab', shiftKey: true });
    expect(document.activeElement).toBe(noteSummaries[1]);

    // Tab from last runtime-note summary wraps back to Close.
    fireEvent.keyDown(window, { key: 'Tab' });
    expect(document.activeElement).toBe(closeBtn);

    // Escape invokes onClose.
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
    document.body.removeChild(opener);
  });

  it('excludes collapsed details descendants, hidden, inert, and display:none controls while keeping enabled pagination in logical order', async () => {
    mockGetSessionHistory.mockResolvedValueOnce({
      history_snapshot: [
        {
          role: 'user',
          id: 'notes-paginated-1',
          content: '[Runtime note] Paginated note',
        },
      ],
      history_runtime_notes: {
        'notes-paginated-1': 'Timing: 0.4s',
      },
      next_cursor: 'page-2',
      prev_cursor: null,
      earlier_compaction: null,
    });

    render(
      <ArchivedHistoryViewer
        initialTarget={{
          agent: 'test-agent',
          session: 'paginated-notes',
          beforeCompaction: 10,
        }}
        onClose={vi.fn()}
      />,
    );

    const closeBtn = await screen.findByRole('button', { name: 'Close archived history viewer' });
    await waitFor(() => {
      expect(screen.getByTestId('archived-runtime-note')).toBeInTheDocument();
    });

    const dialog = screen.getByRole('dialog');
    const hiddenBtn = document.createElement('button');
    hiddenBtn.textContent = 'Hidden';
    hiddenBtn.setAttribute('hidden', '');

    const inertWrap = document.createElement('div');
    inertWrap.setAttribute('inert', '');
    const inertBtn = document.createElement('button');
    inertBtn.textContent = 'Inert';
    inertWrap.appendChild(inertBtn);

    const displayNoneWrap = document.createElement('div');
    displayNoneWrap.style.display = 'none';
    const displayNoneBtn = document.createElement('button');
    displayNoneBtn.textContent = 'Display None';
    displayNoneWrap.appendChild(displayNoneBtn);

    const collapsedDetails = document.createElement('details');
    const collapsedSummary = document.createElement('summary');
    collapsedSummary.textContent = 'Outer summary';
    const collapsedInnerBtn = document.createElement('button');
    collapsedInnerBtn.textContent = 'Collapsed inner button';
    collapsedDetails.append(collapsedSummary, collapsedInnerBtn);

    // Append inside dialog after pagination so Next page stays before collapsedSummary,
    // while collapsedInnerBtn, hiddenBtn, inertBtn, displayNoneBtn must be excluded.
    dialog.append(hiddenBtn, inertWrap, displayNoneWrap, collapsedDetails);

    // Shift+Tab from Close wraps to collapsedSummary (NOT collapsedInnerBtn/inert/hidden/display:none).
    closeBtn.focus();
    fireEvent.keyDown(window, { key: 'Tab', shiftKey: true });
    expect(document.activeElement).toBe(collapsedSummary);

    // Removing the extra test details makes Next page the last focusable element.
    dialog.removeChild(collapsedDetails);
    const nextBtn = screen.getByRole('button', { name: 'Next page' });
    expect(nextBtn).toBeEnabled();
    closeBtn.focus();
    fireEvent.keyDown(window, { key: 'Tab', shiftKey: true });
    expect(document.activeElement).toBe(nextBtn);

    fireEvent.keyDown(window, { key: 'Tab' });
    expect(document.activeElement).toBe(closeBtn);
  });
});
