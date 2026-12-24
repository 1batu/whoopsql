import { useEffect, useRef, type ReactNode } from 'react';
import { useBack } from './back';

interface Props { label: string; className?: string;
  /** Stays open while work is running. */
  still?: boolean; onClose: () => void; children: (close: (then?: () => void) => void) => ReactNode }

/** Open for as long as it is mounted. */
export function Dialog({ label, className, still, onClose, children }: Props) {
  const box = useRef<HTMLDialogElement>(null);
  const closing = useRef(false);
  useEffect(() => {
    box.current!.showModal();
    // The browser would pick the first control, which is not always the useful one.
    box.current!.querySelector<HTMLElement>('[data-first]')?.focus();
  }, []);
  function close(then?: () => void) {
    if (closing.current) return;
    closing.current = true;
    box.current!.classList.add('bye');
    setTimeout(() => { box.current?.close(); onClose(); then?.(); }, 90);
  }
  useBack(true, () => { if (still) return false; close(); });
  return (
    <dialog
      ref={box} aria-label={label} className={className} onCancel={(e) => { e.preventDefault(); if (!still) close(); }}
      onPointerDown={(e) => { if (e.target === e.currentTarget && !still) close(); }}
    ><div>{children(close)}</div></dialog>
  );
}
