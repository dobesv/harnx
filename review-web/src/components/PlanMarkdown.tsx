// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  Component,
  createContext,
  memo,
  useContext,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type ComponentPropsWithoutRef,
  type CSSProperties,
  type ReactNode,
} from 'react';
import ReactMarkdown, { type Components, type ExtraProps } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { markdownUrlTransform, shortCidLabel, stripFrontMatter } from '../lib/planUtils.ts';

// Used by MarkdownImage to avoid nested <a> tags for linked images (`[![alt](img)](href)`).
const InsideLinkContext = createContext(false);

// GFM pads every short row in a table to the header column count inside mdast-util-to-hast. Real
// cells are already bounded by source length, so cap only padded (missing) cells across the whole
// document. Once padding exceeds this budget, that table and later tables needing padding render
// as escaped source text before remark-rehype runs.
const MAX_PADDED_TABLE_CELLS = 2_000;

// Guard against pathological Markdown before recursive transforms, remark-rehype, or Blink see it:
// deep blockquotes (`> ` x 2000) and mixed `> - ` x 800 crash Blink's renderer without throwing JS
// errors, `> ` x 3000+ overflows the JS call stack, and very long delimiter runs (`*` x 8000) stall
// micromark for seconds before throwing RangeError. Measure real mdast depth iteratively right
// after remarkGfm (no source-scanner mismatch) and pre-check only very long delimiter runs.
const MAX_MDAST_DEPTH = 100;
const LONG_DELIMITER_RUN_RE = /\*{501,}|_{501,}|~{501,}/;
const PURE_RULE_LINE_RE = /^[ \t]*(?:\*+|_+|~+)[ \t]*$/;

interface HastElementNode {
  type: 'element';
  tagName: string;
  properties: Record<string, unknown>;
  children: HastNode[];
}

interface HastTextNode {
  type: 'text';
  value: string;
}

type HastNode = HastElementNode | HastTextNode;

interface MdastPosition {
  start: { offset?: number };
  end: { offset?: number };
}

interface MdastNode {
  type: string;
  value?: string;
  lang?: string | null;
  meta?: string | null;
  identifier?: string;
  ordered?: boolean | null;
  start?: number | null;
  align?: Array<string | null> | null;
  position?: MdastPosition;
  children?: MdastNode[];
  data?: {
    hName?: string;
    hProperties?: Record<string, unknown>;
    hChildren?: HastNode[];
  };
}

interface VFileLike {
  value?: string | Uint8Array;
  data?: Record<string, unknown>;
}

const LINE_BREAK_RE = /\r?\n|\r/;
const LINE_BREAK_SPLIT_RE = /\r?\n|\r/g;
const ORDERED_MARKER_RE = /^(\d+)[.)]/;
const BLOCK_CONTAINER_TYPES = new Set(['root', 'blockquote', 'listItem', 'footnoteDefinition']);
const CID_URL_RE = /^cid:(?:plan|media):/;

function sourceString(file?: VFileLike): string {
  if (!file?.value) return '';
  return typeof file.value === 'string' ? file.value : '';
}

function sliceNodeSource(source: string, node: MdastNode): string | null {
  const start = node.position?.start.offset;
  const end = node.position?.end.offset;
  if (typeof start !== 'number' || typeof end !== 'number' || start < 0 || end < start) {
    return null;
  }
  return source.slice(start, end);
}

// Use data.hChildren (raw hast text) instead of mdast children so mdast-util-to-hast does not
// run trimLines on the value and strip leading indentation after newlines.
function makeRawTextNode(value: string, className: string, block: boolean): MdastNode {
  return {
    type: block ? 'commentRawHtmlBlock' : 'commentRawHtmlInline',
    data: {
      hName: block ? 'div' : 'span',
      hProperties: { className: [className] },
      hChildren: [{ type: 'text', value }],
    },
  };
}

function makeSourcePreNode(value: string): MdastNode {
  return {
    type: 'commentSourcePre',
    data: {
      hName: 'pre',
      hProperties: { className: ['rv-markdown-source-fallback'] },
      hChildren: [
        {
          type: 'element',
          tagName: 'code',
          properties: {},
          children: [{ type: 'text', value }],
        },
      ],
    },
  };
}

interface TablePadBudget {
  used: number;
  exceeded: boolean;
}

