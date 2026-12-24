// A small in-memory server that follows the agreed API. Development and the demo on the website use it, the program itself never does.
import type { Cell, Change, Plan, RowFilter, Shape, Sort, Statement, Value } from './api';
import { sample, type Table } from './mock-data';
import { compile, bind, fixed, isNumber, isVolatile, localNow, parse, parseWhere, select, SessionCommand, sorted, SqlError, test, Unsupported, type Col, type Command, type Node, type Raw, type Row } from './mock-sql';

interface Backup { table: string; before: Row[]; after: Row[]; whole?: Table; steps?: { before: Row | null; after: Row | null }[] }

const options = new URLSearchParams(location.search);
/** ?busy=1 in the address is a server with other people on it: undo and saving run into their changes, sessions is huge, and answers take a while. */
const busy = options.has('busy');
const pause = (ms: number) => (busy ? new Promise((r) => setTimeout(r, ms)) : undefined);

class Fail extends Error {
  constructor(public status: number, public code: string, message = '', public mysqlCode?: number, public filterIndex?: number) { super(message); }
}
/** What the SQL engine says, in the words of the server. Its own mistakes stay visible. */
function asFail(e: unknown) {
  if (e instanceof Fail) return e;
  if (e instanceof SqlError) return sqlFail(e.message, e.code);
  if (e instanceof SessionCommand) return new Fail(400, 'session_command');
  if (!(e instanceof Unsupported)) throw e;
  const near = e.near.replace(/\s+/g, ' ').trim();
  const at = near.length > 60 ? `${near.slice(0, 60)}…` : near;
  return new Fail(400, 'sql', localStorage.getItem('lang') === 'tr'
    ? `Buradaki örnek veri bu SQL’in ${at ? `“${at}” kısmını` : 'sonunu'} anlamadı, hiçbir şey çalışmadı. Gerçek kullanımda SQL’inizi veritabanı sunucunuz okur.`
    : `The sample data here does not understand ${at ? `“${at}”` : 'the end of this SQL'}, so nothing ran. In real use your database server reads the SQL.`);
}
const sqlFail = (message: string, code = 1064) => new Fail(400, 'sql', message, code);

const shop = sample(busy);
const dbs: Record<string, Record<string, Table>> = { shop, blog: {} };

/** Deleting a customer takes their sessions along, which is the one thing here that cannot be undone. */
const LINKS = [{ from: 'sessions', column: 'customer_id', to: 'customers' }];
const NULLABLE = new Set(['notes', 'avatar', 'address', 'line', 'message']);
const UNIQUE: Record<string, string> = { customers: 'email' };
const DEFAULTS: Record<string, string> = { stock: '0', status: "'pending'", quantity: '1', created_at: 'current_timestamp()', seen_at: 'current_timestamp()' };

let me = sessionStorage.getItem('mock-user');
let nextId = 1;
const changes: Change[] = [];
const backups = new Map<string, Backup>();
const plans = new Map<string, Plan>();
const cancels = new Map<string, () => void>();

const keyOf = (t: Table, row: Row) => row.slice(0, t.keys);
const id = (x: Row) => JSON.stringify(x);
const count = (t: Table, rows: number) => (t.claims === undefined ? rows : Math.round((rows / Math.max(1, t.rows.length)) * t.claims));

function cell(v: Raw): Cell {
  if (v !== null && typeof v === 'object') return { preview: v.hex.slice(0, 128), bytes: v.hex.length / 2, binary: true };
  if (typeof v === 'string' && v.length > 1024) return { preview: v.slice(0, 1024), bytes: new TextEncoder().encode(v).length, binary: false };
  return v;
}

/** The server sends every number as text. */
const show = (_: Table, row: Row) => row.map((v): Cell => (typeof v === 'number' ? String(v) : cell(v)));
const shapeOf = (type: string): Shape => (/int|decimal|float|double/.test(type) ? 'number' : /date|time/.test(type) ? 'date' : type === 'json' ? 'json' : /blob|binary/.test(type) ? 'binary' : 'text');
const typesOf = (t: Table) => t.columns.map((c) => shapeOf(c[1]));
function find(db: string, name: string) {
  const t = dbs[db]?.[name];
  if (!t) throw sqlFail(`Table '${db}.${name}' doesn't exist`, 1146);
  return t;
}
function columnAt(t: Table, name: string) {
  const i = t.columns.findIndex((c) => c[0].toLowerCase() === name.toLowerCase());
  if (i < 0) throw sqlFail(`Unknown column '${name}' in 'SET'`, 1054);
  return i;
}
const colsOf = (t: Table, name: string): Col[] => t.columns.map((c, i) => ({ name: c[0], type: c[1], of: name, key: i < t.keys }));
const quote = (name: string) => `\`${name.replaceAll('`', '``')}\``;

type Write = Extract<Command, { kind: 'update' | 'delete' }>;
function matched(t: Table, p: Write) {
  const cols = colsOf(t, p.table);
  const rows = sorted(t.rows.filter(test(p.where, cols)), p.order.map((o) => ({ value: compile(bind(o.by, cols, 'ORDER BY'), cols), desc: o.desc })));
  return p.limit === undefined ? rows : rows.slice(0, p.limit);
}
/** Sets the new values one after another, the way MySQL does, so a later one sees the earlier ones. */
function changer(t: Table, p: Extract<Command, { kind: 'update' }>) {
  const cols = colsOf(t, p.table);
  const sets = p.set.map(({ column, to }) => ({ c: columnAt(t, column), value: compile(bind(to, cols, 'SET'), cols) }));
  return (row: Row) => { const copy = [...row]; for (const { c, value } of sets) copy[c] = raw(t, c, value(copy)); return copy; };
}

