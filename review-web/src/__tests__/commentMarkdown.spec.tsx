// SPDX-License-Identifier: MIT OR Apache-2.0

import * as planUtils from '../lib/planUtils.ts';
import { useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {
  CommentMarkdown,
  MarkdownErrorBoundary,
  PlanMarkdown,
  type CidLinkProps,
} from '../components/PlanMarkdown.tsx';
import { CommentThread } from '../components/CommentThread.tsx';
import type { BrowserActor, ReviewComment, ReviewDoc } from '../types.ts';

const TASK_URL = 'cid:plan:pantheon%2Fdaedalus/azC5mg/my-plan/tasks/t1';
const PNG_ATT_URL = 'cid:media:pantheon%2Fdaedalus/abcdef0123456789';
const HTML_ATT_URL = 'cid:media:pantheon%2Fdaedalus/fedcba9876543210';
const HTML_HREF = 'http://127.0.0.2/attachments/fedcba9876543210.html';

const ACTOR: BrowserActor = {
  github_user_id: 7,
  login: 'alice',
};

function makeComment(overrides: Partial<ReviewComment> = {}): ReviewComment {
  return {
    id: 'c'.repeat(32),
    author: { kind: 'github', github_user_id: 7, login: 'alice' },
    anchor: {
      url: 'http://localhost:5190/review/owner/repo/compare/main...feature',
      file: {
        status: 'M',
        old_path: 'src/lib.rs',
        new_path: 'src/lib.rs',
        old_id: '1'.repeat(40),
        new_id: '2'.repeat(40),
        old_mode: '100644',
        new_mode: '100644',
        additions: 1,
        deletions: 1,
        binary: false,
        large: false,
      },
      snapshot: {
        repo: { id: 1, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
        source: 'github',
        base_sha: 'a'.repeat(40),
        head_sha: 'b'.repeat(40),
        merge_base_sha: 'c'.repeat(40),
        worktree: null,
      },
      quote: null,
    },
    body: 'Hello world',
    completed: false,
    content_version: 1,
    version: 1,
    replies: [],
    created_at: '2026-12-31T10:00:00Z',
    updated_at: '2026-12-31T10:00:00Z',
    ...overrides,
  };
}

function makeReview(comments: ReviewComment[]): ReviewDoc {
  return {
    repository: { id: 1, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
    target: { kind: 'commit', repo_id: 1, head_sha: 'b'.repeat(40) },
    generation: 'd'.repeat(32),
    url: 'http://localhost:5190/review/owner/repo/compare/main...feature',
    comments,
    reviewers: {},
    created_at: '2026-12-31T10:00:00Z',
    updated_at: '2026-12-31T10:00:00Z',
  };
}

function renderThread(
  comment: ReviewComment,
  extra: Partial<Omit<Parameters<typeof CommentThread>[0], keyof CidLinkProps>> & CidLinkProps = {},
) {
  return render(
    <CommentThread
      comment={comment}
      review={makeReview([comment])}
      actor={ACTOR}
      publicBase="http://localhost:5190/review/"
      classification={{ sameContext: true, outdated: false, matchingFile: null }}
      selectedForSubmit={false}
      onToggleSubmitSelect={vi.fn()}
      editOpen={false}
      editDraft={comment.body}
      editBaseline={null}
      editError={null}
      editBusy={false}
      onOpenEdit={vi.fn()}
      onChangeEditDraft={vi.fn()}
      onSaveEdit={vi.fn(async () => {})}
      onCancelEdit={vi.fn()}
      onDelete={vi.fn(async () => {})}
      deleteError={null}
      deleteBusy={false}
      replyOpen={false}
      replyDraft=""
      replyError={null}
      replyBusy={false}
      onOpenReply={vi.fn()}
      onChangeReplyDraft={vi.fn()}
      onSubmitReply={vi.fn(async () => {})}
      onCancelReply={vi.fn()}
      onToggleComplete={vi.fn(async () => {})}
      completeBusy={false}
      completeError={null}
      {...extra}
    />,
  );
}

describe('CommentMarkdown (reusable comment, reply, and submission message renderer)', () => {
  afterEach(() => {
    cleanup();
  });

  it('renders lists, task lists, code blocks, inline code, tables, emphasis, headings, blockquotes, and safe links', () => {
    const content = [
      '## Summary',
      '',
      'Use **bold**, *italic*, ~~strike~~, and `inline_code()`.',
      '',
      '- item one',
      '- item two',
      '',
      '1. first',
      '2. second',
      '',
      '- [x] done task',
      '- [ ] open task',
      '',
      '> quoted note',
      '',
      '```ts',
      'const first = 1;',
      'const second = 2;',
      '```',
      '',
      '| Col A | Col B |',
      '| --- | --- |',
      '| val 1 | val 2 |',
      '',
      '[Docs](https://example.com/docs)',
      '[Mail](mailto:alice@example.com)',
      '[Section](#details)',
    ].join('\n');

    const { container } = render(<CommentMarkdown content={content} />);

    expect(screen.getByRole('heading', { level: 4, name: 'Summary' })).toHaveClass('rv-comment-h2');
    expect(container.querySelector('strong')).toHaveTextContent('bold');
    expect(container.querySelector('em')).toHaveTextContent('italic');
    expect(container.querySelector('del')).toHaveTextContent('strike');
    expect(container.querySelector('p code')).toHaveTextContent('inline_code()');
    expect(container.querySelectorAll('ul li').length).toBeGreaterThanOrEqual(4);
    expect(container.querySelectorAll('ol li')).toHaveLength(2);
    expect(container.querySelectorAll('input[type="checkbox"]')).toHaveLength(2);
    expect(container.querySelector('blockquote')).toHaveTextContent('quoted note');

    const pre = container.querySelector('pre');
    expect(pre).not.toBeNull();
    expect(pre?.querySelector('br')).toBeNull();
    expect(pre?.textContent).toBe('const first = 1;\nconst second = 2;\n');

    const tableWrap = container.querySelector('.rv-plan-table-wrap');
    expect(tableWrap?.querySelector('table')).not.toBeNull();
    expect(within(tableWrap as HTMLElement).getByText('val 1')).toBeInTheDocument();

    const docsLink = screen.getByRole('link', { name: 'Docs' });
    expect(docsLink).toHaveAttribute('href', 'https://example.com/docs');
    expect(docsLink).toHaveAttribute('target', '_blank');
    expect(docsLink).toHaveAttribute('rel', 'noopener noreferrer');

    const mailLink = screen.getByRole('link', { name: 'Mail' });
    expect(mailLink).toHaveAttribute('href', 'mailto:alice@example.com');

    const sectionLink = screen.getByRole('link', { name: 'Section' });
    expect(sectionLink).toHaveAttribute(
      'href',
      `${window.location.href.split('#')[0]}#details`,
    );
    expect(sectionLink).not.toHaveAttribute('target');
  });

  it('preserves single line breaks without doubling hard breaks or altering fenced code', () => {
    const content = [
      'line one',
      'line two',
      'line three  ',
      'line four',
      'line five\r\nline six',
      '',
      'new paragraph',
      '',
      '*em one',
      'em two*',
      '',
      'before',
      '`code`',
      'after',
    ].join('\n');

    const { container } = render(<CommentMarkdown content={content} />);
    const paragraphs = container.querySelectorAll('p');
    expect(paragraphs).toHaveLength(4);

    // line one<br>line two<br>line three<br>line four<br>line five<br>line six -> 5 <br>
    expect(paragraphs[0].querySelectorAll('br')).toHaveLength(5);
    expect(paragraphs[1]).toHaveTextContent('new paragraph');
    expect(paragraphs[2].querySelector('em br')).not.toBeNull();
    expect(paragraphs[3].querySelectorAll('br')).toHaveLength(2);
    expect(paragraphs[3].querySelector('code')).toHaveTextContent('code');
  });

  it('keeps comment text starting with --- instead of stripping front matter', () => {
    const frontMatterLike = ['---', 'title: Keep This', 'status: open', '---', 'After block'].join(
      '\n',
    );
    const ruleFirst = ['---', 'Text after rule'].join('\n');

    const first = render(<CommentMarkdown content={frontMatterLike} />);
    expect(screen.getByText(/title: Keep This/)).toBeInTheDocument();
    expect(screen.getByText(/status: open/)).toBeInTheDocument();
    expect(screen.getByText('After block')).toBeInTheDocument();
    expect(first.container.querySelector('hr')).not.toBeNull();
    first.unmount();

    const second = render(<CommentMarkdown content={ruleFirst} />);
    expect(second.container.querySelector('hr')).not.toBeNull();
    expect(screen.getByText('Text after rule')).toBeInTheDocument();
  });

  it('escapes raw HTML, strips unsafe URL schemes, never mounts images, and prevents nested links', () => {
    const content = [
      '<script>window.__commentXss = true;</script>',
      '<img src="https://evil.example/raw.png" onerror="window.__commentImgXss = true" />',
      '<iframe src="https://evil.example/frame"></iframe>',
      '<a href="javascript:alert(1)">Raw HTML link</a>',
      '<svg onload="window.__commentSvgXss = true"></svg>',
      '',
      '[JS lower](javascript:alert(1))',
      '[JS upper](JAVASCRIPT:alert(2))',
      '[Data URL](data:text/html,<script>alert(3)</script>)',
      '[VBScript](vbscript:msgbox(1))',
      '[File URL](file:///etc/passwd)',
      '[Other CID](cid:other:something)',
      '[Empty]()',
      '',
      '![Remote shot](https://evil.example/pixel.png)',
      '![Relative shot](/api/secret.png)',
      '![JS img](javascript:alert(4))',
      '![Data img](data:image/png;base64,iVBORw0KGgo=)',
      '![Data svg literal](data:image/svg+xml,<svg onload=alert(5)>)',
      '[![Linked badge](https://img.example/badge.png)](https://example.com)',
      '[![Blocked outer](https://img.example/blocked.png)](javascript:alert(6))',
    ].join('\n');

    const { container } = render(<CommentMarkdown content={content} />);

    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('iframe')).toBeNull();
    expect(container.querySelector('svg')).toBeNull();
    expect(container.querySelectorAll('a a')).toHaveLength(0);
    expect((window as unknown as { __commentXss?: boolean }).__commentXss).toBeUndefined();
    expect((window as unknown as { __commentImgXss?: boolean }).__commentImgXss).toBeUndefined();
    expect((window as unknown as { __commentSvgXss?: boolean }).__commentSvgXss).toBeUndefined();

    // Raw HTML is shown as literal escaped text, not mounted as elements.
    expect(container.textContent).toContain('<script>window.__commentXss = true;</script>');
    expect(container.textContent).toContain('<a href="javascript:alert(1)">Raw HTML link</a>');

    for (const label of [
      'JS lower',
      'JS upper',
      'Data URL',
      'VBScript',
      'File URL',
      'Other CID',
      'Empty',
    ]) {
      const node = screen.getByText(label);
      expect(node.tagName).toBe('SPAN');
      expect(node).not.toHaveAttribute('href');
    }

    const remoteImg = screen.getByRole('link', { name: '[Image: Remote shot]' });
    expect(remoteImg).toHaveAttribute('href', 'https://evil.example/pixel.png');
    expect(remoteImg).toHaveAttribute('target', '_blank');
    expect(remoteImg).toHaveAttribute('rel', 'noopener noreferrer');

    for (const label of ['[Image: Relative shot]', '[Image: JS img]', '[Image: Data img]']) {
      const node = screen.getByText(label);
      expect(node.tagName).toBe('SPAN');
      expect(node).not.toHaveAttribute('href');
    }
    expect(container.textContent).toContain('<svg onload=alert(5)>');

    const linkedBadge = screen.getByRole('link', { name: '[Image: Linked badge]' });
    expect(linkedBadge).toHaveAttribute('href', 'https://example.com');
    expect(within(linkedBadge).getByText('[Image: Linked badge]').tagName).toBe('SPAN');

    const blockedOuter = screen.getByText('[Image: Blocked outer]');
    expect(blockedOuter.tagName).toBe('SPAN');
    expect(blockedOuter.closest('a')).toBeNull();
  });

  it('preserves line breaks and indentation for pasted HTML/JSX and comments while keeping them escaped', () => {
    const jsxBlock = ['before', '', '<Foo>', '  bar', '</Foo>', '', 'after'].join('\n');
    const htmlComment = ['x', '<!-- one', '  two -->', 'y'].join('\n');
    const inlineSplitTag = 'before <Foo\n  bar="baz"> after';

    const first = render(<CommentMarkdown content={jsxBlock} />);
    expect(first.container.querySelector('foo')).toBeNull();
    const rawJsx = first.container.querySelector('.rv-markdown-raw-html');
    expect(rawJsx).not.toBeNull();
    expect(rawJsx?.textContent).toBe('<Foo>\n  bar\n</Foo>');
    expect(first.container.querySelectorAll('p')).toHaveLength(2);
    first.unmount();

    const second = render(<CommentMarkdown content={htmlComment} />);
    const commentNodes = document.createTreeWalker(second.container, NodeFilter.SHOW_COMMENT);
    expect(commentNodes.nextNode()).toBeNull();
    const rawComment = second.container.querySelector('.rv-markdown-raw-html');
    expect(rawComment).not.toBeNull();
    expect(rawComment?.textContent).toBe('<!-- one\n  two -->');
    second.unmount();

    const third = render(<CommentMarkdown content={inlineSplitTag} />);
    expect(third.container.querySelector('foo')).toBeNull();
    const rawInline = third.container.querySelector('.rv-markdown-raw-html-inline');
    expect(rawInline).not.toBeNull();
    expect(rawInline?.textContent).toBe('<Foo\nbar="baz">');
    third.unmount();

    // PlanMarkdown behavior stays unchanged (no raw-HTML wrapper elements).
    const plan = render(<PlanMarkdown content={jsxBlock} />);
    expect(plan.container.querySelector('.rv-markdown-raw-html')).toBeNull();
    expect(plan.container.querySelector('.rv-markdown-raw-html-inline')).toBeNull();
    expect(plan.container.textContent).toContain('<Foo>\n  bar\n</Foo>');
  });

  it('uses distinct footnote IDs across instances', () => {
    const { container } = render(
      <div>
        <CommentMarkdown content={'First[^1]\n\n[^1]: One'} />
        <CommentMarkdown content={'Second[^1]\n\n[^1]: Two'} />
      </div>,
    );

    const ids = Array.from(container.querySelectorAll('[id]')).map((el) => el.id);
    expect(ids.length).toBeGreaterThanOrEqual(4);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it('caps document-wide padded GFM table cells before remark-rehype cell padding in both comments and plan text', () => {
    const makeSparse = (cols: number, rows: number) => {
      const header = `|${Array.from({ length: cols }, () => 'h').join('|')}|`;
      const sep = `|${Array.from({ length: cols }, () => '-').join('|')}|`;
      const body = Array.from({ length: rows }, () => '|x|').join('\n');
      return `${header}\n${sep}\n${body}`;
    };

    // Single ~16 KiB sparse table (2000 cols x 2000 rows).
    const single = makeSparse(2000, 2000);
    // Repeated ~15.7 KiB sparse tables (95 cols x 100 rows each).
    const repeatedTable = makeSparse(95, 100);
    const repeatCount = Math.floor(15_755 / (repeatedTable.length + 2));
    const repeated = Array.from({ length: repeatCount }, () => repeatedTable).join('\n\n');

    for (const [sampleName, content] of [
      ['single', single],
      ['repeated', repeated],
    ] as const) {
      for (const [label, Component] of [
        ['comment', CommentMarkdown],
        ['plan', PlanMarkdown],
      ] as const) {
        const start = performance.now();
        const { container, unmount } = render(<Component content={content} />);
        const elapsed = performance.now() - start;
        expect(container.querySelector('table'), `${sampleName}/${label}`).toBeNull();
        expect(container.querySelector('td'), `${sampleName}/${label}`).toBeNull();
        const pres = container.querySelectorAll('pre.rv-markdown-source-fallback');
        expect(pres.length, `${sampleName}/${label}`).toBe(sampleName === 'single' ? 1 : repeatCount);
        expect(pres[0]?.textContent, `${sampleName}/${label}`).toContain('|x|');
        expect(elapsed, `${sampleName}/${label}`).toBeLessThan(2000);
        unmount();
      }
    }
  });

  it('tracks padded cells across tables in order at the exact 2000/2001 boundary while keeping genuine unpadded tables rendered', () => {
    const makeTable = (cols: number, rows: number, fillAll: boolean, label: string) => {
      const header = `|${Array.from({ length: cols }, (_, i) => (i === 0 ? label : 'h')).join('|')}|`;
      const sep = `|${Array.from({ length: cols }, () => '-').join('|')}|`;
      const row = fillAll
        ? `|${Array.from({ length: cols }, () => 'v').join('|')}|`
        : '|x|';
      const body = Array.from({ length: rows }, () => row).join('\n');
      return `${header}\n${sep}\n${body}`;
    };

    // Exact boundary: 2,000 missing cells stays a table; 2,001 falls back to source.
    const exact2000 = makeTable(21, 100, false, 'exact2000'); // 100 * 20 = 2,000
    const over2001 = `${makeTable(21, 100, false, 'over2000')}\n\n${makeTable(2, 1, false, 'plus1')}`;
    for (const [label, Component] of [
      ['comment', CommentMarkdown],
      ['plan', PlanMarkdown],
    ] as const) {
      const ok = render(<Component content={exact2000} />);
      expect(ok.container.querySelectorAll('table'), `2000/${label}`).toHaveLength(1);
      expect(ok.container.querySelectorAll('pre.rv-markdown-source-fallback'), `2000/${label}`).toHaveLength(0);
      ok.unmount();

      const over = render(<Component content={over2001} />);
      expect(over.container.querySelectorAll('table'), `2001/${label}`).toHaveLength(1);
      expect(over.container.querySelector('table')?.textContent, `2001/${label}`).toContain('over2000');
      expect(over.container.querySelector('pre.rv-markdown-source-fallback')?.textContent, `2001/${label}`).toContain('plus1');
      over.unmount();
    }

    // Order check:
    // 1. 1,200 missing cells (fits in 2,000 budget) -> renders as table.
    // 2. 1,000 missing cells (cumulative 2,200 > 2,000) -> fallback, trips budget.
    // 3. Large genuine full table (250 x 20 = 5,000 real cells, 0 missing) -> still renders as table.
    // 4. Tiny padded table (2 missing cells) -> fallback because budget was already exceeded.
    const t1 = makeTable(21, 60, false, 'T1-ok'); // 60 * 20 = 1,200 padded
    const t2 = makeTable(21, 50, false, 'T2-trip'); // 50 * 20 = 1,000 padded
    const t3 = makeTable(20, 250, true, 'T3-full'); // 0 padded, 5,000 real cells
    const t4 = makeTable(3, 1, false, 'T4-after'); // 2 padded
    const doc = [t1, t2, t3, t4].join('\n\n');

    for (const [label, Component] of [
      ['comment', CommentMarkdown],
      ['plan', PlanMarkdown],
    ] as const) {
      const { container, unmount } = render(<Component content={doc} />);
      const tables = Array.from(container.querySelectorAll('table')).map((el) => el.textContent ?? '');
      const fallbacks = Array.from(container.querySelectorAll('pre.rv-markdown-source-fallback')).map(
        (el) => el.textContent ?? '',
      );
      expect(tables, label).toHaveLength(2);
      expect(tables[0], label).toContain('T1-ok');
      expect(tables[1], label).toContain('T3-full');
      expect(fallbacks, label).toHaveLength(2);
      expect(fallbacks[0], label).toContain('T2-trip');
      expect(fallbacks[1], label).toContain('T4-after');
      unmount();
    }
  });

  it('does not charge tables inside unused or duplicate footnotes against plan padding budget', () => {
    const bigHeader = `|${Array.from({ length: 50 }, () => 'h').join('|')}|`;
    const bigSep = `|${Array.from({ length: 50 }, () => '-').join('|')}|`;
    const bigRows = Array.from({ length: 60 }, () => '|x|').join('\n');
    const bigSparse = `${bigHeader}\n${bigSep}\n${bigRows}`; // 2,940 padded cells

    const doc = [
      'Used footnote[^ok].',
      '',
      '[^ok]: ok text',
      '',
      '[^ok]:',
      ...bigSparse.split('\n').map((l) => `    ${l}`),
      '',
      '[^unused]:',
      ...bigSparse.split('\n').map((l) => `    ${l}`),
      '',
      '| A | B | C |',
      '| --- | --- | --- |',
      '| visible-ragged |',
    ].join('\n');

    const { container } = render(<PlanMarkdown content={doc} />);
    expect(container.querySelectorAll('pre.rv-markdown-source-fallback')).toHaveLength(0);
    expect(container.querySelectorAll('table')).toHaveLength(1);
    expect(container.querySelector('table')?.textContent).toContain('visible-ragged');
  });

  it('charges tables inside referenced footnotes against the plan padding budget', () => {
    const header = `|${Array.from({ length: 21 }, () => 'h').join('|')}|`;
    const sep = `|${Array.from({ length: 21 }, () => '-').join('|')}|`;
    const rows = Array.from({ length: 100 }, () => '|x|').join('\n');
    const exactBudgetTable = `${header}\n${sep}\n${rows}`; // 2,000 padded cells (fits alone)

    const doc = [
      'See footnote[^budget].',
      '',
      '[^budget]:',
      ...exactBudgetTable.split('\n').map((l) => `    ${l}`),
      '',
      '| A | B | C |',
      '| --- | --- | --- |',
      '| root-ragged |',
    ].join('\n');

    const { container } = render(<PlanMarkdown content={doc} />);
    const tables = container.querySelectorAll('table');
    expect(tables).toHaveLength(1);
    expect(tables[0].textContent).toContain('root-ragged');
    const fallbacks = container.querySelectorAll('pre.rv-markdown-source-fallback');
    expect(fallbacks).toHaveLength(1);
    expect(fallbacks[0].textContent).toContain('|h|h|h|');
  });

  it('hoists nested footnotes referenced inner-first in document order with one fence caption each', () => {
    const content = [
      'Refs [^inner] then [^outer].',
      '',
      '[^unused]: outer unused wrapper',
      '',
      '    [^outer]: outer note',
      '',
      '        ```ts title="outer-cap"',
      '        const o = 1;',
      '        ```',
      '',
      '        [^inner]: inner note',
      '',
      '            ```ts title="inner-cap"',
      '            const i = 2;',
      '            ```',
    ].join('\n');

    const { container } = render(<CommentMarkdown content={content} />);
    const captions = Array.from(container.querySelectorAll('.rv-markdown-code-meta')).map(
      (el) => el.textContent,
    );
    // Footnotes render in reference order (inner then outer); each fence must keep exactly one caption.
    expect(captions).toEqual(['ts title="inner-cap"', 'ts title="outer-cap"']);
    expect(container.querySelectorAll('a[data-footnote-ref]')).toHaveLength(2);
  });

  it('keeps nested definitions, fallback-table refs, and footnote chains consistent in comments', () => {
    const content = [
      // 1. First link binding nested inside an unused footnote must still win over later duplicate.
      'Link [dest][shared] and [^chain-a] and [^nested-used].',
      '',
      '[^unused-wrapper]: unused outer text',
      '',
      '    [shared]: https://first.example/win',
      '    [only-in-unused]: https://hidden-if-wrong.example',
      '',
      '    See [deadref][only-in-unused] and [topdead][top-only-in-unused].',
      '',
      '    [^nested-used]: nested footnote target',
      '',
      '[shared]: https://second.example/wrong',
      '[top-only-in-unused]: https://top-only-unused.example',
      '',
      // 2. Fallback table references definitions that appear nowhere else that renders.
      '| A | B |',
      '| --- | --- |',
      '| [tbl-link][only-tbl] | text[^only-tbl-fn] | extra |',
      '',
      '[only-tbl]: https://from-fallback-table.example',
      '[^only-tbl-fn]: footnote from fallback table',
      '',
      // 3. Used footnote chain stays rendered as footnotes (not raw source blocks).
      '[^chain-a]: chain step A[^chain-b]',
      '[^chain-b]: chain step B[^chain-c]',
      '[^chain-c]: chain step C',
    ].join('\n');

    const { container } = render(<CommentMarkdown content={content} />);

    // (1) First definition inside unused footnote still binds [shared].
    expect(screen.getByRole('link', { name: 'dest' })).toHaveAttribute(
      'href',
      'https://first.example/win',
    );
    expect(container.textContent).toContain('[shared]: https://second.example/wrong');
    expect(container.textContent).toContain('unused outer text');

    // (2) Fallback table refs stay visible as source definitions.
    expect(container.querySelector('pre.rv-markdown-source-fallback')?.textContent).toContain('extra');
    expect(container.textContent).toContain('[only-tbl]: https://from-fallback-table.example');
    expect(container.textContent).toContain('[^only-tbl-fn]: footnote from fallback table');

    // (3) Link definitions referenced only inside an unused footnote stay visible as source text.
    const rawBlocksText = Array.from(container.querySelectorAll('.rv-markdown-raw-html'))
      .map((el) => el.textContent ?? '')
      .join('\n');
    expect(rawBlocksText).toContain('[only-in-unused]: https://hidden-if-wrong.example');
    expect(rawBlocksText).toContain('[top-only-in-unused]: https://top-only-unused.example');

    // (4) Used footnote nested inside an unused footnote has no dead superscript link.
    const footnoteSection = container.querySelector('section[data-footnotes]') as HTMLElement;
    expect(footnoteSection).not.toBeNull();
    const footnoteRefs = Array.from(container.querySelectorAll('a[data-footnote-ref]'));
    expect(footnoteRefs.length).toBeGreaterThanOrEqual(4);
    for (const ref of footnoteRefs) {
      const href = ref.getAttribute('href') ?? '';
      const hashIndex = href.indexOf('#');
      const targetId = hashIndex >= 0 ? href.slice(hashIndex + 1) : '';
      expect(targetId).toBeTruthy();
      expect(container.querySelector(`[id="${targetId}"]`)).not.toBeNull();
    }
    expect(footnoteSection.textContent).toContain('nested footnote target');

    // Used footnote chain renders as footnotes, not raw fallback blocks.
    expect(footnoteSection.textContent).toContain('chain step A');
    expect(footnoteSection.textContent).toContain('chain step B');
    expect(footnoteSection.textContent).toContain('chain step C');
    expect(rawBlocksText).not.toContain('[^chain-a]:');
    expect(rawBlocksText).not.toContain('[^chain-b]:');
    expect(rawBlocksText).not.toContain('[^chain-c]:');
  });

  it('strips a single leading BOM so table fallback slices and ordered-list markers stay aligned', () => {
    const tableWithBom = '\uFEFF| A | B |\n| --- | --- |\n| 1 | 2 | extra |';
    const first = render(<CommentMarkdown content={tableWithBom} />);
    expect(first.container.querySelector('pre.rv-markdown-source-fallback')?.textContent).toBe(
      '| A | B |\n| --- | --- |\n| 1 | 2 | extra |',
    );
    first.unmount();

    const listWithBom = '\uFEFF1. first\n4. fourth\n9. ninth';
    const second = render(<CommentMarkdown content={listWithBom} />);
    const values = Array.from(
      second.container.querySelectorAll('.rv-comment-markdown > ol > li'),
    ).map((li) => li.getAttribute('value'));
    expect(values).toEqual(['1', '4', '9']);
  });

  it('does not remount code or table wrappers when CID props change on plan refresh', () => {
    const content = '```ts\nconst x = 1;\n```\n\n| A | B |\n| --- | --- |\n| 1 | 2 |';
    const handler1 = vi.fn();
    const handler2 = vi.fn();
    const known1 = new Set([TASK_URL]);
    const known2 = new Set([TASK_URL, PNG_ATT_URL]);
    const { container, rerender } = render(
      <PlanMarkdown content={content} onSelectCidUrl={handler1} knownCidUrls={known1} />,
    );
    const preBefore = container.querySelector('pre');
    const wrapBefore = container.querySelector('.rv-plan-table-wrap');
    expect(preBefore).not.toBeNull();
    expect(wrapBefore).not.toBeNull();

    rerender(<PlanMarkdown content={content} onSelectCidUrl={handler2} knownCidUrls={known2} />);
    expect(container.querySelector('pre')).toBe(preBefore);
    expect(container.querySelector('.rv-plan-table-wrap')).toBe(wrapBefore);
    expect(preBefore).not.toHaveAttribute('node');
    expect(container.querySelector('table')).not.toHaveAttribute('node');
  });

  it('does not leak react-markdown node prop onto headings or links', () => {
    const md = [
      '# H1',
      '## H2',
      '### H3',
      '#### H4',
      '##### H5',
      '###### H6',
      '',
      '[ext](https://example.com) and [frag](#details) and note[^n]',
      '',
      '[^n]: footnote',
    ].join('\n');
    for (const rendered of [render(<CommentMarkdown content={md} />), render(<PlanMarkdown content={md} />)]) {
      const elements = rendered.container.querySelectorAll('h1, h2, h3, h4, h5, h6, a');
      expect(elements.length).toBeGreaterThan(0);
      for (const el of Array.from(elements)) {
        expect(el).not.toHaveAttribute('node');
      }
      rendered.unmount();
    }
  });

  it('widens only ordered lists whose largest number has 3+ digits and drops react-markdown node prop', () => {
    const shortList = '1. First\n2. Second\n99. Ninety-ninth';
    const shortPlan = '1. One\n2. Two\n3. Three';
    const startCrossesHundred = '99. Ninety-nine\n100. Hundred';
    const wideExplicit = '9. Nine\n100. Hundred\n1234. Thousand\n12345. TenK\n999999999. NineDigits';
    const nestedWide = '1. Outer\n\n   100. Inner hundred\n   101. Inner next';

    // Short lists (< 100) keep default styling in both modes.
    const cShort = render(<CommentMarkdown content={shortList} />);
    const cShortOl = cShort.container.querySelector('ol')!;
    expect(cShortOl).not.toHaveClass('rv-ol-wide');
    expect(cShortOl).not.toHaveAttribute('node');
    expect(cShortOl.style.getPropertyValue('--rv-ol-digits')).toBe('');
    cShort.unmount();

    const pShort = render(<PlanMarkdown content={shortPlan} />);
    const pShortOl = pShort.container.querySelector('ol')!;
    expect(pShortOl).not.toHaveClass('rv-ol-wide');
    expect(pShortOl).not.toHaveAttribute('node');
    expect(pShortOl.style.getPropertyValue('--rv-ol-digits')).toBe('');
    pShort.unmount();

    // Plan mode widens lists when start + item count reaches 3+ digits.
    const pCross = render(<PlanMarkdown content={startCrossesHundred} />);
    const pCrossOl = pCross.container.querySelector('ol')!;
    expect(pCrossOl).toHaveClass('rv-ol-wide');
    expect(pCrossOl.style.getPropertyValue('--rv-ol-digits')).toBe('3');
    pCross.unmount();

    // Comment mode widens lists from explicit values up to 9 digits.
    const cWide = render(<CommentMarkdown content={wideExplicit} />);
    const cWideOl = cWide.container.querySelector('ol')!;
    expect(cWideOl).toHaveClass('rv-ol-wide');
    expect(cWideOl.style.getPropertyValue('--rv-ol-digits')).toBe('9');
    expect(cWideOl).not.toHaveAttribute('node');
    cWide.unmount();

    // Nested wide list widens only the inner <ol>; outer stays default.
    const cNested = render(<CommentMarkdown content={nestedWide} />);
    const ols = cNested.container.querySelectorAll('ol');
    expect(ols).toHaveLength(2);
    expect(ols[0]).not.toHaveClass('rv-ol-wide');
    expect(ols[1]).toHaveClass('rv-ol-wide');
    expect(ols[1].style.getPropertyValue('--rv-ol-digits')).toBe('3');
    cNested.unmount();
  });

  it('keeps exact links and footnotes on a 16 KiB comment with chained footnotes and nested definitions', () => {
    const lines: string[] = ['Start[^f0] and [l0][d0].', ''];
    let bytes = lines.join('\n').length;
    let i = 0;
    while (bytes < 15_500) {
      const chunk = [
        `[^f${i}]: item ${i} [^f${i + 1}] [l${i}][d${i}]`,
        '',
        `    [d${i}]: https://example.com/${i}`,
        '',
      ].join('\n');
      lines.push(chunk);
      bytes += chunk.length + 1;
      i += 1;
    }
    const content = lines.join('\n');
    expect(content.length).toBeGreaterThanOrEqual(15_500);
    const { container } = render(<CommentMarkdown content={content} />);
    expect(container.querySelector('section[data-footnotes]')).not.toBeNull();
    expect(container.querySelectorAll('a[data-footnote-ref]')).toHaveLength(i);
    expect(container.querySelectorAll('section[data-footnotes] li')).toHaveLength(i);
    expect(container.querySelectorAll('a[href^="https://example.com/"]')).toHaveLength(i + 1);
  });

  it('keeps exact links and footnotes on a 16 KiB comment with nested footnotes inside unused wrappers', () => {
    const refs: string[] = [];
    const defs: string[] = [];
    let bytes = 0;
    let i = 0;
    while (bytes < 15_500) {
      const ref = `[^u${i}]`;
      const def = [
        `[^w${i}]: wrapper ${i}`,
        '',
        `    [d${i}]: https://example.com/${i}`,
        '',
        `    [^u${i}]: nested ${i} [l${i}][d${i}]`,
        '',
      ].join('\n');
      refs.push(ref);
      defs.push(def);
      bytes += ref.length + def.length + 2;
      i += 1;
    }
    const content = `${refs.join(' ')}\n\n${defs.join('\n')}`;
    expect(content.length).toBeGreaterThanOrEqual(15_500);
    const { container } = render(<CommentMarkdown content={content} />);
    expect(container.querySelectorAll('a[data-footnote-ref]')).toHaveLength(i);
    expect(container.querySelectorAll('section[data-footnotes] li')).toHaveLength(i);
    expect(
      container.querySelectorAll('section[data-footnotes] a[href^="https://example.com/"]'),
    ).toHaveLength(i);
  });

  it('does not charge surplus-cell fallback tables against the comment padding budget', () => {
    const header = `|${Array.from({ length: 50 }, () => 'h').join('|')}|`;
    const sep = `|${Array.from({ length: 50 }, () => '-').join('|')}|`;
    const surplusRow = `|${Array.from({ length: 51 }, () => 's').join('|')}|`;
    const shortRows = Array.from({ length: 60 }, () => '|x|').join('\n');
    const surplusTable = `${header}\n${sep}\n${surplusRow}\n${shortRows}`;
    const smallRaggedTable = ['| A | B | C |', '| --- | --- | --- |', '| only-one |'].join('\n');

    const { container } = render(
      <CommentMarkdown content={`${surplusTable}\n\n${smallRaggedTable}`} />,
    );
    expect(container.querySelectorAll('pre.rv-markdown-source-fallback')).toHaveLength(1);
    expect(container.querySelectorAll('table')).toHaveLength(1);
    expect(container.querySelector('table')?.textContent).toContain('only-one');
  });

  it('re-measures keyboard-scrollable tab stops when content changes without box resize', async () => {
    const setScrollMetrics = (el: HTMLElement, clientWidth: number, scrollWidth: number) => {
      Object.defineProperty(el, 'clientWidth', { configurable: true, get: () => clientWidth });
      Object.defineProperty(el, 'scrollWidth', { configurable: true, get: () => scrollWidth });
    };

    const { container, rerender } = render(
      <CommentMarkdown content={'```ts\nshort\n```\n\n| A |\n| --- |\n| 1 |'} />,
    );
    const pre = container.querySelector('pre') as HTMLElement;
    const tableWrap = container.querySelector('.rv-plan-table-wrap') as HTMLElement;

    setScrollMetrics(pre, 200, 120);
    setScrollMetrics(tableWrap, 200, 120);
    expect(pre).not.toHaveAttribute('tabindex');
    expect(tableWrap).not.toHaveAttribute('tabindex');

    // Content grows wider without changing clientWidth.
    setScrollMetrics(pre, 200, 600);
    setScrollMetrics(tableWrap, 200, 600);
    await act(async () => {
      rerender(
        <CommentMarkdown
          content={`\`\`\`ts\n${'x'.repeat(200)}\n\`\`\`\n\n| A |\n| --- |\n| ${'y'.repeat(200)} |`}
        />,
      );
      await Promise.resolve();
    });
    expect(container.querySelector('pre')).toBe(pre);
    expect(container.querySelector('.rv-plan-table-wrap')).toBe(tableWrap);
    expect(pre).toHaveAttribute('tabindex', '0');
    expect(pre).toHaveAttribute('role', 'region');
    expect(pre).toHaveAttribute('aria-label', 'Code block');
    expect(tableWrap).toHaveAttribute('tabindex', '0');
    expect(tableWrap).toHaveAttribute('role', 'region');
    expect(tableWrap).toHaveAttribute('aria-label', 'Table');

    // Content shrinks back while clientWidth stays 200.
    setScrollMetrics(pre, 200, 120);
    setScrollMetrics(tableWrap, 200, 120);
    await act(async () => {
      rerender(<CommentMarkdown content={'```ts\nshort\n```\n\n| A |\n| --- |\n| 1 |'} />);
      await Promise.resolve();
    });
    expect(container.querySelector('pre')).toBe(pre);
    expect(container.querySelector('.rv-plan-table-wrap')).toBe(tableWrap);
    expect(pre).not.toHaveAttribute('tabindex');
    expect(pre).not.toHaveAttribute('role');
    expect(tableWrap).not.toHaveAttribute('tabindex');
    expect(tableWrap).not.toHaveAttribute('role');
  });

  it('keeps surplus table cells, unused/duplicate definitions, fence meta, and custom list numbers in comments only', () => {
    const content = [
      '| A | B |',
      '| --- | --- |',
      '| 1 | 2 | extra-cell |',
      '',
      'Used [link][ok] here.',
      '',
      '[ok]: https://example.com/ok',
      '[ok]: https://example.com/duplicate',
      '[INFO]: connected',
      '',
      'Has footnote[^used].',
      '',
      '[^used]: used note',
      '[^used]: duplicate note',
      '[^unused]: keep this note',
      '[^chain]: points to [^only-by-chain]',
      '[^only-by-chain]: transitive unused',
      '',
      '```ts src/auth.ts title="login"',
      'export const ok = true;',
      '```',
      '',
      '1. first',
      '4. fourth',
      '9. ninth',
    ].join('\n');

    const comment = render(<CommentMarkdown content={content} />);
    expect(comment.container.querySelector('table')).toBeNull();
    expect(comment.container.querySelector('pre.rv-markdown-source-fallback')?.textContent).toContain(
      'extra-cell',
    );
    expect(screen.getByRole('link', { name: 'link' })).toHaveAttribute(
      'href',
      'https://example.com/ok',
    );
    expect(comment.container.textContent).toContain('[ok]: https://example.com/duplicate');
    expect(comment.container.textContent).toContain('[INFO]: connected');
    expect(comment.container.textContent).toContain('used note');
    expect(comment.container.textContent).toContain('[^used]: duplicate note');
    expect(comment.container.textContent).toContain('[^unused]: keep this note');
    expect(comment.container.textContent).toContain('[^chain]: points to [^only-by-chain]');
    expect(comment.container.textContent).toContain('[^only-by-chain]: transitive unused');
    expect(comment.container.querySelector('.rv-markdown-code-meta')).toHaveTextContent(
      'ts src/auth.ts title="login"',
    );
    const listValues = Array.from(
      comment.container.querySelectorAll('.rv-comment-markdown > ol > li'),
    ).map((li) => li.getAttribute('value'));
    expect(listValues).toEqual(['1', '4', '9']);
    comment.unmount();

    // PlanMarkdown keeps standard GFM behavior.
    const plan = render(<PlanMarkdown content={content} />);
    expect(plan.container.querySelector('table')).not.toBeNull();
    expect(plan.container.textContent).not.toContain('extra-cell');
    expect(plan.container.textContent).not.toContain('[INFO]: connected');
    expect(plan.container.textContent).not.toContain('keep this note');
    expect(plan.container.querySelector('.rv-markdown-code-meta')).toBeNull();
  });

  it('hides the GFM Footnotes heading with rv-sr-only and shifts comment headings below h2', () => {
    const content = [
      '# H1',
      '## H2',
      '### H3',
      '#### H4',
      '##### H5',
      '###### H6',
      '',
      'Ref[^1]',
      '',
      '[^1]: Note text',
    ].join('\n');

    const comment = render(<CommentMarkdown content={content} />);
    expect(comment.container.querySelector('h1, h2')).toBeNull();
    expect(screen.getByRole('heading', { level: 3, name: 'H1' })).toHaveClass('rv-comment-h1');
    expect(screen.getByRole('heading', { level: 4, name: 'H2' })).toHaveClass('rv-comment-h2');
    expect(screen.getByRole('heading', { level: 5, name: 'H3' })).toHaveClass('rv-comment-h3');
    expect(screen.getByRole('heading', { level: 6, name: 'H4' })).toHaveClass('rv-comment-h4');
    expect(screen.getByRole('heading', { level: 6, name: 'H5' })).toHaveClass('rv-comment-h4');
    expect(screen.getByRole('heading', { level: 6, name: 'H6' })).toHaveClass('rv-comment-h4');
    const commentFnHeading = comment.container.querySelector('h4[id$="footnote-label"]');
    expect(commentFnHeading).toHaveClass('rv-sr-only');
    expect(commentFnHeading).not.toHaveClass('sr-only');
    comment.unmount();

    const plan = render(<PlanMarkdown content={content} />);
    expect(screen.getByRole('heading', { level: 1, name: 'H1' })).toBeInTheDocument();
    const planFnHeading = plan.container.querySelector('h2[id$="footnote-label"]');
    expect(planFnHeading).toHaveClass('rv-sr-only');
    expect(planFnHeading).not.toHaveClass('sr-only');
  });

  it('preserves raw HTML inside blockquotes, lists, and footnotes without mounting elements', () => {
    const content = [
      '> <Box>',
      '>   in quote',
      '> </Box>',
      '',
      '- <Row>',
      '    in list',
      '  </Row>',
      '',
      'See footnote[^fn].',
      '',
      '[^fn]: <Note>',
      '      in footnote',
      '    </Note>',
    ].join('\n');

    const { container } = render(<CommentMarkdown content={content} />);
    expect(container.querySelector('box, row, note')).toBeNull();
    expect(container.querySelector('blockquote .rv-markdown-raw-html')?.textContent).toContain(
      '<Box>\n  in quote\n</Box>',
    );
    expect(container.querySelector('li .rv-markdown-raw-html')?.textContent).toContain(
      '<Row>\n  in list\n</Row>',
    );
    expect(container.querySelector('section[data-footnotes] .rv-markdown-raw-html')?.textContent).toContain(
      '<Note>',
    );
  });

  it('memoizes CommentMarkdown so unrelated parent state updates do not reparse Markdown', async () => {
    const transformSpy = vi.spyOn(planUtils, 'markdownUrlTransform');
    function Wrapper() {
      const [draft, setDraft] = useState('');
      return (
        <div>
          <input aria-label="Draft" value={draft} onChange={(e) => setDraft(e.target.value)} />
          <CommentMarkdown content="See [docs](https://example.com)" />
        </div>
      );
    }

    try {
      render(<Wrapper />);
      expect(transformSpy).toHaveBeenCalledTimes(1);
      await userEvent.type(screen.getByLabelText('Draft'), 'abc');
      expect(transformSpy).toHaveBeenCalledTimes(1);
    } finally {
      transformSpy.mockRestore();
    }
  });

  it('requires knownCidUrls whenever onSelectCidUrl is passed', () => {
    const handler = vi.fn();
    // @ts-expect-error onSelectCidUrl requires knownCidUrls
    const invalidProps: CidLinkProps = { onSelectCidUrl: handler };
    expect(invalidProps.onSelectCidUrl).toBe(handler);
  });

  it('fails closed at runtime when onSelectCidUrl is passed without knownCidUrls', () => {
    const handler = vi.fn();
    const content = `See [Task](${TASK_URL}) and ![Shot](${PNG_ATT_URL})`;
    const runtimeProps = { content, onSelectCidUrl: handler } as unknown as Parameters<
      typeof PlanMarkdown
    >[0];

    const { container } = render(<PlanMarkdown {...runtimeProps} />);
    const linkRef = screen.getByText('Task');
    expect(linkRef.tagName).toBe('SPAN');
    expect(linkRef).toHaveClass('rv-plan-cid-ref');
    expect(linkRef).toHaveAttribute('title', TASK_URL);

    const imageRef = screen.getByText('[Image: Shot]');
    expect(imageRef.tagName).toBe('SPAN');
    expect(imageRef).toHaveClass('rv-plan-image-fallback');
    expect(imageRef).toHaveAttribute('title', PNG_ATT_URL);

    expect(container.querySelector(`a[href="${TASK_URL}"]`)).toBeNull();
    expect(container.querySelector(`a[href="${PNG_ATT_URL}"]`)).toBeNull();
    expect(handler).not.toHaveBeenCalled();
  });

  it('excludes footnote references inside GFM-discarded table cells from the plan padding budget', () => {
    const bigHeader = `|${Array.from({ length: 21 }, () => 'h').join('|')}|`;
    const bigSep = `|${Array.from({ length: 21 }, () => '-').join('|')}|`;
    const bigRows = Array.from({ length: 100 }, () => '|x|').join('\n');
    const exactBudgetTable = `${bigHeader}\n${bigSep}\n${bigRows}`; // 2,000 padded cells

    const doc = [
      '| Col1 | Col2 |',
      '| --- | --- |',
      '| keep | ok | discarded[^big] |',
      '',
      'Visible[^small].',
      '',
      '[^big]:',
      ...exactBudgetTable.split('\n').map((l) => `    ${l}`),
      '',
      '[^small]:',
      '    | A | B | C |',
      '    | --- | --- | --- |',
      '    | small-ragged |',
    ].join('\n');

    const { container } = render(<PlanMarkdown content={doc} />);
    expect(container.querySelectorAll('pre.rv-markdown-source-fallback')).toHaveLength(0);
    const tables = container.querySelectorAll('table');
    expect(tables).toHaveLength(2);
    expect(tables[1].textContent).toContain('small-ragged');

    // When the same footnote is referenced from a rendered cell, it consumes the budget (the
    // 2,000-cell table in [^big] renders, pushing [^small]'s table to a source fallback).
    const renderedRefDoc = doc.replace('| keep | ok | discarded[^big] |', '| keep[^big] | ok |');
    const second = render(<PlanMarkdown content={renderedRefDoc} />);
    expect(second.container.querySelectorAll('pre.rv-markdown-source-fallback')).toHaveLength(1);
    expect(second.container.querySelectorAll('table')).toHaveLength(2);

    // Comment mode still renders surplus-cell tables as source fallback.
    const comment = render(<CommentMarkdown content={doc} />);
    expect(comment.container.querySelectorAll('pre.rv-markdown-source-fallback').length).toBeGreaterThanOrEqual(1);
  });

  it('falls back to readable raw source on deeply nested or hostile Markdown and recovers on change', () => {
    const deepBq = `${'> '.repeat(4000)}x`;
    // Over the depth limit but cheap to parse; the e2e spec covers 2000+ levels in a real browser.
    const deepBq300 = `${'> '.repeat(300)}x`;
    const deepBqMultiline = `${'> '.repeat(120)}first\nsecond line`;
    const deepMixed = `${'> - '.repeat(200)}x`;
    const deepUl = Array.from({ length: 125 }, (_, i) => `${'  '.repeat(i)}- x`).join('\n');
    const deepEm = `${'*'.repeat(8000)}x${'*'.repeat(8000)}`;
    const deepStrong = `${'**'.repeat(4000)}x${'**'.repeat(4000)}`;
    const deepEmUnder = `${'_'.repeat(8000)}x${'_'.repeat(8000)}`;
    const deepNestedEm = `${'*'.repeat(250)}x${'*'.repeat(250)}`;

    // Cases that fooled the previous line-based source scanner (unclosed/closed fences inside
    // blockquotes or lists, and indented code lines containing ```).
    const fenceMisses: Array<[string, string]> = [
      ['bq fence unclosed 300', `> \`\`\`\n> code\n\n${deepBq300}`],
      ['bq fence closed 300', `> \`\`\`\n> code\n> \`\`\`\n\n${deepBq300}`],
      ['indented code fence 300', `p\n\n    \`\`\`\n\n${deepBq300}`],
      ['list fence unclosed 300', `- \`\`\`\n\nq\n\n${deepBq300}`],
    ];

    for (const [label, body] of [
      ['bq 4000', deepBq],
      ['bq 300', deepBq300],
      ['bq 120 multiline', deepBqMultiline],
      ['mixed bq+ul 200', deepMixed],
      ['ul 125', deepUl],
      ['em* 8000', deepEm],
      ['strong** 4000', deepStrong],
      ['em_ 8000', deepEmUnder],
      ['nested em 250', deepNestedEm],
      ...fenceMisses,
    ] as const) {
      for (const Comp of [CommentMarkdown, PlanMarkdown]) {
        const { container, unmount } = render(<Comp content={body} />);
        const fallback = container.querySelector('.rv-markdown-plain-fallback');
        expect(fallback, `${Comp.name} ${label}`).not.toBeNull();
        expect(fallback?.textContent, `${Comp.name} ${label}`).toBe(body);
        unmount();
      }
    }

    // Recovery after editing a deep body back to ordinary Markdown.
    const { container, rerender } = render(<CommentMarkdown content={deepBq300} />);
    expect(container.querySelector('.rv-markdown-plain-fallback')).not.toBeNull();
    rerender(<CommentMarkdown content="**Recovered** text" />);
    expect(container.querySelector('.rv-markdown-plain-fallback')).toBeNull();
    expect(container.querySelector('strong')?.textContent).toBe('Recovered');

    // Plan recovery as well.
    const plan = render(<PlanMarkdown content={deepBq300} />);
    expect(plan.container.querySelector('.rv-markdown-plain-fallback')).not.toBeNull();
    plan.rerender(<PlanMarkdown content="**Plan recovered**" />);
    expect(plan.container.querySelector('.rv-markdown-plain-fallback')).toBeNull();
    expect(plan.container.querySelector('strong')?.textContent).toBe('Plan recovered');

    // Benign content must still render formatted in both modes (no scanner false alarms).
    const tildeList = Array.from({ length: 120 }, (_, i) => `- step ${i + 1} takes ~${i + 1} ms`).join(
      '\n',
    );
    const globTable = [
      '| Pattern | Example |',
      '| --- | --- |',
      ...Array.from({ length: 120 }, (_, i) => `| src/**/${i} | **/*.ts |`),
    ].join('\n');
    const nestedBq20 = `${'> '.repeat(20)}nested quote`;
    const nestedList20 = Array.from({ length: 20 }, (_, i) => `${'  '.repeat(i)}- level ${i + 1}`).join(
      '\n',
    );

    for (const Comp of [CommentMarkdown, PlanMarkdown]) {
      const listRender = render(<Comp content={tildeList} />);
      expect(listRender.container.querySelector('.rv-markdown-plain-fallback')).toBeNull();
      expect(listRender.container.querySelectorAll('li')).toHaveLength(120);
      listRender.unmount();

      const tableRender = render(<Comp content={globTable} />);
      expect(tableRender.container.querySelector('.rv-markdown-plain-fallback')).toBeNull();
      expect(tableRender.container.querySelectorAll('tbody tr')).toHaveLength(120);
      tableRender.unmount();

      const bqRender = render(<Comp content={nestedBq20} />);
      expect(bqRender.container.querySelector('.rv-markdown-plain-fallback')).toBeNull();
      expect(bqRender.container.querySelectorAll('blockquote')).toHaveLength(20);
      bqRender.unmount();

      const ulRender = render(<Comp content={nestedList20} />);
      expect(ulRender.container.querySelector('.rv-markdown-plain-fallback')).toBeNull();
      expect(ulRender.container.querySelectorAll('li')).toHaveLength(20);
      ulRender.unmount();
    }

    // Fenced deep code and long pure separator rules must render normally.
    const fenced = ['```md', deepBq300, '```'].join('\n');
    const fencedRender = render(<CommentMarkdown content={fenced} />);
    expect(fencedRender.container.querySelector('.rv-markdown-plain-fallback')).toBeNull();
    expect(fencedRender.container.querySelector('pre code')?.textContent).toContain('x');

    for (const hr of ['*'.repeat(200), '*'.repeat(600), '_'.repeat(600), '-'.repeat(200)]) {
      const hrRender = render(<CommentMarkdown content={hr} />);
      expect(hrRender.container.querySelector('.rv-markdown-plain-fallback')).toBeNull();
      expect(hrRender.container.querySelector('hr')).not.toBeNull();
      hrRender.unmount();
    }
  });

  it('falls back for long delimiter runs inside fences but ignores bare-CR pure rules', () => {
    const fenced = ['```md', `text ${'*'.repeat(501)}`, '```'].join('\n');
    const fencedRender = render(<CommentMarkdown content={fenced} />);
    expect(fencedRender.container.querySelector('.rv-markdown-plain-fallback')?.textContent).toBe(fenced);

    const bareCrRule = `before\r${'*'.repeat(501)}\rafter`;
    const ruleRender = render(<CommentMarkdown content={bareCrRule} />);
    expect(ruleRender.container.querySelector('.rv-markdown-plain-fallback')).toBeNull();
  });

  it('catches unexpected child render errors in MarkdownErrorBoundary and recovers when resetKey changes', () => {
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      const MaybeThrow = ({ fail }: { fail: boolean }) => {
        if (fail) throw new RangeError('boom');
        return <p>Healthy render</p>;
      };

      const { container, rerender } = render(
        <MarkdownErrorBoundary
          resetKey="bad-body"
          commentMode
          fallbackText={'line one\nline two'}
          className="rv-comment-markdown"
        >
          <MaybeThrow fail />
        </MarkdownErrorBoundary>,
      );

      const fallback = container.querySelector('.rv-markdown-plain-fallback');
      expect(fallback).not.toBeNull();
      expect(fallback?.textContent).toBe('line one\nline two');

      // Same resetKey stays on fallback.
      rerender(
        <MarkdownErrorBoundary
          resetKey="bad-body"
          commentMode
          fallbackText={'line one\nline two'}
          className="rv-comment-markdown"
        >
          <MaybeThrow fail={false} />
        </MarkdownErrorBoundary>,
      );
      expect(container.querySelector('.rv-markdown-plain-fallback')).not.toBeNull();

      // Changing only commentMode clears the error too.
      rerender(
        <MarkdownErrorBoundary
          resetKey="bad-body"
          commentMode={false}
          fallbackText={'line one\nline two'}
          className="rv-comment-markdown"
        >
          <MaybeThrow fail={false} />
        </MarkdownErrorBoundary>,
      );
      expect(container.querySelector('.rv-markdown-plain-fallback')).toBeNull();
      expect(container.querySelector('p')?.textContent).toBe('Healthy render');

      // Fail again in the original mode, so the next step starts from the fallback.
      rerender(
        <MarkdownErrorBoundary
          resetKey="bad-body"
          commentMode
          fallbackText={'line one\nline two'}
          className="rv-comment-markdown"
        >
          <MaybeThrow fail />
        </MarkdownErrorBoundary>,
      );
      expect(container.querySelector('.rv-markdown-plain-fallback')).not.toBeNull();

      // Changed resetKey clears the error and renders the recovered content.
      rerender(
        <MarkdownErrorBoundary
          resetKey="good-body"
          commentMode
          fallbackText="good-body"
          className="rv-comment-markdown"
        >
          <MaybeThrow fail={false} />
        </MarkdownErrorBoundary>,
      );
      expect(container.querySelector('.rv-markdown-plain-fallback')).toBeNull();
      expect(container.querySelector('p')?.textContent).toBe('Healthy render');
    } finally {
      errorSpy.mockRestore();
    }
  });
});

describe('CommentThread Markdown integration', () => {
  afterEach(() => {
    cleanup();
  });

  it('renders comment and reply bodies as Markdown and keeps cid links non-dead without a plan handler', () => {
    const comment = makeComment({
      body: [
        '**Comment** line one',
        'line two',
        `See [Task](${TASK_URL}) and ![shot](${PNG_ATT_URL})`,
      ].join('\n'),
      replies: [
        {
          id: 'r'.repeat(32),
          author: { kind: 'machine', principal: 'pantheon/iris' },
          body: ['*Reply* with `code`', `Ref [Task](${TASK_URL})`].join('\n'),
          created_at: '2026-12-31T10:05:00Z',
        },
      ],
    });

    const { container } = renderThread(comment);

    const commentBody = container.querySelector('.rv-comment-body') as HTMLElement;
    expect(commentBody.querySelector('strong')).toHaveTextContent('Comment');
    expect(commentBody.querySelectorAll('br')).toHaveLength(2);
    expect(within(commentBody).getByText('Task').tagName).toBe('SPAN');
    expect(within(commentBody).getByText('Task')).toHaveAttribute('title', TASK_URL);
    expect(within(commentBody).getByText('[Image: shot]').tagName).toBe('SPAN');
    expect(within(commentBody).getByText('[Image: shot]')).toHaveAttribute('title', PNG_ATT_URL);
    expect(commentBody.querySelector('img')).toBeNull();

    const replyBody = container.querySelector('.rv-reply-body') as HTMLElement;
    expect(replyBody.querySelector('em')).toHaveTextContent('Reply');
    expect(replyBody.querySelector('code')).toHaveTextContent('code');
    expect(replyBody.querySelectorAll('br')).toHaveLength(1);
    expect(within(replyBody).getByText('Task').tagName).toBe('SPAN');
    expect(within(replyBody).getByText('Task')).toHaveAttribute('title', TASK_URL);
    expect(container.querySelectorAll('a[href^="cid:"]')).toHaveLength(0);
  });

  it('opens cid links and eligible HTML attachments on plan pages in both comments and replies', async () => {
    const onSelectCidUrl = vi.fn();
    const htmlAttachmentUrls = new Map([[HTML_ATT_URL, HTML_HREF]]);
    const comment = makeComment({
      body: `Open [Task](${TASK_URL}) or [Mockup](${HTML_ATT_URL})`,
      replies: [
        {
          id: 'r'.repeat(32),
          author: { kind: 'machine', principal: 'pantheon/iris' },
          body: `Check ![Diagram](${PNG_ATT_URL})`,
          created_at: '2026-12-31T10:05:00Z',
        },
      ],
    });

    const { container } = renderThread(comment, {
      onSelectCidUrl,
      htmlAttachmentUrls,
      knownCidUrls: new Set([TASK_URL, PNG_ATT_URL]),
    });

    const taskLink = screen.getByRole('link', { name: 'Task' });
    expect(taskLink).toHaveAttribute('href', TASK_URL);
    await userEvent.click(taskLink);
    expect(onSelectCidUrl).toHaveBeenCalledWith(TASK_URL);

    const htmlLink = screen.getByRole('link', { name: 'Mockup' });
    expect(htmlLink).toHaveAttribute('href', HTML_HREF);
    expect(htmlLink).toHaveAttribute('target', '_blank');
    expect(htmlLink).toHaveAttribute('rel', 'noopener noreferrer');

    const diagramLink = screen.getByRole('link', { name: '[Image: Diagram]' });
    await userEvent.click(diagramLink);
    expect(onSelectCidUrl).toHaveBeenCalledWith(PNG_ATT_URL);
    expect(container.querySelector('img')).toBeNull();
  });

  it('renders cid links outside knownCidUrls as plain references even when onSelectCidUrl is provided', async () => {
    const otherPlanTaskUrl = 'cid:plan:pantheon%2Fdaedalus/other/other-plan/tasks/t9';
    const unknownAttUrl = 'cid:media:pantheon%2Fdaedalus/deadbeefdeadbeef';
    const onSelectCidUrl = vi.fn();
    const htmlAttachmentUrls = new Map([[HTML_ATT_URL, HTML_HREF]]);
    const knownCidUrls = new Set([TASK_URL]);
    const comment = makeComment({
      body: [
        `Known [Task](${TASK_URL})`,
        `Other [OtherTask](${otherPlanTaskUrl})`,
        `HTML [Mockup](${HTML_ATT_URL})`,
      ].join('\n'),
      replies: [
        {
          id: 'r'.repeat(32),
          author: { kind: 'machine', principal: 'pantheon/iris' },
          body: `Unknown ![Shot](${unknownAttUrl}) and [Missing](${unknownAttUrl})`,
          created_at: '2026-12-31T10:05:00Z',
        },
      ],
    });

    const { container } = renderThread(comment, {
      onSelectCidUrl,
      htmlAttachmentUrls,
      knownCidUrls,
    });

    const knownLink = screen.getByRole('link', { name: 'Task' });
    await userEvent.click(knownLink);
    expect(onSelectCidUrl).toHaveBeenCalledWith(TASK_URL);

    expect(screen.getByRole('link', { name: 'Mockup' })).toHaveAttribute('href', HTML_HREF);

    const otherTask = screen.getByText('OtherTask');
    expect(otherTask.tagName).toBe('SPAN');
    expect(otherTask).toHaveClass('rv-plan-cid-ref');
    expect(otherTask).toHaveAttribute('title', otherPlanTaskUrl);

    const unknownShot = screen.getByText('[Image: Shot]');
    expect(unknownShot.tagName).toBe('SPAN');
    expect(unknownShot).toHaveClass('rv-plan-image-fallback');
    expect(unknownShot).toHaveAttribute('title', unknownAttUrl);

    const unknownLink = screen.getByText('Missing');
    expect(unknownLink.tagName).toBe('SPAN');
    expect(unknownLink).toHaveClass('rv-plan-cid-ref');
    expect(unknownLink).toHaveAttribute('title', unknownAttUrl);
    expect(container.querySelector(`a[href="${otherPlanTaskUrl}"]`)).toBeNull();
    expect(container.querySelector(`a[href="${unknownAttUrl}"]`)).toBeNull();
  });

  it('keeps the edit textarea and edit-conflict latest comment text as raw source', () => {
    const latestRaw = '---\n**Latest** [link](https://example.com)\n- item';
    const draftRaw = '**Draft**\nline two';
    const comment = makeComment({
      body: latestRaw,
      content_version: 2,
    });

    const { container } = renderThread(comment, {
      editOpen: true,
      editDraft: draftRaw,
      editBaseline: { contentVersion: 1, body: '**Old**' },
      onReconcileEdit: vi.fn(),
    });

    const textarea = screen.getByLabelText('Edit comment');
    expect(textarea).toHaveValue(draftRaw);

    const conflictLatest = container.querySelector('.rv-edit-conflict-body') as HTMLElement;
    expect(conflictLatest.textContent).toBe(latestRaw);
    expect(conflictLatest.querySelector('strong')).toBeNull();
    expect(conflictLatest.querySelector('a')).toBeNull();
    expect(conflictLatest.querySelector('ul')).toBeNull();
    expect(conflictLatest.querySelector('hr')).toBeNull();
  });

  it('keeps CommentThread and sibling reply visible when a comment or reply body overflows nesting limits', () => {
    const crashingCommentBody = `${'> '.repeat(4000)}x`;
    const crashingReplyBody = `${'> '.repeat(4000)}reply-x\nsecond line`;
    const comment = makeComment({
      body: crashingCommentBody,
      replies: [
        {
          id: 'r1'.padEnd(32, '0'),
          author: { kind: 'machine', principal: 'pantheon/iris' },
          body: crashingReplyBody,
          created_at: '2026-12-31T10:05:00Z',
        },
        {
          id: 'r2'.padEnd(32, '0'),
          author: { kind: 'github', github_user_id: 7, login: 'alice' },
          body: '**Healthy** reply',
          created_at: '2026-12-31T10:06:00Z',
        },
      ],
    });

    const { container } = renderThread(comment);
    const commentFallback = container.querySelector('.rv-comment-body .rv-markdown-plain-fallback');
    expect(commentFallback).not.toBeNull();
    expect(commentFallback?.textContent).toBe(crashingCommentBody);

    const replies = container.querySelectorAll('.rv-reply-body');
    expect(replies).toHaveLength(2);
    expect(replies[0].querySelector('.rv-markdown-plain-fallback')?.textContent).toBe(
      crashingReplyBody,
    );
    expect(replies[1].querySelector('strong')?.textContent).toBe('Healthy');
  });
});