function createTablePadBudget(): TablePadBudget {
  return { used: 0, exceeded: false };
}

function getTableSourceFallback(
  table: MdastNode,
  source: string,
  preserveSurplusCells: boolean,
  budget: TablePadBudget,
): string | null {
  const rows = table.children ?? [];
  if (rows.length === 0) return null;
  const headerCols = table.align?.length ?? rows[0].children?.length ?? 0;
  let paddedCells = 0;
  for (const row of rows) {
    const cols = row.children?.length ?? 0;
    if (preserveSurplusCells && cols > headerCols) {
      return sliceNodeSource(source, table);
    }
    if (cols < headerCols) {
      paddedCells += headerCols - cols;
    }
  }
  if (paddedCells === 0) {
    return null;
  }
  if (budget.exceeded || budget.used + paddedCells > MAX_PADDED_TABLE_CELLS) {
    const raw = sliceNodeSource(source, table);
    if (raw === null) return null;
    budget.exceeded = true;
    return raw;
  }
  budget.used += paddedCells;
  return null;
}

interface FirstBindings {
  linkDefs: Map<string, MdastNode>;
  footnoteDefs: Map<string, MdastNode>;
}

// Collect the first definition for each identifier in document pre-order across the whole AST
// (including inside other definitions), matching mdast-util-to-hast's binding rules.
function collectFirstBindings(tree: MdastNode): FirstBindings {
  const linkDefs = new Map<string, MdastNode>();
  const footnoteDefs = new Map<string, MdastNode>();

  const walk = (node: MdastNode): void => {
    if (node.type === 'definition') {
      if (node.identifier && !linkDefs.has(node.identifier)) {
        linkDefs.set(node.identifier, node);
      }
      return;
    }
    if (node.type === 'footnoteDefinition') {
      if (node.identifier && !footnoteDefs.has(node.identifier)) {
        footnoteDefs.set(node.identifier, node);
      }
    }
    if (node.children) {
      for (const child of node.children) walk(child);
    }
  };
  walk(tree);
  return { linkDefs, footnoteDefs };
}

interface ReachabilityResult {
  usedLinkIds: Set<string>;
  usedFootnoteIds: Set<string>;
}

// Walk only flow content that actually renders: start at root, skip definition bodies until a
// reachable footnoteReference activates their first binding, and swap tables that exceed the
// document-wide padding budget (or contain surplus cells in comment mode) for source <pre><code>
// before scanning references inside them.
function resolveReachableAndCapTables(
  tree: MdastNode,
  source: string,
  preserveSurplusCells: boolean,
  bindings: FirstBindings,
): ReachabilityResult {
  const budget = createTablePadBudget();
  const usedLinkIds = new Set<string>();
  const usedFootnoteIds = new Set<string>();
  const queue: MdastNode[] = [tree];
  let head = 0;

  const visitNodeList = (children: MdastNode[], maxCount?: number): void => {
    const limit = maxCount === undefined ? children.length : Math.min(children.length, maxCount);
    for (let i = 0; i < limit; i += 1) {
      const child = children[i];
      if (child.type === 'definition' || child.type === 'footnoteDefinition') {
        continue;
      }
      if (child.type === 'table') {
        const raw = getTableSourceFallback(child, source, preserveSurplusCells, budget);
        if (raw !== null) {
          children[i] = makeSourcePreNode(raw);
          continue;
        }
        if (!preserveSurplusCells && child.align && child.children) {
          // GFM's mdast-util-to-hast drops cells at index >= align.length; skip them so
          // footnote references inside discarded cells cannot consume the padding budget.
          const colLimit = child.align.length;
          for (const row of child.children) {
            if (row.children) {
              visitNodeList(row.children, colLimit);
            }
          }
          continue;
        }
        visitChildren(child);
        continue;
      }
      if (child.type === 'linkReference' || child.type === 'imageReference') {
        if (child.identifier) usedLinkIds.add(child.identifier);
      } else if (child.type === 'footnoteReference') {
        const id = child.identifier;
        if (id && !usedFootnoteIds.has(id)) {
          const def = bindings.footnoteDefs.get(id);
          if (def) {
            usedFootnoteIds.add(id);
            queue.push(def);
          }
        }
      } else if (!preserveSurplusCells && child.type === 'list' && child.ordered) {
        applyOrderedListPadding(child);
      }
      visitChildren(child);
    }
  };

  const visitChildren = (node: MdastNode): void => {
    if (!node.children) return;
    visitNodeList(node.children);
  };

  while (head < queue.length) {
    visitChildren(queue[head]);
    head += 1;
  }

  return { usedLinkIds, usedFootnoteIds };
}

