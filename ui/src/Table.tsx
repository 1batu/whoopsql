import { useEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { createPortal } from 'react-dom';
import { ArrowDown, ArrowLeft, ArrowRight, ArrowUp, ArrowUpRight, Columns3, Copy, Download, CopyPlus, Ellipsis, EyeOff, KeyRound, ListFilter, PanelRight, PencilLine, Plus, Save as Disk, Search, SquarePen, SquareTerminal, Trash2, Undo2, X } from 'lucide-react';
import { Button } from './Button';
import { api, ApiError, serverNow, toApiError, type Cell, type Column, type Value, type EditPlan, type RowFilter, type RowsPage, type Sort, type TableDetail, type TableInfo } from './api';
import { Data } from './Data';
import { optionsOf, type FieldSource } from './Fields';
import { countEdits, isCut, known, noEdits, remove, revert, setCell, toBatch, toCell, type Edits } from './edits';
import { EmptyState, Skeleton } from './Empty';
import { Export, rowsAsText, type Source } from './Export';
import { FilterBar, finished, newCond, RAW, toFilter, type Cond, type Conds } from './Filter';
import { cellText, useHeights, type At, type Mark } from './Grid';
import { errorText, mac, mod, noFill, useText } from './i18n';
import { giveBack, MenuButton, MenuPanel, type Item, type Spot as Corner } from './Menu';
import { FIRST, keepSize, Pager, sizeFor, type Spot } from './Pager';
import { isNarrow, useNarrow } from './narrow';
import { Discard, Save } from './Save';
import { useLate } from './useLoad';

export const isView = (x: TableInfo) => x.kind.toLowerCase().includes('view');
export interface Undone { version: number; lit: number; wait: number; db: string; table: string }
export interface Slots { head: HTMLElement | null; wait: HTMLElement | null; tools: HTMLElement | null }
/** Opens a table, with a condition when coming from a linked row. */
export type OpenTable = (db: string, table: string, where?: { column: string; value: string }[]) => void;

interface Ask extends Conds { find: string; filter: RowFilter; sort: Sort[]; spot: Spot }
interface Loaded { version: number; asked: string; stamp: string; page: RowsPage; detail: TableDetail | ApiError }
interface Editing { id: string; column: string; text: string; base: ReturnType<typeof known> }
const EVERYTHING: RowFilter = { filters: [], match: 'and' };

const keyOf = (columns: string[], keys: string[], row: Cell[]) => JSON.stringify(keys.map((k) => row[columns.indexOf(k)]));

/** Finds the rows an undo brought back by comparing the page before and after it. */
function returned(old: RowsPage, now: RowsPage, keys: string[]) {
  const before = new Map(old.rows.map((r) => [keyOf(old.columns, keys, r), JSON.stringify(r)]));
  const ids = now.rows.map((r) => keyOf(now.columns, keys, r));
  // Rows past the old page are simply new to the screen, not restored.
  const last = old.hasMore ? ids.findLastIndex((k) => before.has(k)) : ids.length;
  const found = new Set<number>();
  now.rows.forEach((r, i) => { if (i < last && before.get(ids[i]) !== JSON.stringify(r)) found.add(i); });
  return found;
}

/** The default as a plain value, or nothing when only the server can work it out. MariaDB quotes text, MySQL does not. */
function defaultOf(c: Column): string | null | undefined {
  const d = c.default;
  if (d === null || d === 'NULL') return c.nullable ? null : undefined;
  const quoted = d.match(/^'(.*)'$/s);
  if (quoted) return quoted[1].replaceAll("''", "'").replace(/\\(.)/g, '$1');
  return /DEFAULT_GENERATED/i.test(c.extra) || /\(|^current_|^now\b/i.test(d) ? undefined : d;
}
function nowFor(type: string) {
  const text = serverNow();
  if (!text) return null;
  return /^date\b/i.test(type) ? text.slice(0, 10) : /^time\b/i.test(type) ? text.slice(11, 19) : /^year/i.test(type) ? text.slice(0, 4) : text.slice(0, 19).replace('T', ' ');
}

interface Props {
  db: string; name: string; where?: { column: string; value: string }[]; active: boolean; version: number; changed: number; undone: Undone | null; info?: TableInfo; slots: Slots;
  onQuery: (db: string, sql: string) => void; onTable: OpenTable; onKeep: () => void; details: boolean; onDetails: (open: boolean) => void; panelWidth: number; onPanelWidth: (width: number) => void;
  edits: Edits; onEdits: (change: (e: Edits) => Edits) => void; onSaved: () => void;
}

export function TableView({ db, name, where, active, version, changed, undone, info, slots, onQuery, onTable, onKeep, details, onDetails, panelWidth, onPanelWidth, edits: given, onEdits, onSaved }: Props) {
  const t = useText();
  const { ROW } = useHeights();
  const phone = useNarrow();
  const [tab, setTab] = useState<'rows' | 'structure'>('rows');
  const [draft, setDraft] = useState<Conds>(() => ({ match: 'and', conds: (where ?? []).map((w) => ({ ...newCond(w.column), value: w.value })) }));
  const [find, setFind] = useState('');
  const [badCond, setBadCond] = useState<{ id: string; error: ApiError } | null>(null);
  const [filterOpen, setFilterOpen] = useState(!!where);
  const [ask, setAsk] = useState<Ask>(() => ({ ...draft, find: '', filter: toFilter(draft, '', []), sort: [], spot: FIRST }));
  const [size, setSize] = useState(() => sizeFor(db, name));
  const topRow = useRef(0);
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [error, setError] = useState<ApiError | null>(null);
  const [notice, setNotice] = useState<ApiError | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [back, setBack] = useState<{ rows: Set<number>; wait: number }>();
  const [sel, setSel] = useState<Set<string>>(new Set());
  const [editing, setEditing] = useState<Editing | null>(null);
  /** What was just saved stays laid over the old rows until the new ones are here. */
  const [kept, setKept] = useState<Edits | null>(null);
  const edits = kept ?? given;
  const [saving, setSaving] = useState<EditPlan | null>(null);
  const [dropping, setDropping] = useState(false);
  const [entry, setEntry] = useState(0);
  const steps = useRef<Edits[]>([]);
  const lastStep = useRef('');
  const [count, setCount] = useState<{ of: string; n: number } | null>(null);
  const [counting, setCounting] = useState(false);
  const [order, setOrder] = useState<{ name: string; shown: boolean }[] | null>(null);
  const [menu, setMenu] = useState<{ at: Corner; items: Item[]; from: HTMLElement } | null>(null);
  const [exporting, setExporting] = useState(false);
  const counter = useRef<AbortController>(null);

  const stamp = `${version}/${attempt}`;
  const asked = JSON.stringify([ask, size]);
  const filterKey = JSON.stringify(ask.filter);
  const fresh = loaded?.asked === asked && loaded.stamp === stamp;
  // Something was written since these rows were read.
  const stale = !!loaded && loaded.version < changed;
  // An undo says that it is working until its button turns green, and until then the old rows are no lie.
  const slow = useLate(active && !fresh && (stale || loaded?.asked !== asked) && !error, stale && undone?.version === version ? Math.max(150, undone.lit - performance.now()) : 150);
  // Whoever is looking at the table when it changes keeps the rows for that short moment, so nothing blinks. Whoever comes back to it never sees them.
  const watching = useRef(false);
  useEffect(() => { if (!active) watching.current = false; else if (!stale) watching.current = true; });
  const old = stale && (slow || !watching.current);

  useEffect(() => {
    // Tabs in the background wait until they are looked at.
    if (!active || fresh) return;
    const mine = new AbortController();
    const { spot: { n: _, ...place }, filter, sort } = ask;
    Promise.all([
      api.rows(db, name, { ...filter, ...place, sort, limit: size }, mine.signal),
      loaded?.stamp === stamp ? loaded.detail : api.table(db, name, mine.signal).catch(toApiError),
    ]).then(([page, detail]) => {
      if (mine.signal.aborted) return;
      const keys = detail instanceof ApiError ? [] : detail.primaryKey;
      const same = loaded?.asked === asked && keys.length > 0;
      if (same && undone?.version === version && undone.db === db && undone.table === name) {
        // The rows open as they arrive. Only their color waits for the button to turn green.
        setBack({ rows: returned(loaded.page, page, keys), wait: Math.max(0, undone.lit - performance.now()) });
      }
      if (!same) setSel(new Set());
      if (loaded?.stamp !== stamp) setCount(null);
      if (!page.hasPrev && ask.spot.n !== 1) {
        // Walking back from the end reaches the first page without having counted.
        const next = { ...ask, spot: { ...ask.spot, n: 1 } };
        setAsk(next);
        setLoaded({ asked: JSON.stringify([next, size]), stamp, version, page, detail });
      } else setLoaded({ asked, stamp, version, page, detail });
      setKept(null);
      setError(null);
    }, (x) => {
      if (mine.signal.aborted) return;
      const e = toApiError(x);
      const last = loaded && (JSON.parse(loaded.asked)[0] as Ask);
      if (!last || JSON.stringify(last.filter) === filterKey) { setError(e); return; }
      // A filter that cannot run leaves the last good rows, and their filter, in place.
      const raws = ask.conds.filter((c) => c.column === RAW);
      const id = e.filterIndex !== undefined ? ask.conds[e.filterIndex]?.id : raws.length === 1 && e.mysqlCode ? raws[0].id : undefined;
      if (id) setBadCond({ id, error: e });
      else setNotice(e);
      setAsk(last);
    });
    return () => mine.abort();
  }, [asked, stamp, active]);

  useEffect(() => {
    if (!back) return;
    const timer = setTimeout(() => setBack(undefined), 1800 + back.wait);
    return () => clearTimeout(timer);
  }, [back]);
  useEffect(() => () => counter.current?.abort(), []);

  const page = loaded?.page;
  const detail = loaded && !(loaded.detail instanceof ApiError) ? loaded.detail : undefined;
  const keys = detail?.primaryKey ?? [];
  const names = detail?.columns.map((c) => c.name) ?? page?.columns ?? [];

  const editable = keys.length > 0 && !(info && isView(info));
  const fresher = edits.inserts.length;
  // The grid scrolls to a new set, so it has to stay the same one from render to render.
  const backRows = useMemo(() => back && new Set([...back.rows].map((r) => r + fresher)), [back, fresher]);
  // What is on screen: new rows first, then the page with the waiting changes laid over it.
  const { rows, ids, marks, where: rowAt } = useMemo(() => {
    const columns = page?.columns ?? [];
    const marks = new Map<number, Mark>();
    const rows: Cell[][] = edits.inserts.map((x, r) => {
      marks.set(r, { state: 'new', was: {}, unset: columns.filter((c) => !(c in x.values)) });
      return columns.map((c) => (c in x.values ? toCell(x.values[c]) : null));
    });
    const ids = edits.inserts.map((x) => x.id);
    for (const row of page?.rows ?? []) {
      const id = keys.length ? keyOf(columns, keys, row) : `#${ids.length}`;
      const set = edits.updates[id]?.set;
      const gone = edits.deletes[id] && 'gone';
      if (set || gone) marks.set(ids.length, { state: gone || undefined, was: Object.fromEntries(Object.keys(set ?? {}).map((c) => [c, cellText(row[columns.indexOf(c)])])) });
      ids.push(id);
      rows.push(set ? row.map((v, i) => (columns[i] in set ? toCell(set[columns[i]]) : v)) : row);
    }
    return { rows, ids, marks, where: new Map(ids.map((id, r) => [id, r])) };
  }, [page, keys.join('\n'), edits]);
  const picked = useMemo(() => new Set([...sel].flatMap((id) => rowAt.get(id) ?? [])), [sel, rowAt]);

  // Typing settles for a moment before the server is asked.
  useEffect(() => {
    if (find === ask.find || !detail) return;
    const timer = setTimeout(() => narrow({ find }), 250);
    return () => clearTimeout(timer);
  }, [find, !detail]);
  function narrow(change: Partial<Conds & { find: string }>) {
    setAsk((a) => {
      const next = { ...a, ...change };
      return { ...next, filter: toFilter(next, next.find, detail?.columns ?? []), spot: FIRST };
    });
    setError(null);
    setBadCond(null);
    setNotice(null);
  }

  const filtered = ask.filter.filters.length > 0 || !!ask.filter.rawWhere;
  const whole = page && !page.hasMore && ask.spot.n === 1 && (page.pageable || page.rows.length < size) ? page.rows.length : null;
  const exact = count?.of === filterKey ? count.n : fresh ? whole : null;
  const estimate = filtered ? null : info?.rowsEstimate ?? null;
  const go = (spot: Spot) => { setError(null); setAsk((a) => ({ ...a, spot })); };

  /** The first row on screen stays on screen, on whatever page it now belongs to. */
  function resize(to: number) {
    const top = Math.max(0, Math.round((document.querySelector('.pane:not(.away) .grid')?.scrollTop ?? 0) / ROW) - fresher);
    const { n } = ask.spot;
    const before = n > 0 ? (n - 1) * size : exact === null ? null : Math.max(0, exact + n * size);
    keepSize(db, name, to);
    setSize(to);
    if (before === null) { go({ n: -1, last: true }); return; }
    const page = Math.floor((before + top) / to) + 1;
    topRow.current = (before + top) % to + fresher;
    go(page === 1 ? FIRST : { n: page, page });
  }

  function countRows() {
    counter.current?.abort();
    const mine = (counter.current = new AbortController());
    setCounting(true);
    setNotice(null);
    api.count(db, name, ask.filter, mine.signal).then(
      (r) => { if (!mine.signal.aborted) { setCount({ of: filterKey, n: r.count }); setCounting(false); } },
      (e) => { if (!mine.signal.aborted) { setNotice(toApiError(e)); setCounting(false); } },
    );
  }

  function sortBy(column: string, dir: Sort['dir'] | null, more: boolean) {
    onKeep();
    setAsk((a) => {
      const others = more ? a.sort : [];
      const at = others.findIndex((s) => s.column === column);
      const sort = dir === null ? others.filter((s) => s.column !== column) : at < 0 ? [...others, { column, dir }] : others.with(at, { column, dir });
      return { ...a, sort, spot: FIRST };
    });
  }
  function nextSort(column: string, more: boolean) {
    const now = ask.sort.find((s) => s.column === column)?.dir;
    sortBy(column, now === undefined ? 'asc' : now === 'asc' ? 'desc' : null, more);
  }

  // A column added meanwhile shows up at the end, a dropped one simply disappears.
  const layout = useMemo(() => {
    const all = page?.columns ?? [];
    const kept = (order ?? []).filter((o) => all.includes(o.name));
    return [...kept, ...all.filter((c) => !kept.some((o) => o.name === c)).map((c) => ({ name: c, shown: true }))];
  }, [order, page?.columns.join('\n')]);
  const shown = useMemo(() => layout.filter((o) => o.shown).map((o) => page!.columns.indexOf(o.name)), [layout]);
  const show = (column: string, on: boolean) => {
    if (!on && shown.length === 1) return;
    setOrder(layout.map((o) => (o.name === column ? { ...o, shown: on } : o)));
  };
  function shift(column: string, by: -1 | 1) {
    const seen = layout.filter((o) => o.shown);
    const other = seen[seen.findIndex((o) => o.name === column) + by];
    const a = layout.findIndex((o) => o.name === column);
    const b = layout.indexOf(other);
    setOrder(layout.with(a, layout[b]).with(b, layout[a]));
  }

  const types = useMemo(() => page && detail && page.columns.map((c) => detail.columns.find((x) => x.name === c)?.type ?? ''), [page?.columns, detail]);
  const links = useMemo(() => detail?.foreignKeys.flatMap((f) => f.columns) ?? [], [detail]);
  const value = (r: number, column: string) => rows[r][page!.columns.indexOf(column)];

  /** Null when the row does not point anywhere, or when a value is too long to look up. */
  function matching(r: number, from: string[], to: string[]) {
    const pairs = from.map((c, i) => ({ column: to[i], value: value(r, c) }));
    return pairs.every((p) => p.value !== null && typeof p.value !== 'object') ? pairs.map((p) => ({ ...p, value: String(p.value) })) : null;
  }
  function follow(r: number, col: number) {
    const f = detail?.foreignKeys.find((x) => x.columns.includes(page!.columns[col]));
    const pairs = f && matching(r, f.columns, f.refColumns);
    if (pairs) onTable(f.refDb, f.refTable, pairs);
  }

  async function lost(id: string, signal: AbortSignal) {
    // Rows without a key, and rows not saved yet, have names of another form.
    const key: Cell[] = id.startsWith('[') ? JSON.parse(id) : [];
    if (!key.length || key.some((v) => v === null || typeof v === 'object')) return null;
    const found = await api.rows(db, name, { filters: keys.map((column, i) => ({ column, op: 'eq' as const, value: String(key[i]) })), match: 'and', sort: [], limit: 1 }, signal);
    return found.rows[0] ?? null;
  }

  const source: Source = { db, name, filter: ask.filter, sort: ask.sort, columns: shown.map((i) => page!.columns[i]) };
  const chosen = keys.length ? [...picked].filter((r) => r >= fresher).sort((a, b) => a - b).map((r) => keys.map((k) => value(r, k))) : [];
  const attemptCopy = (work: () => Promise<void>) => { setNotice(null); work().catch((e) => setNotice(toApiError(e))); };
  const copyRows = () => attemptCopy(async () => navigator.clipboard.writeText(await rowsAsText({ ...source, filter: EVERYTHING }, chosen, 'csv')));

  const waiting = countEdits(given);
  /** A whole number that JavaScript holds exactly goes as a number, so the SQL reads `id = 1007`. Anything else stays text. */
  const keyValue = (v: Cell, column: string) => (kindOf(column) === 'number' && Number.isSafeInteger(Number(v)) && String(Number(v)) === v ? Number(v) : v);
  /** The row as the server gave it, under the changes. */
  const baseOf = (r: number) => (r < fresher ? { key: [], original: {} } : known(keys.map((k) => keyValue(value(r, k), k)), page!.columns, page!.rows[r - fresher]));
  /** Typing in one field is one step to take back, so steps with the same name join. */
  function change(f: (e: Edits) => Edits, step = '') {
    if (!step || step !== lastStep.current) steps.current = [...steps.current.slice(-99), edits];
    lastStep.current = step;
    onKeep();
    onEdits(f);
  }
  /** What was saved or thrown away cannot be stepped back into. */
  function settle(e: Edits) { steps.current = []; lastStep.current = ''; onEdits(() => e); }
  const stepBack = useRef(() => {});
  stepBack.current = () => { const last = steps.current.pop(); lastStep.current = ''; if (last) { setEditing(null); onEdits(() => last); } };
  useEffect(() => {
    if (!active) return;
    const onKey = (e: KeyboardEvent) => {
      const at = e.target as HTMLElement;
      if (e.key !== 'z' || e.shiftKey || e.altKey || !(mac ? e.metaKey : e.ctrlKey) || document.querySelector('dialog[open]')) return;
      // Other text fields keep their own undo.
      if (at.closest?.('input, textarea, [contenteditable=true]') && !at.closest('.field')) return;
      e.preventDefault();
      stepBack.current();
    };
    addEventListener('keydown', onKey);
    return () => removeEventListener('keydown', onKey);
  }, [active]);
  const fullText = async (r: number, column: string) => (await api.cell(db, name, keys.map((k) => value(r, k)), column)).value;

  const columnOf = (column: string) => detail?.columns.find((x) => x.name === column);
  const unique = useMemo(() => new Set(detail?.indexes.filter((x) => x.unique).flatMap((x) => x.columns)), [detail]);
  function whyNot(rs: number[], column: string): string | undefined {
    const c = columnOf(column);
    if (!editable || !c) return info && isView(info) ? t.reasons.is_view : t.reasons.no_primary_key;
    // MySQL also writes DEFAULT_GENERATED here, for a default that is an expression.
    if (/(^| )(virtual|stored|persistent) generated/i.test(c.extra) || /^generated/i.test(c.extra)) return t.errors.generated_column;
    if (rs.some((r) => edits.deletes[ids[r]])) return t.willBeDeleted;
    if (keys.includes(column) && rs.some((r) => r >= fresher)) return t.keyStays;
    if (rs.length > 1 && (keys.includes(column) || unique.has(column))) return t.uniqueStays;
  }
  const put = (rs: number[], column: string, value: Value | undefined, step?: string, whole?: string) => {
    const list = rs.map((r) => {
      const base = baseOf(r);
      if (whole !== undefined) base.original[column] = kindOf(column) === 'binary' ? { hex: whole } : whole;
      return { id: ids[r], base };
    });
    change((e) => setCell(e, list, column, value), step);
  };
  const kindOf = (column: string) => page!.types?.[page!.columns.indexOf(column)];
  /** An emptied number or date can only mean that there is none. */
  function typed(column: string, text: string): Value {
    const kind = kindOf(column);
    if (kind === 'binary') return { hex: text };
    return (kind === 'number' || kind === 'date') && !text.trim() && columnOf(column)?.nullable ? null : text;
  }
  /** Quick values that fit this column. */
  function fillItems(rs: number[], column: string): Item[] {
    const c = columnOf(column);
    if (!c || whyNot(rs, column)) return [];
    const kind = kindOf(column);
    const fresh = rs.every((r) => r < fresher);
    const literal = defaultOf(c);
    return [
      ...(c.nullable ? [{ text: t.setNull, run: () => put(rs, column, null) }] : []),
      ...(kind === 'text' && !/^(enum|set)/i.test(c.type) ? [{ text: t.setEmpty, run: () => put(rs, column, '') }] : []),
      ...(fresh || typeof literal === 'string' ? [{ text: t.setDefault, note: literal ? literal.slice(0, 20) : undefined, run: () => put(rs, column, fresh ? undefined : literal) }] : []),
      ...(kind === 'date' && serverNow() ? [{ text: t.now, run: () => put(rs, column, nowFor(c.type)) }] : []),
    ];
  }
  function startEdit(r: number, col: number) {
    const column = page!.columns[col];
    // On a phone the keyboard would cover the cell, and the panel has room for the field.
    if (isNarrow() || whyNot([r], column)) return false;
    const v = rows[r][col];
    const text = v === null ? '' : String(v);
    // One line cannot hold these. The panel has a field of the right kind.
    if (typeof v === 'object' && v !== null || text.length > 200 || /[\r\n]/.test(text) || ['binary', 'json'].includes(kindOf(column) ?? '') || optionsOf(columnOf(column)!.type)) return false;
    setEditing({ id: ids[r], column, text, base: baseOf(r) });
    return true;
  }
  function endEdit(e: Editing, text: string | null, move = 0) {
    setEditing((now) => (now === e ? null : now));
    if (text !== null && text !== e.text) {
      const v = typed(e.column, ['number', 'date'].includes(kindOf(e.column) ?? '') ? text.trim() : text);
      change((all) => setCell(all, [e], e.column, v));
    }
    const r = rowAt.get(e.id);
    if (move && r !== undefined) {
      for (let at = shown.indexOf(page!.columns.indexOf(e.column)) + move; at >= 0 && at < shown.length; at += move) {
        if (startEdit(r, shown[at])) return;
      }
    }
  }
  const newId = () => 'new ' + crypto.randomUUID();
  function addRow() {
    const id = newId();
    setTab('rows');
    change((e) => ({ ...e, inserts: [{ id, values: {} }, ...e.inserts] }));
    setSel(new Set([id]));
    const first = detail!.columns.find((c) => !/auto_increment|generated/i.test(c.extra) && layout.some((o) => o.shown && o.name === c.name));
    if (isNarrow()) onDetails(true);
    else if (first) setEditing({ id, column: first.name, text: '', base: { key: [], original: {} } });
  }
  const chosenRows = () => [...picked].sort((a, b) => a - b);
  function duplicate() {
    attemptCopy(async () => {
      const copies: Edits['inserts'] = [];
      for (const r of chosenRows()) {
        const values = { ...edits.inserts.find((x) => x.id === ids[r])?.values, ...(r < fresher ? {} : { ...baseOf(r).original, ...edits.updates[ids[r]]?.set }) };
        for (const c of detail!.columns) {
          if (/auto_increment|generated/i.test(c.extra)) delete values[c.name];
          else if (r >= fresher && isCut(value(r, c.name))) {
            const text = await fullText(r, c.name);
            values[c.name] = page!.types?.[page!.columns.indexOf(c.name)] === 'binary' ? { hex: text } : text;
          }
        }
        copies.push({ id: newId(), values });
      }
      change((e) => ({ ...e, inserts: [...copies, ...e.inserts] }));
      setSel(new Set(copies.map((x) => x.id)));
    });
  }
  const deleteRows = () => { const list = chosenRows().map((r) => ({ id: ids[r], base: baseOf(r) })); change((e) => remove(e, list)); };
  const planSave = async (e = edits) => { setSaving(await api.planEdit(db, name, toBatch(e).batch)); return false; };

  const copyCell = (r: number, column: string) => attemptCopy(async () => {
    const v = value(r, column);
    if (!isCut(v)) return navigator.clipboard.writeText(cellText(v));
    if (!keys.length) return onDetails(true);
    const full = await api.cell(db, name, keys.map((k) => value(r, k)), column);
    await navigator.clipboard.writeText(full.binary ? '0x' + full.value : full.value);
  });
  const isTouched = (r: number, column: string) => {
    const m = marks.get(r);
    return !!m && (m.state === 'new' ? !m.unset!.includes(column) : column in m.was);
  };
  const at = (col: number) => page!.columns[col];
  const fields: FieldSource = {
    closed: !detail || editable ? undefined : whyNot([], ''),
    lock: (rs, col) => whyNot(rs, at(col)),
    pending: (rs, col) => rs.some((r) => isTouched(r, at(col))),
    unset: (rs, col) => rs.every((r) => !!marks.get(r)?.unset?.includes(at(col))),
    was: (r, col) => (r < fresher ? undefined : edits.updates[ids[r]]?.original[at(col)] ?? baseOf(r).original[at(col)]),
    put: (rs, col, text, whole) => put(rs, at(col), typed(at(col), text), `${ids[rs[0]]} ${rs.length} ${col}`, whole),
    done: () => { lastStep.current = ''; },
    pointsTo: (col) => detail?.foreignKeys.find((f) => f.columns.includes(at(col)))?.refTable,
    menu: (rs, col) => {
      const column = at(col);
      const f = detail?.foreignKeys.find((x) => x.columns.includes(column));
      const back = !whyNot(rs, column) && rs.some((r) => r >= fresher && isTouched(r, column));
      return [
        ...fillItems(rs, column),
        ...(rs.length === 1 ? [{ text: t.copyCell, icon: Copy, run: () => copyCell(rs[0], column) }] : []),
        ...(back ? [{ text: t.toOriginal, icon: Undo2, run: () => put(rs, column, undefined) }] : []),
        ...(f && rs.length === 1 && value(rs[0], column) !== null ? [{ text: t.goToRow(f.refTable), icon: ArrowUpRight, run: () => follow(rs[0], col) }] : []),
      ];
    },
  };

  function rowMenu(at: At, col: number): Item[] {
    const v = rows[at.r][col];
    const column = page!.columns[col];
    const id = ids[at.r];
    const many = picked.size > 1 && picked.has(at.r);
    const touched = marks.get(at.r);
    const out = detail?.foreignKeys.filter((f) => f.columns.includes(column)) ?? [];
    const jumps = [
      ...out.map((f) => ({ db: f.refDb, table: f.refTable, text: t.goToRow(f.refTable), pairs: matching(at.r, f.columns, f.refColumns) })),
      ...(detail?.referencedBy ?? []).map((f) => ({ db: f.db, table: f.table, text: t.rowsPointing(f.table), pairs: matching(at.r, f.refColumns, f.columns) })),
    ].filter((j) => j.pairs);
    return [
      ...(whyNot([at.r], column) ? [] : [
        { text: t.edit, icon: PencilLine, note: '↩', run: () => { if (!startEdit(at.r, col)) setEntry((n) => n + 1); } },
        ...fillItems([at.r], column), null,
      ]),
      { text: t.copyCell, icon: Copy, run: () => copyCell(at.r, column) },
      ...(keys.length ? [{ text: sel.size > 1 ? t.copyRows(sel.size) : t.copyRow, disabled: at.r < fresher, icon: Copy, note: 'CSV', run: () => copyRowsNow.current() }, { text: t.export, icon: Download, run: () => setExporting(true) }] : []),
      ...(typeof v === 'object' && v !== null ? [] : [{ text: t.filterBy, icon: ListFilter, run: () => {
        const cond: Cond = { ...newCond(column), ...(v === null ? { op: 'is_null' } : { value: String(v) }) };
        setDraft((d) => ({ ...d, conds: [...d.conds, cond] }));
        narrow({ conds: [...ask.conds, cond], match: draft.match });
        setFilterOpen(true);
        onKeep();
      } }]),
      { text: t.details, icon: PanelRight, run: () => onDetails(true) },
      ...(editable ? [
        null,
        { text: many ? t.duplicateRows(picked.size) : t.duplicate, icon: CopyPlus, run: () => rowWork.current.duplicate() },
        { text: many ? t.deleteRows(picked.size) : t.deleteRow, icon: Trash2, note: mac ? '⌫' : 'Del', disabled: !many && !!edits.deletes[id], run: () => rowWork.current.deleteRows() },
        ...(touched && column in touched.was ? [{ text: t.revertCell, icon: Undo2, run: () => put([at.r], column, undefined) }] : []),
        ...(touched || many ? [{ text: many ? t.revertRows(picked.size) : t.revertRow, icon: Undo2, run: () => change((e) => revert(e, rowWork.current.chosen())) }] : []),
      ] : []),
      ...(jumps.length ? [null, ...jumps.map((j) => ({ text: j.text, icon: ArrowUpRight, run: () => onTable(j.db, j.table, j.pairs!) }))] : []),
    ];
  }
  // The menu is built before the click that opened it has changed the selection.
  const copyRowsNow = useRef(copyRows);
  copyRowsNow.current = copyRows;
  const rowWork = useRef({ duplicate, deleteRows, chosen: () => [...sel] });
  rowWork.current = { duplicate, deleteRows, chosen: () => [...sel] };

  function headMenu(col: number): Item[] {
    const column = page!.columns[col];
    const at = shown.indexOf(col);
    return [
      { text: t.sortAsc, icon: ArrowUp, run: () => sortBy(column, 'asc', false) },
      { text: t.sortDesc, icon: ArrowDown, run: () => sortBy(column, 'desc', false) },
      null,
      { text: t.moveLeft, icon: ArrowLeft, disabled: at === 0, run: () => shift(column, -1) },
      { text: t.moveRight, icon: ArrowRight, disabled: at === shown.length - 1, run: () => shift(column, 1) },
      { text: t.hide, icon: EyeOff, disabled: shown.length === 1, run: () => show(column, false) },
    ];
  }

  function toggleFilter() {
    if (!filterOpen && !draft.conds.length && names.length) setDraft((d) => ({ ...d, conds: [newCond(names[0])] }));
    setFilterOpen(!filterOpen);
  }
  function clearFilter() {
    setDraft({ ...draft, conds: [] });
    narrow({ conds: [] });
    setFilterOpen(false);
    document.getElementById('filter-toggle')?.focus();
  }

  /** The buttons a phone has no room for are still there, only not seen. */
  const press = (id: string) => document.getElementById(id)?.click();

  const total = exact ?? estimate;
  const summary = exact !== null ? t.rows(exact) : estimate !== null ? t.aboutRows(estimate) : '';
  const view = tab === 'rows' && !error ? page : undefined;
  const editRow = editing ? rowAt.get(editing.id) : undefined;
  const cellEdit = editing && editRow !== undefined && page
    ? { id: editing.id + editing.column, r: editRow, col: page.columns.indexOf(editing.column), text: editing.text, end: (text: string | null, move: number) => endEdit(editing, text, move) } : undefined;
  return (
    <>
      {active && slots.head && createPortal(
        <>
          <div className="title">
            <b title={name}>{name}</b>
            <small className={old ? 'unseen' : ''}>
              {[summary, filtered && t.filtered].filter(Boolean).join(', ')}
              {exact === null && page && <button className="plain" disabled={counting} aria-busy={counting} onClick={countRows}>{counting ? t.counting : t.count}</button>}
            </small>
          </div>
          <div className="seg" role="group" aria-label={name}>
            <i />
            <button aria-pressed={tab === 'rows'} onClick={() => setTab('rows')}>{t.rowsTab}</button>
            <button aria-pressed={tab === 'structure'} onClick={() => setTab('structure')}>{t.structureTab}</button>
          </div>
          <label className="search">
            <Search size={16} />
            <input
              {...noFill} id="find-rows" value={find} placeholder={t.findIn(name)} aria-label={t.findIn(name)} spellCheck={false}
              onChange={(e) => { setTab('rows'); onKeep(); setFind(e.target.value); }}
              onKeyDown={(e) => { if (e.key === 'Escape') { setFind(''); e.currentTarget.blur(); } }}
            />
          </label>
        </>, slots.head)}
      {active && slots.wait && waiting > 0 && createPortal(
        <div className="tools wait">
          <button aria-label={t.discard} title={t.discard} onClick={() => setDropping(true)}><X size={18} /></button>
          <Button id="save" kind="prime" icon={Disk} label={t.saveCount(waiting)} busy={t.checking} title={mac ? '⌘S' : 'Ctrl+S'} onError={setNotice} action={() => planSave()} />
        </div>, slots.wait)}
      {active && slots.tools && createPortal(
        <>
          {editable && <button id="add-row" aria-label={t.addRow} title={t.addRow} onClick={addRow}><Plus size={18} /></button>}
          <button id="filter-toggle" className={filtered ? 'live' : ''} aria-expanded={filterOpen} aria-label={t.filter} title={`${t.filter}, F, ${mod('F')}`} onClick={() => { setTab('rows'); toggleFilter(); }}><ListFilter size={18} /></button>
          <MenuButton id="columns" label={t.columns} title={t.columns} className={layout.some((o) => !o.shown) ? 'live' : ''} items={layout.map((o) => ({ text: o.name, checked: o.shown, many: true, run: () => show(o.name, !o.shown) }))}><Columns3 size={18} /></MenuButton>
          <button id="export" aria-label={t.export} title={t.export} disabled={!page} onClick={() => setExporting(true)}><Download size={18} /></button>
          <button id="open-query" aria-label={t.openInQuery} title={t.openInQuery} onClick={() => onQuery(db, `SELECT * FROM \`${name.replaceAll('`', '``')}\` LIMIT 100`)}><SquareTerminal size={18} /></button>
          {phone && (
            <MenuButton
              label={t.moreActions}
              items={[
                ...(editable ? [{ text: t.addRow, icon: Plus, run: () => press('add-row') }] : []),
                { text: t.columns, icon: Columns3, run: () => press('columns') },
                { text: t.export, icon: Download, disabled: !page, run: () => press('export') },
                { text: t.openInQuery, icon: SquareTerminal, run: () => press('open-query') },
                { text: t.newQuery, icon: SquarePen, run: () => onQuery(db, '') },
              ]}
            ><Ellipsis size={18} /></MenuButton>
          )}
        </>, slots.tools)}

      {tab === 'rows' && names.length > 0 && (
        <FilterBar
          open={filterOpen} table={name} draft={draft} applied={ask} columns={names} error={badCond} sql={filtered && fresh ? page?.whereSql : undefined}
          onClose={() => { setFilterOpen(false); document.getElementById('filter-toggle')?.focus(); }} onClear={clearFilter}
          onChange={(d) => { onKeep(); setDraft(d); }}
          onApply={(conds) => { onKeep(); narrow({ conds: finished(conds), match: draft.match }); }}
          onMatch={(match) => { setDraft((d) => ({ ...d, match })); if (ask.conds.length > 1) narrow({ match }); }}
          onQuery={(sql) => onQuery(db, `SELECT * FROM \`${name.replaceAll('`', '``')}\`\nWHERE ${sql}\nLIMIT 100`)}
        />
      )}
      {notice && <p className="bad line" role="alert">{errorText(t, notice)}</p>}
      {tab === 'rows' && error && (
        <EmptyState title={t.notLoaded} text={errorText(t, error)}><button className="btn second" onClick={() => { setError(null); setAttempt((n) => n + 1); }}>{t.retry}</button></EmptyState>
      )}
      <div className={old ? 'body old' : 'body'} hidden={tab !== 'rows' || !!error} style={{ '--lit': `${back?.wait ?? 0}ms` } as CSSProperties}>
      {tab === 'rows' && slow && <Skeleton />}
      {view && (
        <Data
          place={loaded!.asked} label={name} columns={view.columns} order={shown} rows={rows} ids={ids} types={types} kinds={view.types} marks={marks} keys={keys} links={links} back={backRows}
          sel={picked} onSel={(s) => setSel(new Set([...s].map((r) => ids[r])))}
          onEdit={startEdit} onDelete={editable ? deleteRows : undefined}
          editing={cellEdit} sort={ask.sort} onSort={nextSort} onFollow={follow} onCopyRows={keys.length ? copyRows : undefined}
          onMenu={(e, at, col) => setMenu({ from: e.currentTarget as HTMLElement, at: { left: e.clientX, top: e.clientY, bottom: e.clientY - 4 }, items: at ? rowMenu(at, col) : headMenu(col) })}
          details={details} onDetails={onDetails} panelWidth={panelWidth} onPanelWidth={onPanelWidth} lost={keys.length ? lost : undefined} lostNote={filtered && !ask.sort.length ? t.leftFilter : t.leftPage} fields={fields} entry={entry} top={topRow}
          loadFull={keys.length ? (r, c, s) => api.cell(db, name, keys.map((k) => value(r, k)), view.columns[c], s) : undefined}
        >
          {filtered
            ? <EmptyState title={t.noRows} text={t.noRowsText}><button className="btn second" onClick={() => { setFind(''); clearFilter(); }}>{t.clearFilter}</button></EmptyState>
            : <EmptyState title={t.emptyTable} />}
        </Data>
      )}
      </div>
      {tab === 'structure' && loaded?.detail instanceof ApiError && <p className="bad line" role="alert">{errorText(t, loaded.detail)}</p>}
      {tab === 'structure' && slow && <Skeleton />}
      {tab === 'structure' && detail && !old && <Structure detail={detail} onTable={onTable} />}

      {tab === 'rows' && page && !error && <div className={old ? 'unseen' : ''}><Pager page={page} spot={ask.spot} size={size} total={total} exact={exact !== null} onGo={go} onCount={countRows} onSize={resize} /></div>}
      {menu && <MenuPanel label={name} at={menu.at} items={menu.items} onClose={(refocus) => { setMenu(null); if (refocus) giveBack(menu.from); }} />}
      {saving && (
        <Save
          db={db} name={name} edits={edits} plan={saving} onClose={() => setSaving(null)}
          onEdits={(e) => { settle(e); onSaved(); }}
          onAgain={(e) => { settle(e); onSaved(); planSave(e).catch((x) => setNotice(toApiError(x))); }}
          onSaved={(r) => { setKept(edits); settle(noEdits); if (r.historyMissing) setNotice(new ApiError(0, 'unrecorded')); onSaved(); }}
        />
      )}
      {dropping && <Discard n={waiting} onDiscard={() => settle(noEdits)} onClose={() => setDropping(false)} />}
      {exporting && <Export source={source} keys={chosen} onClose={() => setExporting(false)} />}
    </>
  );
}

function Structure({ detail: d, onTable }: { detail: TableDetail; onTable: OpenTable }) {
  const t = useText();
  return (
    <div className="structure">
      <table>
        <thead><tr>{[t.colName, t.colType, t.colNull, t.colDefault, t.colExtra].map((h) => <th key={h} scope="col">{h}</th>)}</tr></thead>
        <tbody>
          {d.columns.map((c) => (
            <tr key={c.name}>
              <th scope="row"><span>{d.primaryKey.includes(c.name) && <KeyRound size={16} aria-label={t.key} />}{c.name}</span></th>
              <td>{c.type}</td><td>{c.nullable ? t.yes : t.no}</td><td>{c.default}</td><td>{c.extra}</td>
            </tr>
          ))}
        </tbody>
      </table>
      {d.indexes.length > 0 && <h2>{t.indexes}</h2>}
      <ul>{d.indexes.map((x) => <li key={x.name}>{x.name} <span className="quiet">({x.columns.join(', ')}){x.unique && `, ${t.unique}`}</span></li>)}</ul>
      {d.foreignKeys.length > 0 && <h2>{t.pointsTo}</h2>}
      <ul>{d.foreignKeys.map((f) => <li key={f.name}>{f.columns.join(', ')} <button className="link" onClick={() => onTable(f.refDb, f.refTable)}>{f.refTable} ({f.refColumns.join(', ')})<ArrowUpRight size={16} /></button></li>)}</ul>
      {d.referencedBy.length > 0 && <h2>{t.pointedBy}</h2>}
      <ul>{d.referencedBy.map((f) => <li key={f.name}>{f.refColumns.join(', ')} <button className="link" onClick={() => onTable(f.db, f.table)}>{f.table} ({f.columns.join(', ')})<ArrowUpRight size={16} /></button></li>)}</ul>
    </div>
  );
}
