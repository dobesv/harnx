import React, { useMemo, useState } from 'react';
import {
  useAuiState,
  useMessagePartText,
  TextMessagePartProvider,
  useSmooth,
} from '@assistant-ui/react';
import { MarkdownTextPrimitive, type CodeHeaderProps, type SyntaxHighlighterProps } from '@assistant-ui/react-markdown';
import { makeLightAsyncSyntaxHighlighter } from '@assistant-ui/react-syntax-highlighter';
import remarkGfm from 'remark-gfm';
import { useAgUiDisplayExtras } from '@assistant-ui/react-ag-ui';
import { hasThinkTags, hasUnclosedThinkOpener, resolveThinkSegments } from '../lib/thinkBlocks';
import { useHistoryReasoningSupport } from '../historyReasoningSupport';
import type { HarnxDisplaySidecar } from '../runtimeNoteDisplay';
import { ThinkingBlock } from './ThinkingBlock';
import { MarkdownLink } from '../markdownLink';
import { markdownUrlTransform } from '../markdownUrl';

const SyntaxHighlighter = makeLightAsyncSyntaxHighlighter({ useInlineStyles: false });

function TranscriptCodeBlock(props: SyntaxHighlighterProps) {
  const { language, code, components: { Pre, Code } } = props;
  if (language && !/^(text|plaintext|txt)$/i.test(language)) {
    return <SyntaxHighlighter {...props} />;
  }

  return (
    <Pre className="aui-plain-text-block">
      <Code>{code}</Code>
    </Pre>
  );
}

function TranscriptCodeHeader({ code }: CodeHeaderProps) {
  const [feedback, setFeedback] = useState<{ code: string; text: string }>();

  async function copyCode() {
    try {
      await navigator.clipboard.writeText(code);
      setFeedback({ code, text: 'Copied' });
    } catch {
      setFeedback({ code, text: 'Could not copy' });
    }
  }

  return (
    <div className="aui-code-header">
      <span role="status">{feedback?.code === code ? feedback.text : ''}</span>
      <button type="button" onClick={copyCode} disabled={!code}>Copy</button>
    </div>
  );
}

const markdownComponents = {
  SyntaxHighlighter: TranscriptCodeBlock,
  CodeHeader: TranscriptCodeHeader,
  a: MarkdownLink,
  table: ({ node: _node, ...props }: any) => (
    <div className="overflow-x-auto">
      <table {...props} />
    </div>
  ),
};

export interface MessageTextPartProps {
  className?: string;
  [key: string]: unknown;
}

export const MessageTextPart: React.FC<MessageTextPartProps> = (props) => {
  const part = useMessagePartText();
  const role = useAuiState((s) => s?.message?.role);
  const displayExtras = useAgUiDisplayExtras<HarnxDisplaySidecar>();
  const legacyHasHistoryReasoning = useHistoryReasoningSupport();
  const hasHistoryReasoning =
    displayExtras !== undefined
      ? displayExtras.hasHistoryReasoning
      : legacyHasHistoryReasoning;
  const { text: smoothedText, status } = useSmooth(part, true);
  const isRunning = status.type === 'running';

  // Inline <think> parsing is kept only as a legacy fallback for assistant rows
  // when the session has not received structured history_reasoning metadata.
  const shouldSegment = useMemo(
    () => !hasHistoryReasoning && role === 'assistant' && hasThinkTags(smoothedText),
    [hasHistoryReasoning, role, smoothedText],
  );
  if (!shouldSegment) {
    return (
      <MarkdownTextPrimitive
        remarkPlugins={[remarkGfm]}
        urlTransform={markdownUrlTransform}
        components={markdownComponents}
        {...props}
      />
    );
  }

  const segments = resolveThinkSegments(smoothedText, { isStreaming: isRunning });

  return (
    <div data-status={status.type} className={props.className}>
      {segments.map((segment, idx) => {
        if (segment.type === 'thought') {
          const isTrailingSegment = idx === segments.length - 1;
          const isSegmentStreaming = isRunning && isTrailingSegment && hasUnclosedThinkOpener(smoothedText);
          return (
            <ThinkingBlock
              key={`thought-${idx}`}
              text={segment.text}
              isStreaming={isSegmentStreaming}
            />
          );
        }
        return (
          <TextMessagePartProvider
            key={`text-${idx}`}
            text={segment.text}
            isRunning={isRunning}
          >
            <MarkdownTextPrimitive
              smooth={false}
              remarkPlugins={[remarkGfm]}
              urlTransform={markdownUrlTransform}
              components={markdownComponents}
            />
          </TextMessagePartProvider>
        );
      })}
    </div>
  );
};
