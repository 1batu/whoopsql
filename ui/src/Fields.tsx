import { useEffect, useMemo, useRef, useState } from 'react';
import { ChevronDown, ChevronsUpDown, KeyRound, Link2 } from 'lucide-react';
import { ApiError, toApiError, type Cell, type Shape, type Value } from './api';
import { isCut } from './edits';
import { cellText } from './Grid';
import { errorText, noFill, useText } from './i18n';
import { MenuButton, type Item } from './Menu';
import { useLoad } from './useLoad';

export type LoadFull = (row: number, col: number, signal: AbortSignal) => Promise<{ value: string; binary: boolean }>;
/** How the panel changes a table. Cells in the grid go the same way, so both always show the same. */
export interface FieldSource {
  /** Why nothing at all can be changed here. */
  closed?: string;
  /** Why this one cannot be changed. */
  lock: (rows: number[], col: number) => string | undefined;
  pending: (rows: number[], col: number) => boolean;
  unset: (rows: number[], col: number) => boolean;
  was: (row: number, col: number) => Value | undefined;
  /** `whole` is the full stored value, when only its beginning came with the rows. */
  put: (rows: number[], col: number, text: string, whole?: string) => void;
  done: () => void;
  menu: (rows: number[], col: number) => Item[];
  pointsTo: (col: number) => string | undefined;
}