function planOne(p: Command, db: string, n: number): Statement {
  const base = { id: String(n), sql: p.text, rowsExact: true, undoable: false, noWhere: false, large: false };
  if (p.kind === 'select' || p.kind === 'show') {
    // Wrong names are known now, but a real server only says so when it runs.
    return { ...base, kind: 'read' };
  }
  const t = find(db, p.table);
  if (p.kind === 'insert') return { ...base, kind: 'other', reason: 'unsupported' };
  const writesRows = p.kind === 'delete' || p.kind === 'update';
  const certain = !writesRows || !(isVolatile(p.where) || p.order.some((o) => isVolatile(o.by)));
  const hit = !certain ? [] : p.kind === 'delete' || p.kind === 'update' ? matched(t, p) : t.rows;
  // Trying the first few finds a wrong name or value before anything is asked.
  if (p.kind === 'update') hit.slice(0, 5).forEach(changer(t, p));
  const rows = certain ? count(t, hit.length) : undefined;
  const named = (x: Node) => (x.t === 'col' ? x.n.toLowerCase() : '');
  const reason = t.view ? 'is_view' : !t.keys ? 'no_primary_key'
    : p.kind === 'delete' && LINKS.some((l) => l.to === p.table) ? 'cascade'
    : p.kind === 'update' && p.set.some((x) => columnAt(t, x.column) < t.keys) ? 'changes_key'
    : !certain ? 'unstable_where'
    : writesRows && p.limit !== undefined && !t.columns.slice(0, t.keys).every((c) => p.order.some((o) => named(o.by) === c[0])) ? 'limit_without_order'
    : !writesRows && LINKS.some((l) => l.to === p.table || l.from === p.table) ? 'foreign_key' : undefined;
  return {
    ...base, kind: p.kind, table: p.table, rows, rowsExact: rows === undefined || rows <= 100_000, undoable: !reason, reason,
    sample: certain ? { columns: t.columns.map((c) => c[0]), types: typesOf(t), rows: hit.slice(0, 5).map((r) => show(t, r)) } : undefined,
    warnings: reason ? undefined : unsure(), noWhere: writesRows && !p.where, large: writesRows && (rows ?? 0) > 1_000_000,
  };
}

function record(c: Partial<Change> & Pick<Change, 'kind' | 'db' | 'table' | 'sql' | 'rows' | 'state'>, actor = me!) {
  const change: Change = {
    id: String(nextId++), at: new Date().toISOString(), actor, mine: actor === me,
    warnings: c.state === 'undoable' ? unsure()?.concat(c.kind === 'delete' ? 'other_databases_hidden' : []) : undefined, expiresAt: c.state === 'undoable' ? new Date(Date.now() + 7 * 864e5).toISOString() : undefined, ...c,
  };
  changes.unshift(change);
  return change;
}

function write(db: string, s: Statement, withUndo: boolean, actor?: string) {
  const [p] = parse(s.sql);
  const reason = s.reason ?? (withUndo ? undefined : 'turned_off');
  const state = withUndo ? 'undoable' : 'none';
  if (p.kind === 'select' || p.kind === 'show') throw new Fail(400, 'unsupported');
  const name = p.table;
  const t = find(db, name);
  if (p.kind === 'insert') {
    const names = p.columns ?? t.columns.map((c) => c[0]);
    const lists = p.values.map((list, n) => {
      if (list.length !== names.length) throw sqlFail(`Column count doesn't match value count at row ${n + 1}`, 1136);
      return Object.fromEntries(names.flatMap((c, i) => { const to = list[i]; return to ? [[t.columns[columnAt(t, c)][0], compile(bind(to, []), [])([])]] : []; }));
    });
    const added = insert(name, t, t.rows, lists);
    t.rows = added.rows;
    return { change: record({ kind: 'other', db, table: '', sql: s.sql, rows: 0, state: 'none', reason }, actor), affected: lists.length };
  }
  if (t.view) throw sqlFail(`The target table ${name} of the ${p.kind.toUpperCase()} is not updatable`, 1288);
  let backup: Backup;
  let affected: number | undefined;
  if (p.kind === 'drop_table' || p.kind === 'truncate') {
    const from = LINKS.find((l) => l.to === name && dbs[db][l.from])?.from;
    if (from) throw sqlFail(p.kind === 'truncate' ? `Cannot truncate a table referenced in a foreign key constraint (\`${from}\`)` : 'Cannot delete or update a parent row: a foreign key constraint fails', p.kind === 'truncate' ? 1701 : 1451);
    backup = { table: name, before: [], after: [], whole: p.kind === 'truncate' ? { ...t } : t };
    if (p.kind === 'truncate') Object.assign(t, { rows: [], next: t.next && 1, claims: t.claims && 0 });
    else delete dbs[db][name];
  } else {
    const before = matched(t, p);
    affected = count(t, before.length);
    const hit = new Set(before);
    if (p.kind === 'delete') {
      backup = { table: name, before, after: [] };
      if (t.claims !== undefined) t.claims -= affected;
      t.rows = t.rows.filter((r) => !hit.has(r));
      cascade(db, name, before);
    } else {
      const after = before.map(changer(t, p));
      const swap = new Map(before.map((r, i) => [r, after[i]]));
      const rows = t.rows.map((r) => swap.get(r) ?? r);
      check(name, t, rows, after, p.set.map((x) => columnAt(t, x.column)));
      t.rows = rows;
      backup = { table: name, before, after: after.map((r) => [...r]) };
      if (t.busy && after.length > 4) after.slice(0, 4).forEach((r) => { r[2] = (Number(r[2]) + 1).toFixed(2); });
    }
  }
  const change = record({ kind: p.kind, db, table: name, sql: s.sql, rows: affected ?? 0, state, reason }, actor);
  if (withUndo) backups.set(change.id, backup);
  return { change, affected };
}
function cascade(db: string, name: string, gone: Row[]) {
  for (const l of LINKS) {
    const t = l.to === name ? dbs[db][l.from] : undefined;
    if (!t) continue;
    const ids = new Set(gone.map((r) => r[0]));
    const c = columnAt(t, l.column);
    t.rows = t.rows.filter((r) => !ids.has(r[c]));
  }
}
/** The keys, the unique columns and the links that a real server guards. */
function check(name: string, t: Table, rows: Row[], fresh: Row[], touched: number[]) {
  const once = (key: string, of: (r: Row) => string) => {
    const seen = new Set<string>();
    for (const r of rows) { const k = of(r); if (seen.has(k)) throw sqlFail(`Duplicate entry '${k}' for key '${key}'`, 1062); seen.add(k); }
  };
  if (touched.some((c) => c < t.keys)) once('PRIMARY', (r) => keyOf(t, r).join('-'));
  const unique = UNIQUE[name] ? columnAt(t, UNIQUE[name]) : -1;
  if (touched.includes(unique)) once(UNIQUE[name], (r) => String(r[unique]).toLowerCase());
  for (const l of LINKS) {
    const c = l.from === name ? columnAt(t, l.column) : -1;
    if (!touched.includes(c)) continue;
    const ids = new Set(shop[l.to]?.rows.map((r) => r[0]));
    if (fresh.some((r) => !ids.has(r[c]))) throw sqlFail('Cannot add or update a child row: a foreign key constraint fails', 1452);
  }
}
/** The rows with new ones added, or an error and no row changed. */
function insert(name: string, t: Table, rows: Row[], lists: Record<string, Value>[]) {
  if (t.view) throw sqlFail(`The target table ${name} of the INSERT is not insertable-into`, 1471);
  let next = t.next ?? 1;
  const fresh = lists.map((values) => t.columns.map(([column, , extra], c): Raw => {
    const v = values[column];
    if (extra && (v === undefined || v === null)) return next++;
    if (v !== undefined) { const to = raw(t, c, v); if (extra) next = Math.max(next, Number(to) + 1); return to; }
    const d = DEFAULTS[column];
    if (d) return d.startsWith('current') ? localNow() : raw(t, c, d.replaceAll("'", ''));
    if (NULLABLE.has(column)) return null;
    throw sqlFail(`Field '${column}' doesn't have a default value`, 1364);
  }));
  // A refused insert uses up its number too, as in InnoDB.
  if (t.next) t.next = next;
  const all = rows.concat(fresh);
  check(name, t, all, fresh, t.columns.map((_, i) => i));
  return { rows: t.keys ? all.sort(byKey) : all, fresh };
}

