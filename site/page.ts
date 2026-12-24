import type { Demo } from './demo/start';
import { alts, tr } from './tr';

type Frame = Window & { demo?: Demo };
type Lang = 'en' | 'tr';
type Text = Record<'ready' | 'broken' | 'dark' | 'light' | 'other', string> & Record<'gone' | 'back', (n: string) => string>;

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const all = <T extends HTMLElement>(selector: string) => [...document.querySelectorAll<T>(selector)];
/** What only this script says. The rest is in index.html and tr.ts. */
const lines: Record<Lang, Text> = {
  en: {
    dark: 'Dark', light: 'Light', other: 'Türkçe',
    ready: 'This is sample data. Go ahead.',
    gone: (n) => `${n} orders are gone. Now press Undo, below the table.`,
    back: (n) => `All ${n} orders are back. In your own work it asks first when there is no WHERE.`,
    broken: 'That did not work on the sample data. Reload the page to start over.',
  },
  tr: {
    dark: 'Koyu', light: 'Açık', other: 'English',
    ready: 'Bunlar örnek veri. Çekinmeyin.',
    gone: (n) => `${n} sipariş gitti. Şimdi altta Geri al’a basın.`,
    back: (n) => `${n} siparişin hepsi geri geldi. Gerçek kullanımda WHERE yoksa program önce size sorar.`,
    broken: 'Örnek veride bu işlem olmadı. Baştan başlamak için sayfayı yenileyin.',
  },
};
const shots = import.meta.glob<string>('../docs/media/*-*-*.webp', { eager: true, query: '?url', import: 'default' });
const words = all('[data-t]').map((el) => ({ el, en: el.innerHTML, tr: tr[el.dataset.t!] }));
const pictures = all<HTMLImageElement>('[data-shot]').map((el) => ({ el, name: el.dataset.shot!, en: el.alt, tr: alts[el.dataset.shot!] }));
const guides = all<HTMLAnchorElement>('[data-tr]').map((el) => ({ el, en: el.href, tr: el.href.replace(/README\.md#.*/, `README.tr.md#${el.dataset.tr}`) }));

const frame = $<HTMLIFrameElement>('app');
const run = $<HTMLButtonElement>('run');
const system = matchMedia('(prefers-color-scheme: dark)');
// The program keeps its language and theme under the same names, so both always agree.
const stored = (key: string) => { try { return localStorage.getItem(key); } catch { return null; } };
const store = (key: string, value: string) => { try { localStorage.setItem(key, value); } catch { /* It only is not remembered. */ } };

let lang: Lang = stored('lang') === 'tr' ? 'tr' : 'en';
let state: 'ready' | 'gone' | 'back' | 'broken' = 'ready';
let rows = 0;
/** The delete that Run made. Other undos in the program are not this story. */
let change = '';

function draw() {
  const t = lines[lang];
  const theme = stored('theme') ?? 'auto';
  const dark = theme === 'dark' || (theme !== 'light' && system.matches);
  const line = t[state];
  document.documentElement.lang = lang;
  document.documentElement.dataset.theme = theme;
  if (frame.contentDocument) frame.contentDocument.documentElement.dataset.theme = theme;
  for (const x of words) x.el.innerHTML = x[lang];
  for (const x of guides) x.el.href = x[lang];
  for (const x of pictures) {
    x.el.alt = x[lang];
    x.el.src = shots[`../docs/media/${x.name}-${lang}-${dark ? 'dark' : 'light'}.webp`];
  }
  $('lang').textContent = t.other;
  $('lang').lang = lang === 'tr' ? 'en' : 'tr';
  $('theme').textContent = dark ? t.light : t.dark;
  $('status').textContent = typeof line === 'string' ? line : line(rows.toLocaleString(lang));
  run.ariaDisabled = String(state === 'gone');
}

function start() {
  state = 'ready';
  run.disabled = true;
  frame.src = 'demo/index.html';
}
/** The program begins under the words, however many lines they take. */
const place = () => frame.contentDocument?.documentElement.style.setProperty('--top', `${$('top').offsetHeight}px`);

frame.onload = () => {
  const demo = (frame.contentWindow as Frame).demo;
  if (!demo) return;
  // The program also loads again by itself, after Disconnect.
  state = 'ready';
  demo.onUndo = (id) => { if (id === change) { state = 'back'; draw(); } };
  run.disabled = false;
  place();
  draw();
};
run.onclick = async () => {
  if (state === 'gone') return;
  try {
    const done = await (frame.contentWindow as Frame).demo!.run('orders', 'DELETE FROM orders');
    [state, rows, change] = ['gone', done.rows, done.change];
  } catch { state = 'broken'; }
  draw();
};
$('lang').onclick = () => {
  lang = lang === 'tr' ? 'en' : 'tr';
  store('lang', lang);
  start();
  draw();
};
$('theme').onclick = () => {
  const now = stored('theme');
  store('theme', now === 'dark' || (now !== 'light' && system.matches) ? 'light' : 'dark');
  draw();
};
system.onchange = draw;
// Only the program inside the frame, or another tab, gets here.
addEventListener('storage', () => { lang = stored('lang') === 'tr' ? 'tr' : 'en'; draw(); });
new ResizeObserver(place).observe($('top'));

for (const id of ['lang', 'theme', 'try', 'app']) $(id).hidden = false;
start();
draw();
