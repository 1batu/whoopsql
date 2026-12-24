import { useLayoutEffect, useRef, useState, type ButtonHTMLAttributes } from 'react';
import { Check, LoaderCircle, type LucideIcon } from 'lucide-react';
import { toApiError, type ApiError } from './api';
import { useText } from './i18n';

export const pause = (ms: number) => new Promise((r) => setTimeout(r, ms));
const calm = matchMedia('(prefers-reduced-motion: reduce)');
/** How long a finished undo is shown before it goes away. */
export const STAY = 1200;
type Face = 'idle' | 'busy' | 'done' | 'failed';

/** One soft ring from the undo button across the screen, and then a green light at its edges when everything came back. Only undo has them. */
export function wave(whole: boolean) {
  if (calm.matches) return;
  if (whole) {
    const light = document.createElement('div');
    light.className = 'light';
    document.body.append(light);
    // It waits until the ring has faded, because blue and green together turn into turquoise.
    light.animate([{ opacity: 0 }, { opacity: 1, offset: .4 }, { opacity: 0 }], { delay: 360, duration: 700, easing: 'ease-in-out' }).onfinish = () => light.remove();
  }
  const from = document.querySelector('.btn.undo[aria-busy]')?.getBoundingClientRect();
  if (!from) return;
  const el = document.createElement('div');
  const [x, y] = [from.left + from.width / 2, from.top + from.height / 2];
  el.className = 'wave';
  el.style.left = `${x}px`;
  el.style.top = `${y}px`;
  document.body.append(el);
  const far = Math.hypot(Math.max(x, innerWidth - x), Math.max(y, innerHeight - y)) / 160;
  el.animate([{ transform: 'scale(.1)', opacity: 1 }, { opacity: .8, offset: .6 }, { transform: `scale(${far})`, opacity: 0 }], { duration: 380, easing: 'cubic-bezier(.3,.5,.5,1)' }).onfinish = () => el.remove();
}

interface Props extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'onClick' | 'onError' | 'children'> {
  kind: 'prime' | 'second' | 'undo' | 'forever';
  icon: LucideIcon;
  label: string;
  busy: string;
  /** Left out when the success is seen somewhere else, such as rows coming back. */
  done?: string;
  /** Returning false means nothing was started. */
  action: () => Promise<unknown>;
  /** Called with null when a new attempt starts, so an old reason does not linger. */
  onError: (e: ApiError | null) => void;
  onDone?: () => void;
}

/** The one button for work that takes time. A quick answer shows no indicator at all, except for undo, which always shows its steps. */
export function Button({ kind, icon: Icon, label, busy, done, action, onError, onDone, className = '', ...rest }: Props) {
  const [face, setFace] = useState<Face>('idle');
  const [working, setWorking] = useState(false);
  const [was, setWas] = useState('');
  const lock = useRef(false);
  const icon = useRef<HTMLSpanElement>(null);
  const text = useRef<HTMLSpanElement>(null);
  const left = useRef<number | null>(null);
  const old = useRef({ left: 0, width: 0 });
  const t = useText();
  const undo = kind === 'undo';
  const words = { idle: label, busy, done: done ?? label, failed: t.retry };
  const run = useRef(0);

  function turn(to: Face, from: Face) {
    left.current = icon.current?.getBoundingClientRect().left ?? null;
    if (text.current) old.current = { left: text.current.offsetLeft, width: text.current.offsetWidth };
    if (!calm.matches) setWas(words[from]);
    setFace(to);
  }
  // The words change length, so the icon glides to its new place instead of jumping.
  useLayoutEffect(() => {
    if (left.current === null || calm.matches) return;
    const dx = left.current - icon.current!.getBoundingClientRect().left;
    left.current = null;
    // The new words start somewhere else. The old ones fade where they were read, or they would jump out of the button.
    const gone = text.current!.querySelector<HTMLElement>('.was');
    if (gone) Object.assign(gone.style, { left: `${old.current.left - text.current!.offsetLeft}px`, width: `${old.current.width}px`, maxWidth: 'none' });
    if (dx) icon.current!.animate([{ translate: `${dx}px 0` }, { translate: '0 0' }], { duration: 160, easing: 'cubic-bezier(.2,.8,.2,1)' });
  }, [face]);

  async function press() {
    if (lock.current) return;
    lock.current = true;
    const mine = ++run.current;
    onError(null);
    if (face === 'failed') setFace('idle');
    setWorking(true);
    let since = 0;
    const show = () => { since = performance.now(); turn('busy', 'idle'); };
    const late = undo ? undefined : setTimeout(show, 200);
    if (undo) show();
    let failure: ApiError | null = null;
    let result: unknown;
    try { result = await action(); } catch (e) { failure = toApiError(e); }
    clearTimeout(late);
    // An indicator that only flashes is worse than none.
    if (since && result !== false) await pause(Math.max(0, 400 - (performance.now() - since)));
    const from = since ? 'busy' : 'idle';
    setWorking(false);
    if (!failure && done && (undo ? result === true : result !== false)) {
      turn('done', from);
      if (undo) {
        // There is nothing left to press here, so it stays done until its owner takes it away.
        await pause(STAY);
        onDone?.();
        return;
      }
      // Only a button that is about to close something stays closed itself. Others can be pressed again at once.
      if (!onDone) lock.current = false;
      // What closes with the button waits only until the check mark has been seen.
      await pause(onDone ? 450 : 900);
      if (run.current !== mine) return;
      onDone?.();
      turn('idle', 'done');
    } else {
      if (failure) turn('failed', from);
      else if (since) turn('idle', from);
      if (result === false) setWas('');
      if (failure) onError(failure);
      else if (result !== false) onDone?.();
    }
    lock.current = false;
  }

  return (
    <button type="button" {...rest} className={`btn ${kind} ${className}${face === 'done' ? ' swell' : face === 'busy' ? ' tight' : ''}`} aria-busy={working || undefined} onClick={press}>
      {[label, busy, done, t.retry].map((x) => x && <span key={x} className="room" aria-hidden="true">{x}</span>)}
      <span className="face">
        <span ref={icon} className="ic" key={face}>
          {face === 'busy' ? <LoaderCircle size={16} className="ring" /> : face === 'done' ? <Check size={16} className="tick" /> : <Icon size={16} />}
        </span>
        <span ref={text} className="words">
          {was && <span className="was" aria-hidden="true" onAnimationEnd={() => setWas('')}>{was}</span>}
          <span key={face} className={was ? 'now' : ''} aria-live="polite">{words[face]}</span>
        </span>
      </span>
    </button>
  );
}