/** ?warn=1 in the address is a database user who cannot see triggers and links. */
const unsure = () => (options.has('warn') ? ['triggers_unverified', 'foreign_keys_unverified'] : undefined);

function oldRows(changeId: string, after: number, limit: number) {
  const c = changes.find((x) => x.id === changeId);
  if (!c) throw new Fail(404, 'change_not_found');
  const b = backups.get(changeId);
  if (!b || (c.state !== 'undoable' && c.state !== 'partial')) throw new Fail(409, 'not_undoable');
  const t = b.whole ?? find(c.db, b.table);
  const rows = b.steps ? b.steps.flatMap((s) => (s.before ? [s.before] : [])) : b.whole ? b.whole.rows : b.before;
  const cols = t.columns.map((_, i) => i).filter((i) => c.kind !== 'update' || i < t.keys || rows.some((r, n) => r[i] !== b.after[n]?.[i]));
  const at = <T,>(x: T[]) => cols.map((i) => x[i]);
  return { columns: at(t.columns.map((x) => x[0])), types: at(typesOf(t)), primaryKey: t.columns.slice(0, t.keys).map((x) => x[0]), rows: rows.slice(after, after + limit).map((r) => at(show(t, r))), next: after + limit < rows.length ? String(after + limit) : null };
}

function undo(changeId: string, skip: boolean, accept: boolean) {
  const change = changes.find((c) => c.id === changeId);
  const b = backups.get(changeId);
  if (!change || !b) throw new Fail(409, change?.state === 'undone' ? 'already_undone' : 'not_undoable');
  // ?undo=refused in the address shows what a server error looks like.
  if (options.get('undo') === 'refused') throw sqlFail("Field 'code' doesn't have a default value", 1364);
  if (options.get('undo') === 'triggers' && !accept) throw new Fail(409, 'triggers_added', 'Undo would run triggers added after the change: orders_log');
  const tables = dbs[change.db];
  let restored = 0;
  let clashes: Row[] = [];
  const t = tables[b.table];
  if (b.steps) {
    if (!t) throw new Fail(409, 'schema_changed');
    const liveOf = (r: Row) => t.rows.find((x) => id(keyOf(t, x)) === id(keyOf(t, r)));
    const good = b.steps.filter((s) => (s.after ? id(liveOf(s.after) ?? []) === id(s.after) : !liveOf(s.before!)));
    clashes = b.steps.filter((s) => !good.includes(s)).map((s) => keyOf(t, (s.after ?? s.before)!));
    if (clashes.length && !skip) return { applied: false, restored: 0, conflicts: clashes.length, conflictKeys: clashes };
    for (const s of good) {
      const live = s.after && liveOf(s.after);
      if (live) t.rows = t.rows.filter((r) => r !== live);
      if (s.before) t.rows = [...t.rows, s.before];
    }
    t.rows = t.rows.toSorted(byKey);
    restored = good.length;
    b.steps = b.steps.filter((s) => !good.includes(s));
  } else if (b.whole) {
    if (change.kind === 'truncate' && t?.rows.length) throw new Fail(409, 'not_empty');
    tables[b.table] = b.whole;
  } else {
    if (!t) throw new Fail(409, 'schema_changed');
    const now = new Map(t.rows.map((r) => [id(keyOf(t, r)), r]));
    const good: number[] = [];
    b.before.forEach((r, i) => {
      const live = now.get(id(keyOf(t, r)));
      if (change.kind === 'delete' ? !live : live && id(live) === id(b.after[i])) good.push(i);
      else clashes.push(keyOf(t, r));
    });
    if (clashes.length && !skip) {
      return { applied: false, restored: 0, conflicts: clashes.length, conflictKeys: clashes.slice(0, 100) };
    }
    if (change.kind === 'delete') {
      restored = Math.round(((change.rows ?? 0) * good.length) / Math.max(1, b.before.length));
      if (t.claims !== undefined) t.claims += restored;
      t.rows = t.rows.concat(good.map((i) => b.before[i])).sort(byKey);
    } else {
      const back = new Map(good.map((i) => [now.get(id(keyOf(t, b.before[i])))!, b.before[i]]));
      t.rows = t.rows.map((r) => back.get(r) ?? r);
      restored = good.length;
    }
    const left = new Set(good);
    b.before = b.before.filter((_, i) => !left.has(i));
    b.after = b.after.filter((_, i) => !left.has(i));
  }
  Object.assign(change, {
    state: clashes.length ? 'partial' : 'undone', undoneBy: me!, undoneAt: new Date().toISOString(),
    restored: b.whole ? undefined : (change.restored ?? 0) + restored, conflicts: clashes.length,
  });
  if (!clashes.length) backups.delete(changeId);
  record({ kind: 'undo', db: change.db, table: change.table, sql: '', rows: restored, state: 'none', undoOf: change.id, restored, conflicts: clashes.length });
  return { applied: true, restored, conflicts: clashes.length, conflictKeys: clashes.slice(0, 100) };
}

