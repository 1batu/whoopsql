import { memo, useEffect, useId, useMemo, useRef, useState, type ClipboardEvent, type KeyboardEvent, type MouseEvent, type PointerEvent, type RefObject } from 'react';
import { ArrowDown, ArrowUp, ArrowUpRight, KeyRound } from 'lucide-react';
import type { Cell, Shape as Kind, Sort } from './api';
import { noFill, useText } from './i18n';
import { useNarrow } from './narrow';

/** The heights of a row and of the names above them. A finger needs more than a mouse. */
export const useHeights = () => (useNarrow() ? { ROW: 44, HEAD: 44 } : { ROW: 32, HEAD: 42 });
const EXTRA = 12;
const PAD = 14;
const SIDE = 10;

/** The column counts from the left as shown, not as stored. */
export interface At { r: number; c: number }
/** How a row differs from what is stored. */
export interface Mark { state?: 'new' | 'gone'; was: Record<string, string>; unset?: string[] }
export interface Editing { id: string; r: number; col: number; text: string; end: (text: string | null, move: number) => void }

export function cellText(v: Cell) {
  if (v === null) return 'NULL';
  if (typeof v === 'object') return v.binary ? `0x${v.preview}${v.preview.length < v.bytes * 2 ? '…' : ''}` : v.preview + '…';
  return String(v);
}

const ruler = document.createElement('div');
ruler.className = 'ruler';
/** The widest of these texts. The page draws them itself, because a canvas sets a decimal point tighter than the table does. */
function widest(texts: Iterable<string>, bold = false) {
  ruler.style.fontWeight = bold ? '600' : '400';
  ruler.textContent = [...texts].join('\n');
  document.body.append(ruler);
  const { width } = ruler.getBoundingClientRect();
  ruler.remove();
  return Math.ceil(width) + 1;
}
const EXACT = new Set<Kind | undefined>(['number', 'date']);
function fit(name: string, mark: boolean, rows: Cell[][], c: number, max: number) {
  // All digits are equally wide in the table, so most numbers and dates come down to a few patterns.
  const texts = new Set(rows.map((row) => cellText(row[c]).slice(0, 240).replace(/\d/g, '0').replace(/\s+/g, ' ')));
  const width = Math.max(widest([name], true) + 20 + (mark ? 20 : 0), widest(texts));
  return Math.min(max, Math.max(56, width + 2 * PAD));
}

interface Shape { col: number; width: number; numeric: boolean; dim: boolean; link: boolean }

function CellInput({ edit, label }: { edit: Editing; label: string }) {
  const box = useRef<HTMLInputElement>(null);
  const over = useRef(false);
  const finish = (text: string | null, move = 0) => { if (!over.current) { over.current = true; edit.end(text, move); } };
  useEffect(() => {
    const el = box.current!;
    el.focus();
    el.select();
    // Scrolling far away removes the row, and what was typed must not go with it.
    return () => finish(el.value);
  }, []);
  return (
    <input
      ref={box} defaultValue={edit.text} aria-label={label} spellCheck={false} {...noFill} onBlur={(e) => finish(e.target.value)}
      onDoubleClick={(e) => e.stopPropagation()} onPointerDown={(e) => e.stopPropagation()}
      onKeyDown={(e) => {
        if (e.metaKey || e.ctrlKey || e.nativeEvent.isComposing) return;
        e.stopPropagation();
        if (e.key === 'Enter') finish(e.currentTarget.value);
        else if (e.key === 'Escape') finish(null);
        else if (e.key === 'Tab') finish(e.currentTarget.value, e.shiftKey ? -1 : 1);
        else return;
        e.preventDefault();
      }}
    />
  );
}

