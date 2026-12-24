export type Cell = string | number | boolean | null | { preview: string; bytes: number; binary: boolean };
/** What is sent when writing. Binary values travel as hex. */
export type Value = string | number | boolean | null | { hex: string };
export type Shape = 'number' | 'text' | 'binary' | 'date' | 'json';
export type Kind = 'edit' | 'read' | 'update' | 'delete' | 'drop_table' | 'truncate' | 'other';

export interface Session { server: string; version: string; user: string; undoReady: boolean; undoReason?: string; otherDatabasesHidden?: boolean;
  /** Read from the live connection, not from what was asked for. */
  encrypted?: boolean;
  /** The database is not on the computer that runs WhoopSQL, as far as its address tells. */
  remote?: boolean;
  /** The clock of the database server, without a time zone. Missing when it could not be read. */
  now?: string }
export interface TableInfo { name: string; kind: string; rowsEstimate: number | null; bytes: number | null }
export interface Column { name: string; type: string; nullable: boolean; key: string; default: string | null; extra: string }
export interface TableDetail {
  columns: Column[];
  indexes: { name: string; columns: string[]; unique: boolean }[];
  primaryKey: string[];
  foreignKeys: { name: string; columns: string[]; refDb: string; refTable: string; refColumns: string[] }[];
  referencedBy: { name: string; db: string; table: string; columns: string[]; refColumns: string[] }[];
}
export type Op = 'eq' | 'neq' | 'lt' | 'lte' | 'gt' | 'gte' | 'contains' | 'starts_with' | 'ends_with' | 'is_null' | 'not_null' | 'in' | 'between';
export interface RowFilter { filters: ({ column: string; op: Op; value?: string | string[] } | { raw: string })[]; match: 'and' | 'or'; rawWhere?: string }
export interface Sort { column: string; dir: 'asc' | 'desc' }
/** One place in the ordered rows. Cursors are quick at any depth, a page number has to skip rows. */
export interface Place { after?: string; before?: string; last?: boolean; page?: number }
export interface RowsPage {
  columns: string[]; types?: Shape[]; rows: Cell[][]; next: string | null; prev: string | null;
  hasMore: boolean; hasPrev: boolean; pageable: boolean; rowsEstimate: number;
  /** What the rows were filtered by, as SQL that can be read and reused. */
  whereSql?: string;
}
export type Format = 'csv' | 'json' | 'sql';
export interface Statement {
  id: string; kind: Kind; table?: string; sql: string; rows?: number; rowsExact: boolean;
  undoable: boolean; reason?: string; noWhere: boolean; large: boolean;
  /** Up to five of the rows that would change, as they are now. */
  sample?: { columns: string[]; types?: Shape[]; rows: Cell[][] };
  /** What the server could not make sure of before promising an undo. */
  warnings?: string[];
}
export interface Plan { planId: string; statements: Statement[] }
export interface RunResult {
  columns?: string[]; types?: Shape[]; rows?: Cell[][]; truncated?: boolean; affected?: number; changeId?: string; ms: number;
  /** The command ran, but its history record could not be written. */
  historyMissing?: boolean;
}
export interface Change {
  /** Made in this session. The same user can have others. */
  mine: boolean;
  id: string; at: string; actor: string; kind: Kind | 'undo' | 'orphan'; db: string; table: string; sql: string; rows: number;
  state: 'pending' | 'undoable' | 'undone' | 'partial' | 'expired' | 'deleted' | 'none';
  expiresAt?: string; reason?: string; undoOf?: string; undoneBy?: string; undoneAt?: string; restored?: number; conflicts?: number;
  warnings?: string[];
}
/** Values as they were before a change, from its backup. */
export interface OldRows { columns: string[]; types: Shape[]; primaryKey: string[]; rows: Cell[][]; next: string | null }
export interface UndoResult { applied: boolean; restored: number; conflicts: number; conflictKeys: Cell[][] }
export interface EditBatch {
  updates: { key: Cell[]; set: Record<string, Value>; original: Record<string, Value> }[];
  inserts: { values: Record<string, Value> }[];
  deletes: { key: Cell[]; original: Record<string, Value> }[];
}
export interface EditPlan { sql: string[]; undoable: boolean; reason?: string; warnings?: string[] }
export interface EditConflict { op: 'update' | 'delete'; index: number; key: Cell[]; missing: boolean; diffs: { column: string; expected: Cell | Value; actual: Cell }[] }
export interface EditResult { applied: boolean; changeId?: string; historyMissing?: boolean; conflicts?: EditConflict[] }
/** How the way to the database is protected, from the loosest to the strictest. */
export const TLS = ['off', 'preferred', 'required', 'verify'] as const;
export type Tls = typeof TLS[number];
export interface Auth { authenticated: boolean; mode: 'password' | 'token'; defaults: { host?: string | null; port?: number | null; user?: string | null; locked?: boolean;
  tls?: Tls;
  /** Set by whoever installed it, so it can be made stricter here but not looser. */
  tlsFixed?: boolean } }
interface Login { host: string; port: number; user: string; password: string; database?: string; tls?: Tls }

export class ApiError extends Error {
  constructor(public status: number, public code: string, message = '', public mysqlCode?: number, public line?: number, public filterIndex?: number) {
    super(message);
  }
}

export const toApiError = (e: unknown) => (e instanceof ApiError ? e : new ApiError(0, 'network'));

