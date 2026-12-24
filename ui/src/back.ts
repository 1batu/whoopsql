import { useEffect, useRef } from 'react';
import { useNarrow } from './narrow';

/** What covers the page now, the newest last. A closer returns false while it has to stay. */
const open: { close: () => unknown }[] = [];
let moving = false;
// Each cover has one step in the browser's history, and the step knows its own number.
const steps = () => Number(history.state?.cover) || 0;

function settle() {
  if (moving) return;
  while (steps() < open.length) history.pushState({ cover: steps() + 1 }, '');
  // Moving takes a moment, and nothing may be added to the history before it ends.
  if (steps() > open.length) { moving = true; history.go(open.length - steps()); }
}
addEventListener('popstate', () => {
  if (moving) moving = false;
  else if (open.length > steps()) {
    // What is typed in a field is finished when the field is left.
    (document.activeElement as HTMLElement | null)?.blur();
    while (open.length > steps() && open.at(-1)!.close() !== false) open.pop();
  }
  settle();
});
// Reloading keeps the steps but not what they belonged to.
settle();

/** On a phone, going back closes this before it leaves the page. */
export function useBack(shown: boolean, close: () => unknown) {
  const latest = useRef(close);
  latest.current = close;
  const on = useNarrow() && shown;
  useEffect(() => {
    if (!on) return;
    const me = { close: () => latest.current() };
    open.push(me);
    settle();
    return () => { const at = open.indexOf(me); if (at >= 0) open.splice(at, 1); settle(); };
  }, [on]);
}
