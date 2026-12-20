import React from 'react';
import { formatRuntimeNoteLabel } from '../runtimeNoteDisplay';

export interface RuntimeNoteBlockProps {
  /** Compact label from server runtime-note companion metadata. */
  label: string;
  /** Complete original note text rendered literally without Markdown/HTML. */
  content: string;
  /** Wire message ID for diagnostics/tests. */
  wireId?: string;
  className?: string;
}

export const RuntimeNoteBlock: React.FC<RuntimeNoteBlockProps> = ({
  label,
  content,
  wireId,
  className = '',
}) => {
  const { prefix, suffix } = formatRuntimeNoteLabel(label);

  return (
    <details
      className={`aui-runtime-note ${className}`.trim()}
      data-wire-id={wireId}
    >
      <summary className="aui-runtime-note-summary">
        <span className="aui-runtime-note-label">
          <span className="aui-runtime-note-prefix">{prefix}</span>
          {suffix ? ` · ${suffix}` : null}
        </span>
        <span className="aui-runtime-note-chevron" aria-hidden="true" />
      </summary>
      <div className="aui-runtime-note-body">{content}</div>
    </details>
  );
};