// Caps document-wide GFM table padding (missing cells) across rendered flow and reachable footnotes
// before remark-rehype pads rows.
function remarkCapTables() {
  return (tree: MdastNode, file?: VFileLike) => {
    if (file?.data?.nestingExceeded) return;
    const source = sourceString(file);
    const bindings = collectFirstBindings(tree);
    resolveReachableAndCapTables(tree, source, false, bindings);
  };
}

// Widen left padding only for ordered lists whose largest rendered number has 3+ digits so
// ordinary lists keep the default 1.5em hanging indent while wide markers never clip.
function applyOrderedListPadding(list: MdastNode): void {
  const items = list.children ?? [];
  if (items.length === 0) return;
  const start = typeof list.start === 'number' && Number.isFinite(list.start) ? list.start : 1;
  let current = start;
  let maxNumber = 0;
  for (let i = 0; i < items.length; i += 1) {
    const explicit = items[i].data?.hProperties?.value;
    if (typeof explicit === 'number' && Number.isFinite(explicit)) {
      current = explicit;
    }
    if (current > maxNumber) {
      maxNumber = current;
    }
    current += 1;
  }
  const digits = maxNumber > 0 ? String(Math.trunc(maxNumber)).length : 0;
  if (digits < 3) return;
  const existingClass = list.data?.hProperties?.className;
  const classNames = Array.isArray(existingClass)
    ? [...existingClass, 'rv-ol-wide']
    : typeof existingClass === 'string'
      ? [existingClass, 'rv-ol-wide']
      : ['rv-ol-wide'];
  list.data = {
    ...list.data,
    hProperties: {
      ...list.data?.hProperties,
      className: classNames,
      'data-ol-digits': String(digits),
    },
  };
}

function preserveOrderedListMarkers(list: MdastNode, source: string): void {
  const items = list.children ?? [];
  if (items.length === 0) return;
  const start = typeof list.start === 'number' ? list.start : 1;
  const markers: Array<number | null> = [];
  let differs = false;
  for (let i = 0; i < items.length; i += 1) {
    const offset = items[i].position?.start.offset;
    let marker: number | null = null;
    if (typeof offset === 'number' && offset >= 0) {
      const match = source.slice(offset, offset + 20).match(ORDERED_MARKER_RE);
      if (match) {
        const parsed = Number.parseInt(match[1], 10);
        if (Number.isSafeInteger(parsed)) marker = parsed;
      }
    }
    markers.push(marker);
    if (marker !== null && marker !== start + i) {
      differs = true;
    }
  }
  if (!differs) return;
  for (let i = 0; i < items.length; i += 1) {
    const marker = markers[i];
    if (marker !== null) {
      items[i].data = {
        ...items[i].data,
        hProperties: {
          ...items[i].data?.hProperties,
          value: marker,
        },
      };
    }
  }
}

interface CommentTransformState {
  source: string;
  bindings: FirstBindings;
  usedLinkIds: Set<string>;
  usedFootnoteIds: Set<string>;
  placedDefs: Set<MdastNode>;
}