const GridRow = memo(function GridRow({ id, r, row, shape, names, mark, edit, now, picked, back, onOpen, onFollow }: {
  id: string; r: number; row: Cell[]; shape: Shape[]; names: string[]; mark?: Mark; edit?: Editing; now: number; picked: boolean; back: boolean;
  onOpen: (row: number, c: number) => void; onFollow: (row: number, c: number) => void;
}) {
  const t = useText();
  const { ROW, HEAD } = useHeights();
  return (
    <div
      role="row" aria-rowindex={r + 2} aria-selected={picked} style={{ top: HEAD + r * ROW }}
      className={'grid-row' + (r % 2 ? '' : ' alt') + (picked ? ' now' : '') + (back ? ' back' : '') + (mark?.state ? ' ' + mark.state : '')}
    >
      {shape.map(({ col, width, numeric, dim, link }, c) => {
        const v = row[col];
        const was = mark?.was[names[col]];
        const unset = mark?.unset?.includes(names[col]);
        const text = unset ? t.byDefault : cellText(v).slice(0, 300);
        return (
          <div
            key={c} id={`${id}-${r}-${c}`} role="gridcell" data-r={r} data-c={c} style={{ width }} onDoubleClick={() => onOpen(r, c)}
            className={(numeric ? 'num' : '') + (dim || v === null ? ' quiet' : '') + (edit?.col === col ? ' typing' : '') + (now === c ? ' cell-now' : '')}
          >
            {edit?.col === col ? <CellInput key={edit.id} edit={edit} label={names[col]} /> : was === undefined ? text : <u title={t.wasValue(was)}>{text}</u>}
            {link && v !== null && edit?.col !== col && <button className="follow" tabIndex={-1} aria-label={t.follow} title={t.follow} onClick={() => onFollow(r, c)} onDoubleClick={(e) => e.stopPropagation()}><ArrowUpRight size={16} /></button>}
          </div>
        );
      })}
    </div>
  );
});

interface Props {
  label: string;
  columns: string[];
  /** Which columns to show and in what order. */
  order?: number[];
  types?: string[];
  kinds?: Kind[];
  marks?: Map<number, Mark>;
  editing?: Editing;
  /** Starts changing a cell. False when it cannot be changed here. */
  onEdit?: (r: number, column: number) => boolean;
  onDelete?: () => void;
  keys?: string[];
  links?: string[];
  rows: Cell[][];
  cur: At | null;
  onCur: (at: At) => void;
  /** Rows chosen together. Without it only the current row can be chosen. */
  sel?: Set<number>;
  onSel?: (rows: Set<number>) => void;
  /** Read the chosen row in full. */
  onOpen: () => void;
  /** Show or hide the row reader without leaving the table. */
  onPeek: () => void;
  sort?: Sort[];
  onSort?: (column: string, more: boolean) => void;
  onFollow?: (r: number, column: number) => void;
  onMenu?: (e: { currentTarget: EventTarget; clientX: number; clientY: number }, at: At | null, column: number) => void;
  onCopyRows?: () => void;
  /** Rows that undo has just brought back. */
  back?: Set<number>;
  /** Changes when these are other rows, and then reading starts at the top. */
  place?: string;
  /** The row to start from in the next place. Used once. */
  top?: RefObject<number>;
}

