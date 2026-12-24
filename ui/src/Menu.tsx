import { useLayoutEffect, useRef, useState, type ButtonHTMLAttributes, type KeyboardEvent, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { Check, type LucideIcon } from 'lucide-react';
import { noFill } from './i18n';
import { useBack } from './back';
import { isNarrow } from './narrow';

/** A line of text is a heading and null is a separator. */
export type Item = null | string | {
  text: string; icon?: LucideIcon; note?: string; checked?: boolean; disabled?: boolean;
  /** Several of these can be on, and choosing one leaves the menu open. */
  many?: boolean; run: () => void;
};
export interface Spot { left: number; top: number; bottom: number; width?: number }

/** Focus goes back only if the chosen item has not taken it somewhere else. */
export function giveBack(to: HTMLElement | null) {
  const now = document.activeElement;
  if (!now || now === document.body || now.closest('.menu')) to?.focus({ preventScroll: true });
}

export function MenuPanel({ items: every, at, label, search, onClose }: { items: Item[]; at: Spot; label: string; search?: string; onClose: (refocus: boolean) => void }) {
  const box = useRef<HTMLDivElement>(null);
  const [wanted, setWanted] = useState('');
  const items = wanted ? every.filter((x) => x !== null && typeof x !== 'string' && x.text.toLowerCase().includes(wanted.toLowerCase())) : every;
  const typed = useRef({ text: '', at: 0 });
  const closing = useRef(false);
  const onClosed = useRef<ReturnType<typeof setTimeout>>(undefined);

  function close(refocus: boolean) {
    if (closing.current) return;
    closing.current = true;
    box.current!.classList.add('bye');
    onClosed.current = setTimeout(() => onClose(refocus), 90);
  }

  useBack(true, () => close(true));
  useLayoutEffect(() => {
    const el = box.current!;
    el.showPopover();
    if (at.width) el.style.minWidth = `${at.width}px`;
    el.style.left = `${Math.max(8, Math.min(at.left, innerWidth - el.offsetWidth - 8))}px`;
    const under = at.bottom + 6;
    // Above the button it hangs from its lower edge, so it stays there while a search makes it shorter.
    if (under + el.offsetHeight > innerHeight - 8) el.style.bottom = `${Math.min(innerHeight - at.top + 6, innerHeight - el.offsetHeight - 8)}px`;
    else el.style.top = `${under}px`;
    (el.querySelector<HTMLElement>('[aria-checked=true]:not([role=menuitemcheckbox])') ?? el.querySelector<HTMLElement>('button:enabled'))?.focus();
    // On a phone the field waits for a tap, or the keyboard would cover the list at once.
    if (search && !isNarrow()) {
      document.activeElement!.scrollIntoView({ block: 'center' });
      el.querySelector('input')!.focus({ preventScroll: true });
    }
    const away = (e: PointerEvent) => {
      if (el.contains(e.target as Node)) return;
      close(false);
      if (!isNarrow()) return;
      // A tap beside the menu only closes it, or it would also open the row under the finger.
      const tap = new AbortController();
      addEventListener('click', (c) => { c.preventDefault(); c.stopPropagation(); tap.abort(); }, { capture: true, signal: tap.signal });
      setTimeout(() => tap.abort(), 600);
    };
    const gone = () => close(false);
    addEventListener('pointerdown', away, true);
    addEventListener('blur', gone);
    // There the menu stands at the lower edge by itself, and the keyboard opening for the field also counts as a resize.
    if (!isNarrow()) addEventListener('resize', gone);
    return () => {
      clearTimeout(onClosed.current);
      removeEventListener('pointerdown', away, true);
      removeEventListener('blur', gone);
      removeEventListener('resize', gone);
    };
  }, []);

  function onKey(e: KeyboardEvent) {
    e.stopPropagation();
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const all = [...box.current!.querySelectorAll<HTMLButtonElement>('button:enabled')];
    const i = all.indexOf(document.activeElement as HTMLButtonElement);
    const to: Record<string, number> = { ArrowDown: (i + 1) % all.length, ArrowUp: (i - 1 + all.length) % all.length, Home: 0, End: all.length - 1 };
    const inSearch = e.target instanceof HTMLInputElement;
    if (inSearch && (e.key === 'Home' || e.key === 'End')) return;
    if (inSearch && e.key === 'Enter') all[0]?.click();
    else if (e.key in to) all[to[e.key]]?.focus();
    else if (e.key === 'Escape' || e.key === 'Tab') close(true);
    else if (search && (e.key.length === 1 || e.key === 'Backspace')) {
      // Moving the focus first lets the key itself land in the field.
      box.current!.querySelector('input')!.focus({ preventScroll: true });
      return;
    } else if (e.key.length === 1 && e.key !== ' ') {
      const now = Date.now();
      typed.current = { text: (now - typed.current.at > 700 ? '' : typed.current.text) + e.key.toLocaleLowerCase(), at: now };
      all.find((b) => b.dataset.text!.toLocaleLowerCase().startsWith(typed.current.text))?.focus();
    } else return;
    e.preventDefault();
  }

  // Outside of whatever opened it, so the button styles of a toolbar or a row cannot reach it. Everything outside an open dialog is dead to the mouse, so there it stays inside.
  return createPortal(
    <div ref={box} popover="manual" role="menu" aria-label={label} className="menu" onKeyDown={onKey} onContextMenu={(e) => e.preventDefault()}>
      {search && <input value={wanted} placeholder={search} aria-label={search} spellCheck={false} {...noFill} onChange={(e) => { setWanted(e.target.value); box.current!.scrollTop = 0; }} />}
      {items.map((x, i) => (x === null ? <hr key={i} /> : typeof x === 'string' ? <p key={i}>{x}</p> : (
        <button
          key={i} type="button" tabIndex={-1} disabled={x.disabled} data-text={x.text}
          role={x.checked === undefined ? 'menuitem' : x.many ? 'menuitemcheckbox' : 'menuitemradio'} aria-checked={x.checked}
          onPointerMove={(e) => { if (document.activeElement !== e.currentTarget) e.currentTarget.focus(); }}
          onClick={() => { if (!x.many) close(true); x.run(); }}
        >
          {x.checked ? <Check size={16} /> : x.icon && x.checked === undefined ? <x.icon size={16} /> : <span />}
          <span>{x.text}</span><small>{x.note}</small>
        </button>
      )))}
    </div>,
    document.querySelector('dialog[open]') ?? document.body,
  );
}

interface Props extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'onClick'> { items: Item[]; label: string; search?: string; children: ReactNode }

export function MenuButton({ items, label, search, children, ...rest }: Props) {
  const button = useRef<HTMLButtonElement>(null);
  const [at, setAt] = useState<Spot | null>(null);
  const open = () => { if (!at) setAt(button.current!.getBoundingClientRect()); };
  return (
    <>
      <button
        ref={button} type="button" aria-haspopup="menu" aria-expanded={!!at} aria-label={label} {...rest} onClick={open}
        onKeyDown={(e) => { if (e.key === 'ArrowDown') { e.preventDefault(); e.stopPropagation(); open(); } }}
      >{children}</button>
      {at && <MenuPanel items={items} at={at} label={label} search={search} onClose={(refocus) => { setAt(null); if (refocus) giveBack(button.current); }} />}
    </>
  );
}