function transformCommentNode(node: MdastNode, state: CommentTransformState): void {
  if (!node.children) return;
  const isBlockContainer = BLOCK_CONTAINER_TYPES.has(node.type);
  const nextChildren: MdastNode[] = [];
  let changed = false;

  for (const child of node.children) {
    if (child.type === 'text' && child.value && LINE_BREAK_RE.test(child.value)) {
      changed = true;
      const parts = child.value.split(LINE_BREAK_SPLIT_RE);
      for (let i = 0; i < parts.length; i += 1) {
        const part = parts[i];
        if (part.length > 0) {
          nextChildren.push({ type: 'text', value: part });
        }
        if (i < parts.length - 1) {
          nextChildren.push({ type: 'break' });
        }
      }
    } else if (child.type === 'html' && typeof child.value === 'string') {
      // Keep raw HTML/JSX as escaped literal text with preserved line breaks and (for block
      // nodes) indentation, without putting white-space: pre-wrap on the whole comment.
      changed = true;
      nextChildren.push(
        makeRawTextNode(
          child.value,
          isBlockContainer ? 'rv-markdown-raw-html' : 'rv-markdown-raw-html-inline',
          isBlockContainer,
        ),
      );
    } else if (child.type === 'definition') {
      const id = child.identifier ?? '';
      const isActive = Boolean(
        id && state.bindings.linkDefs.get(id) === child && state.usedLinkIds.has(id),
      );
      if (isActive) {
        state.placedDefs.add(child);
        nextChildren.push(child);
      } else {
        const raw = sliceNodeSource(state.source, child);
        if (raw !== null) {
          changed = true;
          nextChildren.push(makeRawTextNode(raw, 'rv-markdown-raw-html', true));
        } else {
          nextChildren.push(child);
        }
      }
    } else if (child.type === 'footnoteDefinition') {
      const id = child.identifier ?? '';
      const isActive = Boolean(
        id && state.bindings.footnoteDefs.get(id) === child && state.usedFootnoteIds.has(id),
      );
      if (isActive) {
        state.placedDefs.add(child);
        transformCommentNode(child, state);
        nextChildren.push(child);
      } else {
        const raw = sliceNodeSource(state.source, child);
        if (raw !== null) {
          changed = true;
          nextChildren.push(makeRawTextNode(raw, 'rv-markdown-raw-html', true));
        } else {
          nextChildren.push(child);
        }
      }
    } else if (child.type === 'code' && child.meta) {
      changed = true;
      const caption = child.lang ? `${child.lang} ${child.meta}` : child.meta;
      nextChildren.push(makeRawTextNode(caption, 'rv-markdown-code-meta', true));
      nextChildren.push(child);
    } else if (child.type === 'list' && child.ordered) {
      preserveOrderedListMarkers(child, state.source);
      applyOrderedListPadding(child);
      transformCommentNode(child, state);
      nextChildren.push(child);
    } else {
      transformCommentNode(child, state);
      nextChildren.push(child);
    }
  }

  if (changed) {
    node.children = nextChildren;
  }
}

// Preserves single line breaks, raw HTML/JSX (block indentation intact; inline split-tag
// continuation indentation is stripped by mdast-util-from-markdown before plugins run),
// table source when over the document padding budget or containing surplus cells, unused/duplicate
// link and footnote definitions, code fence info-line meta, and non-sequential ordered list markers.
// Active first bindings that sat inside unused/duplicate footnotes are hoisted to root so links
// never change destination and used footnotes never lose their target.
function remarkCommentPreserve() {
  return (tree: MdastNode, file?: VFileLike) => {
    if (file?.data?.nestingExceeded) return;
    const source = sourceString(file);
    const bindings = collectFirstBindings(tree);
    const { usedLinkIds, usedFootnoteIds } = resolveReachableAndCapTables(
      tree,
      source,
      true,
      bindings,
    );
    const state: CommentTransformState = {
      source,
      bindings,
      usedLinkIds,
      usedFootnoteIds,
      placedDefs: new Set(),
    };
    transformCommentNode(tree, state);

    const rootChildren = tree.children ?? (tree.children = []);
    // Hoist active footnotes in document pre-order (parents before children) and before link
    // definitions so nested active footnotes are transformed once under their parent and any active
    // link definition nested inside a hoisted footnote is marked placed before checking the rest.
    for (const [id, fnDef] of bindings.footnoteDefs) {
      if (usedFootnoteIds.has(id) && !state.placedDefs.has(fnDef)) {
        state.placedDefs.add(fnDef);
        transformCommentNode(fnDef, state);
        rootChildren.push(fnDef);
      }
    }
    for (const id of usedLinkIds) {
      const def = bindings.linkDefs.get(id);
      if (def && !state.placedDefs.has(def)) {
        state.placedDefs.add(def);
        rootChildren.push(def);
      }
    }
  };
}

function hasLongDelimiterRun(source: string): boolean {
  if (!LONG_DELIMITER_RUN_RE.test(source)) return false;
  const lines = source.split(LINE_BREAK_SPLIT_RE);
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (LONG_DELIMITER_RUN_RE.test(line) && !PURE_RULE_LINE_RE.test(line)) {
      return true;
    }
  }
  return false;
}

