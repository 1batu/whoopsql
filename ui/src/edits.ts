import type { Cell, EditBatch, EditConflict, Value } from './api';

interface Known { key: Cell[]; original: Record<string, Value> }
/** Changes waiting to be saved. Rows are named by their key, so paging and filtering cannot lose them. */
export interface Edits {
  updates: Record<string, Known & { set: Record<string, Value> }>;
  deletes: Record<string, Known>;
  inserts: { id: string; values: Record<string, Value> }[];
}
export const noEdits: Edits = { updates: {}, deletes: {}, inserts: [] };

/** Long values arrive as only their beginning. */
export const isCut = (v: Cell) => v !== null && typeof v === 'object' && !(v.binary && v.preview.length === v.bytes * 2);
export const toCell = (v: Value): Cell => (v !== null && typeof v === 'object' ? { preview: v.hex, bytes: v.hex.length / 2, binary: true } : v);
const toValue = (v: Cell): Value => (v !== null && typeof v === 'object' ? { hex: v.preview } : v);
const same = (a: Value | undefined, b: Value | undefined) => JSON.stringify(a) === JSON.stringify(b);

/** What was first read. The server compares it before writing. A shortened value cannot be compared, so it is left out. */
export const known = (key: Cell[], columns: string[], row: Cell[]): Known =>
  ({ key, original: Object.fromEntries(columns.flatMap((c, i) => (isCut(row[i]) ? [] : [[c, toValue(row[i])]]))) });

const without = <T,>(all: Record<string, T>, ids: string[]) => Object.fromEntries(Object.entries(all).filter(([id]) => !ids.includes(id)));

/** Puts one value in the same column of every given row. Without a value the column goes back to what it was. */
export function setCell(e: Edits, rows: { id: string; base: Known }[], column: string, value: Value | undefined): Edits {
  const fresh = new Set(e.inserts.map((x) => x.id));
  const mine = new Set(rows.map((r) => r.id));
  const updates = { ...e.updates };
  for (const { id, base } of rows) {
    if (fresh.has(id)) continue;
    // The first reading wins, because a later one could hide what someone else did in between.
    const u = updates[id] ?? { ...base, set: {} };
    const original = { ...base.original, ...u.original };
    const set = { ...u.set };
    if (value === undefined || same(value, original[column])) delete set[column];
    else set[column] = value;
    if (Object.keys(set).length) updates[id] = { ...u, original, set };
    else delete updates[id];
  }
  const inserts = e.inserts.map((x) => {
    if (!mine.has(x.id)) return x;
    const { [column]: _, ...values } = x.values;
    return { ...x, values: value === undefined ? values : { ...values, [column]: value } };
  });
  return { ...e, updates, inserts };
}
export const revert = (e: Edits, ids: string[]): Edits =>
  ({ updates: without(e.updates, ids), deletes: without(e.deletes, ids), inserts: e.inserts.filter((x) => !ids.includes(x.id)) });
export const remove = (e: Edits, rows: { id: string; base: Known }[]): Edits => ({
  ...e,
  deletes: { ...e.deletes, ...Object.fromEntries(rows.filter((r) => !e.inserts.some((x) => x.id === r.id)).map((r) => [r.id, e.updates[r.id] ? { key: r.base.key, original: e.updates[r.id].original } : r.base])) },
  inserts: e.inserts.filter((x) => !rows.some((r) => r.id === x.id)),
});

/** The rows to write, and which row each entry stands for. A row about to be deleted is not updated first. */
export function toBatch(e: Edits): { batch: EditBatch; ids: { update: string[]; delete: string[] } } {
  const update = Object.keys(e.updates).filter((id) => !e.deletes[id]);
  return {
    batch: { updates: update.map((id) => e.updates[id]), deletes: Object.values(e.deletes), inserts: e.inserts.map(({ values }) => ({ values })) },
    ids: { update, delete: Object.keys(e.deletes) },
  };
}
export const countEdits = (e: Edits | undefined) => (e ? Object.keys({ ...e.updates, ...e.deletes }).length + e.inserts.length : 0);

/** Accepts what is in the table now as the new starting point, so the same change can be written over it. */
export function writeOver(e: Edits, conflicts: EditConflict[]): Edits {
  const { ids } = toBatch(e);
  // There is nothing left to write over when the row itself is gone.
  let next = revert(e, conflicts.filter((c) => c.missing).map((c) => ids[c.op][c.index]));
  for (const c of conflicts) {
    if (c.missing) continue;
    const kind = c.op === 'update' ? 'updates' : 'deletes';
    const id = ids[c.op][c.index];
    const original = { ...next[kind][id].original };
    for (const d of c.diffs) {
      if (isCut(d.actual)) delete original[d.column];
      else original[d.column] = toValue(d.actual);
    }
    next = { ...next, [kind]: { ...next[kind], [id]: { ...next[kind][id], original } } };
  }
  return next;
}