const tablesOf = (db: string) => Object.entries(dbs[db] ?? {}).sort(([a], [b]) => (a < b ? -1 : 1));
const byKey = (x: Row, y: Row) => Number(x[0]) - Number(y[0]) || Number(x[1]) - Number(y[1]) || 0;
const met = new Set<string>();

function raw(t: Table, c: number, v: Value): Raw {
  const [name, type] = t.columns[c];
  const shape = shapeOf(type);
  if (v === null) { if (NULLABLE.has(name)) return null; throw sqlFail(`Column '${name}' cannot be null`, 1048); }
  if (typeof v === 'object') return v;
  if (shape === 'binary') throw new Fail(400, 'invalid_binary');
  if (shape === 'number') {
    if (String(v).trim() === '' || isNaN(Number(v))) throw sqlFail(`Incorrect ${type.replace(/\(.*/, '')} value: '${v}' for column '${name}' at row 1`, 1366);
    if (Math.abs(Number(v)) >= (type.startsWith('decimal(10') ? 1e8 : type === 'int' ? 2 ** 31 : 2 ** 63)) throw sqlFail(`Out of range value for column '${name}' at row 1`, 1264);
    return type.startsWith('decimal') ? fixed(Number(v), 2) : Math.round(Number(v));
  }
  const s = String(v);
  if (type.startsWith('enum')) { const found = type.match(/'[^']*'/g)!.find((x) => x.slice(1, -1) === s.toLowerCase()); if (!found) throw sqlFail(`Data truncated for column '${name}' at row 1`, 1265); return found.slice(1, -1); }
  if (shape === 'date') {
    const m = s.trim().match(/^(\d{4}-\d\d-\d\d)(?:[ T](\d\d:\d\d)(:\d\d)?)?$/);
    const d = m && new Date(`${m[1]}T${m[2] ?? '00:00'}${m[3] ?? ':00'}Z`);
    if (!d || isNaN(d.getTime()) || d.toISOString().slice(0, 10) !== m[1]) throw sqlFail(`Incorrect datetime value: '${s}' for column '${name}' at row 1`, 1292);
    return d.toISOString().slice(0, 19).replace('T', ' ');
  }
  if (shape === 'json') { try { JSON.parse(s); } catch { throw sqlFail(`Invalid JSON text for column '${name}'`, 3140); } }
  const most = Number(type.match(/^varchar\((\d+)/)?.[1] ?? Infinity);
  if ([...s].length > most) throw sqlFail(`Data too long for column '${name}' at row 1`, 1406);
  return s;
}
const quoted = (v: Value | Cell) => (v === null ? 'NULL' : typeof v === 'number' ? String(v) : typeof v === 'object' ? `X'${'hex' in v ? v.hex : v.preview}'` : `'${String(v).replaceAll('\\', '\\\\').replaceAll("'", "\\'")}'`);

function planEdit(b: any) {
  const t = find(b.db, b.name);
  if (t.view) throw new Fail(400, 'is_view');
  if (!t.keys) throw new Fail(400, 'no_primary_key');
  const at = (key: Cell[]) => key.map((v, i) => `\`${t.columns[i][0]}\` = ${quoted(v)}`).join(' AND ');
  const reason = (b.deletes.length || b.inserts.length) && LINKS.some((l) => l.to === b.name) ? 'cascade' : undefined;
  return {
    warnings: reason ? undefined : unsure(), undoable: !reason, reason, counts: { updates: b.updates.length, inserts: b.inserts.length, deletes: b.deletes.length },
    sql: [
      ...b.deletes.map((d: any) => `DELETE FROM \`${b.name}\` WHERE ${at(d.key)};`),
      ...b.updates.map((u: any) => `UPDATE \`${b.name}\` SET ${Object.entries(u.set).map(([c, v]) => `\`${c}\` = ${quoted(v as Value)}`).join(', ')} WHERE ${at(u.key)};`),
      ...b.inserts.map((x: any) => `INSERT INTO \`${b.name}\` (${Object.keys(x.values).map((c) => `\`${c}\``).join(', ')}) VALUES (${Object.values(x.values).map((v) => quoted(v as Value)).join(', ')});`),
    ] as string[],
  };
}
function applyEdit(b: any) {
  const plan = planEdit(b);
  if (b.withUndo && !plan.undoable) throw new Fail(409, 'undo_unavailable');
  const t = find(b.db, b.name);
  const liveOf = (key: Cell[]) => t.rows.find((r) => id(keyOf(t, r).map(String)) === id(key.map(String)));
  if (t.busy && b.updates[0]) {
    // Someone else is quicker, once per row, so the comparison can be seen.
    const row = liveOf(b.updates[0].key);
    if (row && !met.has(id(b.updates[0].key))) { met.add(id(b.updates[0].key)); t.rows = t.rows.map((r) => (r === row ? r.with(3, Number(r[3]) + 7) : r)); }
  }
  const conflicts = (['update', 'delete'] as const).flatMap((op) => b[`${op}s`].flatMap((x: any, index: number) => {
    const row = liveOf(x.key);
    if (!row) return [{ op, index, key: x.key, missing: true, diffs: [] }];
    const diffs = Object.entries(x.original).flatMap(([column, expected]) => {
      const c = columnAt(t, column);
      return id([row[c]]) === id([expected === null ? null : raw(t, c, expected as Value)]) ? [] : [{ column, expected, actual: show(t, row)[c] }];
    });
    return diffs.length ? [{ op, index, key: x.key, missing: false, diffs }] : [];
  }));
  if (conflicts.length) return { applied: false, conflicts };
  const steps: Backup['steps'] = [];
  let rows = t.rows;
  for (const d of b.deletes) { const before = liveOf(d.key)!; rows = rows.filter((r) => r !== before); steps.push({ before, after: null }); }
  for (const u of b.updates) {
    const before = liveOf(u.key)!;
    const after = [...before];
    for (const [c, v] of Object.entries(u.set)) after[columnAt(t, c)] = raw(t, columnAt(t, c), v as Value);
    rows = rows.map((r) => (r === before ? after : r));
    steps.push({ before, after });
  }
  check(b.name, t, rows, steps.flatMap((s) => (s.after ? [s.after] : [])), b.updates.flatMap((u: any) => Object.keys(u.set).map((c) => columnAt(t, c))));
  if (b.inserts.length) {
    const added = insert(b.name, t, rows, b.inserts.map((x: any) => x.values));
    rows = added.rows;
    for (const after of added.fresh) steps.push({ before: null, after });
  }
  cascade(b.db, b.name, b.deletes.map((d: any) => liveOf(d.key)!));
  t.rows = rows.toSorted(byKey);
  const change = record({ kind: 'edit', db: b.db, table: b.name, sql: plan.sql.join('\n'), rows: steps.length, state: b.withUndo ? 'undoable' : 'none', reason: plan.reason });
  if (b.withUndo) backups.set(change.id, { table: b.name, before: [], after: [], steps });
  return { applied: true, changeId: change.id };
}

function showing(db: string, what: string, name: string) {
  const text = (columns: string[], rows: Raw[][]) => ({ columns, rows: rows.map((r) => r.map(cell)) });
  if (what === 'tables') return text([`Tables_in_${db}`], Object.keys(dbs[db]).sort().map((n) => [n]));
  if (what === 'databases') return text(['Database'], Object.keys(dbs).sort().map((n) => [n]));
  const d = detail(db, name);
  if (what === 'columns') return text(['Field', 'Type', 'Null', 'Key', 'Default', 'Extra'], d.columns.map((c) => [c.name, c.type, c.nullable ? 'YES' : 'NO', c.key, c.default, c.extra]));
  if (what === 'index') return text(['Table', 'Non_unique', 'Key_name', 'Seq_in_index', 'Column_name'], d.indexes.flatMap((x) => x.columns.map((c, i) => [name, x.unique ? '0' : '1', x.name, String(i + 1), c])));
  if (find(db, name).view) return text(['View', 'Create View'], [[name, `CREATE VIEW ${quote(name)} AS SELECT cast(created_at AS date) AS \`day\`, count(*) AS orders, sum(total) AS revenue FROM orders GROUP BY cast(created_at AS date)`]]);
  const lines = [
    ...d.columns.map((c) => `${quote(c.name)} ${c.type}${c.nullable ? '' : ' NOT NULL'}${c.default ? ` DEFAULT ${c.default}` : ''}${c.extra ? ` ${c.extra.toUpperCase()}` : ''}`),
    ...d.indexes.map((x) => `${x.name === 'PRIMARY' ? 'PRIMARY KEY' : `${x.unique ? 'UNIQUE ' : ''}KEY ${quote(x.name)}`} (${x.columns.map(quote).join(',')})`),
    ...d.foreignKeys.map((f) => `CONSTRAINT ${quote(f.name)} FOREIGN KEY (${f.columns.map(quote).join(',')}) REFERENCES ${quote(f.refTable)} (${f.refColumns.map(quote).join(',')}) ON DELETE CASCADE`),
  ];
  return text(['Table', 'Create Table'], [[name, `CREATE TABLE ${quote(name)} (\n  ${lines.join(',\n  ')}\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4`]]);
}