function mdastExceedsMaxDepth(tree: MdastNode, maxDepth: number): boolean {
  const stack: Array<{ node: MdastNode; depth: number }> = [{ node: tree, depth: 0 }];
  while (stack.length > 0) {
    const current = stack.pop()!;
    if (current.depth > maxDepth) return true;
    const children = current.node.children;
    if (children) {
      for (let i = 0; i < children.length; i += 1) {
        stack.push({ node: children[i], depth: current.depth + 1 });
      }
    }
  }
  return false;
}

// Measures real mdast depth iteratively right after remarkGfm so deeply nested trees swap to the
// same plain-text fallback without throwing (avoiding React error-boundary console noise) and
// before recursive transforms, remark-rehype, or Blink ever see them.
function remarkGuardDepth() {
  return (tree: MdastNode, file?: VFileLike) => {
    if (!mdastExceedsMaxDepth(tree, MAX_MDAST_DEPTH)) return;
    if (file?.data) {
      file.data.nestingExceeded = true;
    }
    tree.children = [
      {
        type: 'markdownPlainFallback',
        data: {
          hName: 'div',
          hProperties: { className: ['rv-markdown-plain-fallback'] },
          hChildren: [{ type: 'text', value: sourceString(file) }],
        },
      },
    ];
  };
}

const BASE_REMARK_PLUGINS = [remarkGfm, remarkGuardDepth, remarkCapTables];
const COMMENT_REMARK_PLUGINS = [remarkGfm, remarkGuardDepth, remarkCommentPreserve];

const BASE_REHYPE_OPTIONS = {
  footnoteLabelProperties: { className: ['rv-sr-only'] },
};

function canSelectCidUrl(
  url: string,
  onSelectCidUrl?: (cidUrl: string) => void,
  knownCidUrls?: ReadonlySet<string>,
): onSelectCidUrl is (cidUrl: string) => void {
  return Boolean(onSelectCidUrl && knownCidUrls?.has(url));
}

function useHorizontalScrollable<T extends HTMLElement>() {
  const ref = useRef<T>(null);
  const [scrollable, setScrollable] = useState(false);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const update = () => {
      setScrollable(el.scrollWidth > el.clientWidth + 1);
    };
    update();
    const resizeObserver =
      typeof ResizeObserver !== 'undefined' ? new ResizeObserver(update) : null;
    resizeObserver?.observe(el);
    const mutationObserver =
      typeof MutationObserver !== 'undefined' ? new MutationObserver(update) : null;
    // Re-measure when content changes even if the wrapper's own box keeps the same size.
    mutationObserver?.observe(el, {
      childList: true,
      subtree: true,
      characterData: true,
    });
    return () => {
      resizeObserver?.disconnect();
      mutationObserver?.disconnect();
    };
  }, []);

  return { ref, scrollable };
}

function ScrollableTableWrap({ children }: { children: ReactNode }) {
  const { ref, scrollable } = useHorizontalScrollable<HTMLDivElement>();
  return (
    <div
      ref={ref}
      className="rv-plan-table-wrap"
      tabIndex={scrollable ? 0 : undefined}
      role={scrollable ? 'region' : undefined}
      aria-label={scrollable ? 'Table' : undefined}
    >
      {children}
    </div>
  );
}

function MarkdownTable({
  children,
  node: _node,
  ...props
}: ComponentPropsWithoutRef<'table'> & ExtraProps) {
  return (
    <ScrollableTableWrap>
      <table {...props}>{children}</table>
    </ScrollableTableWrap>
  );
}

function ScrollablePre({
  children,
  node: _node,
  ...props
}: ComponentPropsWithoutRef<'pre'> & ExtraProps) {
  const { ref, scrollable } = useHorizontalScrollable<HTMLPreElement>();
  return (
    <pre
      ref={ref}
      {...props}
      tabIndex={scrollable ? 0 : undefined}
      role={scrollable ? 'region' : undefined}
      aria-label={scrollable ? 'Code block' : undefined}
    >
      {children}
    </pre>
  );
}

function MarkdownOl({
  node: _node,
  'data-ol-digits': digitsRaw,
  style,
  ...props
}: ComponentPropsWithoutRef<'ol'> & ExtraProps & { 'data-ol-digits'?: string }) {
  const digits = digitsRaw ? Number.parseInt(digitsRaw, 10) : 0;
  const mergedStyle =
    digits >= 3 ? ({ ...style, '--rv-ol-digits': String(digits) } as CSSProperties) : style;
  return <ol {...props} style={mergedStyle} />;
}

