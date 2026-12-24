import { useCallback, useEffect, useRef, useState, type CSSProperties, type KeyboardEvent as ReactKey } from 'react';
import wordmark from './assets/whoopsql.svg?raw';
import { ChevronsUpDown, Database, DoorOpen, Eye, PanelLeft, PanelRight, Download, History as Clock, Plus, Save as Disk, Search, Languages, ListFilter, LockOpen, LogOut, RefreshCw, Settings as Gear, SquarePen, SquareTerminal, SunMoon, Table2 } from 'lucide-react';
import { api, setSignedOutHandler, toApiError, type ApiError, type Auth, type Session, type TableInfo } from './api';
import { Connect, SignIn } from './Connect';
import { countEdits, noEdits, type Edits } from './edits';
import { Discard } from './Save';
import { Timeline } from './Timeline';
import { EmptyState } from './Empty';
import { History } from './History';
import { detailsKey, errorText, findKey, mac, TextContext, texts, useText, type Lang } from './i18n';
import { useBack } from './back';
import { MenuButton } from './Menu';
import { useNarrow } from './narrow';
import { Palette, type Command } from './Palette';
import { Query } from './Query';
import { Settings, type Look } from './Settings';
import { Split } from './Split';
import { isView, TableView, type OpenTable, type Slots, type Undone } from './Table';
import { Tabs } from './Tabs';
import { UndoBar } from './UndoBar';
import { useLoad, useStored } from './useLoad';

// The two rings in the middle of the logo, seen through a smaller window.
const rings = wordmark.replace(/viewBox="[^"]*"/, 'viewBox="219 54 130 92"');

const SYSTEM = ['information_schema', 'mysql', 'performance_schema', 'sys', '_whoopsql'];

export function App() {
  const [lang, setLang] = useStored('lang', 'en');
  const [theme, setTheme] = useStored('theme', 'auto');
  const [session, setSession] = useState<Session | null | undefined>(undefined);
  const [database, setDatabase] = useState('');
  const [auth, setAuth] = useState<Auth | null>(null);
  const [error, setError] = useState<ApiError | null>(null);
  const t = texts[lang as Lang] ?? texts.en;
  const look: Look = { lang: t.locale as Lang, setLang, theme, setTheme };

  useEffect(() => { document.documentElement.lang = t.locale; }, [t]);
  useEffect(() => { document.documentElement.dataset.theme = theme; }, [theme]);

  function check() {
    setError(null);
    api.auth().then(async (a) => {
      setAuth(a);
      // Not connected yet is the usual start, not a failure.
      setSession(a.authenticated ? await api.session().catch((e) => { if (toApiError(e).status === 401) return null; throw e; }) : null);
    }).catch((e) => setError(toApiError(e)));
  }
  useEffect(() => {
    setSignedOutHandler(check);
    check();
  }, []);

  return (
    <TextContext value={t}>
      {error && <EmptyState title="WhoopSQL" text={errorText(t, error)}><button className="btn second" onClick={check}>{t.retry}</button></EmptyState>}
      {!error && session === null && auth && !auth.authenticated && (auth.mode === 'password'
        ? <SignIn look={look} onDone={check} />
        : <EmptyState title="WhoopSQL" text={t.errors.unauthorized} />)}
      {!error && session === null && auth?.authenticated && <Connect look={look} defaults={auth.defaults} onConnect={(s, name) => { setDatabase(name); setSession(s); }} />}
      {session && <Workspace session={session} database={database} look={look} onLeave={() => { sessionStorage.removeItem('work'); check(); }} canSignOut={auth?.mode === 'password'} />}
    </TextContext>
  );
}

/** A loose tab is replaced by the next table you click. Working in it or double-clicking keeps it. */
type Tab = { id: number; db: string } & ({ table: string; loose: boolean; where?: { column: string; value: string }[]; turn?: number; edits?: Edits } | { table: null; history?: undefined; n: number; sql: string } | { table: null; history: true; n: 0 });
interface Work { who: string; db: string; tabs: Tab[]; active: number }

/** A connection that timed out gives the same person their unsaved work back, and nobody else. */
function readWork(database: string, who: string): Work {
  try {
    const work = JSON.parse(sessionStorage.getItem('work')!);
    if (work?.who === who) return work;
  } catch { /* A damaged record only costs the open tabs. */ }
  return { who, db: database, tabs: [], active: 0 };
}