export function Grid({ label, columns, order, types, kinds, marks: rowMarks, editing, onEdit, onDelete, keys, links, rows, cur, onCur, sel, onSel, onOpen, onPeek, sort, onSort, onFollow, onMenu, onCopyRows, back, place, top }: Props) {
  const t = useText();
  const narrow = useNarrow();
  const { ROW, HEAD } = useHeights();
  const id = useId();
  const box = useRef<HTMLDivElement>(null);
  const anchor = useRef(0);
  const [first, setFirst] = useState(0);
  const [room, setRoom] = useState({ width: 0, height: 800 });
  const [sizes, setSizes] = useState<Record<number, number>>({});
  const drag = useRef<{ col: number; x: number; width: number } | null>(null);
  const shown = useMemo(() => order ?? columns.map((_, i) => i), [order, columns]);

  // Rows are memoized, so they need callbacks that never change.
  const latest = useRef({ onOpen, onCur, onEdit, onFollow, shown });
  latest.current = { onOpen, onCur, onEdit, onFollow, shown };
  const open = useRef((r: number, c: number) => { const l = latest.current; l.onCur({ r, c }); if (!l.onEdit?.(r, l.shown[c])) l.onOpen(); }).current;
  const follow = useRef((r: number, c: number) => latest.current.onFollow?.(r, latest.current.shown[c])).current;

  useEffect(() => {
    const watch = new ResizeObserver(() => { const el = box.current; if (el) setRoom({ width: el.clientWidth, height: el.clientHeight }); });
    watch.observe(box.current!);
    return () => watch.disconnect();
  }, []);

  useEffect(() => {
    box.current!.scrollTop = (top?.current ?? 0) * ROW;
    if (top) top.current = 0;
  }, [place]);

  const start = Math.max(0, first - EXTRA);
  const end = Math.min(rows.length, first + Math.ceil(room.height / ROW) + EXTRA);

  const sample = useMemo(() => rows.slice(0, 100), [rows]);
  const marks = columns.map((c) => !!keys?.includes(c));
  const shape = useMemo(() => {
    const list = shown.map((col): Shape => {
      const link = !!links?.includes(columns[col]);
      // A shortened number, date or key is a wrong one, so these always get the room they need.
      const exact = marks[col] || link || EXACT.has(kinds?.[col]);
      return {
        col, link, width: sizes[col] ?? (exact ? fit(columns[col], marks[col], rows, col, Infinity) + (link ? 24 : 0) : fit(columns[col], marks[col], sample, col, 320)),
        numeric: kinds?.[col] === 'number',
        dim: marks[col] || kinds?.[col] === 'date',
      };
    });
    // Spare room goes to the text columns, so a narrow table still fills the page.
    const loose = list.filter((x) => !x.numeric && !marks[x.col] && sizes[x.col] === undefined);
    const spare = room.width - 2 * SIDE - list.reduce((sum, x) => sum + x.width, 0);
    const base = loose.reduce((sum, x) => sum + x.width, 0);
    if (spare > 0) for (const x of loose) x.width += Math.floor((spare * x.width) / base);
    return list;
  }, [columns, shown, marks.join(), types?.join(), kinds?.join(), links?.join(), rows, sizes, room.width]);
  const width = shape.reduce((sum, c) => sum + c.width, 2 * SIDE);

  useEffect(() => {
    if (!back?.size) return;
    const el = box.current!;
    const y = Math.min(...back) * ROW;
    if (y < el.scrollTop || y + ROW + HEAD > el.scrollTop + el.clientHeight - 90) el.scrollTop = Math.max(0, y - 2 * ROW);
  }, [back]);

  const span = (a: number, b: number) => new Set(Array.from({ length: Math.abs(a - b) + 1 }, (_, i) => Math.min(a, b) + i));
  function choose(r: number, c: number, e: { shiftKey: boolean; metaKey?: boolean; ctrlKey?: boolean }, click: boolean) {
    onCur({ r, c });
    if (!onSel) return;
    if (e.shiftKey) { onSel(span(anchor.current, r)); return; }
    anchor.current = r;
    if (click && (e.metaKey || e.ctrlKey)) {
      const next = new Set(sel);
      if (!next.delete(r)) next.add(r);
      onSel(next);
    } else onSel(new Set([r]));
  }

  function move(r: number, c: number, e: KeyboardEvent) {
    r = Math.max(0, Math.min(rows.length - 1, r));
    c = Math.max(0, Math.min(shape.length - 1, c));
    choose(r, c, { shiftKey: e.shiftKey }, false);
    const el = box.current!;
    const y = r * ROW;
    // The floating bars cover the lower edge, so the chosen row stays above them.
    if (y < el.scrollTop) el.scrollTop = y;
    else if (y + ROW + HEAD > el.scrollTop + el.clientHeight - 90) el.scrollTop = y + ROW + HEAD + 90 - el.clientHeight;
    const left = shape.slice(0, c).reduce((sum, x) => sum + x.width, 0);
    if (left < el.scrollLeft) el.scrollLeft = left;
    else if (left + shape[c].width + 2 * SIDE > el.scrollLeft + el.clientWidth) el.scrollLeft = left + shape[c].width + 2 * SIDE - el.clientWidth;
  }

  function onKey(e: KeyboardEvent) {
    if (!rows.length || e.altKey || e.target !== e.currentTarget) return;
    // The chosen row can disappear. Then the keys start again from what is on screen.
    const { r, c } = cur ?? { r: Math.min(first, rows.length - 1), c: 0 };
    const page = Math.max(1, Math.floor((room.height - HEAD - 90) / ROW) - 1);
    const all = e.ctrlKey || e.metaKey;
    const to: Record<string, [number, number]> = {
      ArrowUp: [all ? 0 : r - 1, c], ArrowDown: [all ? rows.length - 1 : r + 1, c],
      ArrowLeft: [r, all ? 0 : c - 1], ArrowRight: [r, all ? shape.length - 1 : c + 1],
      Home: [all ? 0 : r, 0], End: [all ? rows.length - 1 : r, shape.length - 1],
      PageUp: [r - page, c], PageDown: [r + page, c],
    };
    if (to[e.key]) move(...(cur ? to[e.key] : [r, c] as [number, number]), e);
    else if (all && e.key === 'a' && onSel) onSel(span(0, rows.length - 1));
    else if (e.key === 'Enter' && !all && cur) open(cur.r, cur.c);
    else if ((e.key === 'Delete' || e.key === 'Backspace') && cur && onDelete) onDelete();
    else if (e.key === ' ') onPeek();
    else return;
    e.preventDefault();
  }

  function onCopy(e: ClipboardEvent) {
    if (!cur || !getSelection()?.isCollapsed) return;
    const v = rows[cur.r][shown[cur.c]];
    if (sel && sel.size > 1 && onCopyRows) onCopyRows();
    // A shortened value must not be copied as if it were whole.
    else if (v !== null && typeof v === 'object') onOpen();
    else e.clipboardData.setData('text/plain', cellText(v));
    e.preventDefault();
  }

  const cellAt = (target: EventTarget) => {
    const at = (target as HTMLElement).closest<HTMLElement>('[data-r]')?.dataset;
    return at && { r: Number(at.r), c: Number(at.c) };
  };
  const press = useRef<{ x: number; y: number; timer: ReturnType<typeof setTimeout> } | null>(null);
  const touched = useRef(false);
  const held = useRef(false);
  const letGo = () => { clearTimeout(press.current?.timer); press.current = null; };
  useEffect(() => letGo, []);
  function onDown(e: PointerEvent) {
    held.current = false;
    touched.current = e.pointerType === 'touch';
    if (touched.current) {
      // A finger that comes down may be about to scroll, so choosing waits for the tap. Not every phone reports a long press, so it is timed here.
      letGo();
      const { target, clientX, clientY } = e;
      press.current = { x: clientX, y: clientY, timer: setTimeout(() => { held.current = true; menuAt(target as HTMLElement, clientX, clientY); }, 450) };
      return;
    }
    const at = cellAt(e.target);
    if (e.button !== 0 || !at || (e.target as HTMLElement).closest('button')) return;
    if (e.shiftKey) e.preventDefault();
    box.current!.focus();
    choose(at.r, at.c, e, true);
  }
  function onMove(e: PointerEvent) {
    if (press.current && Math.hypot(e.clientX - press.current.x, e.clientY - press.current.y) > 10) letGo();
  }
  function onClick(e: MouseEvent) {
    const at = cellAt(e.target);
    if (held.current || !at || (e.target as HTMLElement).closest('button, input')) return;
    if (touched.current) choose(at.r, at.c, e, true);
    // There is no room for the row beside the table.
    if (narrow) onPeek();
  }
  function onContext(e: MouseEvent) {
    if (!onMenu) return;
    if (touched.current) e.preventDefault();
    else if (menuAt(e.target as HTMLElement, e.clientX, e.clientY)) e.preventDefault();
  }
  function menuAt(target: HTMLElement, clientX: number, clientY: number) {
    const at = cellAt(target);
    const head = target.closest<HTMLElement>('[data-col]')?.dataset.col;
    if (!onMenu || !at && head === undefined) return false;
    if (at && !sel?.has(at.r)) choose(at.r, at.c, { shiftKey: false }, false);
    else if (at) onCur(at);
    onMenu({ currentTarget: box.current!, clientX, clientY }, at ?? null, at ? shown[at.c] : Number(head));
    return true;
  }

  function onGrip(e: PointerEvent<HTMLElement>, x: Shape) {
    e.preventDefault();
    e.stopPropagation();
    e.currentTarget.setPointerCapture(e.pointerId);
    drag.current = { col: x.col, x: e.clientX, width: x.width };
  }
  function onDrag(e: PointerEvent) {
    const d = drag.current;
    if (d) setSizes((s) => ({ ...s, [d.col]: Math.max(48, Math.round(d.width + e.clientX - d.x)) }));
  }

  const visible = cur && cur.r >= start && cur.r < end;
  return (
    <div
      ref={box} className="grid" role="grid" aria-label={label} tabIndex={0} aria-multiselectable={!!onSel}
      aria-rowcount={rows.length + 1} aria-colcount={shape.length} aria-activedescendant={visible ? `${id}-${cur.r}-${cur.c}` : undefined}
      onKeyDown={onKey} onCopy={onCopy} onPointerDown={onDown} onPointerMove={onMove} onPointerUp={letGo} onPointerCancel={letGo}
      onClickCapture={(e) => { if (held.current) { e.preventDefault(); e.stopPropagation(); } }} onClick={onClick} onContextMenu={onContext}
      onScroll={(e) => setFirst(Math.floor(e.currentTarget.scrollTop / ROW))}
    >
      <div className="grid-head" role="row" aria-rowindex={1} style={{ width }}>
        {shape.map((x) => {
          const name = columns[x.col];
          const at = sort?.findIndex((s) => s.column === name) ?? -1;
          const dir = at < 0 ? undefined : sort![at].dir;
          const inner = <>{marks[x.col] && <KeyRound size={16} />}<span>{name}</span>{dir && (dir === 'asc' ? <ArrowUp size={16} /> : <ArrowDown size={16} />)}{dir && sort!.length > 1 && <small>{at + 1}</small>}</>;
          return (
            <div
              key={x.col} role="columnheader" data-col={x.col} style={{ width: x.width }} className={(x.numeric ? 'num' : '') + (dir ? ' sorted' : '')}
              title={[name, types?.[x.col], marks[x.col] && t.key].filter(Boolean).join(', ')} aria-sort={dir && (dir === 'asc' ? 'ascending' : 'descending')}
            >
              {onSort ? <button type="button" onClick={(e) => onSort(name, e.shiftKey)}>{inner}</button> : <span className="name">{inner}</span>}
              <i
                className="grip" onPointerDown={(e) => onGrip(e, x)} onPointerMove={onDrag}
                onPointerUp={() => { drag.current = null; }} onPointerCancel={() => { drag.current = null; }}
                onDoubleClick={() => setSizes((s) => ({ ...s, [x.col]: fit(name, marks[x.col], rows, x.col, 1200) }))}
              />
            </div>
          );
        })}
      </div>
      <div role="rowgroup" className="rows" style={{ height: rows.length * ROW, width }}>
        {rows.slice(start, end).map((row, i) => (
          <GridRow
            key={start + i} id={id} r={start + i} row={row} shape={shape} names={columns} mark={rowMarks?.get(start + i)} edit={editing?.r === start + i ? editing : undefined} now={cur?.r === start + i ? cur.c : -1}
            picked={sel?.size ? sel.has(start + i) : cur?.r === start + i} back={!!back?.has(start + i)} onOpen={open} onFollow={follow}
          />
        ))}
      </div>
    </div>
  );
}