// Never mount <img>: SPA navigation from a commit page skips the HTML shell's PLAN_PAGE_CSP,
// so this component is what prevents agent-authored Markdown from auto-fetching remote URLs.
function MarkdownImage({
  src,
  alt,
  onSelectCidUrl,
  htmlAttachmentUrls,
  knownCidUrls,
}: {
  src?: string;
  alt?: string;
  onSelectCidUrl?: (cidUrl: string) => void;
  htmlAttachmentUrls?: ReadonlyMap<string, string>;
  knownCidUrls?: ReadonlySet<string>;
}) {
  const insideLink = useContext(InsideLinkContext);
  const label = alt?.trim() ? alt.trim() : null;
  const isCid = Boolean(src && CID_URL_RE.test(src));
  if (!insideLink && src) {
    if (isCid) {
      const htmlUrl = htmlAttachmentUrls?.get(src);
      if (htmlUrl) {
        return (
          <a
            href={htmlUrl}
            target="_blank"
            rel="noopener noreferrer"
            className="rv-plan-cid-link"
          >
            {`[Image: ${label ?? shortCidLabel(src)}]`}
          </a>
        );
      }
      if (canSelectCidUrl(src, onSelectCidUrl, knownCidUrls)) {
        return (
          <a
            href={src}
            className="rv-plan-cid-link"
            onClick={(event) => {
              event.preventDefault();
              onSelectCidUrl(src);
            }}
          >
            {`[Image: ${label ?? shortCidLabel(src)}]`}
          </a>
        );
      }
      return (
        <span className="rv-plan-image-fallback" title={src}>
          {`[Image: ${label ?? shortCidLabel(src)}]`}
        </span>
      );
    }
    if (/^https?:\/\//i.test(src)) {
      return (
        <a href={src} target="_blank" rel="noopener noreferrer" title={src}>
          {`[Image: ${label ?? src}]`}
        </a>
      );
    }
  }
  const fallbackText = label ?? (src && isCid ? shortCidLabel(src) : src);
  return (
    <span className="rv-plan-image-fallback" title={src && isCid ? src : undefined}>
      {fallbackText ? `[Image: ${fallbackText}]` : '[Image]'}
    </span>
  );
}

function resolveFragmentHref(href: string): string {
  if (!href.startsWith('#') || typeof window === 'undefined') {
    return href;
  }
  try {
    return new URL(href, window.location.href).toString();
  } catch {
    return href;
  }
}

export type CidLinkProps =
  | {
      onSelectCidUrl: (cidUrl: string) => void;
      /** Set of `cid:` URLs present on the page; required whenever `onSelectCidUrl` is passed. */
      knownCidUrls: ReadonlySet<string>;
      htmlAttachmentUrls?: ReadonlyMap<string, string>;
    }
  | {
      onSelectCidUrl?: undefined;
      knownCidUrls?: undefined;
      htmlAttachmentUrls?: ReadonlyMap<string, string>;
    };

export type SafeMarkdownProps = {
  content: string;
  /** Strip leading YAML front matter (plan documents only; never comments or messages). */
  stripFrontMatter?: boolean;
  /** Enable comment preservation (line breaks, raw HTML/JSX, unused defs, fence meta, list numbers). */
  commentMode?: boolean;
  className?: string;
} & CidLinkProps;

function commentHeadingClass(base: string, extra?: string): string {
  return extra ? `${base} ${extra}` : base;
}

function MarkdownPlainFallback({ text, className }: { text: string; className?: string }) {
  return (
    <div className={className ? `rv-markdown ${className}` : 'rv-markdown'}>
      <div className="rv-markdown-plain-fallback">{text}</div>
    </div>
  );
}

interface MarkdownErrorBoundaryProps {
  resetKey: string;
  commentMode: boolean;
  fallbackText: string;
  className?: string;
  children: ReactNode;
}

interface MarkdownErrorBoundaryState {
  hasError: boolean;
  prevResetKey: string;
  prevCommentMode: boolean;
}

export class MarkdownErrorBoundary extends Component<
  MarkdownErrorBoundaryProps,
  MarkdownErrorBoundaryState
