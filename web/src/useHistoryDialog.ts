import { useEffect, type RefObject } from 'react';

export const FOCUSABLE_SELECTOR =
  'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), details > summary:first-child:not([tabindex="-1"]), [tabindex]:not([tabindex="-1"])';

function isVisibleAndActiveFocusable(
  el: HTMLElement,
  dialog: HTMLElement,
  hasLayout: boolean,
): boolean {
  if (el.hasAttribute('disabled') || el.matches(':disabled') || el.getAttribute('tabindex') === '-1') {
    return false;
  }
  if (globalThis.getComputedStyle(el).visibility === 'hidden') {
    return false;
  }

  let cur: HTMLElement | null = el;
  while (cur && dialog.contains(cur)) {
    if (cur.hasAttribute('hidden') || cur.hasAttribute('inert')) {
      return false;
    }
    if (globalThis.getComputedStyle(cur).display === 'none') {
      return false;
    }
    if (cur !== el && cur.tagName === 'DETAILS' && !cur.hasAttribute('open')) {
      const firstSummary = Array.from(cur.children).find((child) => child.tagName === 'SUMMARY');
      if (el.tagName !== 'SUMMARY' || el.parentElement !== cur || firstSummary !== el) {
        return false;
      }
    }
    if (cur === dialog) break;
    cur = cur.parentElement;
  }

  if (hasLayout && el.getClientRects().length === 0) {
    return false;
  }

  return true;
}

export function getDialogFocusables(dialog: HTMLElement): HTMLElement[] {
  const hasLayout = dialog.getClientRects().length > 0;
  return Array.from(dialog.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter((el) =>
    isVisibleAndActiveFocusable(el, dialog, hasLayout),
  );
}

function shouldWrapToLast(current: Element | null, first: HTMLElement, dialog: HTMLElement): boolean {
  return current === first || !dialog.contains(current);
}

function shouldWrapToFirst(current: Element | null, last: HTMLElement, dialog: HTMLElement): boolean {
  return current === last || !dialog.contains(current);
}

function trapFocusDirection(
  event: KeyboardEvent,
  dialog: HTMLElement,
  firstElement: HTMLElement,
  lastElement: HTMLElement,
): void {
  const currentActive = globalThis.document.activeElement;
  if (event.shiftKey && shouldWrapToLast(currentActive, firstElement, dialog)) {
    event.preventDefault();
    lastElement.focus();
    return;
  }
  if (!event.shiftKey && shouldWrapToFirst(currentActive, lastElement, dialog)) {
    event.preventDefault();
    firstElement.focus();
  }
}

function handleDialogTab(event: KeyboardEvent, dialog: HTMLElement | null): void {
  if (!dialog) return;
  const focusables = getDialogFocusables(dialog);
  if (focusables.length === 0) {
    event.preventDefault();
    return;
  }
  trapFocusDirection(event, dialog, focusables[0], focusables[focusables.length - 1]);
}

function useDialogEscapeAndTab(
  dialogRef: RefObject<HTMLElement | null>,
  onClose: () => void,
): void {
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        onClose();
        return;
      }
      if (event.key === 'Tab') {
        handleDialogTab(event, dialogRef.current);
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [dialogRef, onClose]);
}

function restoreAttribute(el: HTMLElement, attr: string, value: string | null | undefined): void {
  if (value !== null && value !== undefined) {
    el.setAttribute(attr, value);
  } else {
    el.removeAttribute(attr);
  }
}

function restoreBackdrop(appContainer: HTMLElement | null, prevInert: string | null | undefined, prevAriaHidden: string | null | undefined, prevBodyOverflow: string): void {
  if (appContainer) {
    restoreAttribute(appContainer, 'inert', prevInert);
    restoreAttribute(appContainer, 'aria-hidden', prevAriaHidden);
  }
  globalThis.document.body.style.overflow = prevBodyOverflow;
}

function useDialogInertBackdrop(): void {
  useEffect(() => {
    const appContainer = globalThis.document.querySelector<HTMLElement>('.app-container');
    const prevInert = appContainer?.getAttribute('inert');
    const prevAriaHidden = appContainer?.getAttribute('aria-hidden');
    const prevBodyOverflow = globalThis.document.body.style.overflow;

    if (appContainer) {
      appContainer.setAttribute('inert', '');
      appContainer.setAttribute('aria-hidden', 'true');
    }
    globalThis.document.body.style.overflow = 'hidden';

    return () => restoreBackdrop(appContainer, prevInert, prevAriaHidden, prevBodyOverflow);
  }, []);
}

function useDialogInitialFocus(closeButtonRef: RefObject<HTMLButtonElement | null>): void {
  useEffect(() => {
    const previouslyFocused = globalThis.document.activeElement;
    closeButtonRef.current?.focus();
    return () => {
      if (previouslyFocused instanceof HTMLElement && previouslyFocused.isConnected) {
        previouslyFocused.focus();
      }
    };
  }, [closeButtonRef]);
}

export function useHistoryDialog(
  dialogRef: RefObject<HTMLElement | null>,
  closeButtonRef: RefObject<HTMLButtonElement | null>,
  onClose: () => void,
): void {
  // Declare before initial focus: effect cleanups run in declaration order, so inert must be removed before restoring opener focus.
  // The "restores focus to opener only after inert is removed from app container" test guards this browser behavior.
  useDialogInertBackdrop();
  useDialogInitialFocus(closeButtonRef);
  useDialogEscapeAndTab(dialogRef, onClose);
}
