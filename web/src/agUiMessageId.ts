import type { ThreadMessage } from '@assistant-ui/react';

// AG-UI can assign a stable local row ID before the server supplies its wire ID.
export function agUiMessageId(message: Pick<ThreadMessage, 'id' | 'metadata'>): string {
  const agui = message.metadata?.custom?.agui;
  if (typeof agui === 'object' && agui !== null && 'messageId' in agui) {
    const { messageId } = agui;
    if (typeof messageId === 'string' && messageId.trim()) return messageId;
  }
  return message.id;
}