> {
  state: MarkdownErrorBoundaryState = {
    hasError: false,
    prevResetKey: this.props.resetKey,
    prevCommentMode: this.props.commentMode,
  };

  static getDerivedStateFromError(): Partial<MarkdownErrorBoundaryState> {
    return { hasError: true };
  }

  static getDerivedStateFromProps(
    props: MarkdownErrorBoundaryProps,
    state: MarkdownErrorBoundaryState,
  ): Partial<MarkdownErrorBoundaryState> | null {
    if (props.resetKey !== state.prevResetKey || props.commentMode !== state.prevCommentMode) {
      return {
        hasError: false,
        prevResetKey: props.resetKey,
        prevCommentMode: props.commentMode,
      };
    }
    return null;
  }

  render(): ReactNode {
    if (this.state.hasError) {
      return (
        <MarkdownPlainFallback text={this.props.fallbackText} className={this.props.className} />
      );
    }
    return this.props.children;
  }
}

/**
 * Shared safe Markdown renderer for plan documents, comments, replies, and submission messages.
 * Escapes raw HTML, blocks unsafe URL schemes, caps document-wide table padding before
 * remark-rehype, never mounts `<img>`, and renders `cid:` links as inert text unless eligible HTML
 * or in `knownCidUrls`.
 * In comment mode, preserves single line breaks and block HTML/JSX indentation (inline split-tag
 * continuation indentation is stripped by mdast-util-from-markdown before plugins run), plus
 * surplus table cells, unused/duplicate link and footnote definitions, code fence info-line meta,
 * and non-sequential ordered list numbers.
 */