const lines = (s: string) => s.replace(/\r\n?/g, '\n');
export const optionsOf = (type: string) => (/^enum\(/i.test(type) ? [...type.matchAll(/'((?:[^']|'')*)'/g)].map((m) => m[1].replaceAll("''", "'")) : null);

function pretty(text: string) {
  if (!/^\s*[[{]/.test(text)) return { text, json: false };
  try {
    const value = JSON.parse(text);
    const bare = (s: string) => s.replace(/\s/g, '');
    // Parsing can round large numbers. Then the original text is shown untouched.
    return { text: bare(JSON.stringify(value)) === bare(text) ? JSON.stringify(value, null, 2) : text, json: true };
  } catch {
    return { text, json: false };
  }
}
const isJson = (s: string) => { try { JSON.parse(s); return true; } catch { return false; } };

interface Props {
  name: string; type: string; kind?: Shape; isKey: boolean; col: number; rows: number[]; cells: Cell[]; now: boolean;
  source: FieldSource; load?: LoadFull; onFocus: () => void;
}

export function Field({ name, type, kind, isKey, col, rows, cells, now, source, load, onFocus }: Props) {
  const t = useText();
  const [whole, setWhole] = useState<string>();
  const [error, setError] = useState<ApiError | null>(null);
  /** Hex that is not complete yet. It is not a value, so it stays here. */
  const [half, setHalf] = useState<string | null>(null);
  const loading = useRef<AbortController>(undefined);
  useEffect(() => () => loading.current?.abort(), []);

  const first = cells[0];
  const mixed = cells.length > 1 && cells.some((v) => isCut(v) || JSON.stringify(v) !== JSON.stringify(first));
  const pending = source.pending(rows, col);
  const cut = !mixed && isCut(first) && whole === undefined;
  const lock = source.lock(rows, col);
  const binary = kind === 'binary';
  const show = (s: string, asJson: boolean) => (binary ? s && '0x' + s : lines(asJson ? pretty(s).text : s));
  const stored = mixed || first === null ? '' : typeof first === 'object' ? whole ?? first.preview : String(first);
  // While it is being changed JSON stays as typed, or the text would jump under the cursor.
  const text = half ?? show(stored, kind === 'json' && !pending) + (cut ? '…' : '');
  const was = source.was(rows[0], col);
  const original = whole ?? (typeof was === 'string' ? was : undefined);
  const unset = source.unset(rows, col);
  const hint = mixed ? t.mixed : unset ? t.byDefault : first === null ? 'NULL' : '';
  const [long] = useState(() => /text|json|blob|binary/i.test(type) || stored.includes('\n'));
  const options = lock ? null : optionsOf(type);
  const problem = error ? errorText(t, error) : half !== null ? t.errors.invalid_binary : kind === 'json' && pending && stored && !isJson(stored) ? t.badJson : '';

  function enter() {
    onFocus();
    if (!cut || lock || !load || loading.current) return;
    const mine = (loading.current = new AbortController());
    setError(null);
    load(rows[0], col, mine.signal).then(
      (v) => { if (!mine.signal.aborted) setWhole(v.value); },
      (e) => { loading.current = undefined; if (!mine.signal.aborted) setError(toApiError(e)); },
    );
  }
  function change(now: string) {
    if (binary) {
      const hex = now.replace(/^0x|\s/gi, '').toLowerCase();
      if (hex.length % 2 || /[^0-9a-f]/.test(hex)) { setHalf(now); return; }
      setHalf(null);
      source.put(rows, col, hex, whole);
      return;
    }
    // The browser turns every line end into \n and JSON is shown tidied. Going back to what was there must count as unchanged.
    const same = rows.length === 1 && original !== undefined && now === show(original, kind === 'json');
    const windows = original !== undefined && original.includes('\r\n') && !/(^|[^\r])\n/.test(original);
    source.put(rows, col, same ? original : windows ? now.replaceAll('\n', '\r\n') : now, whole);
  }
  const problemId = `field-${col}-problem`;
  const common = {
    value: text, placeholder: hint, readOnly: !!lock || cut, title: lock, spellCheck: false, ...noFill,
    'aria-label': `${name}, ${type}${lock ? `, ${lock}` : ''}`, 'aria-invalid': problem ? true : undefined, 'aria-describedby': problem ? problemId : undefined,
    onFocus: enter, onBlur: () => { if (kind === 'number' || kind === 'date') { const now = text.trim(); if (now !== text) change(now); } source.done(); },
  };
  return (
    <section className={'field' + (now ? ' now' : '') + (pending ? ' waits' : '')}>
      <h3>
        {isKey && <KeyRound size={16} aria-label={t.key} />}{source.pointsTo(col) && <Link2 size={16} aria-label={t.goToRow(source.pointsTo(col)!)} />}
        <b title={name}>{name}</b><small title={type}>{type}</small>
      </h3>
      <div>
        {options
          ? <MenuButton className="pop" label={`${name}, ${mixed ? t.mixed : cellText(first)}`} onFocus={enter} items={options.map((x) => ({ text: x || t.emptyText, checked: !mixed && x === first, run: () => source.put(rows, col, x) }))}><span className={mixed || first === null ? 'quiet' : ''}>{hint || text || t.emptyText}</span><ChevronsUpDown size={16} /></MenuButton>
          : long ? <textarea rows={1} className={binary || kind === 'json' ? 'code' : ''} {...common} onChange={(e) => change(e.target.value)} />
          : <input {...common} onChange={(e) => change(e.target.value)} />}
        <MenuButton className="more" label={t.moreFor(name)} title={t.moreFor(name)} items={source.menu(rows, col)}><ChevronDown size={16} /></MenuButton>
      </div>
      <p className="bad" id={problemId} role={problem ? 'alert' : undefined}>{problem}</p>
    </section>
  );
}

const LONG = 600;
const LINES = 14;

export function ReadOnly({ value, load }: { value: Cell; load?: (signal: AbortSignal) => Promise<{ value: string; binary: boolean }> }) {
  const t = useText();
  const [all, setAll] = useState(false);
  const cut = value !== null && typeof value === 'object' ? value : null;
  const full = useLoad(async (signal) => {
    if (!isCut(value) || !load) return null;
    // Holding an arrow key should not ask for every row it passes.
    await new Promise((r) => setTimeout(r, 150));
    if (signal.aborted) return null;
    const whole = await load(signal);
    return whole.binary ? '0x' + whole.value : whole.value;
  }, []);
  const { text, json } = useMemo(() => pretty(full.data ?? cellText(value)), [full.data, value]);
  const short = text.slice(0, LONG).split('\n').slice(0, LINES).join('\n');
  const long = short.length < text.length;
  return (
    <>
      <pre className={(json || cut?.binary ? 'code' : '') + (value === null ? ' quiet' : '')}>{long && !all ? short + '…' : text}</pre>
      {long && <button className="plain" aria-expanded={all} onClick={() => setAll(!all)}>{all ? t.showLess : t.showAll}</button>}
      {cut?.binary && <p className="quiet">{t.binary(cut.bytes)}</p>}
      {cut && !load && isCut(value) && <p className="quiet">{t.cellCut(cut.bytes)}</p>}
      {full.error && <p className="bad" role="alert">{errorText(t, full.error)}</p>}
    </>
  );
}
