import { useContext } from 'react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import '@testing-library/jest-dom';
import { NoticeList, SendErrorIndicator } from '../App';
import { ChatProvider } from '../ChatProvider';
import { PendingContext } from '../PendingContext';

const notice = (level: string, message: string) => ({
  type: 'CUSTOM', name: 'notice', value: { level, message },
});

class SilentEventSource {
  onopen = null;
  addEventListener() {}
  removeEventListener() {}
  close() {}
}

function ClearButton() {
  const { clearNotices } = useContext(PendingContext);
  return <button onClick={clearNotices}>clear</button>;
}

beforeEach(() => {
  vi.stubGlobal('EventSource', SilentEventSource);
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it('shows the notices of a turn that completes, without reporting a failed run', async () => {
  const events = [
    { type: 'RUN_STARTED', threadId: 't', runId: 'r' },
    notice('warning', "SessionStart hook 'notify' failed"),
    notice('warning', "Stop hook 'notify' failed"),
    notice('warning', "Stop hook 'notify' failed"),
    notice('error', "hook 'gate' rejected the prompt"),
    { type: 'RUN_FINISHED', threadId: 't', runId: 'r' },
  ];
  const body = events.map((event) => `data: ${JSON.stringify(event)}\n\n`).join('');
  vi.stubGlobal('fetch', vi.fn(async () => new Response(body, {
    status: 200, headers: { 'content-type': 'text/event-stream' },
  })));

  render(
    <ChatProvider agentName="alpha" sessionId="s1" isFreshSession={false} onOpenSubAgent={vi.fn()}>
      <NoticeList />
      <SendErrorIndicator />
      <ClearButton />
    </ChatProvider>,
  );

  const log = screen.getByRole('log');
  await waitFor(() => expect(within(log).getByText(/gate/)).toBeVisible());
  expect(within(log).getByText(/SessionStart/)).toBeVisible();
  expect(within(log).getAllByText(/Stop/)).toHaveLength(1);
  expect(screen.queryByTestId('send-error')).toBeNull();

  fireEvent.click(screen.getByText('clear'));
  expect(log).toBeEmptyDOMElement();
});