export function SafeMarkdown({
  content,
  stripFrontMatter: shouldStripFrontMatter = false,
  commentMode = false,
  className,
  onSelectCidUrl,
  htmlAttachmentUrls,
  knownCidUrls,
}: SafeMarkdownProps) {
  // micromark skips a single leading U+FEFF without advancing offsets; strip it first so
  // source slices and ordered-list marker lookups stay aligned.
  const withoutBom = content.startsWith('\uFEFF') ? content.slice(1) : content;
  const body = shouldStripFrontMatter ? stripFrontMatter(withoutBom) : withoutBom;
  const longDelimRun = useMemo(() => hasLongDelimiterRun(body), [body]);
  const instanceId = useId();
  const clobberPrefix = `user-content-${instanceId.replace(/[^a-zA-Z0-9_-]/g, '')}-`;
  const footnoteLabelId = `${clobberPrefix}footnote-label`;
  const remarkPlugins = commentMode ? COMMENT_REMARK_PLUGINS : BASE_REMARK_PLUGINS;

  const components: Components = useMemo(
    () => ({
      ...(commentMode
        ? {
            h1: ({ node: _node, className: cn, children, ...props }) => (
              <h3 {...props} className={commentHeadingClass('rv-comment-h1', cn)}>
                {children}
              </h3>
            ),
            h2: ({ node: _node, id, className: cn, children, ...props }) => (
              <h4
                {...props}
                id={id === 'footnote-label' ? footnoteLabelId : id}
                className={commentHeadingClass('rv-comment-h2', cn)}
              >
                {children}
              </h4>
            ),
            h3: ({ node: _node, className: cn, children, ...props }) => (
              <h5 {...props} className={commentHeadingClass('rv-comment-h3', cn)}>
                {children}
              </h5>
            ),
            h4: ({ node: _node, className: cn, children, ...props }) => (
              <h6 {...props} className={commentHeadingClass('rv-comment-h4', cn)}>
                {children}
              </h6>
            ),
            h5: ({ node: _node, className: cn, children, ...props }) => (
              <h6 {...props} className={commentHeadingClass('rv-comment-h4', cn)}>
                {children}
              </h6>
            ),
            h6: ({ node: _node, className: cn, children, ...props }) => (
              <h6 {...props} className={commentHeadingClass('rv-comment-h4', cn)}>
                {children}
              </h6>
            ),
          }
        : {
            h2: ({ node: _node, id, children, ...props }) => (
              <h2 {...props} id={id === 'footnote-label' ? footnoteLabelId : id}>
                {children}
              </h2>
            ),
          }),
      a: ({ node: _node, href, children, 'aria-describedby': ariaDescribedBy, ...props }) => {
        const resolvedDescribedBy =
          ariaDescribedBy === 'footnote-label' ? footnoteLabelId : ariaDescribedBy;
        if (!href) {
          return (
            <InsideLinkContext.Provider value={true}>
              <span className="rv-markdown-blocked-link">{children}</span>
            </InsideLinkContext.Provider>
          );
        }
        if (CID_URL_RE.test(href)) {
          const htmlUrl = htmlAttachmentUrls?.get(href);
          if (htmlUrl) {
            return (
              <InsideLinkContext.Provider value={true}>
                <a
                  {...props}
                  aria-describedby={resolvedDescribedBy}
                  href={htmlUrl}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="rv-plan-cid-link"
                >
                  {children}
                </a>
              </InsideLinkContext.Provider>
            );
          }
          if (canSelectCidUrl(href, onSelectCidUrl, knownCidUrls)) {
            return (
              <InsideLinkContext.Provider value={true}>
                <a
                  {...props}
                  aria-describedby={resolvedDescribedBy}
                  href={href}
                  className="rv-plan-cid-link"
                  onClick={(event) => {
                    event.preventDefault();
                    onSelectCidUrl(href);
                  }}
                >
                  {children}
                </a>
              </InsideLinkContext.Provider>
            );
          }
          return (
            <InsideLinkContext.Provider value={true}>
              <span className="rv-plan-cid-ref" title={href}>
                {children}
              </span>
            </InsideLinkContext.Provider>
          );
        }
        if (href.startsWith('#')) {
          return (
            <InsideLinkContext.Provider value={true}>
              <a {...props} aria-describedby={resolvedDescribedBy} href={resolveFragmentHref(href)}>
                {children}
              </a>
            </InsideLinkContext.Provider>
          );
        }
        return (
          <InsideLinkContext.Provider value={true}>
            <a
              {...props}
              aria-describedby={resolvedDescribedBy}
              href={href}
              target="_blank"
              rel="noopener noreferrer"
            >
              {children}
            </a>
          </InsideLinkContext.Provider>
        );
      },
      img: ({ src, alt }) => (
        <MarkdownImage
          src={src}
          alt={alt}
          onSelectCidUrl={onSelectCidUrl}
          htmlAttachmentUrls={htmlAttachmentUrls}
          knownCidUrls={knownCidUrls}
        />
      ),
      ol: MarkdownOl,
      pre: ScrollablePre,
      table: MarkdownTable,
    }),
    [commentMode, footnoteLabelId, htmlAttachmentUrls, knownCidUrls, onSelectCidUrl],
  );

  if (longDelimRun) {
    return <MarkdownPlainFallback text={body} className={className} />;
  }

  return (
    <MarkdownErrorBoundary
      resetKey={body}
      commentMode={commentMode}
      fallbackText={body}
      className={className}
    >
      <div className={className ? `rv-markdown ${className}` : 'rv-markdown'}>
        <ReactMarkdown
          remarkPlugins={remarkPlugins}
          remarkRehypeOptions={{ ...BASE_REHYPE_OPTIONS, clobberPrefix }}
          urlTransform={markdownUrlTransform}
          components={components}
        >
          {body}
        </ReactMarkdown>
      </div>
    </MarkdownErrorBoundary>
  );
}

export type PlanMarkdownProps = {
  content: string;
} & CidLinkProps;

export const PlanMarkdown = memo(function PlanMarkdown(props: PlanMarkdownProps) {
  const { content, ...cidProps } = props;
  return (
    <SafeMarkdown
      content={content}
      stripFrontMatter
      className="rv-plan-markdown"
      {...cidProps}
    />
  );
});

export type CommentMarkdownProps = {
  content: string;
  className?: string;
} & CidLinkProps;

/**
 * Compact Markdown renderer for review comments, replies, and submission messages.
 * Keeps leading `---` text intact, preserves single line breaks and pasted block HTML/JSX
 * indentation (inline split-tag continuation indentation is stripped by the parser), shows
 * otherwise-dropped GFM text as source, and shifts `#` headings down to `h3`–`h6`.
 */
export const CommentMarkdown = memo(function CommentMarkdown(props: CommentMarkdownProps) {
  const { content, className, ...cidProps } = props;
  return (
    <SafeMarkdown
      content={content}
      commentMode
      className={className ? `rv-comment-markdown ${className}` : 'rv-comment-markdown'}
      {...cidProps}
    />
  );
});