function read(db: string, sql: string) {
  const [p] = parse(sql);
  if (p.kind === 'show') return { ...showing(db, p.what, p.table), truncated: false };
  if (p.kind !== 'select') throw new Fail(400, 'unsupported');
  const r = select(p, (name) => { const t = find(db, name); return { columns: colsOf(t, name), rows: t.rows }; }, 500);
  return { ...r, types: r.types.map(shapeOf), rows: r.rows.map((x) => x.map(cell)) };
}

async function run(b: { db: string; planId: string; statementId: string; withUndo: boolean; accepted: boolean }) {
  const s = plans.get(b.planId)?.statements.find((x) => x.id === b.statementId);
  if (!s) throw new Fail(404, 'plan_not_found');
  if (s.kind !== 'read' && (!b.withUndo || s.noWhere || s.large) && !b.accepted) throw new Fail(409, 'confirmation_required');
  if (b.withUndo && !planOne(parse(s.sql)[0], b.db, 0).undoable) throw new Fail(409, 'undo_unavailable');
  // ?plan=used in the address loses every first answer, the way a dropped connection does.
  if (options.get('plan') === 'used' && !met.has('plan')) { met.add('plan'); if (s.kind !== 'read') write(b.db, s, b.withUndo); throw new Fail(409, 'plan_used'); }
  const started = performance.now();
  const sleep = s.sql.match(/^\s*select\s+sleep\((\d+)\)\s*$/i);
  const wait = sleep ? Number(sleep[1]) * 1000 : s.large ? 2500 : 0;
  const slot = `${b.planId}/${b.statementId}`;
  if (wait) {
    await new Promise<void>((done, stop) => {
      const timer = setTimeout(done, wait);
      cancels.set(slot, () => { clearTimeout(timer); stop(sqlFail('Query execution was interrupted', 1317)); });
    }).finally(() => cancels.delete(slot));
  }
  const ms = () => Math.max(1, Math.round(performance.now() - started));
  if (sleep) return { columns: [s.sql.trim().slice(7)], types: ['number'], rows: [['0']], truncated: false, ms: ms() };
  if (s.kind === 'read') return { ...read(b.db, s.sql), ms: ms() };
  const { change, affected } = write(b.db, s, b.withUndo);
  return { affected, changeId: change.id, ms: ms() };
}