function Workspace({ session, database, look, canSignOut, onLeave }: { session: Session; database: string; look: Look; canSignOut: boolean; onLeave: () => void }) {
  const t = useText();
  const [work, setWork] = useState(() => readWork(database, `${session.user} ${session.server}`));
  const { db, tabs, active } = work;
  /** Rows read before the version in `changed` may no longer be true. A plain refresh changes nothing. */
  const [{ version, changed }, setVersion] = useState({ version: 0, changed: 0 });
  const [undone, setUndone] = useState<Undone | null>(null);
  const [locked, setLocked] = useState<number[]>([]);
  const [side, setSide] = useStored('side', '232');
  // On a phone these two cover the table, so they open only when asked for and what was chosen on a wide screen is kept.
  const narrow = useNarrow();
  const wide = { details: useStored('details', 'off'), list: useStored('list', 'on') };
  const over = { details: useState('off'), list: useState(tabs.length ? 'off' : 'on') };
  const [details, setDetails] = (narrow ? over : wide).details;
  const [listOpen, setListOpen] = (narrow ? over : wide).list;
  useEffect(() => over.details[1]('off'), [active]);
  useBack(listOpen === 'on', () => setListOpen('off'));
  const toggleList = () => setListOpen(listOpen === 'on' ? 'off' : 'on');
  const [singleKeys, setSingleKeys] = useStored('singleKeys', 'on');
  const [leaveError, setLeaveError] = useState<ApiError | null>(null);
  const [dialog, setDialog] = useState<'find' | 'settings' | null>(null);
  const [past, setPast] = useState(false);
  const [shownChange, setShownChange] = useState('');
  /** A tab with unsaved changes that is about to close, 'all' when disconnecting, or 'out' when signing out. */
  const [leaving, setLeaving] = useState<number | 'all' | 'out' | null>(null);
  // The open table fills these two places of the top bar.
  const [slots, setSlots] = useState<Slots>({ head: null, wait: null, tools: null });
  const headSlot = useCallback((head: HTMLElement | null) => setSlots((s) => ({ ...s, head })), []);
  const toolSlot = useCallback((tools: HTMLElement | null) => setSlots((s) => ({ ...s, tools })), []);
  const waitSlot = useCallback((wait: HTMLElement | null) => setSlots((s) => ({ ...s, wait })), []);
  const nav = useRef<HTMLElement>(null);
  const tab = tabs.find((x) => x.id === active);

  useEffect(() => {
    // Very long unsaved values may not fit. They stay in the open page, and closing it still asks.
    try { sessionStorage.setItem('work', JSON.stringify(work)); } catch { /* see above */ }
  }, [work]);
  const editsOf = (x: Tab) => (x.table === null ? 0 : countEdits(x.edits));
  const unsaved = tabs.reduce((n, x) => n + editsOf(x), 0);
  useEffect(() => {
    if (!unsaved) return;
    const ask = (e: BeforeUnloadEvent) => e.preventDefault();
    addEventListener('beforeunload', ask);
    return () => removeEventListener('beforeunload', ask);
  }, [unsaved > 0]);

  const databases = useLoad((s) => api.databases(s), [version]);
  const names = databases.data?.map((d) => d.name) ?? [];
  const known = names.includes(db);
  const tables = useLoad(async (s) => (known ? { db, list: await api.tables(db, s) } : undefined), [db, known, version]);
  const listOf = (name: string) => (tables.data?.db === name ? tables.data.list : undefined);

  useEffect(() => {
    if (names.length && !known) setWork((w) => ({ ...w, db: names.find((n) => !SYSTEM.includes(n)) ?? names[0] }));
  }, [databases.data, known]);

  useEffect(() => {
    if (!undone) return;
    const timer = setTimeout(() => setUndone(null), 1800 + undone.wait);
    return () => clearTimeout(timer);
  }, [undone]);

  const newId = (w: Work) => Math.max(0, ...w.tabs.map((x) => x.id)) + 1;
  const show = (id: number) => setWork((w) => ({ ...w, active: id }));
  const keepTab = (id: number) => setWork((w) => ({ ...w, tabs: w.tabs.map((x) => (x.id === id && x.table !== null ? { ...x, loose: false } : x)) }));

  const newTable = (w: Work, tab: { db: string; table: string; loose: boolean; where?: { column: string; value: string }[] }): Work => {
    // A linked row opens beside the table it was reached from, never over it.
    const loose = tab.where ? undefined : w.tabs.find((x) => x.table !== null && x.loose);
    const next: Tab = { ...tab, id: loose?.id ?? newId(w) };
    return { ...w, active: next.id, tabs: loose ? w.tabs.map((x) => (x === loose ? next : x)) : [...w.tabs, next] };
  };
  function openTable(table: string, keep: boolean) {
    setWork((w) => {
      const open = w.tabs.find((x) => x.table === table && x.db === w.db);
      if (open) return { ...w, active: open.id, tabs: keep ? w.tabs.map((x) => (x === open && x.table !== null ? { ...x, loose: false } : x)) : w.tabs };
      return newTable(w, { db: w.db, table, loose: !keep });
    });
  }
  const follow: OpenTable = (inDb, table, where) => setWork((w) => {
    const open = w.tabs.find((x) => x.table === table && x.db === inDb);
    if (!open || open.table === null) return newTable(w, { db: inDb, table, loose: false, where });
    if (!where) return { ...w, active: open.id };
    return { ...w, active: open.id, tabs: w.tabs.map((x) => (x === open ? { ...open, where, loose: false, turn: (open.turn ?? 0) + 1 } : x)) };
  });
  function openQuery(inDb: string, sql = '') {
    setWork((w) => {
      const id = newId(w);
      const n = Math.max(0, ...w.tabs.map((x) => (x.table === null ? x.n : 0))) + 1;
      return { ...w, active: id, tabs: [...w.tabs, { id, db: inDb, table: null, n, sql }] };
    });
  }
  function openHistory(change?: string) {
    // Asking for the same change again still has to bring it back into view.
    if (change) setShownChange(`${change} ${Date.now()}`);
    setWork((w) => {
      const open = w.tabs.find((x) => x.table === null && x.history);
      const id = open?.id ?? newId(w);
      return { ...w, active: id, tabs: open ? w.tabs : [...w.tabs, { id, db: w.db, table: null, history: true, n: 0 }] };
    });
  }
  function close(id: number, sure = false) {
    // A tab with a running command stays, because closing it would hide how the command ended.
    if (locked.includes(id)) return;
    if (!sure && tabs.some((x) => x.id === id && editsOf(x))) { setLeaving(id); return; }
    setWork((w) => {
      const at = w.tabs.findIndex((x) => x.id === id);
      const rest = w.tabs.filter((x) => x.id !== id);
      return { ...w, tabs: rest, active: w.active === id ? rest[Math.min(at, rest.length - 1)]?.id ?? 0 : w.active };
    });
  }
  const refresh = () => setVersion((v) => ({ ...v, version: v.version + 1 }));
  const wrote = () => setVersion((v) => ({ version: v.version + 1, changed: v.version + 1 }));
  const label = (x: Tab) => (x.table === null ? (x.history ? t.history : t.queryTab(x.n)) : x.db === db ? x.table : `${x.db}.${x.table}`);

  /** On a table this shows its own past below it. Anywhere else it opens the whole history. */
  const pastKey = () => { if (tab?.table != null && !narrow) setPast(!past); else openHistory(); };

  const keyState = useRef({ work, refresh, openQuery, pastKey, show, details, setDetails, toggleList, singleKeys, close });
  keyState.current = { work, refresh, openQuery, pastKey, show, details, setDetails, toggleList, singleKeys, close };
  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      const now = keyState.current;
      const command = mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
      if (command && !e.shiftKey && !e.altKey && 'kris'.includes(e.key)) {
        e.preventDefault();
        if (e.key === 'k') { if (!document.querySelector('dialog[open]')) setDialog('find'); }
        else if (e.key === 's') {
          // The cell being typed in is part of what gets saved.
          if ((document.activeElement as HTMLElement | null)?.closest('.data')) (document.activeElement as HTMLElement).blur();
          if (!document.querySelector('dialog[open]')) setTimeout(() => document.getElementById('save')?.click());
        } else if (e.key === 'r') now.refresh();
        else now.setDetails(now.details === 'on' ? 'off' : 'on');
        return;
      }
      const filter = document.getElementById('filter-toggle');
      if (command && !e.shiftKey && !e.altKey && e.key === 'f' && filter && !document.querySelector('dialog[open]')) {
        e.preventDefault();
        if (filter.ariaExpanded === 'true') document.querySelector<HTMLElement>('.cond :is(.values input, .cm-content, .pop)')?.focus();
        else filter.click();
        return;
      }
      if (now.singleKeys !== 'on' || e.ctrlKey || e.metaKey || e.altKey || e.defaultPrevented) return;
      if (document.querySelector('dialog[open]') || (e.target as HTMLElement).closest('input, textarea, [contenteditable=true]')) return;
      const at = Number(e.key);
      if (at >= 1 && now.work.tabs[at - 1]) now.show(now.work.tabs[at - 1].id);
      else if (e.key.toLowerCase() === 'n') now.openQuery(now.work.db);
      else if (e.key.toLowerCase() === 'h') now.pastKey();
      else if (e.key.toLowerCase() === 'l') now.toggleList();
      else if (e.key === '/') document.getElementById('find-rows')?.focus();
      else if (e.key.toLowerCase() === 'f') document.getElementById('filter-toggle')?.click();
      else if (e.key.toLowerCase() === 'u') document.getElementById('undo')?.focus();
      else if (e.key === '?') setDialog('settings');
      else return;
      e.preventDefault();
    }
    addEventListener('keydown', onKey);
    return () => removeEventListener('keydown', onKey);
  }, []);

  function onListKey(e: ReactKey) {
    if (e.key === 'Escape' && narrow) toggleList();
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    const all = [...nav.current!.querySelectorAll<HTMLElement>('li button')];
    const at = all.indexOf(document.activeElement as HTMLElement);
    all[Math.max(0, Math.min(all.length - 1, at + (e.key === 'ArrowDown' ? 1 : -1)))]?.focus();
    e.preventDefault();
  }

  async function leave(out = false) {
    try {
      await (out ? api.logout() : api.disconnect());
      onLeave();
    } catch (e) {
      setLeaveError(toApiError(e));
    }
  }

  const exposed = session.encrypted === false && session.remote;
  const problem = leaveError ?? databases.error ?? tables.error;
  const onUndone = (inDb: string, table: string, lit: number) => { setUndone({ version: version + 1, db: inDb, table, lit, wait: Math.max(0, lit - performance.now()) }); wrote(); };
  const [panelWidth, setPanelWidth] = useStored('panel', '320');
  const panel = { panelWidth: Number(panelWidth) || 320, onPanelWidth: (w: number) => setPanelWidth(String(w)), details: details === 'on', onDetails: (open: boolean) => setDetails(open ? 'on' : 'off') };
  const list = listOf(db);
  const groups: [string, TableInfo[]][] = [[t.tables, (list ?? []).filter((x) => !isView(x))], [t.views, (list ?? []).filter(isView)]];
  const current = tab?.db === db ? tab.table : null;
  const tabStop = list?.some((x) => x.name === current) ? current : groups.flatMap((g) => g[1])[0]?.name;
  const iconOf = (x: Tab) => (x.table === null ? (x.history ? Clock : SquareTerminal) : listOf(x.db)?.some((y) => y.name === x.table && isView(y)) ? Eye : Table2);

  const dark = look.theme === 'dark' || (look.theme === 'auto' && matchMedia('(prefers-color-scheme: dark)').matches);
  const commands = (): Command[] => [
    ...tabs.filter((x) => x.id !== active).map((x) => ({ group: t.openTabs, text: label(x), icon: iconOf(x), run: () => show(x.id) })),
    ...groups.flatMap(([group, items]) => items.map((x) => ({ group, text: x.name, icon: isView(x) ? Eye : Table2, note: x.rowsEstimate === null || isView(x) ? '' : t.num(x.rowsEstimate), run: () => openTable(x.name, true) }))),
    { group: t.commands, text: t.newQuery, icon: SquarePen, note: 'N', run: () => openQuery(db) },
    { group: t.commands, text: t.history, icon: Clock, run: () => openHistory() },
    ...(document.getElementById('save') ? [{ group: t.commands, text: t.keyWords.save, icon: Disk, note: mac ? '⌘S' : 'Ctrl+S', run: () => document.getElementById('save')?.click() }] : []),
    ...(document.getElementById('add-row') ? [{ group: t.commands, text: t.addRow, icon: Plus, run: () => document.getElementById('add-row')?.click() }] : []),
    ...(tab?.table != null ? [{ group: t.commands, text: t.filter, icon: ListFilter, note: 'F', run: () => document.getElementById('filter-toggle')?.click() },
      { group: t.commands, text: t.export, icon: Download, run: () => document.getElementById('export')?.click() }] : []),
    { group: t.commands, text: t.keyWords.details, icon: PanelRight, note: detailsKey, run: () => panel.onDetails(!panel.details) },
    { group: t.commands, text: t.keyWords.list, icon: PanelLeft, note: 'L', run: toggleList },
    { group: t.commands, text: t.keyWords.refresh, icon: RefreshCw, note: mac ? '⌘R' : 'Ctrl+R', run: refresh },
    { group: t.commands, text: dark ? t.lightTheme : t.darkTheme, icon: SunMoon, run: () => look.setTheme(dark ? 'light' : 'dark') },
    { group: t.commands, text: look.lang === 'tr' ? 'English' : 'Türkçe', icon: Languages, run: () => look.setLang(look.lang === 'tr' ? 'en' : 'tr') },
    { group: t.commands, text: t.settings, icon: Gear, note: '?', run: () => setDialog('settings') },
    ...names.filter((n) => n !== db).map((n) => ({ group: t.databases, text: n, icon: Database, run: () => setWork((w) => ({ ...w, db: n })) })),
  ];

  return (
    <div className={listOpen === 'on' ? 'app' : 'app listless'} style={{ '--side': `${Number(side) || 232}px`, '--panel-width': `${panel.panelWidth}px` } as CSSProperties}>
      <aside className="side" hidden={listOpen !== 'on'}>
        <MenuButton
          className="db" label={`${t.database}, ${db}`} aria-label={`${t.database}, ${db}${exposed ? `. ${t.notEncrypted}` : ''}`}
          items={[
            t.databases, ...names.map((n) => ({ text: n, checked: n === db, run: () => setWork((w) => ({ ...w, db: n })) })),
            ...(session.otherDatabasesHidden ? [t.databasesHidden] : []),
            ...(session.encrypted ? [t.encrypted] : []),
            null, { text: t.settings, icon: Gear, note: '?', run: () => setDialog('settings') },
            { text: t.disconnect, icon: LogOut, disabled: locked.length > 0, run: () => (unsaved ? setLeaving('all') : leave()) },
            ...(canSignOut ? [{ text: t.signOut, icon: DoorOpen, disabled: locked.length > 0, run: () => (unsaved ? setLeaving('out') : leave(true)) }] : []),
          ]}
        ><i className="oo" aria-hidden="true" dangerouslySetInnerHTML={{ __html: rings }} /><span><b>{db}</b><small><span title={session.user}>{session.user}</span>{exposed && <span title={t.notEncrypted}><LockOpen size={12} />{t.notEncryptedShort}</span>}</small></span><ChevronsUpDown size={16} /></MenuButton>
        <nav ref={nav} aria-label={t.tables} onKeyDown={onListKey}>
          {list?.length === 0 && <p className="quiet">{t.noTables}</p>}
          {groups.map(([title, items], g) => (g === 0 || items.length > 0) && (
            <section key={title}>
              <h2>{title}{g === 0 && <button aria-label={t.find} onClick={() => setDialog('find')}>{narrow ? <Search size={18} /> : <kbd>{findKey}</kbd>}</button>}</h2>
              <ul>
                {items.map((x) => (
                  <li key={x.name}>
                    <button
                      className={'t' + (x.name === current ? ' on' : '') + (undone?.db === db && undone.table === x.name ? ' back' : '')}
                      style={undone ? { animationDelay: `${undone.wait}ms` } : undefined}
                      aria-current={x.name === current ? 'page' : undefined} tabIndex={x.name === tabStop ? 0 : -1} title={x.name}
                      onClick={() => { openTable(x.name, false); if (narrow) setListOpen('off'); }} onDoubleClick={() => openTable(x.name, true)}
                    >{isView(x) ? <Eye size={16} /> : <Table2 size={16} />}<span>{x.name}</span><small>{isView(x) || x.rowsEstimate === null ? '' : t.num(x.rowsEstimate)}</small></button>
                  </li>
                ))}
              </ul>
            </section>
          ))}
        </nav>
        <Split label={t.listWidth} value={Number(side) || 232} min={168} max={480} onChange={(v) => setSide(String(v))} onShut={toggleList} />
      </aside>

      {narrow && listOpen === 'on' && <button className="shade" aria-label={t.close} onClick={toggleList} />}

      <header>
        <div className="tools"><button aria-label={t.keyWords.list} title={`${t.keyWords.list}, L`} className="pane-toggle" aria-pressed={listOpen === 'on'} onClick={toggleList}><PanelLeft size={18} /></button></div>
        <div ref={headSlot} className="slot">{tab?.table === null && <div className="title"><b>{label(tab)}</b>{!tab.history && <small>{tab.db}</small>}</div>}</div>
        <div ref={waitSlot} className="slot-wait" />
        <div className="tools">
          <div ref={toolSlot} className="slot" />
          <button aria-label={t.history} title={`${t.history}, H`} aria-pressed={tab?.table === null ? !!tab.history : past && !!tab && !narrow} onClick={pastKey}><Clock size={18} /></button>
          <button id="new-query" aria-label={t.newQuery} title={`${t.newQuery}, N`} disabled={!known} onClick={() => openQuery(db)}><SquarePen size={18} /></button>
          <button aria-label={t.keyWords.details} title={`${t.keyWords.details}, ${detailsKey}`} className="pane-toggle" aria-pressed={panel.details} onClick={() => panel.onDetails(!panel.details)}><PanelRight size={18} /></button>
        </div>
      </header>

      <Tabs
        tabs={tabs.map((x) => ({ id: x.id, text: label(x), icon: iconOf(x), loose: x.table !== null && x.loose, locked: locked.includes(x.id), waiting: editsOf(x) > 0 }))}
        active={active} onShow={show} onClose={(id) => close(id)} onKeep={keepTab}
      />

      <main className={past && !narrow && tab?.table != null ? 'past' : ''}>
        {problem && <p className="bad line" role="alert">{errorText(t, problem)} <button className="plain" onClick={() => { setLeaveError(null); refresh(); }}>{t.retry}</button></p>}
        <div className="panes">
          {tabs.map((x) => (
            <div key={x.id} role="tabpanel" aria-labelledby={`tab-${x.id}`} className={x.id === active ? 'pane' : 'pane away'}>
              {x.table !== null
                ? <TableView
                    key={`${x.db}/${x.table}/${x.turn ?? 0}`} db={x.db} name={x.table} where={x.where} active={x.id === active} version={version} changed={changed} undone={undone} slots={slots}
                    info={listOf(x.db)?.find((y) => y.name === x.table)} onQuery={openQuery} onTable={follow} onKeep={() => keepTab(x.id)} {...panel} details={panel.details && (!narrow || x.id === active)}
                    edits={x.edits ?? noEdits} onSaved={wrote}
                    onEdits={(f) => setWork((w) => ({ ...w, tabs: w.tabs.map((y) => (y.id === x.id && y.table !== null ? { ...y, edits: f(y.edits ?? noEdits) } : y)) }))}
                  />
                : x.history
                ? <History session={session} start={shownChange} active={x.id === active} version={version} onUndone={onUndone} onRefresh={refresh} />
                : <Query
                    db={x.db} tables={listOf(x.db)} initial={x.sql} {...panel} details={panel.details && (!narrow || x.id === active)}
                    onText={(sql) => setWork((w) => ({ ...w, tabs: w.tabs.map((y) => (y.id === x.id ? { ...y, sql } as Tab : y)) }))}
                    onLock={(on) => setLocked((l) => (on ? [...l.filter((i) => i !== x.id), x.id] : l.filter((i) => i !== x.id)))}
                    onChanged={wrote}
                  />}
            </div>
          ))}
          {!tabs.length && (
            <EmptyState title={t.startTitle} text={t.start}>
              <button className="btn prime" onClick={() => setDialog('find')}>{t.find}</button>
            </EmptyState>
          )}
        </div>
        {past && !narrow && tab?.table != null && <Timeline key={`${tab.db}/${tab.table}`} db={tab.db} table={tab.table} version={version} onUndone={onUndone} onRefresh={refresh} onAll={openHistory} />}
        {!(tab?.table === null ? tab.history : past && tab && !narrow) && <div className="floor"><UndoBar session={session} version={version} onUndone={onUndone} /></div>}
      </main>

      {leaving !== null && <Discard label={leaving === 'out' ? t.discardSignOut : leaving === 'all' ? t.discardDisconnect : undefined} n={typeof leaving === 'string' ? unsaved : editsOf(tabs.find((x) => x.id === leaving)!)} onDiscard={() => (typeof leaving === 'string' ? leave(leaving === 'out') : close(leaving, true))} onClose={() => setLeaving(null)} />}
      {dialog === 'find' && <Palette commands={commands()} onClose={() => setDialog(null)} />}
      {dialog === 'settings' && <Settings look={look} session={session} singleKeys={singleKeys === 'on'} onSingleKeys={(on) => setSingleKeys(on ? 'on' : 'off')} onClose={() => setDialog(null)} />}
    </div>
  );
}
