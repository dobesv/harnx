// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import type { DiffLineAnnotation, SelectedLineRange } from '@pierre/diffs';

vi.mock('@pierre/diffs/react', () => ({
  WorkerPoolContextProvider: ({ children }: { children: ReactNode }) => <>{children}</>,
  FileDiff: ({
    options,
    lineAnnotations,
    renderAnnotation,
  }: {
    options?: { onLineSelectionEnd?: (range: SelectedLineRange | null) => void };
    lineAnnotations?: DiffLineAnnotation<unknown>[];
    renderAnnotation?: (annotation: DiffLineAnnotation<unknown>) => ReactNode;
  }) => (
    <div data-testid="mock-pierre-diff">
      <button
        type="button"
        onClick={() =>
          options?.onLineSelectionEnd?.({
            side: 'deletions',
            endSide: 'additions',
            start: 1,
            end: 3,
          })
        }
      >
        Trigger cross-side selection
      </button>
      <button
        type="button"
        onClick={() =>
          options?.onLineSelectionEnd?.({
            side: 'additions',
            endSide: 'additions',
            start: 2,
            end: 2,
          })
        }
      >
        Trigger single-side selection
      </button>
      <div data-testid="mock-inline-annotations">
        {(lineAnnotations ?? []).map((ann, idx) => (
          <div key={idx}>{renderAnnotation?.(ann)}</div>
        ))}
      </div>
    </div>
  ),
}));

import { DiffWorkspace } from '../components/DiffWorkspace.tsx';
import { fileKey } from '../lib/reviewState.ts';
import type {
  FileContent,
  FileEntry,
  ReviewComment,
  ReviewDoc,
  Snapshot,
  ViewedState,
} from '../types.ts';

const baseSha = 'a'.repeat(40);
const headSha = 'b'.repeat(40);
const mergeBaseSha = 'c'.repeat(40);

const snapshot: Snapshot = {
  repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
  source: 'github',
  base_sha: baseSha,
  head_sha: headSha,
  merge_base_sha: mergeBaseSha,
  worktree: null,
};

const sampleFile: FileEntry = {
  status: 'M',
  old_path: 'src/app.ts',
  new_path: 'src/app.ts',
  old_id: '1'.repeat(40),
  new_id: '2'.repeat(40),
  old_mode: '100644',
  new_mode: '100644',
  additions: 1,
  deletions: 1,
  binary: false,
  large: false,
};

const sampleKey = fileKey(sampleFile);

const oldLines = Array.from({ length: 30 }, (_, i) => `line ${i + 1}`).join('\n') + '\n';
const newLines = oldLines.replace('line 2\n', 'line 2 updated\n');
const sampleContent: FileContent = {
  file: sampleFile,
  old_content: oldLines,
  new_content: newLines,
  patch: [
    'diff --git a/src/app.ts b/src/app.ts',
    '--- a/src/app.ts',
    '+++ b/src/app.ts',
    '@@ -1,4 +1,4 @@',
    ' line 1',
    '-line 2',
    '+line 2 updated',
    ' line 3',
    ' line 4',
  ].join('\n'),
  placeholder: null,
};

function makeComment(id: string, start: number, end: number, body: string): ReviewComment {
  return {
    id,
    author: { kind: 'github', github_user_id: 7, login: 'alice' },
    content_version: 1,
    version: 1,
    body,
    anchor: {
      snapshot,
      file: sampleFile,
      quote: {
        side: 'new',
        start,
        end,
        text: `line ${start}`,
        blob_id: sampleFile.new_id!,
      },
      url: 'http://localhost/review/owner/repo/compare/a...b',
    },
    replies: [],
    completed: false,
    created_at: '2026-12-11T00:00:00Z',
    updated_at: '2026-12-11T00:00:00Z',
  };
}

