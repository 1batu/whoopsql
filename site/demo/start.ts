import './session';
import { handle } from '../../ui/src/mock';
import { mac } from '../../ui/src/i18n';
import type { Change, Plan, RunResult } from '../../ui/src/api';

/** What the page around the program can do with it. */
export interface Demo {
  run: (table: string, sql: string) => Promise<{ rows: number; change: string }>;
  onUndo?: (change: string) => void;
}
declare global { interface Window { demo?: Demo } }

// The program is the real one. Only its server is replaced, by the sample one in ui/src/mock.ts.
const real = window.fetch;
let leaving = false;
// Runs before the program's own question about unsaved changes, which it has already asked by then.
addEventListener('beforeunload', (e) => { if (leaving) e.stopImmediatePropagation(); });
window.fetch = async (input, init) => {
  if (typeof input !== 'string' || !input.startsWith('/api/')) return real(input, init);
  init?.signal?.throwIfAborted();
  // There is nothing to connect to here, so leaving starts over.
  if (input === '/api/disconnect') { leaving = true; location.reload(); return new Promise(() => {}); }
  const res = await handle(init?.method ?? 'GET', input.slice(4), init?.body ? JSON.parse(init.body as string) : undefined);
  const undo = input.match(/^\/api\/changes\/(\w+)\/undo$/);
  // Told when the button turns green, not while it still spins.
  if (undo && res.ok && (await res.clone().json()).applied) setTimeout(() => window.demo?.onUndo?.(undo[1]), 450);
  init?.signal?.throwIfAborted();
  return res;
};

async function ask<T>(path: string, body: unknown): Promise<T> {
  const res = await handle('POST', path, body);
  if (!res.ok) throw new Error((await res.json()).error.code);
  return res.json();
}

window.demo = {
  async run(table, sql) {
    const db = 'shop';
    const { planId, statements: [s] } = await ask<Plan>('/plan', { db, sql });
    const done = await ask<RunResult>('/run', { db, planId, statementId: s.id, withUndo: s.undoable, accepted: true });
    document.querySelector<HTMLElement>(`.t[title="${table}"]`)?.click();
    // The program's own shortcut for reading everything again.
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'r', metaKey: mac, ctrlKey: !mac }));
    return { rows: done.affected ?? 0, change: done.changeId as Change['id'] };
  },
};

if (parent !== window) {
  // A frame adds its steps to the history of the page around it, and there Back has to leave the page.
  // So the program counts its steps in place, and the browser never sees more than one.
  const put = history.replaceState.bind(history);
  history.pushState = (state) => put(state, '');
  history.go = (by = 0) => {
    put({ cover: (Number(history.state?.cover) || 0) + by }, '');
    setTimeout(() => dispatchEvent(new PopStateEvent('popstate', { state: history.state })));
  };
}

await import('../../ui/src/main');
await import('./demo.css');

const page = document.documentElement;
if (parent === window) {
  const bar = document.querySelector<HTMLElement>('.bar')!;
  // The language is chosen in the program, which then marks the document with it.
  const say = () => {
    const tr = page.lang === 'tr';
    bar.querySelector('p')!.textContent = tr ? 'Bunlar örnek veri. Sayfayı yenileyince başa döner.' : 'This is sample data. Reload the page to start over.';
    bar.querySelector('a')!.textContent = tr ? 'Tanıtım sayfasına dön' : 'Back to the website';
  };
  bar.hidden = false;
  page.style.setProperty('--top', `${bar.offsetHeight}px`);
  say();
  new MutationObserver(say).observe(page, { attributeFilter: ['lang'] });
} else {
  // On the page the wheel moves the page. Whoever presses on a table or a list wants to move that instead.
  const hold = (on: boolean) => page.classList.toggle('held', on);
  hold(true);
  addEventListener('pointerdown', (e) => { if (e.pointerType !== 'touch') hold(!(e.target as Element).closest('main .pane, .side nav')); }, true);
  // A finger that moves the page also starts with a press, so only a finished tap counts. After Undo the page goes on moving.
  addEventListener('click', (e) => { if ((e as PointerEvent).pointerType === 'touch') hold(!!(e.target as Element).closest('.undobar')); }, true);
  addEventListener('blur', () => hold(true));
}
