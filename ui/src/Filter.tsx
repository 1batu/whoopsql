import { lazy, Suspense, useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { Check, ChevronsUpDown, Minus, Plus } from 'lucide-react';
import type { ApiError, Column, Op, RowFilter } from './api';
import { Dialog } from './Dialog';
import { errorText, mac, mod, noFill, runKey, useText } from './i18n';
import { MenuButton } from './Menu';

const Editor = lazy(() => import('./Editor'));

export const RAW = '';
const ANY = '*';
/** Column names cannot be empty, and a lone star is what the server takes for any column. */
export interface Cond { id: string; on: boolean; column: string; op: Op; value: string; to: string }
export interface Conds { conds: Cond[]; match: 'and' | 'or' }

export const OPS: Op[] = ['eq', 'neq', 'gt', 'gte', 'lt', 'lte', 'contains', 'starts_with', 'ends_with', 'in', 'between', 'is_null', 'not_null'];
const bare = (op: Op) => op === 'is_null' || op === 'not_null';
export const newCond = (column: string): Cond => ({ id: crypto.randomUUID(), on: true, column, op: column === ANY ? 'contains' : 'eq', value: '', to: '' });

function one(c: Cond): RowFilter['filters'][0] | null {
  if (c.column === RAW) return c.value.trim() ? { raw: c.value.trim() } : null;
  const { column, op } = c;
  if (bare(op)) return { column, op };
  if (op === 'in') {
    const value = c.value.split(',').map((x) => x.trim()).filter(Boolean);
    return value.length ? { column, op, value } : null;
  }
  if (op === 'between') return c.value && c.to ? { column, op, value: [c.value, c.to] } : null;
  return c.value ? { column, op, value: c.value } : null;
}
/** An unfinished condition is left out, so half a line never empties the table. */
export const finished = (conds: Cond[]) => conds.filter(one);

export function toFilter({ conds, match }: Conds, find: string, columns: Column[]): RowFilter {
  const filters = conds.flatMap((c) => one(c) ?? []);
  if (!find.trim()) return { filters, match };
  // LIKE uses ! as its escape sign, because a backslash would need escaping twice.
  const like = `'%${find.trim().replace(/[!%_]/g, '!$&').replaceAll('\\', '\\\\').replaceAll("'", "''")}%'`;
  const readable = columns.filter((c) => !/blob|binary|^bit|geometry|point|polygon|linestring/i.test(c.type));
  return { filters, match, rawWhere: readable.map((c) => `\`${c.name.replaceAll('`', '``')}\` LIKE ${like} ESCAPE '!'`).join(' OR ') || undefined };
}

interface Props {
  open: boolean; table: string; columns: string[]; draft: Conds; applied: Conds; error: { id: string; error: ApiError } | null; sql?: string;
  onChange: (d: Conds) => void; onApply: (conds: Cond[]) => void; onMatch: (m: Conds['match']) => void;
  onClear: () => void; onClose: () => void; onQuery: (sql: string) => void;
}

export function FilterBar({ open, table, columns, draft: d, applied, error, sql, onChange, onApply, onMatch, onClear, onClose, onQuery }: Props) {
  const t = useText();
  const box = useRef<HTMLDivElement>(null);
  const goTo = useRef<string | null>(null);
  const [showing, setShowing] = useState(false);
  const set = (id: string, change: Partial<Cond>) => onChange({ ...d, conds: d.conds.map((c) => (c.id === id ? { ...c, ...change } : c)) });
  const nameOf = (column: string) => (column === RAW ? t.rawSql : column === ANY ? t.anyColumn : column);

  const focusRow = (id?: string) => {
    const row = id ? box.current!.querySelector(`[data-id="${id}"]`) : box.current!.querySelector('.cond');
    (row?.querySelector<HTMLElement>('.values input, .cm-content') ?? row?.querySelector<HTMLElement>('.pop'))?.focus();
  };
  useEffect(() => {
    if (goTo.current) focusRow(goTo.current);
    goTo.current = null;
  }, [d.conds.length]);
  useEffect(() => { if (open && box.current!.contains(document.activeElement) === false) focusRow(); }, [open]);

  function add(i: number) {
    const next = newCond(d.conds[i]?.column ?? columns[0]);
    goTo.current = next.id;
    onChange({ ...d, conds: d.conds.toSpliced(i + 1, 0, next) });
  }
  function remove(i: number) {
    if (d.conds.length === 1) return onClear();
    goTo.current = (d.conds[i + 1] ?? d.conds[i - 1]).id;
    onChange({ ...d, conds: d.conds.toSpliced(i, 1) });
  }
  function applyOne(c: Cond) {
    if (!c.on) set(c.id, { on: true });
    onApply([{ ...c, on: true }]);
  }
  function pick(c: Cond, column: string) {
    // SQL is not a value and a value is not SQL, so nothing is carried over between them.
    const kept = (column === RAW) === (c.column === RAW);
    set(c.id, { column, ...(kept ? {} : { value: '', to: '' }), ...(column === ANY && c.op === 'eq' ? { op: 'contains' as const } : {}) });
  }
  const applyAll = () => onApply(d.conds.filter((c) => c.on));

  /** Runs before the fields see the key, because the SQL field has its own use for some of these. */
  function onKey(e: KeyboardEvent) {
    const target = e.target as HTMLElement;
    if (target.closest('.menu, dialog')) return;
    const i = d.conds.findIndex((c) => c.id === target.closest<HTMLElement>('[data-id]')?.dataset.id);
    const key = e.key.toLowerCase();
    if ((mac ? e.metaKey : e.ctrlKey) && !e.altKey) {
      if (key === 'i' && !e.shiftKey) add(i < 0 ? d.conds.length - 1 : i);
      else if (key === 'i') { if (i >= 0) remove(i); }
      else if (key === 'enter') applyAll();
      else if (key === 'b' && i >= 0) set(d.conds[i].id, { on: !d.conds[i].on });
      else if (key === 'arrowup' || key === 'arrowdown') focusRow(d.conds[i + (key === 'arrowup' ? -1 : 1)]?.id ?? d.conds[Math.max(i, 0)]?.id);
      else return;
    } else if (key === 'enter' && target.tagName === 'INPUT' && i >= 0 && !e.nativeEvent.isComposing) applyOne(d.conds[i]);
    else return;
    e.preventDefault();
    e.stopPropagation();
  }

  return (
    <div
      ref={box} className={open ? 'filter' : 'filter shut'} inert={!open} role="group" aria-label={t.filter} onKeyDownCapture={onKey}
      onKeyDown={(e) => { if (e.key === 'Escape' && !e.defaultPrevented && !(e.target as HTMLElement).closest('.menu, dialog')) { e.preventDefault(); onClose(); } }}
    >
      <div>
        <div className="conds">
          {d.conds.map((c, i) => {
            const was = applied.conds.find((x) => x.id === c.id);
            const state = !was ? null : JSON.stringify(was) === JSON.stringify(c) ? 'live' : 'changed';
            const ready = one(c) && state !== 'live';
            const bad = error?.id === c.id ? `bad-${c.id}` : undefined;
            return (
              <div key={c.id} data-id={c.id} className={'cond' + (c.column === RAW ? ' raw' : '') + (c.on ? '' : ' off')}>
                <span className="state" role="img" aria-label={state ? t[state === 'live' ? 'applied' : 'notApplied'] : undefined} aria-hidden={!state} title={state ? t[state === 'live' ? 'applied' : 'notApplied'] : undefined}>
                  {state === 'live' ? <Check size={16} /> : state && <i />}
                </span>
                <label className="use"><input type="checkbox" checked={c.on} aria-label={t.useCond} title={`${t.useCond}, ${mod('B')}`} onChange={(e) => set(c.id, { on: e.target.checked })} /></label>
                <MenuButton
                  className="pop" label={`${t.colName}, ${nameOf(c.column)}`} search={t.searchColumn}
                  items={[
                    ...[RAW, ANY].map((x) => ({ text: nameOf(x), checked: x === c.column, run: () => pick(c, x) })), null,
                    ...columns.map((x) => ({ text: x, checked: x === c.column, run: () => pick(c, x) })),
                  ]}
                ><span>{nameOf(c.column)}</span><ChevronsUpDown size={16} /></MenuButton>
                {c.column === RAW ? (
                  <div className="sql-line" aria-describedby={bad}>
                    <Suspense>
                      <Editor line initial={c.value} table={table} schema={{ [table]: columns }} readOnly={false} label={t.rawSql} hint={t.whereHint} onChange={(value) => set(c.id, { value })} onRun={() => applyOne(c)} />
                    </Suspense>
                  </div>
                ) : (
                  <>
                    <MenuButton className="pop" label={`${t.operator}, ${t.ops[c.op]}`} items={OPS.map((x) => ({ text: t.ops[x], checked: x === c.op, run: () => set(c.id, { op: x }) }))}><span>{t.ops[c.op]}</span><ChevronsUpDown size={16} /></MenuButton>
                    {bare(c.op) ? <span /> : (
                      <div className="values">
                        <input {...noFill} value={c.value} aria-label={t.value} aria-invalid={bad ? true : undefined} aria-describedby={bad} placeholder={c.op === 'in' ? t.listHint : ''} spellCheck={false} onChange={(e) => set(c.id, { value: e.target.value })} />
                        {c.op === 'between' && <><span>{t.and}</span><input {...noFill} value={c.to} aria-label={t.value} spellCheck={false} onChange={(e) => set(c.id, { to: e.target.value })} /></>}
                      </div>
                    )}
                  </>
                )}
                <div className="pm">
                  <button type="button" className={ready ? 'wide ready' : 'wide'} title="Enter" onClick={() => applyOne(c)}>{t.apply}</button>
                  <button type="button" aria-label={t.removeCond} title={`${t.removeCond}, ${mod(mac ? '⇧I' : 'Shift+I')}`} onClick={() => remove(i)}><Minus size={16} /></button>
                  <button type="button" aria-label={t.addCond} title={`${t.addCond}, ${mod('I')}`} onClick={() => add(i)}><Plus size={16} /></button>
                </div>
                {bad && <p className="bad" id={bad} role="alert">{errorText(t, error!.error)}</p>}
              </div>
            );
          })}
        </div>
        <footer>
          <MenuButton className="pop" label={`${t.match}, ${t[d.match]}`} title={t.match} items={(['and', 'or'] as const).map((m) => ({ text: t[m], checked: d.match === m, run: () => onMatch(m) }))}><span>{t[d.match]}</span><ChevronsUpDown size={16} /></MenuButton>
          <button className="btn second" onClick={onClear}>{t.clear}</button>
          <button className="btn second" disabled={!sql} onClick={() => setShowing(true)}>SQL</button>
          <button className="btn second" title={runKey} onClick={applyAll}>{t.applyAll}</button>
        </footer>
        {showing && sql && (
          <Dialog label="WHERE" className="wide" onClose={() => setShowing(false)}>
            {(close) => (
              <div className="ask">
                <h2>WHERE</h2>
                <pre tabIndex={0}>{sql}</pre>
                <footer>
                  <button className="btn second" onClick={() => close()}>{t.close}</button>
                  <button className="btn prime" data-first onClick={() => close(() => onQuery(sql))}>{t.openInQuery}</button>
                </footer>
              </div>
            )}
          </Dialog>
        )}
      </div>
    </div>
  );
}
