import { useEffect, useMemo, useRef, useState, type ComponentProps, type ReactNode } from 'react';
import { Ellipsis, Search, X } from 'lucide-react';
import type { Cell } from './api';
import { Field, ReadOnly, type FieldSource, type LoadFull } from './Fields';
import { Grid, type At } from './Grid';
import { noFill, useText } from './i18n';
import { useBack } from './back';
import { useNarrow } from './narrow';
import { Split } from './Split';

interface Props extends Omit<ComponentProps<typeof Grid>, 'cur' | 'onCur' | 'onOpen' | 'onPeek'> {
  /** Names for the rows, for when their values cannot tell them apart. */
  ids?: string[];
  loadFull?: LoadFull;
  fields?: FieldSource;
  /** Going up asks for the panel, with the current field ready to type in. */
  entry?: number;
  details: boolean;
  onDetails: (open: boolean) => void;
  panelWidth: number;
  onPanelWidth: (width: number) => void;
  /** Reads the chosen row again when the same page no longer has it, for example because a saved value moved it out of the filter. */
  lost?: (id: string, signal: AbortSignal) => Promise<Cell[] | null>;
  lostNote?: string;
  /** Takes the place of the table when there are no rows. */
  children?: ReactNode;
}

/** A table with a panel beside it that shows the chosen row field by field, and changes it where that is possible. */
export function Data({ details, onDetails, panelWidth, onPanelWidth, lost, lostNote, children, ids, loadFull, fields, entry = 0, ...grid }: Props) {
  const { columns, rows, types, sel, editing } = grid;
  const order = grid.order ?? columns.map((_, i) => i);
  const t = useText();
  const narrow = useNarrow();
  const [chosen, setChosen] = useState<{ id: string; at: At; place?: string } | null>(null);
  const [left, setLeft] = useState<{ id: string; row: Cell[] | null } | null>(null);
  const [wanted, setWanted] = useState('');
  const [entered, setEntered] = useState(0);
  // The choice belongs to a row, not to a position.
  const idOf = (r: number) => ids?.[r] ?? JSON.stringify(rows[r]);
  const cur = useMemo(() => {
    if (!chosen) return null;
    const { r, c } = chosen.at;
    if (rows[r] && idOf(r) === chosen.id) return chosen.at;
    const now = ids?.indexOf(chosen.id) ?? -1;
    return now < 0 ? null : { r: now, c };
  }, [chosen, rows, ids]);
  const setCur = (at: At) => setChosen({ id: idOf(at.r), at, place: grid.place });
  const gone = lost && chosen && !cur && chosen.place === grid.place ? chosen.id : null;
  useEffect(() => {
    if (!gone) return;
    const mine = new AbortController();
    const settle = (row: Cell[] | null) => { if (!mine.signal.aborted) setLeft({ id: gone, row }); };
    lost!(gone, mine.signal).then(settle, () => settle(null));
    return () => mine.abort();
  }, [gone, rows]);
  const asking = !!gone && left?.id !== gone;
  const kept = gone && !asking ? left!.row : null;
  const panel = useRef<HTMLElement>(null);
  const area = useRef<HTMLDivElement>(null);

  const open = () => { onDetails(true); setWanted(''); setEntered((n) => n + 1); };
  useEffect(() => { if (entry) open(); }, [entry]);
  useEffect(() => {
    if (entered && details) (panel.current?.querySelector<HTMLElement>('.now :is(input, textarea, .pop)') ?? panel.current)?.focus();
  }, [entered]);
  useEffect(() => { panel.current?.querySelector('.now')?.scrollIntoView({ block: 'nearest' }); }, [cur?.r, cur?.c, details]);
  // The panel follows the cell being typed in, also into a row that was just added.
  useEffect(() => { if (editing) setCur({ r: editing.r, c: Math.max(0, order.indexOf(editing.col)) }); }, [editing?.id]);
  // The panel writes to the row it shows, so that is always one of the highlighted rows, also after duplicating or coming back from the structure.
  useEffect(() => {
    if (sel?.size && !(cur && sel.has(cur.r))) setCur({ r: Math.min(...sel), c: cur?.c ?? 0 });
  }, [sel]);

  // On a phone the panel covers the table, so it waits for a row.
  const shown = details && (narrow ? cur || kept : rows.length > 0 || asking || kept);
  useBack(!!shown, () => onDetails(false));
  const many = !!cur && !!fields && !fields.closed && !!sel && sel.size > 1 && sel.has(cur.r);
  const chosenRows = !cur ? [] : many ? [...sel].sort((a, b) => a - b) : [cur.r];
  // Columns hidden in the table still belong to the row.
  const all = [...order, ...columns.map((_, i) => i).filter((i) => !order.includes(i))].filter((c) => columns[c].toLowerCase().includes(wanted.trim().toLowerCase()));
  return (
    <div className="data" ref={area}>
      {rows.length > 0 || !children ? <Grid {...grid} cur={cur} onCur={setCur} onOpen={open} onPeek={() => onDetails(narrow ? !shown : !details)} /> : children}
      {shown && (
        <aside
          ref={panel} className="details row" tabIndex={-1} aria-label={t.details}
          onKeyDown={(e) => { if (e.key === 'Escape' && !e.defaultPrevented) { e.preventDefault(); area.current?.querySelector<HTMLElement>('.grid')?.focus(); } }}
        >
          <Split label={t.panelWidth} value={panelWidth} min={240} max={640} flip onChange={onPanelWidth} onShut={() => onDetails(false)} />
          <header>
            <label className="search"><Search size={16} /><input {...noFill} value={wanted} placeholder={t.findField} aria-label={t.findField} spellCheck={false} onChange={(e) => setWanted(e.target.value)} /></label>
            {narrow && cur && grid.onMenu && <button className="x" aria-label={t.moreActions} onClick={(e) => grid.onMenu!(e, cur, order[cur.c])}><Ellipsis size={18} /></button>}
            <button className="x" aria-label={t.close} title={t.close} onClick={() => onDetails(false)}><X size={16} /></button>
            {fields?.closed && <p className="quiet">{fields.closed}</p>}
            {kept && <p className="part" role="status">{lostNote}</p>}
            {many && <p className="part" role="status">{t.writesTo(chosenRows.length)}</p>}
          </header>
          <div className="fields">
            {!cur && !kept && !asking && <p className="quiet">{fields && !fields.closed ? t.pickToEdit : t.pickRow}</p>}
            {(cur || kept) && all.length === 0 && <p className="quiet">{t.noField}</p>}
            {kept && all.map((c) => (
              <section key={`left-${c}`}><h3><b>{columns[c]}</b><small>{types?.[c]}</small></h3><ReadOnly key={JSON.stringify(kept[c])} value={kept[c]} /></section>
            ))}
            {cur && all.map((c) => (fields && !fields.closed
              ? <Field
                  key={`${many ? 'many' : idOf(cur.r)}-${c}`} name={columns[c]} type={types?.[c] ?? ''} kind={grid.kinds?.[c]} isKey={!!grid.keys?.includes(columns[c])} col={c}
                  rows={chosenRows} cells={chosenRows.map((r) => rows[r][c])} now={c === order[cur.c]} source={fields} load={loadFull}
                  onFocus={() => { const at = order.indexOf(c); if (at >= 0 && at !== cur.c) setCur({ r: cur.r, c: at }); }}
                />
              : <section key={`${cur.r}-${c}`} className={c === order[cur.c] ? 'now' : ''}>
                  <h3><b>{columns[c]}</b><small>{types?.[c]}</small></h3>
                  <ReadOnly value={rows[cur.r][c]} load={loadFull && ((s) => loadFull(cur.r, c, s))} />
                </section>
            ))}
          </div>
        </aside>
      )}
    </div>
  );
}
