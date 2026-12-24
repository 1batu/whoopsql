// Takes the pictures of the page and the READMEs from the running demo: node shots.mjs [refuse,edit,history,filter,undo,share]
// Needs `vite preview` on port 8320, Chrome, and ffmpeg for the moving one. CHROME can hold another path to Chrome.
import { execFileSync, spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const CHROME = process.env.CHROME ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const out = new URL('../docs/media/', import.meta.url).pathname;
const profile = mkdtempSync(join(tmpdir(), 'whoopsql-shots-'));
const wait = (ms) => new Promise((r) => setTimeout(r, ms));

const chrome = spawn(CHROME, ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`, '--hide-scrollbars', '--no-first-run', 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] });
const port = await new Promise((done) => { let text = ''; chrome.stderr.on('data', (d) => { const m = (text += d).match(/127\.0\.0\.1:(\d+)/); if (m) done(m[1]); }); });
const [tab] = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).filter((x) => x.type === 'page');
const socket = new WebSocket(tab.webSocketDebuggerUrl);
await new Promise((r) => { socket.onopen = r; });
const waiting = new Map();
/** Pictures of a recording, while there is one. */
let frames;
socket.onmessage = (e) => { const m = JSON.parse(e.data); 
  // Leaving a page with unsaved edits asks first, and everything waits for the answer.
  if (m.method === 'Page.screencastFrame') {
    frames?.push({ at: m.params.metadata.timestamp, data: m.params.data });
    send('Page.screencastFrameAck', { sessionId: m.params.sessionId });
  }
  if (m.method === 'Page.javascriptDialogOpening') send('Page.handleJavaScriptDialog', { accept: true });
  waiting.get(m.id)?.(m); waiting.delete(m.id); };
let last = 0;
const send = (method, params = {}) => new Promise((done, stop) => {
  waiting.set(++last, (m) => (m.error ? stop(new Error(`${method}: ${m.error.message}`)) : done(m.result)));
  socket.send(JSON.stringify({ id: last, method, params }));
});
const run = async (expression) => {
  const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? expression);
  return r.result.value;
};

/** The box of the last visible element with this selector and text, or of another one by its place. */
const box = async (selector, text = '', nth = -1) => {
  const b = await run(`(() => { const e = [...document.querySelectorAll(${JSON.stringify(selector)})].filter((x) => x.offsetParent && (x.innerText + (x.ariaLabel ?? '')).includes(${JSON.stringify(text)})).at(${nth}); if (!e) return null; const r = e.getBoundingClientRect(); return { x: r.x, y: r.y, width: r.width, height: r.height }; })()`);
  if (!b) throw new Error(`Nothing like ${selector} ${text}`);
  return b;
};
const click = async (selector, text, { button = 'left', count = 1, nth = -1 } = {}) => {
  const b = await box(selector, text, nth);
  const at = { x: b.x + b.width / 2, y: b.y + b.height / 2, button };
  for (let n = 1; n <= count; n++) for (const type of ['mousePressed', 'mouseReleased']) await send('Input.dispatchMouseEvent', { type, ...at, clickCount: n });
  await wait(700);
};
const type = (text) => send('Input.insertText', { text });

const key = async (name, code, more = {}) => { for (const kind of ['keyDown', 'keyUp']) await send('Input.dispatchKeyEvent', { type: kind, key: name, code: name, windowsVirtualKeyCode: code, ...more }); await wait(400); };
const cell = (row, column) => `.pane:not(.away) .grid-row:nth-child(${row}) > div:nth-child(${column})`;
const edit = async (at, text) => {
  await click(at, '', { count: 2 });
  await key('a', 65, { commands: ['selectAll'] });
  await type(text);
  await key('Enter', 13);
};

const WORDS = {
  en: { newQuery: 'New query', run: 'Run', save: 'Save', history: 'History', all: 'Whole history', only: 'Filter by this value', copy: 'Duplicate' },
  tr: { newQuery: 'Yeni sorgu', run: 'Çalıştır', save: 'kaydet', history: 'Geçmiş', all: 'Bütün geçmiş', only: 'Bu değere göre süz', copy: 'Satırı çoğalt' },
};
const sheet = () => box('.app > main');
/** What to do before the picture, and which part of the window it shows. */
const SHOTS = {
  refuse: { size: [912, 650], clip: sheet, async take(t) {
    await click('button', t.newQuery);
    await click('.cm-content');
    await type('DELETE FROM customers\nWHERE id = 5');
    await click('button', t.run);
    await wait(600);
  } },
  edit: { size: [1240, 720], async take(t) {
    await click('.t[title=products]');
    await edit(cell(3, 3), '16.90');
    await edit(cell(6, 2), 'Frame, olive');
    await click(cell(9, 2));
    await key('Backspace', 8);
    await click('button', t.save);
    await wait(600);
  } },
  history: { size: [1240, 720], async take(t) {
    await click('button', t.history);
    await click('button', t.all);
    await click('.event', 'mehmet@', { nth: 0 });
  } },
  filter: { size: [1040, 720], clip: sheet, async take(t) {
    await click(cell(18, 4), '', { button: 'right' });
    await click('[role=menuitem]', t.only);
    for (let n = 0; n < 2; n++) await click('.grid-head button', 'total');
  } },
};

/** The first screen of the page, from Run to Undo, as a GIF. */
async function undo() {
  const [width, height] = [1100, 660];
  await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
  await send('Page.navigate', { url: 'http://127.0.0.1:8320/' });
  await wait(500);
  await run(`localStorage.setItem('lang', 'en'); localStorage.setItem('theme', 'light')`);
  await send('Page.navigate', { url: 'http://127.0.0.1:8320/' });
  await wait(2500);
  // A recording has no pointer of its own.
  await run(`document.querySelector('.first').style.minHeight = '100svh'; document.body.insertAdjacentHTML('beforeend', '<svg id="hand" width="22" height="30" viewBox="0 0 22 30" style="position:fixed;z-index:9;pointer-events:none;left:0;top:0;transform:translate(640px,380px);transition:transform .7s cubic-bezier(.4,0,.2,1)"><path d="M2 2v20l5-4.500 3.500 8 3.500-1.500-3.500-8h7z" fill="#000" stroke="#fff" stroke-width="1.500"/></svg>')`);
  const press = async (x, y) => {
    await run(`document.getElementById('hand').style.transform = 'translate(${x}px, ${y}px)'`);
    await wait(1000);
    for (const type of ['mousePressed', 'mouseReleased']) await send('Input.dispatchMouseEvent', { type, x, y, button: 'left', clickCount: 1 });
  };
  const middle = (path) => run(`(() => { const r = ${path}.getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; })()`);
  frames = [];
  await send('Page.startScreencast', { format: 'png' });
  await wait(900);
  await press(...await middle(`document.getElementById('run')`));
  await wait(1500);
  await press(...await middle(`document.getElementById('app').contentDocument.querySelector('.undobar button')`));
  await wait(3200);
  await send('Page.stopScreencast');
  // Frames only come when something moves, so each one stays until the next.
  const list = frames.map((f, i) => {
    writeFileSync(join(profile, `${i}.png`), Buffer.from(f.data, 'base64'));
    return `file '${i}.png'\nduration ${Math.max(.01, (frames[i + 1]?.at ?? f.at + 1.5) - f.at).toFixed(3)}\n`;
  });
  writeFileSync(join(profile, 'list.txt'), `${list.join('')}file '${frames.length - 1}.png'\n`);
  execFileSync('ffmpeg', ['-y', '-loglevel', 'error', '-f', 'concat', '-i', join(profile, 'list.txt'), '-vf', 'fps=20,split[a][b];[a]palettegen=stats_mode=full[p];[b][p]paletteuse=dither=none:diff_mode=rectangle', join(out, 'undo.gif')]);
}

/** What a link to the page shows elsewhere. Large, because it is mostly seen small. */
async function share() {
  await send('Emulation.setDeviceMetricsOverride', { width: 1200, height: 630, deviceScaleFactor: 1, mobile: false });
  await send('Page.navigate', { url: 'about:blank' });
  const logo = readFileSync(new URL('../ui/src/assets/whoopsql.svg', import.meta.url), 'utf8');
  const html = `<style>
    * { box-sizing: border-box; margin: 0; }
    body { display: flex; flex-direction: column; justify-content: space-between; height: 630px; padding: 68px 76px 72px; font-family: -apple-system, system-ui, sans-serif; color: #f5f5f7; background: #141416; -webkit-font-smoothing: antialiased; }
    svg { display: block; width: 250px; height: auto; }
    h1 { font-size: 104px; line-height: 108px; font-weight: 650; letter-spacing: -.032em; }
    p { display: flex; align-items: center; justify-content: space-between; height: 104px; padding: 0 14px 0 40px; border-radius: 52px; font: 34px ui-monospace, Menlo, monospace; background: #222225; box-shadow: inset 0 0 0 1px #ffffff24; }
    b { padding: 0 44px; border-radius: 38px; font: 600 32px/76px -apple-system, system-ui, sans-serif; background: #0a7aff; }
  </style>${logo}<h1>Forgot the WHERE?<br>Undo it.</h1><p>DELETE FROM orders<b>Undo</b></p>`;
  await run(`document.body.innerHTML = ${JSON.stringify(html)}`);
  const { data } = await send('Page.captureScreenshot', { format: 'png' });
  writeFileSync(new URL('./public/share.png', import.meta.url), Buffer.from(data, 'base64'));
}

try {
  await send('Page.enable');
  const only = process.argv[2]?.split(',');
  const asked = (name) => !only || only.includes(name);
  if (asked('undo')) await undo();
  if (asked('share')) await share();
  let old;
  for (const [name, shot] of Object.entries(SHOTS).filter(([n]) => asked(n))) {
    for (const lang of (process.env.LANGS ?? 'en,tr').split(',')) for (const theme of (process.env.THEMES ?? 'light,dark').split(',')) {
      const [width, height] = shot.size;
      await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 2, mobile: false });
      if (old) await send('Page.removeScriptToEvaluateOnNewDocument', { identifier: old });
      old = (await send('Page.addScriptToEvaluateOnNewDocument', { source: `localStorage.setItem('lang', '${lang}'); localStorage.setItem('theme', '${theme}');` })).identifier;
      await send('Page.navigate', { url: 'http://127.0.0.1:8320/demo/index.html' });
      await wait(1800);
      await run(`document.querySelector('.bar').remove(); document.documentElement.style.setProperty('--top', '0px')`);
      await shot.take(WORDS[lang]);
      const clip = shot.clip ? { ...(await shot.clip()), scale: 1 } : undefined;
      const { data } = await send('Page.captureScreenshot', { format: 'webp', quality: 82, clip });
      writeFileSync(join(out, `${name}-${lang}-${theme}.webp`), Buffer.from(data, 'base64'));
    }
  }
} finally {
  // A polite close would wait for an answer about unsaved edits.
  chrome.kill('SIGKILL');
  await new Promise((r) => chrome.once('exit', r));
  rmSync(profile, { recursive: true, force: true, maxRetries: 3 });
}