async function send(method: string, path: string, body?: unknown, signal?: AbortSignal): Promise<Response> {
  if (import.meta.env.DEV && import.meta.env.MODE !== 'api') {
    return (await import('./mock')).handle(method, path, body);
  }
  const headers: Record<string, string> = {};
  if (method !== 'GET') headers['X-Whoopsql'] = '1';
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  return fetch('/api' + path, {
    method, headers, signal, credentials: 'same-origin', body: body === undefined ? undefined : JSON.stringify(body),
  });
}

let onSignedOut = () => {};
export const setSignedOutHandler = (fn: () => void) => { onSignedOut = fn; };

async function open(method: string, path: string, body?: unknown, signal?: AbortSignal): Promise<Response> {
  const res = await send(method, path, body, signal);
  if (res.ok) return res;
  // These say for themselves what a refusal means.
  if (res.status === 401 && !['/connect', '/session', '/auth/login', '/auth/logout'].includes(path)) onSignedOut();
  const text = await res.text();
  const e = (text ? JSON.parse(text) : null)?.error ?? {};
  throw new ApiError(res.status, e.code ?? 'unknown', e.message, e.mysqlCode, e.line, e.filterIndex);
}
async function call<T>(method: string, path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
  const text = await (await open(method, path, body, signal)).text();
  return (text ? JSON.parse(text) : null) as T;
}

/** Closing the request does not stop the work on the server, so giving up also has to say so. */
function stoppable<T>(signal: AbortSignal | undefined, start: (queryId: string) => Promise<T>) {
  const queryId = crypto.randomUUID();
  const stop = () => { call('POST', '/cancel', { queryId }).catch(() => {}); };
  signal?.addEventListener('abort', stop, { once: true });
  return start(queryId).finally(() => signal?.removeEventListener('abort', stop));
}

const query = (o: Record<string, string>) => '?' + new URLSearchParams(o);

// shortcut: an hour off after a daylight saving switch, until the page is opened again.
let ahead: number | null = null;
let hidden = false;
function noted(s: Session) {
  hidden = !!s.otherDatabasesHidden;
  ahead = s.now ? Date.parse(s.now.replace(' ', 'T') + 'Z') - Date.now() : null;
  return s;
}
/** Said next to every delete, because a hidden database can hold tables linked to this one. */
export const deleteNotes = () => (hidden ? ['other_databases_hidden'] : []);
/** The time on the database server, as if it were UTC. Null when it is not known. */
export const serverNow = () => (ahead === null ? null : new Date(Date.now() + ahead).toISOString());

export const api = {
  auth: () => call<Auth>('GET', '/auth/status'),
  login: (password: string) => call<void>('POST', '/auth/login', { password }),
  logout: () => call<void>('POST', '/auth/logout'),
  session: () => call<Session>('GET', '/session').then(noted),
  connect: (login: Login) => call<Session>('POST', '/connect', login).then(noted),
  disconnect: () => call<void>('POST', '/disconnect'),
  databases: (s?: AbortSignal) => call<{ name: string }[]>('GET', '/databases', undefined, s),
  tables: (db: string, s?: AbortSignal) => call<TableInfo[]>('GET', '/tables' + query({ db }), undefined, s),
  table: (db: string, name: string, s?: AbortSignal) => call<TableDetail>('GET', '/table' + query({ db, name }), undefined, s),
  rows: (db: string, name: string, ask: RowFilter & Place & { sort: Sort[]; limit: number }, s?: AbortSignal) =>
    stoppable(s, (queryId) => call<RowsPage>('POST', '/rows', { db, name, ...ask, queryId }, s)),
  count: (db: string, name: string, filter: RowFilter, s?: AbortSignal) =>
    stoppable(s, (queryId) => call<{ count: number }>('POST', '/count', { db, name, ...filter, queryId }, s)),
  export: (db: string, name: string, ask: RowFilter & { sort: Sort[]; format: Format; columns: string[]; keys?: Cell[][]; escapeFormulas: boolean }, s?: AbortSignal) =>
    open('POST', '/export', { db, name, ...ask }, s),
  cell: (db: string, name: string, key: Cell[], column: string, s?: AbortSignal) =>
    call<{ value: string; binary: boolean }>('GET', '/cell' + query({ db, name, key: JSON.stringify(key), column }), undefined, s),
  schema: (db: string, s?: AbortSignal) => call<{ tables: { name: string; columns: string[] }[] }>('GET', '/schema' + query({ db }), undefined, s),
  planEdit: (db: string, name: string, batch: EditBatch) => call<EditPlan>('POST', '/edit/plan', { db, name, ...batch }),
  applyEdit: (db: string, name: string, batch: EditBatch, withUndo: boolean) =>
    call<EditResult>('POST', '/edit/apply', { db, name, ...batch, withUndo, accepted: true }),
  plan: (db: string, sql: string) => call<Plan>('POST', '/plan', { db, sql }),
  run: (body: { db: string; planId: string; statementId: string; withUndo: boolean; accepted: boolean }) =>
    call<RunResult>('POST', '/run', body),
  cancel: (planId: string, statementId: string) => call<void>('POST', '/cancel', { planId, statementId }),
  changes: (before?: string, s?: AbortSignal) => call<Change[]>('GET', '/changes' + (before ? query({ before }) : ''), undefined, s),
  deleteBackup: (id: string) => call<unknown>('DELETE', `/changes/${encodeURIComponent(id)}/backup`),
  oldRows: (id: string, after?: string, s?: AbortSignal) => call<OldRows>('GET', `/changes/${encodeURIComponent(id)}/rows` + (after ? query({ after }) : ''), undefined, s),
  undo: (id: string, skipConflicts: boolean, acceptTriggers: boolean) => call<UndoResult>('POST', `/changes/${encodeURIComponent(id)}/undo`, { skipConflicts, acceptTriggers }),
};
