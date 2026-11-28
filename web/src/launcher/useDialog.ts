import { useEffect, useRef, type RefObject } from "react";

const FOCUSABLE = 'input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), button:not([disabled]), [href], [tabindex]:not([tabindex="-1"])';

/** The modal dialog in front: the last one in the page (a picker opened from a dialog comes after it). */
function topmost(): Element | null {
  const all = document.querySelectorAll('[role="dialog"][aria-modal="true"]');
  return all.length ? all[all.length - 1]! : null;
}

/**
 * Shared behaviour of the launcher's modal dialogs (`ref` on the element with `role="dialog"`):
 * Escape closes the dialog in front only (a file picker opened from it closes first); on opening
 * the first control inside the dialog gets the focus (not the close button of the header; the
 * dialog itself if there is none yet); on closing the focus goes back where it was.
 */
export function useDialog(ref: RefObject<HTMLElement | null>, onClose: () => void) {
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    const el = ref.current;
    if (el) {
      if (!el.hasAttribute("tabindex")) el.tabIndex = -1;
      const first = [...el.querySelectorAll<HTMLElement>(FOCUSABLE)].find((x) => !x.closest(".wb-picker__head"));
      (first ?? el).focus();
    }
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      const top = topmost();
      if (top && ref.current && top !== ref.current) return;
      close.current();
    };
    window.addEventListener("keydown", key);
    return () => {
      window.removeEventListener("keydown", key);
      if (before && before.isConnected && typeof before.focus === "function") before.focus();
    };
  }, []);
}
