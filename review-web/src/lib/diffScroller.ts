// SPDX-License-Identifier: MIT OR Apache-2.0

import type { PostRenderPhase } from '@pierre/diffs';

/**
 * Connects a file's diff to a horizontal scroll bar of our own.
 *
 * The diff library scrolls long lines in panes inside its shadow root (one, or two in split
 * view). Their scroll bars are at the end of the file, so in a tall file they are off screen.
 * The panes' own bars are hidden, and `bar`, an element that sticks to the bottom of the
 * viewport, scrolls them instead. `bar`'s only child is sized to give it the panes' range.
 */
export class DiffScroller {
  private bar: HTMLElement | null = null;
  private container: HTMLElement | null = null;
  private panes: HTMLElement[] = [];
  /** The pane with the longest lines. In split view the library keeps the other in step. */
  private lead: HTMLElement | null = null;
  private resizeObserver: ResizeObserver | null = null;
  /** Positions we set, whose scroll events must not be sent back and cut a scroll short. */
  private sentToLead: number | null = null;
  private sentToBar: number | null = null;

  readonly setBar = (bar: HTMLElement | null): void => {
    this.bar?.removeEventListener('scroll', this.onBarScroll);
    this.bar = bar;
    bar?.addEventListener('scroll', this.onBarScroll, { passive: true });
    this.connect();
  };

  readonly onPostRender = (
    container: HTMLElement,
    _instance: unknown,
    phase: PostRenderPhase,
  ): void => {
    this.container = phase === 'unmount' ? null : container;
    this.connect();
  };

  private connect(): void {
    this.resizeObserver?.disconnect();
    this.panes =
      this.bar && this.container
        ? Array.from(
            this.container.shadowRoot?.querySelectorAll<HTMLElement>('[data-code]') ?? [],
          )
        : [];
    if (this.panes.length === 0) {
      this.measure();
      return;
    }
    // Observing also reports the current sizes, before the next paint.
    this.resizeObserver ??= new ResizeObserver(() => this.measure());
    for (const pane of this.panes) {
      pane.style.scrollbarWidth = 'none';
      this.resizeObserver.observe(pane);
      for (const column of pane.children) {
        this.resizeObserver.observe(column);
      }
    }
  }

  private measure(): void {
    let lead: HTMLElement | null = null;
    let range = 0;
    for (const pane of this.panes) {
      const paneRange = pane.scrollWidth - pane.clientWidth;
      if (paneRange > range) {
        lead = pane;
        range = paneRange;
      }
    }
    if (lead !== this.lead) {
      this.lead?.removeEventListener('scroll', this.onLeadScroll);
      lead?.addEventListener('scroll', this.onLeadScroll, { passive: true });
      this.lead = lead;
      this.sentToLead = null;
    }
    if (!this.bar) {
      return;
    }
    this.bar.hidden = lead === null;
    const spacer = this.bar.firstElementChild;
    if (lead && spacer instanceof HTMLElement) {
      spacer.style.width = `calc(100% + ${range}px)`;
      this.moveBarToLead();
    }
  }

  private moveBarToLead(): void {
    if (this.bar && this.lead && !isAt(this.bar, this.lead.scrollLeft)) {
      this.bar.scrollLeft = this.lead.scrollLeft;
      this.sentToBar = this.bar.scrollLeft;
    }
  }

  private readonly onBarScroll = (): void => {
    if (!this.bar || !this.lead) {
      return;
    }
    const echo = isAt(this.bar, this.sentToBar);
    this.sentToBar = null;
    if (!echo && !isAt(this.lead, this.bar.scrollLeft)) {
      this.lead.scrollLeft = this.bar.scrollLeft;
      this.sentToLead = this.lead.scrollLeft;
    }
  };

  private readonly onLeadScroll = (): void => {
    const echo = this.lead !== null && isAt(this.lead, this.sentToLead);
    this.sentToLead = null;
    if (!echo) {
      this.moveBarToLead();
    }
  };
}

function isAt(element: HTMLElement, position: number | null): boolean {
  return position !== null && Math.abs(element.scrollLeft - position) < 1;
}
