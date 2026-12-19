// SPDX-License-Identifier: MIT OR Apache-2.0

import { createContext, useContext, useId } from 'react';
import ReactMarkdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { markdownUrlTransform, shortCidLabel, stripFrontMatter } from '../lib/planUtils.ts';

// Used by MarkdownImage to avoid nested <a> tags for linked images (`[![alt](img)](href)`).
const InsideLinkContext = createContext(false);

// Never mount <img>: SPA navigation from a commit page skips the HTML shell's PLAN_PAGE_CSP,
// so this component is what prevents agent-authored Markdown from auto-fetching remote URLs.
function MarkdownImage({
  src,
  alt,
  onSelectCidUrl,
  htmlAttachmentUrls,
}: {
  src?: string;
  alt?: string;
  onSelectCidUrl?: (cidUrl: string) => void;
  htmlAttachmentUrls?: ReadonlyMap<string, string>;
}) {
  const insideLink = useContext(InsideLinkContext);
  const label = alt?.trim() ? alt.trim() : null;
  if (!insideLink) {
    if (src && /^cid:(?:plan|media):/.test(src)) {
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
      return (
        <a
          href={src}
          className="rv-plan-cid-link"
          onClick={(event) => {
            if (onSelectCidUrl) {
              event.preventDefault();
              onSelectCidUrl(src);
            }
          }}
        >
          {`[Image: ${label ?? shortCidLabel(src)}]`}
        </a>
      );
    }
    if (src && /^https?:\/\//i.test(src)) {
      return (
        <a href={src} target="_blank" rel="noopener noreferrer" title={src}>
          {`[Image: ${label ?? src}]`}
        </a>
      );
    }
  }
  const fallbackText =
    label ?? (src && /^cid:(?:plan|media):/.test(src) ? shortCidLabel(src) : src);
  return (
    <span className="rv-plan-image-fallback">
      {fallbackText ? `[Image: ${fallbackText}]` : '[Image]'}
    </span>
  );
}

interface PlanMarkdownProps {
  content: string;
  onSelectCidUrl?: (cidUrl: string) => void;
  htmlAttachmentUrls?: ReadonlyMap<string, string>;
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

export function PlanMarkdown({ content, onSelectCidUrl, htmlAttachmentUrls }: PlanMarkdownProps) {
  const body = stripFrontMatter(content);
  const instanceId = useId();
  const clobberPrefix = `user-content-${instanceId.replace(/[^a-zA-Z0-9_-]/g, '')}-`;
  const footnoteLabelId = `${clobberPrefix}footnote-label`;

  const components: Components = {
    h2: ({ id, children, ...props }) => (
      <h2 {...props} id={id === 'footnote-label' ? footnoteLabelId : id}>
        {children}
      </h2>
    ),
    a: ({ href, children, 'aria-describedby': ariaDescribedBy, ...props }) => {
      const resolvedDescribedBy =
        ariaDescribedBy === 'footnote-label' ? footnoteLabelId : ariaDescribedBy;
      if (href && /^cid:(?:plan|media):/.test(href)) {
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
        return (
          <InsideLinkContext.Provider value={true}>
            <a
              {...props}
              aria-describedby={resolvedDescribedBy}
              href={href}
              className="rv-plan-cid-link"
              onClick={(event) => {
                if (onSelectCidUrl) {
                  event.preventDefault();
                  onSelectCidUrl(href);
                }
              }}
            >
              {children}
            </a>
          </InsideLinkContext.Provider>
        );
      }
      if (href?.startsWith('#')) {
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
      />
    ),
    table: ({ children, ...props }) => (
      <div className="rv-plan-table-wrap">
        <table {...props}>{children}</table>
      </div>
    ),
  };

  return (
    <div className="rv-plan-markdown">
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        remarkRehypeOptions={{ clobberPrefix }}
        urlTransform={markdownUrlTransform}
        components={components}
      >
        {body}
      </ReactMarkdown>
    </div>
  );
}