// A past to read: other people, other days, every state.
const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();
const PEOPLE = ['ayse@10.0.0.4', 'mehmet@10.0.0.7', 'deploy@10.0.0.2'];
const dayAgo = (days: number) => ago(days * 1440).slice(0, 10);
type Past = Pick<Change, 'kind' | 'table' | 'sql' | 'rows' | 'state'> & Partial<Change>;
/** What people did, by a number that varies it and the days since. */
const PAST: ((i: number, days: number) => Past)[] = [
  (i, days) => ({ kind: 'update', table: 'orders', sql: `UPDATE orders\nSET status = 'shipped'\nWHERE status = 'paid'\n  AND created_at < '${dayAgo(days + 2)}'`, rows: 61 + (i * 37) % 90, state: 'expired' }),
  (i) => ({ kind: 'update', table: 'products', sql: `UPDATE products\nSET stock = stock + ${20 + (i % 4) * 10}\nWHERE id = ${1 + (i * 53) % 620}`, rows: 1, state: 'expired' }),
  (i, days) => ({ kind: 'delete', table: 'sessions', sql: `DELETE FROM sessions\nWHERE seen_at < '${dayAgo(days + 14)}'`, rows: 1180 + (i * 71) % 400, state: 'expired' }),
  (i) => ({ kind: 'delete', table: 'customers', sql: `DELETE FROM customers WHERE id = ${9141 + i}`, rows: 1, state: 'none', reason: 'cascade' }),
  (i) => ({ kind: 'update', table: 'customers', sql: `UPDATE customers\nSET notes = 'Invoice by e-mail'\nWHERE id = ${1 + (i * 613) % 9140}`, rows: 1, state: 'expired' }),
  (_, days) => ({ kind: 'drop_table', table: `import_${dayAgo(days + 1).replaceAll('-', '')}`, sql: `DROP TABLE import_${dayAgo(days + 1).replaceAll('-', '')}`, rows: 0, state: 'undone' }),
  (i) => ({ kind: 'other', table: '', sql: i % 2 ? 'ALTER TABLE orders ADD INDEX by_status (status, created_at)' : 'ALTER TABLE products MODIFY name VARCHAR(120) NOT NULL', rows: 0, state: 'none', reason: 'unsupported' }),
];
const past = (minutes: number, what: number, i: number, who: string) => {
  const change = PAST[what](i, minutes / 1440);
  const at = ago(minutes);
  if (change.state === 'expired') change.expiresAt = ago(minutes - 7 * 1440);
  if (change.state !== 'undone') { record({ ...change, db: 'shop', at }, who); return; }
  const c = record({ ...change, db: 'shop', at, undoneBy: PEOPLE[0], undoneAt: ago(minutes - 3) }, who);
  record({ db: 'shop', at: c.undoneAt, kind: 'undo', table: c.table, sql: '', rows: 0, state: 'none', undoOf: c.id }, PEOPLE[0]);
};
for (let i = 120; i > 0; i--) past(7 * 1440 + i * 190, i % 40 ? (i * 5 + (i >> 3)) % 6 : 6, i, PEOPLE[i % 3]);
/** These really ran, so they really can be undone. */
const did = (minutes: number, sql: string, who: string) => {
  const { change } = write('shop', planOne(parse(sql)[0], 'shop', 0), true, who);
  Object.assign(change, { at: ago(minutes), expiresAt: ago(minutes - 7 * 1440) });
};
did(9130, "UPDATE customers\nSET notes = 'Invoice by e-mail'\nWHERE id = 4127", PEOPLE[1]);
did(7212, `DELETE FROM sessions\nWHERE seen_at < '${dayAgo(13)}'`, PEOPLE[2]);
past(5871, 6, 1, PEOPLE[1]);
did(4384, 'UPDATE products\nSET stock = stock + 40\nWHERE id = 123', PEOPLE[0]);
past(2933, 3, 4, PEOPLE[1]);
past(1602, 5, 0, PEOPLE[1]);
if (busy) record({ db: 'shop', at: ago(1470), kind: 'orphan', table: 'import_9', sql: '-- orphan backup table trash_9f2c', rows: 0, state: 'none', reason: 'orphan:drop_table' }, PEOPLE[2]);
did(95, 'UPDATE products\nSET price = price - 1\nWHERE id BETWEEN 601 AND 608', PEOPLE[1]);
did(25, 'DELETE FROM old_logs\nWHERE id <= 38', PEOPLE[0]);

const text = (v: Raw) => (v !== null && typeof v === 'object' ? v.hex : String(v));

const OPS = { eq: '=', neq: '<>', lt: '<', lte: '<=', gt: '>', gte: '>=' };
/** The filter as SQL. The same text finds the rows and is shown to the reader, so the two cannot differ. */
function conditions(t: Table, name: string, ask: RowFilter) {
  const one = (column: string, f: Exclude<RowFilter['filters'][0], { raw: string }>): string => {
    const type = t.columns[columnAt(t, column)][1];
    const value = (v: string) => (isNumber(type) && /^-?\d+(\.\d+)?$/.test(v) ? v : quoted(v));
    const like = (v: string) => `${quote(column)} LIKE ${quoted(v)} ESCAPE '\\\\'`;
    const [v, list] = [String(f.value), f.value as string[]];
    const part = v.replace(/[\\%_]/g, '\\$&');
    switch (f.op) {
      case 'is_null': return `${quote(column)} IS NULL`;
      case 'not_null': return `${quote(column)} IS NOT NULL`;
      case 'in': return `${quote(column)} IN (${list.map(value).join(', ')})`;
      case 'between': return `${quote(column)} BETWEEN ${value(list[0])} AND ${value(list[1])}`;
      case 'contains': return like(`%${part}%`);
      case 'starts_with': return like(`${part}%`);
      case 'ends_with': return like(`%${part}`);
      default: return `${quote(column)} ${OPS[f.op]} ${value(v)}`;
    }
  };
  const parts = (ask.filters ?? []).map((f, i) => {
    if (!('raw' in f)) return f.column !== '*' ? one(f.column, f) : `(${t.columns.filter((c) => /null/.test(f.op) || shapeOf(c[1]) !== 'binary').map((c) => one(c[0], f)).join(' OR ')})`;
    if (/;|_whoopsql/i.test(f.raw)) throw new Fail(400, 'invalid_where', '', undefined, i);
    // Read on its own first, so the message lands beside the right condition.
    try { test(parseWhere(f.raw), colsOf(t, name)); } catch (e) { throw Object.assign(asFail(e), { filterIndex: i }); }
    return `(${f.raw})`;
  });
  const all = parts.length > 1 ? `(${parts.join(` ${ask.match.toUpperCase()} `)})` : parts[0];
  return [all, ask.rawWhere && `(${ask.rawWhere})`].filter(Boolean).join(' AND ') || undefined;
}