describe('DiffWorkspace cycle2 correctness guards', () => {
  afterEach(() => {
    cleanup();
  });

  it('rejects cross-side line selections, renders collapsed-context line comments outside inline annotations, and expands on Comment on file', async () => {
    const inlineComment = makeComment('1'.repeat(32), 2, 2, 'Visible hunk line note');
    const contextComment = makeComment('2'.repeat(32), 25, 25, 'Collapsed context line note');

    const review: ReviewDoc = {
      repository: snapshot.repo,
      target: { kind: 'commit', repo_id: 42, head_sha: headSha },
      generation: 'g'.repeat(32),
      url: 'http://localhost/review/owner/repo/compare/a...b',
      comments: [inlineComment, contextComment],
      reviewers: {},
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };

    const onOpenLineComposer = vi.fn();
    const onCloseLineComposer = vi.fn();
    const onOpenFileComposer = vi.fn();
    const onToggleCollapse = vi.fn(async () => {});

    const viewedState: ViewedState = {
      generation: review.generation,
      github_user_id: 7,
      files: {
        k1: {
          base_sha: baseSha,
          merge_base_sha: mergeBaseSha,
          path: 'src/app.ts',
          old_id: sampleFile.old_id,
          new_id: sampleFile.new_id,
          viewed: false,
          collapsed: false,
        },
      },
    };

    const user = userEvent.setup();
    const { rerender } = render(
      <DiffWorkspace
        snapshot={snapshot}
        files={[sampleFile]}
        fileContents={{ [sampleKey]: sampleContent }}
        fileLoading={{}}
        fileErrors={{}}
        onRetryFile={() => {}}
        review={review}
        actor={{ github_user_id: 7, login: 'alice' }}
        publicBase="http://localhost/review/"
        viewedState={viewedState}
        viewedBusyKeys={{}}
        diffStyle="unified"
        activeFileKey={null}
        onToggleViewed={async () => {}}
        onToggleCollapse={onToggleCollapse}
        selectedSubmitIds={new Set()}
        onToggleSubmitSelect={() => {}}
        drafts={{}}
        onChangeDraft={() => {}}
        openFileComposers={{}}
        onOpenFileComposer={onOpenFileComposer}
        onCloseFileComposer={() => {}}
        activeLineComposer={null}
        onOpenLineComposer={onOpenLineComposer}
        onCloseLineComposer={onCloseLineComposer}
        createBusyKeys={{}}
        createErrors={{}}
        onCreateComment={async () => {}}
        openEdits={{}}
        editBusyIds={{}}
        editErrors={{}}
        onOpenEdit={() => {}}
        onSaveEdit={async () => {}}
        onCancelEdit={() => {}}
        deleteBusyIds={{}}
        deleteErrors={{}}
        onDeleteComment={async () => {}}
        openReplies={{}}
        replyBusyIds={{}}
        replyErrors={{}}
        onOpenReply={() => {}}
        onSubmitReply={async () => {}}
        onCancelReply={() => {}}
        completeBusyIds={{}}
        completeErrors={{}}
        onToggleComplete={async () => {}}
        onNavigateAnchorUrl={() => {}}
      />,
    );

    // Inline hunk comment goes inside Pierre inline annotations; collapsed unchanged-context comment renders in visible card stack
    const inlineContainer = screen.getByTestId('mock-inline-annotations');
    expect(inlineContainer).toHaveTextContent('Visible hunk line note');
    expect(inlineContainer).not.toHaveTextContent('Collapsed context line note');
    expect(screen.getByText('Collapsed context line note')).toBeInTheDocument();

    // Cross-side drag shows role="alert" and does NOT open line composer
    await user.click(screen.getByRole('button', { name: 'Trigger cross-side selection' }));
    expect(onOpenLineComposer).not.toHaveBeenCalled();
    expect(onCloseLineComposer).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('alert')).toHaveTextContent(/single side \(Old or New\)/i);

    // Valid single-side drag clears error and opens line composer
    await user.click(screen.getByRole('button', { name: 'Trigger single-side selection' }));
    expect(onOpenLineComposer).toHaveBeenCalledWith({
      fileKey: sampleKey,
      side: 'new',
      start: 2,
      end: 2,
    });
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();

    // Collapsed card + Comment on file expands card and opens composer
    const collapsedViewed: ViewedState = {
      ...viewedState,
      files: {
        k1: { ...viewedState.files.k1, collapsed: true },
      },
    };
    rerender(
      <DiffWorkspace
        snapshot={snapshot}
        files={[sampleFile]}
        fileContents={{ [sampleKey]: sampleContent }}
        fileLoading={{}}
        fileErrors={{}}
        onRetryFile={() => {}}
        review={review}
        actor={{ github_user_id: 7, login: 'alice' }}
        publicBase="http://localhost/review/"
        viewedState={collapsedViewed}
        viewedBusyKeys={{}}
        diffStyle="unified"
        activeFileKey={null}
        onToggleViewed={async () => {}}
        onToggleCollapse={onToggleCollapse}
        selectedSubmitIds={new Set()}
        onToggleSubmitSelect={() => {}}
        drafts={{}}
        onChangeDraft={() => {}}
        openFileComposers={{}}
        onOpenFileComposer={onOpenFileComposer}
        onCloseFileComposer={() => {}}
        activeLineComposer={null}
        onOpenLineComposer={onOpenLineComposer}
        onCloseLineComposer={onCloseLineComposer}
        createBusyKeys={{}}
        createErrors={{}}
        onCreateComment={async () => {}}
        openEdits={{}}
        editBusyIds={{}}
        editErrors={{}}
        onOpenEdit={() => {}}
        onSaveEdit={async () => {}}
        onCancelEdit={() => {}}
        deleteBusyIds={{}}
        deleteErrors={{}}
        onDeleteComment={async () => {}}
        openReplies={{}}
        replyBusyIds={{}}
        replyErrors={{}}
        onOpenReply={() => {}}
        onSubmitReply={async () => {}}
        onCancelReply={() => {}}
        completeBusyIds={{}}
        completeErrors={{}}
        onToggleComplete={async () => {}}
        onNavigateAnchorUrl={() => {}}
      />,
    );

    await user.click(screen.getByRole('button', { name: 'Comment on file' }));
    expect(onToggleCollapse).toHaveBeenCalledWith(sampleFile, false, false);
    expect(onOpenFileComposer).toHaveBeenCalledWith(sampleKey);
  });

  it('surfaces client-side diff budget error cleanly while keeping saved comments visible', () => {
    const oversized = 'x'.repeat(300_000);
    const overBudgetContent: FileContent = {
      file: sampleFile,
      old_content: oversized,
      new_content: `${oversized}y`,
      patch: null,
      placeholder: null,
    };
    const comment = makeComment('3'.repeat(32), 5, 5, 'Comment on huge file');
    const review: ReviewDoc = {
      repository: snapshot.repo,
      target: { kind: 'commit', repo_id: 42, head_sha: headSha },
      generation: 'g'.repeat(32),
      url: 'http://localhost/review/owner/repo/compare/a...b',
      comments: [comment],
      reviewers: {},
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };

    render(
      <DiffWorkspace
        snapshot={snapshot}
        files={[sampleFile]}
        fileContents={{ [sampleKey]: overBudgetContent }}
        fileLoading={{}}
        fileErrors={{}}
        onRetryFile={() => {}}
        review={review}
        actor={{ github_user_id: 7, login: 'alice' }}
        publicBase="http://localhost/review/"
        viewedState={null}
        viewedBusyKeys={{}}
        diffStyle="unified"
        activeFileKey={null}
        onToggleViewed={async () => {}}
        onToggleCollapse={async () => {}}
        selectedSubmitIds={new Set()}
        onToggleSubmitSelect={() => {}}
        drafts={{}}
        onChangeDraft={() => {}}
        openFileComposers={{}}
        onOpenFileComposer={() => {}}
        onCloseFileComposer={() => {}}
        activeLineComposer={null}
        onOpenLineComposer={() => {}}
        onCloseLineComposer={() => {}}
        createBusyKeys={{}}
        createErrors={{}}
        onCreateComment={async () => {}}
        openEdits={{}}
        editBusyIds={{}}
        editErrors={{}}
        onOpenEdit={() => {}}
        onSaveEdit={async () => {}}
        onCancelEdit={() => {}}
        deleteBusyIds={{}}
        deleteErrors={{}}
        onDeleteComment={async () => {}}
        openReplies={{}}
        replyBusyIds={{}}
        replyErrors={{}}
        onOpenReply={() => {}}
        onSubmitReply={async () => {}}
        onCancelReply={() => {}}
        completeBusyIds={{}}
        completeErrors={{}}
        onToggleComplete={async () => {}}
        onNavigateAnchorUrl={() => {}}
      />,
    );

    expect(screen.getByRole('alert')).toHaveTextContent(/exceeded the browser diff size budget/i);
    expect(screen.getByText('Comment on huge file')).toBeInTheDocument();
  });
});