function wanted(t: Table, name: string, ask: RowFilter & { sort?: Sort[] }) {
  const cols = colsOf(t, name);
  const where = conditions(t, name, ask);
  const rows = where ? t.rows.filter(test(parseWhere(where), cols)) : t.rows;
  return sorted(rows, (ask.sort ?? []).map((s) => ({ value: compile({ t: 'col', n: '', i: columnAt(t, s.column) }, cols), desc: s.dir === 'desc' })));
}

function exported(body: any) {
  const t = find(body.db, body.name);
  const keys = body.keys?.length ? new Set(body.keys.map((k: Cell[]) => id(k.map(String)))) : null;
  const rows = wanted(t, body.name, body).filter((r) => !keys || keys.has(id(keyOf(t, r).map(String))));
  const cols: number[] = body.columns.map((c: string) => columnAt(t, c));
  const shapes = typesOf(t);
  const csv = (v: Raw, c: number) => {
    const s = v === null ? '' : text(v);
    const risky = body.escapeFormulas && (shapes[c] === 'text' || shapes[c] === 'json') && /^[=+\-@]/.test(s);
    return risky || /[",\r\n]/.test(s) ? `"${risky ? "'" : ''}${s.replaceAll('"', '""')}"` : s;
  };
  const lit = (v: Raw, c: number) => (v !== null && shapes[c] === 'number' ? String(v) : quoted(v));
  // Long numbers stay text in JSON, because many readers would round them.
  const plain = (v: Raw, c: number) => (v === null || t.columns[c][1] === 'int' ? v : text(v));
  if (body.format === 'json') return `[${rows.map((r) => `\n${JSON.stringify(Object.fromEntries(cols.map((c) => [t.columns[c][0], plain(r[c], c)])))}`).join()}${rows.length ? '\n' : ''}]\n`;
  if (body.format === 'sql') return rows.map((r) => `INSERT INTO ${quote(body.name)} (${body.columns.map(quote).join(', ')}) VALUES (${cols.map((c) => lit(r[c], c)).join(', ')});\n`).join('');
  return [body.columns, ...rows.map((r) => cols.map((c) => csv(r[c], c)))].map((line) => line.join() + '\r\n').join('');
}

function detail(db: string, name: string) {
  const t = find(db, name);
  const keys = t.columns.slice(0, t.keys).map((c) => c[0]);
  const link = (l: typeof LINKS[0]) => `${l.from}_${l.column}`;
  const from = LINKS.filter((l) => l.from === name);
  return {
    columns: t.columns.map(([column, type, extra]) => ({ name: column, type, extra: extra ?? '', nullable: NULLABLE.has(column), key: keys.includes(column) ? 'PRI' : UNIQUE[name] === column ? 'UNI' : from.some((l) => l.column === column) ? 'MUL' : '', default: t.view ? null : DEFAULTS[column] ?? null })),
    indexes: [...(keys.length ? [{ name: 'PRIMARY', columns: keys, unique: true }] : []), ...(UNIQUE[name] ? [{ name: UNIQUE[name], columns: [UNIQUE[name]], unique: true }] : []), ...from.map((l) => ({ name: link(l), columns: [l.column], unique: false }))],
    primaryKey: keys,
    foreignKeys: from.map((l) => ({ name: link(l), columns: [l.column], refDb: 'shop', refTable: l.to, refColumns: ['id'] })),
    referencedBy: LINKS.filter((l) => l.to === name && dbs[db][l.from]).map((l) => ({ name: link(l), db: 'shop', table: l.from, columns: [l.column], refColumns: ['id'] })),
  };
}

async function route(method: string, path: string, body: any): Promise<unknown> {
  const url = new URL(path, 'http://mock');
  const q = (name: string) => url.searchParams.get(name) ?? '';
  const near = (host: string) => /^(localhost|127\.|::1)/.test(host);
  const setup = options;
  const session = () => ({ server: 'MariaDB', version: '11.8 (sample data)', user: me, undoReady: true, encrypted: sessionStorage.getItem('mock-tls') === '1', remote: sessionStorage.getItem('mock-remote') === '1', otherDatabasesHidden: setup.has('warn') || undefined, now: localNow() });
  // ?auth=password, ?auth=token, ?lock=1 and ?tls=required in the address show the other ways it can be set up.
  const mode = setup.get('auth') === 'password' ? 'password' : 'token';
  const signed = mode === 'password' ? sessionStorage.getItem('mock-signed') === '1' : setup.get('auth') !== 'token';
  const locked = setup.get('lock') === '1';
  if (url.pathname === '/auth/status') return { authenticated: signed, mode, defaults: locked ? { host: 'db', port: 3306, user: 'root', locked, tls: setup.get('tls') ?? 'preferred', tlsFixed: setup.has('tls') } : { host: null, port: null, user: null, locked, tls: setup.get('tls') ?? 'preferred', tlsFixed: setup.has('tls') } };
  if (url.pathname === '/auth/login') {
    if (body.password === 'wrong') throw new Fail(401, 'invalid_password');
    sessionStorage.setItem('mock-signed', '1');
    return { ok: true };
  }
  if (!signed) throw new Fail(401, 'unauthorized');
  if (url.pathname === '/auth/logout') {
    me = '';
    sessionStorage.removeItem('mock-user');
    sessionStorage.removeItem('mock-signed');
    return { ok: true };
  }
  if (url.pathname === '/connect') {
    if (locked && body.host !== 'db') throw new Fail(403, 'host_locked');
    if (body.password === 'wrong') throw sqlFail(`Access denied for user '${body.user}'@'localhost'`, 1045);
    if (body.host === 'nowhere') throw new Fail(500, 'db_error');
    if (body.database && !dbs[body.database]) throw sqlFail(`Unknown database '${body.database}'`, 1049);
    // plain.example has no encryption, wrong.example a certificate for another name, old.example an ancient TLS and strict.example a stricter setup.
    const tls = body.tls ?? 'preferred';
    if (setup.has('tls') && ['off', 'preferred', 'required', 'verify'].indexOf(tls) < ['off', 'preferred', 'required', 'verify'].indexOf(setup.get('tls')!)) throw new Fail(403, 'tls_locked');
    if (body.host.startsWith('plain') && ['required', 'verify'].includes(tls)) throw new Fail(400, 'tls_unavailable');
    if (body.host.startsWith('wrong') && tls === 'verify') throw new Fail(400, 'tls_untrusted');
    if (body.host.startsWith('old') && tls !== 'off') throw new Fail(400, 'tls_failed');
    if (body.host.startsWith('strict')) throw new Fail(403, 'tls_locked');
    sessionStorage.setItem('mock-remote', near(body.host) ? '0' : '1');
    sessionStorage.setItem('mock-tls', tls === 'off' || body.host.startsWith('plain') || near(body.host) ? '0' : '1');
    me = `${body.user}@localhost`;
    for (const c of changes) c.mine = false;
    sessionStorage.setItem('mock-user', me);
    return session();
  }
  if (!me) throw new Fail(401, 'not_connected');
  const undoPath = url.pathname.match(/^\/changes\/(\w+)\/undo$/);
  if (undoPath) return undo(undoPath[1], !!body?.skipConflicts, !!body?.acceptTriggers);
  const oldPath = url.pathname.match(/^\/changes\/(\w+)\/rows$/);
  if (oldPath) return oldRows(oldPath[1], Number(q('after')), 100);
  const backupPath = url.pathname.match(/^\/changes\/(\w+)\/backup$/);
  if (backupPath) {
    const c = changes.find((x) => x.id === backupPath[1]);
    if (!c) throw new Fail(404, 'change_not_found');
    if (c.state === 'undoable' || c.state === 'partial') c.state = 'deleted';
    backups.delete(c.id);
    return { ok: true };
  }
  switch (`${method} ${url.pathname}`) {
    case 'GET /session': return session();
    case 'POST /disconnect': me = null; sessionStorage.removeItem('mock-user'); return null;
    case 'GET /databases': return Object.keys(dbs).map((name) => ({ name }));
    case 'GET /tables': return tablesOf(q('db')).map(([name, t]) => ({
      name, kind: t.view ? 'view' : 'table', rowsEstimate: t.view ? null : count(t, t.rows.length), bytes: t.view ? null : count(t, t.rows.length) * 96 }));
    case 'GET /table': return detail(q('db'), q('name'));
    case 'POST /rows': {
      const t = find(body.db, body.name);
      const all = wanted(t, body.name, body);
      const n = body.limit;
      // A cursor is the position of the row it stands on.
      let from = body.last ? Math.max(0, all.length - n) : body.after ? Number(body.after) + 1 : body.before ? Math.max(0, Number(body.before) - n) : ((body.page ?? 1) - 1) * n;
      const to = body.before ? Number(body.before) : from + n;
      // The table that claims millions of rows repeats its few real ones.
      if (t.claims !== undefined && all.length) from %= all.length;
      const rows = all.slice(from, t.claims === undefined ? to : from + n);
      const hasMore = t.keys > 0 && !body.last && to < all.length;
      const hasPrev = t.keys > 0 && from > 0;
      if (body.name === 'sessions') await pause(700);
      return {
        columns: t.columns.map((c) => c[0]), types: typesOf(t), rows: rows.map((r) => show(t, r)), hasMore, hasPrev, pageable: t.keys > 0,
        next: hasMore ? String(from + rows.length - 1) : null, prev: hasPrev ? String(from) : null, rowsEstimate: count(t, t.rows.length),
        whereSql: conditions(t, body.name, body),
      };
    }
    case 'POST /count': {
      const t = find(body.db, body.name);
      await pause(400);
      return { count: count(t, wanted(t, body.name, body).length), ms: 1 };
    }
    case 'GET /cell': {
      const t = find(q('db'), q('name'));
      const row = t.rows.find((r) => id(keyOf(t, r).map(String)) === id(JSON.parse(q('key')).map(String)));
      if (!row) throw new Fail(404, 'not_found');
      const v = row[columnAt(t, q('column'))];
      return v !== null && typeof v === 'object' ? { value: v.hex, binary: true } : { value: String(v), binary: false };
    }
    case 'GET /schema': return { tables: tablesOf(q('db')).map(([name, t]) => ({ name, columns: t.columns.map((c) => c[0]) })), truncated: false };
    case 'POST /edit/plan': return planEdit(body);
    case 'POST /edit/apply': await pause(600); return applyEdit(body);
    case 'POST /plan': {
      const plan = { planId: String(nextId++), statements: parse(body.sql).map((p, i) => planOne(p, body.db, i)) };
      if (!plan.statements.length) throw new Fail(400, 'empty_sql');
      plans.set(plan.planId, plan);
      return plan;
    }
    case 'POST /run': return run(body);
    case 'POST /cancel': cancels.get(`${body.planId}/${body.statementId}`)?.(); return null;
    case 'GET /changes': {
      const from = q('before') ? changes.findIndex((c) => c.id === q('before')) + 1 : 0;
      return changes.slice(from, from + 50);
    }
  }
  throw new Fail(404, 'not_found');
}

export async function handle(method: string, path: string, body: any): Promise<Response> {
  await new Promise((r) => setTimeout(r, 90));
  try {
    if (path === '/export') {
      const file = exported(body);
      await pause(900);
      return new Response(file);
    }
    return Response.json((await route(method, path, body)) ?? null);
  } catch (x) {
    const e = asFail(x);
    return Response.json({ error: { code: e.code, message: e.message, mysqlCode: e.mysqlCode, filterIndex: e.filterIndex } }, { status: e.status });
  }
}
