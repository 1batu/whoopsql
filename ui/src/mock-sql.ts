// The SQL that the sample server in mock.ts understands. A small part of MySQL, and anything outside it is refused before it runs.
export type Raw = string | number | null | { hex: string };
export type Row = Raw[];
export interface Col { name: string; type: string; of?: string; key?: boolean }
export interface TableRows { columns: Col[]; rows: Row[] }

type Fn = { t: 'fn'; n: string; args: Node[]; distinct?: boolean; star?: boolean; sep?: string };
export type Node =
  | { t: 'lit'; v: Raw; type?: string }
  | { t: 'col'; n: string; q?: string; i?: number }
  | { t: 'un'; op: 'not' | '-'; a: Node }
  | { t: 'bin'; op: string; a: Node; b: Node }
  | { t: 'like'; a: Node; b: Node; esc: string; re?: boolean }
  | { t: 'in'; a: Node; list: Node[] }
  | { t: 'between'; a: Node; lo: Node; hi: Node }
  | { t: 'is'; a: Node; v: null | boolean }
  | { t: 'case'; of?: Node; when: [Node, Node][]; other?: Node }
  | { t: 'interval'; a: Node; unit: string }
  | Fn;
export interface Order { by: Node; desc: boolean }
interface Source { table: string; as: string; on?: Node; left?: boolean }
export interface Select {
  kind: 'select'; distinct: boolean; items: { star?: string | true; node?: Node; name: string }[]; from: Source[];
  where?: Node; group: Node[]; having?: Node; order: Order[]; limit?: number; offset: number;
}
export type Command = { text: string } & (
  | Select
  | { kind: 'show'; what: 'tables' | 'databases' | 'columns' | 'create' | 'index'; table: string }
  | { kind: 'insert'; table: string; columns: string[] | null; values: (Node | null)[][] }
  | { kind: 'update'; table: string; set: { column: string; to: Node }[]; where?: Node; order: Order[]; limit?: number }
  | { kind: 'delete'; table: string; where?: Node; order: Order[]; limit?: number }
  | { kind: 'truncate'; table: string }
  | { kind: 'drop_table'; table: string }
);

/** An error of the database itself, with its number. */
export class SqlError extends Error { constructor(message: string, public code: number) { super(message); } }
/** Something a real server may well accept, but the sample one does not. */
export class Unsupported extends Error { constructor(public near: string) { super(near); } }
export class SessionCommand extends Error {}

interface Token { k: 'word' | 'name' | 'num' | 'str' | 'hex' | 'op' | 'end'; v: string; at: number; end: number }
const SPACE = /(?:\s+|--(?=\s|$)[^\n]*|#[^\n]*|\/\*[\s\S]*?\*\/)+/y;
const TOKENS: [Token['k'], RegExp][] = [
  ['hex', /x'[0-9a-f]*'/iy], ['str', /'(?:[^'\\]|\\[\s\S]|'')*'|"(?:[^"\\]|\\[\s\S]|"")*"/y], ['name', /`(?:[^`]|``)+`/y],
  ['num', /(?:\d+(?:\.\d+)?|\.\d+)(?:e[+-]?\d+)?/iy], ['word', /[\p{L}_$][\p{L}\p{N}_$]*/uy], ['op', /<=>|<=|>=|<>|!=|\|\||&&|[-+*/%=<>(),.;]/y],
];
const ESCAPES: Record<string, string> = { n: '\n', r: '\r', t: '\t', 0: '\0', b: '\b', Z: '\x1a', '%': '\\%', _: '\\_' };

function tokens(sql: string) {
  const list: Token[] = [];
  let at = 0;
  const step = (re: RegExp) => { re.lastIndex = at; return re.exec(sql)?.[0]; };
  while (true) {
    at += step(SPACE)?.length ?? 0;
    if (at >= sql.length) break;
    const hit = TOKENS.map(([k, re]) => [k, step(re)] as const).find((x) => x[1]);
    if (!hit) throw new Unsupported(sql.slice(at));
    const [k, text] = hit as [Token['k'], string];
    const v = k === 'str' ? text.slice(1, -1).replace(/\\([\s\S])|''|""/g, (all, c) => (c ? ESCAPES[c] ?? c : all[0] === text[0] ? text[0] : all))
      : k === 'hex' ? text.slice(2, -1).toLowerCase() : k === 'name' ? text.slice(1, -1).replaceAll('``', '`') : text;
    list.push({ k, v, at, end: at += text.length });
  }
  return list;
}

const RESERVED = new Set(('select from where and or not xor in is like regexp between order group by having limit offset join inner left right cross natural on using union insert into values update set delete '
  + 'case when then else end as distinct null true false interval div mod drop truncate table show describe create alter exists all any with for').split(' '));
const COMPARE = new Set(['=', '<=>', '<', '<=', '>', '>=', '<>', '!=']);
const AGGREGATES = new Set(['count', 'sum', 'avg', 'min', 'max', 'group_concat']);

class Parser {
  i = 0;
  last: Token;
  constructor(public sql: string, public list: Token[]) { const end = list.at(-1)?.end ?? 0; this.last = { k: 'end', v: '', at: end, end }; }
  get now() { return this.list[this.i] ?? this.last; }
  fail(): never { throw new Unsupported(this.sql.slice(this.now.at, this.last.end)); }
  is(...words: string[]) { return words.every((w, n) => { const x = this.list[this.i + n]; return !!x && (x.k === 'word' || x.k === 'op') && x.v.toLowerCase() === w; }); }
  eat(...words: string[]) { const yes = this.is(...words); if (yes) this.i += words.length; return yes; }
  need(...words: string[]) { if (!this.eat(...words)) this.fail(); }
  name() {
    const x = this.now;
    if (x.k !== 'name' && (x.k !== 'word' || RESERVED.has(x.v.toLowerCase()))) this.fail();
    this.i++;
    return x.v;
  }
  many<T>(one: () => T) { const all = [one()]; while (this.eat(',')) all.push(one()); return all; }
  whole() { if (this.now.k !== 'num' || !/^\d+$/.test(this.now.v)) this.fail(); return Number(this.list[this.i++].v); }

  expr(): Node { return this.chain([['or', '||']], () => this.chain([['and', '&&']], () => this.not())); }
  chain(ops: string[][], next: () => Node): Node {
    let a = next();
    while (true) {
      const op = ops.find((names) => names.some((n) => this.is(n)));
      if (!op) return a;
      this.i++;
      a = { t: 'bin', op: op[0], a, b: next() };
    }
  }
  not(): Node { return this.eat('not') ? { t: 'un', op: 'not', a: this.not() } : this.compare(); }
  compare(): Node {
    let a = this.sum();
    while (true) {
      if (this.now.k === 'op' && COMPARE.has(this.now.v)) {
        const op = this.list[this.i++].v;
        a = { t: 'bin', op: op === '<>' ? '!=' : op, a, b: this.sum() };
        continue;
      }
      if (this.eat('is')) {
        const no = this.eat('not');
        if (!this.is('null') && !this.is('true') && !this.is('false')) this.fail();
        const word = this.list[this.i++].v.toLowerCase();
        a = this.flip(no, { t: 'is', a, v: word === 'null' ? null : word === 'true' });
        continue;
      }
      const from = this.i;
      const no = this.eat('not');
      if (this.eat('like')) {
        const b = this.sum();
        a = this.flip(no, { t: 'like', a, b, esc: this.eat('escape') ? this.text() : '\\' });
      } else if (this.eat('regexp') || this.eat('rlike')) a = this.flip(no, { t: 'like', a, b: this.sum(), esc: '', re: true });
      else if (this.eat('between')) { const lo = this.sum(); this.need('and'); a = this.flip(no, { t: 'between', a, lo, hi: this.sum() }); }
      else if (this.eat('in')) { this.need('('); a = this.flip(no, { t: 'in', a, list: this.many(() => this.expr()) }); this.need(')'); }
      else { this.i = from; return a; }
    }
  }
  flip(no: boolean, a: Node): Node { return no ? { t: 'un', op: 'not', a } : a; }
  text() { if (this.now.k !== 'str') this.fail(); return this.list[this.i++].v; }
  sum(): Node { return this.chain([['+'], ['-']], () => this.chain([['*'], ['/'], ['%', 'mod'], ['div']], () => this.unary())); }
  unary(): Node { return this.eat('-') ? { t: 'un', op: '-', a: this.unary() } : (this.eat('+'), this.one()); }
  one(): Node {
    const x = this.now;
    if (x.k === 'num') { this.i++; const dot = x.v.match(/^\d*\.(\d+)$/); return { t: 'lit', v: Number(x.v), type: dot ? `decimal(65,${dot[1].length})` : /e/i.test(x.v) ? 'double' : 'bigint' }; }
    if (x.k === 'str') { this.i++; return { t: 'lit', v: x.v }; }
    if (x.k === 'hex') { this.i++; return { t: 'lit', v: { hex: x.v } }; }
    if (this.eat('(')) { const a = this.expr(); this.need(')'); return a; }
    if (this.eat('null')) return { t: 'lit', v: null };
    if (this.eat('true')) return { t: 'lit', v: 1, type: 'bigint' };
    if (this.eat('false')) return { t: 'lit', v: 0, type: 'bigint' };
    if (this.eat('interval')) { const a = this.sum(); return { t: 'interval', a, unit: this.name().toLowerCase() }; }
    if (this.eat('case')) {
      const of = this.is('when') ? undefined : this.expr();
      const when: [Node, Node][] = [];
      while (this.eat('when')) { const c = this.expr(); this.need('then'); when.push([c, this.expr()]); }
      const other = this.eat('else') ? this.expr() : undefined;
      if (!when.length) this.fail();
      this.need('end');
      return { t: 'case', of, when, other };
    }
    if (x.k === 'word' && this.list[this.i + 1]?.v === '(' && this.list[this.i + 1].k === 'op') return this.call();
    if (this.is('current_timestamp') || this.is('current_date')) { this.i++; return { t: 'fn', n: x.v.toLowerCase(), args: [] }; }
    const names = [this.name()];
    while (this.eat('.')) names.push(this.name());
    return { t: 'col', n: names.at(-1)!, q: names.at(-2) };
  }
  call(): Node {
    const n = this.now.v.toLowerCase();
    if (!(n in FUNCTIONS) && !AGGREGATES.has(n) && n !== 'cast' && n !== 'if') this.fail();
    this.i += 2;
    const f: Fn = { t: 'fn', n, args: [] };
    if (n === 'cast') {
      f.args.push(this.expr());
      this.need('as');
      const to = this.list[this.i++]?.v.toLowerCase();
      if (!['char', 'signed', 'unsigned', 'date', 'datetime', 'decimal'].includes(to)) { this.i--; this.fail(); }
      const digits = this.eat('(') ? this.many(() => this.whole()) : [];
      if (digits.length) this.need(')');
      this.eat('integer');
      f.args.push({ t: 'lit', v: to === 'decimal' ? `decimal(${digits[0] ?? 10},${digits[1] ?? 0})` : to });
    } else if (this.eat('*')) { if (n !== 'count') this.fail(); f.star = true; }
    else if (!this.is(')')) {
      f.distinct = AGGREGATES.has(n) && this.eat('distinct');
      f.args = this.many(() => this.expr());
      if (n === 'group_concat' && this.eat('separator')) f.sep = this.text();
    }
    this.need(')');
    if (AGGREGATES.has(n) && !f.star && f.args.length !== 1) this.fail();
    return f;
  }

  table() {
    const names = [this.name()];
    if (this.eat('.')) names.push(this.name());
    if (names.length === 2 && names[0].toLowerCase() !== 'shop') throw new SqlError(`Table '${names.join('.')}' doesn't exist`, 1146);
    return names.at(-1)!;
  }
  source(): Source {
    const table = this.table();
    const named = this.eat('as') || this.now.k === 'name' || (this.now.k === 'word' && !RESERVED.has(this.now.v.toLowerCase()));
    return { table, as: named ? this.name() : table };
  }
  where() { return this.eat('where') ? this.expr() : undefined; }
  order(): Order[] {
    if (!this.eat('order', 'by')) return [];
    return this.many(() => { const by = this.expr(); const desc = this.eat('desc'); if (!desc) this.eat('asc'); return { by, desc }; });
  }
  select(): Select {
    const distinct = this.eat('distinct');
    const items = this.many((): Select['items'][0] => {
      if (this.eat('*')) return { star: true, name: '*' };
      if (this.list[this.i + 1]?.v === '.' && this.list[this.i + 2]?.v === '*') { const star = this.name(); this.i += 2; return { star, name: '*' }; }
      const from = this.now.at;
      const node = this.expr();
      const text = node.t === 'col' ? node.n : this.sql.slice(from, this.list[this.i - 1].end);
      const named = this.eat('as') || this.now.k === 'name' || (this.now.k === 'word' && !RESERVED.has(this.now.v.toLowerCase()));
      return { node, name: named ? (this.now.k === 'str' ? this.text() : this.name()) : text };
    });
    const from: Source[] = [];
    if (this.eat('from')) {
      from.push(this.source());
      while (true) {
        const left = this.eat('left');
        if (left) this.eat('outer'); else this.eat('inner');
        if (!this.eat('join')) { if (left) this.fail(); break; }
        const s = this.source();
        this.need('on');
        from.push({ ...s, left, on: this.expr() });
      }
    }
    const where = this.where();
    const group = this.eat('group', 'by') ? this.many(() => this.expr()) : [];
    const having = this.eat('having') ? this.expr() : undefined;
    const order = this.order();
    let limit: number | undefined;
    let offset = 0;
    if (this.eat('limit')) {
      limit = this.whole();
      if (this.eat(',')) { offset = limit; limit = this.whole(); } else if (this.eat('offset')) offset = this.whole();
    }
    return { kind: 'select', distinct, items, from, where, group, having, order, limit, offset };
  }
  cap() { return this.eat('limit') ? this.whole() : undefined; }

  command(): Command {
    if (/^(begin|commit|rollback|start|set|use|lock|unlock|savepoint)$/i.test(this.now.v)) throw new SessionCommand();
    const text = this.sql.slice(this.now.at, this.last.end);
    const done = <T extends object>(x: T) => { if (this.now.k !== 'end') this.fail(); return { text, ...x }; };
    if (this.eat('select')) return done(this.select());
    if (this.eat('show')) {
      if (this.eat('tables')) return done({ kind: 'show' as const, what: 'tables' as const, table: '' });
      if (this.eat('databases') || this.eat('schemas')) return done({ kind: 'show' as const, what: 'databases' as const, table: '' });
      if (this.eat('create', 'table')) return done({ kind: 'show' as const, what: 'create' as const, table: this.table() });
      const what = this.eat('index') || this.eat('indexes') || this.eat('keys') ? 'index' as const : this.eat('columns') || this.eat('fields') ? 'columns' as const : this.fail();
      if (!this.eat('from')) this.need('in');
      return done({ kind: 'show' as const, what, table: this.table() });
    }
    if (this.eat('describe') || this.eat('desc') || (this.is('explain') && !this.is('explain', 'select') && this.eat('explain'))) return done({ kind: 'show' as const, what: 'columns' as const, table: this.table() });
    if (this.eat('insert', 'into')) {
      const table = this.table();
      const columns = this.eat('(') ? this.many(() => this.name()) : null;
      if (columns) this.need(')');
      if (!this.eat('values')) this.need('value');
      const values = this.many(() => { this.need('('); const all = this.many(() => (this.eat('default') ? null : this.expr())); this.need(')'); return all; });
      return done({ kind: 'insert' as const, table, columns, values });
    }
    if (this.eat('update')) {
      const table = this.table();
      this.need('set');
      const set = this.many(() => { let column = this.name(); if (this.eat('.')) column = this.name(); this.need('='); return { column, to: this.expr() }; });
      return done({ kind: 'update' as const, table, set, where: this.where(), order: this.order(), limit: this.cap() });
    }
    if (this.eat('delete', 'from')) return done({ kind: 'delete' as const, table: this.table(), where: this.where(), order: this.order(), limit: this.cap() });
    if (this.eat('truncate')) { this.eat('table'); return done({ kind: 'truncate' as const, table: this.table() }); }
    if (this.eat('drop', 'table')) return done({ kind: 'drop_table' as const, table: this.table() });
    return this.fail();
  }
}

/** Every command in the text. One that is not understood refuses all of them, so nothing runs halfway. */
export function parse(sql: string): Command[] {
  const parts: Token[][] = [[]];
  for (const x of tokens(sql)) if (x.k === 'op' && x.v === ';') parts.push([]); else parts.at(-1)!.push(x);
  return parts.filter((p) => p.length).map((p) => new Parser(sql, p).command());
}
export function parseWhere(sql: string): Node {
  const p = new Parser(sql, tokens(sql));
  const node = p.expr();
  if (p.now.k !== 'end') p.fail();
  return node;
}

/** Visits a node and everything in it, and may put another in its place. */
function walk(n: Node, f: (n: Node) => Node | undefined): Node {
  const to = f(n);
  if (to) return to;
  const go = (x: Node) => walk(x, f);
  switch (n.t) {
    case 'un': case 'is': case 'interval': return { ...n, a: go(n.a) };
    case 'bin': case 'like': return { ...n, a: go(n.a), b: go(n.b) };
    case 'in': return { ...n, a: go(n.a), list: n.list.map(go) };
    case 'between': return { ...n, a: go(n.a), lo: go(n.lo), hi: go(n.hi) };
    case 'case': return { ...n, of: n.of && go(n.of), when: n.when.map(([c, r]) => [go(c), go(r)]), other: n.other && go(n.other) };
    case 'fn': return { ...n, args: n.args.map(go) };
    default: return n;
  }
}
function some(n: Node | undefined, test: (n: Node) => boolean) {
  let hit = false;
  if (n) walk(n, (x) => { hit ||= test(x); return undefined; });
  return hit;
}
const VOLATILE = new Set(['now', 'current_timestamp', 'sysdate', 'curdate', 'current_date', 'rand', 'uuid', 'version', 'database', 'user', 'unix_timestamp']);
export const isVolatile = (n?: Node) => some(n, (x) => x.t === 'fn' && VOLATILE.has(x.n));
const isAggregate = (n?: Node) => some(n, (x) => x.t === 'fn' && AGGREGATES.has(x.n));

export function bind(node: Node, cols: Col[], where = 'WHERE'): Node {
  return walk(node, (n) => {
    if (n.t === 'fn' && AGGREGATES.has(n.n) && where === 'WHERE') throw new SqlError('Invalid use of group function', 1111);
    if (n.t !== 'col' || n.i !== undefined) return undefined;
    const same = (a = '', b = '') => a.toLowerCase() === b.toLowerCase();
    const hits = cols.flatMap((c, i) => (same(c.name, n.n) && (!n.q || same(c.of, n.q)) ? [i] : []));
    const full = n.q ? `${n.q}.${n.n}` : n.n;
    if (!hits.length) throw new SqlError(`Unknown column '${full}' in '${where}'`, 1054);
    if (hits.length > 1) throw new SqlError(`Column '${full}' in ${where} is ambiguous`, 1052);
    return { t: 'col', n: '', i: hits[0] };
  });
}

export const isNumber = (type: string) => /int|decimal|double|float/.test(type);
const scaleOf = (type: string) => (/int/.test(type) ? 0 : type.startsWith('decimal') ? Number(type.match(/,\s*(\d+)/)?.[1] ?? 0) : null);
export const fixed = (n: number, scale: number) => (Math.abs(n) < 1e15 && !String(n).includes('e') ? Number(`${Math.sign(n) * Math.round(Number(`${Math.abs(n)}e${scale}`))}e-${scale}`) : n).toFixed(scale);
/** A value as the server writes it. */
export function shown(v: Raw, type: string): string | null | { hex: string } {
  if (typeof v !== 'number') return v;
  const scale = scaleOf(type);
  return scale === null ? String(Number(v.toPrecision(15))) : fixed(v, scale);
}

const num = (v: Raw) => (typeof v === 'number' ? v : typeof v === 'string' ? parseFloat(v) || 0 : 0);
const str = (v: Raw) => (v !== null && typeof v === 'object' ? v.hex : String(v));
const DATE = /^(\d{4})-(\d\d)-(\d\d)(?:[ T](\d\d):(\d\d)(?::(\d\d))?)?/;
const collator = new Intl.Collator('en', { sensitivity: 'base' });
export function compare(a: Raw, b: Raw) {
  if (typeof a === 'number' || typeof b === 'number') return num(a) - num(b);
  const [x, y] = [str(a), str(b)];
  // Plain text such as dates needs no language rules, and those are slow.
  if (DATE.test(x) && DATE.test(y)) { const long = (s: string) => (s.length === 10 ? `${s} 00:00:00` : s); return long(x) < long(y) ? -1 : Number(long(x) > long(y)); }
  return x === y ? 0 : collator.compare(x, y);
}
const truth = (v: Raw) => (v === null ? null : num(v) !== 0);
const bit = (b: boolean) => Number(b);

const toDate = (v: Raw) => { const m = str(v).match(DATE); return m ? new Date(Date.UTC(+m[1], +m[2] - 1, +m[3], +(m[4] ?? 0), +(m[5] ?? 0), +(m[6] ?? 0))) : null; };
const stamp = (d: Date) => d.toISOString().slice(0, 19).replace('T', ' ');
export const localNow = () => { const d = new Date(); return stamp(new Date(d.getTime() - d.getTimezoneOffset() * 60_000)); };
const UNITS: Record<string, number> = { second: 1000, minute: 60_000, hour: 36e5, day: 864e5, week: 7 * 864e5 };
function shift(v: Raw, n: Raw, unit: string) {
  const d = v === null || n === null ? null : toDate(v);
  if (!d) return null;
  const months = { month: 1, quarter: 3, year: 12 }[unit];
  if (months) {
    const day = d.getUTCDate();
    d.setUTCDate(1);
    d.setUTCMonth(d.getUTCMonth() + months * num(n));
    d.setUTCDate(Math.min(day, new Date(Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + 1, 0)).getUTCDate()));
  } else if (UNITS[unit]) d.setTime(d.getTime() + num(n) * UNITS[unit]);
  else throw new Unsupported(`INTERVAL ${unit}`);
  return str(v).length === 10 && !/second|minute|hour/.test(unit) ? stamp(d).slice(0, 10) : stamp(d);
}
const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
function format(d: Date, f: string) {
  const two = (n: number) => String(n).padStart(2, '0');
  const [y, m, day, h] = [d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCHours()];
  const map: Record<string, string | number> = { Y: y, y: two(y % 100), m: two(m + 1), c: m + 1, M: MONTHS[m], b: MONTHS[m].slice(0, 3), d: two(day), e: day, H: two(h), k: h, i: two(d.getUTCMinutes()), s: two(d.getUTCSeconds()), S: two(d.getUTCSeconds()), W: DAYS[d.getUTCDay()], a: DAYS[d.getUTCDay()].slice(0, 3), T: stamp(d).slice(11) };
  return f.replace(/%(.)/g, (_, c) => String(map[c] ?? c));
}
function json(v: Raw, path: string): Raw {
  try {
    const x = path.replace(/^\$\.?/, '').split(/[.[\]]+/).filter(Boolean).reduce((o, k) => o?.[k.replace(/^"|"$/g, '')], JSON.parse(str(v)));
    return x === undefined || x === null ? null : JSON.stringify(x);
  } catch { throw new SqlError('Invalid JSON text in argument 1 to function json_extract', 3141); }
}
const unquote = (v: Raw) => { try { const x = JSON.parse(str(v)); return typeof x === 'string' ? x : str(v); } catch { return v; } };

type F = [type: string | 'first', run: (a: Raw[]) => Raw, nulls?: true];
const part = (f: (d: Date) => number): F => ['bigint', ([v]) => { const d = toDate(v); return d && f(d); }];
const text = (f: (s: string[], a: Raw[]) => Raw): F => ['text', (a) => f(a.map(str), a)];
const round = (n: number, s: number) => (s < 0 ? Math.round(n / 10 ** -s) * 10 ** -s : Number(fixed(n, s)));
/** Without the last mark a NULL among the arguments makes the result NULL. */
const FUNCTIONS: Record<string, F> = {
  concat: text((s) => s.join('')), concat_ws: ['text', ([sep, ...rest]) => (sep === null ? null : rest.filter((x) => x !== null).map(str).join(str(sep))), true],
  lower: text(([s]) => s.toLowerCase()), lcase: text(([s]) => s.toLowerCase()), upper: text(([s]) => s.toUpperCase()), ucase: text(([s]) => s.toUpperCase()),
  trim: text(([s]) => s.trim()), ltrim: text(([s]) => s.trimStart()), rtrim: text(([s]) => s.trimEnd()), reverse: text(([s]) => [...s].reverse().join('')),
  left: text(([s], [, n]) => [...s].slice(0, num(n)).join('')), right: text(([s], [, n]) => [...s].slice(Math.max(0, [...s].length - num(n))).join('')),
  substring: text(([s], [, from, len]) => { const all = [...s]; const at = num(from) < 0 ? all.length + num(from) : num(from) - 1; return at < 0 ? '' : all.slice(at, len === undefined ? undefined : at + num(len)).join(''); }),
  replace: text(([s, a, b]) => (a ? s.replaceAll(a, b) : s)), lpad: text(([s, , p], [, n]) => s.padStart(num(n), p).slice(0, num(n))), rpad: text(([s, , p], [, n]) => s.padEnd(num(n), p).slice(0, num(n))),
  length: ['bigint', ([v]) => (typeof v === 'object' && v ? v.hex.length / 2 : new TextEncoder().encode(str(v)).length)], char_length: ['bigint', ([v]) => [...str(v)].length],
  instr: ['bigint', ([a, b]) => str(a).toLowerCase().indexOf(str(b).toLowerCase()) + 1], locate: ['bigint', ([b, a]) => str(a).toLowerCase().indexOf(str(b).toLowerCase()) + 1],
  abs: ['first', ([a]) => Math.abs(num(a))], ceil: ['bigint', ([a]) => Math.ceil(num(a))], ceiling: ['bigint', ([a]) => Math.ceil(num(a))], floor: ['bigint', ([a]) => Math.floor(num(a))],
  round: ['first', ([a, n]) => round(num(a), num(n ?? 0))], mod: ['first', ([a, b]) => (num(b) ? num(a) % num(b) : null)], power: ['double', ([a, b]) => num(a) ** num(b)], sqrt: ['double', ([a]) => (num(a) < 0 ? null : Math.sqrt(num(a)))],
  greatest: ['first', (a) => a.reduce((x, y) => (compare(x, y) < 0 ? y : x))], least: ['first', (a) => a.reduce((x, y) => (compare(x, y) > 0 ? y : x))],
  coalesce: ['first', (a) => a.find((x) => x !== null) ?? null, true], ifnull: ['first', (a) => a[0] ?? a[1], true], nullif: ['first', ([a, b]) => (a !== null && b !== null && compare(a, b) === 0 ? null : a), true],
  now: ['datetime', localNow], current_timestamp: ['datetime', localNow], sysdate: ['datetime', localNow], curdate: ['date', () => localNow().slice(0, 10)], current_date: ['date', () => localNow().slice(0, 10)],
  unix_timestamp: ['bigint', ([v]) => Math.floor((v === undefined ? Date.now() : toDate(v)?.getTime() ?? 0) / 1000)],
  date: ['date', ([v]) => { const d = toDate(v); return d && stamp(d).slice(0, 10); }], time: ['time', ([v]) => { const d = toDate(v); return d && stamp(d).slice(11); }],
  year: part((d) => d.getUTCFullYear()), month: part((d) => d.getUTCMonth() + 1), day: part((d) => d.getUTCDate()), dayofmonth: part((d) => d.getUTCDate()), quarter: part((d) => Math.floor(d.getUTCMonth() / 3) + 1),
  hour: part((d) => d.getUTCHours()), minute: part((d) => d.getUTCMinutes()), second: part((d) => d.getUTCSeconds()), dayofweek: part((d) => d.getUTCDay() + 1), weekday: part((d) => (d.getUTCDay() + 6) % 7),
  dayname: ['text', ([v]) => { const d = toDate(v); return d && DAYS[d.getUTCDay()]; }], monthname: ['text', ([v]) => { const d = toDate(v); return d && MONTHS[d.getUTCMonth()]; }],
  date_format: ['text', ([v, f]) => { const d = toDate(v); return d && format(d, str(f)); }],
  datediff: ['bigint', ([a, b]) => { const [x, y] = [toDate(a), toDate(b)]; return x && y && Math.floor(x.getTime() / 864e5) - Math.floor(y.getTime() / 864e5); }],
  date_add: ['datetime', () => null], date_sub: ['datetime', () => null],
  json_extract: ['json', ([v, p]) => json(v, str(p))], json_unquote: ['text', ([v]) => unquote(v)], json_value: ['text', ([v, p]) => { const x = json(v, str(p)); return x === null ? null : unquote(x); }],
  rand: ['double', () => Math.random()], uuid: ['text', () => crypto.randomUUID()], version: ['text', () => '11.8 (sample data)'], database: ['text', () => 'shop'], user: ['text', () => 'demo@localhost'],
};
FUNCTIONS.substr = FUNCTIONS.substring;
FUNCTIONS.pow = FUNCTIONS.power;
FUNCTIONS.character_length = FUNCTIONS.char_length;
// The fewest and the most arguments, for the functions that would otherwise read one that is not there.
const COUNTS: Record<string, [number, number]> = { concat: [1, 99], concat_ws: [2, 99], coalesce: [1, 99], greatest: [2, 99], least: [2, 99], substring: [2, 3], substr: [2, 3], round: [1, 2], replace: [3, 3], lpad: [3, 3], rpad: [3, 3], if: [3, 3], unix_timestamp: [0, 1] };
for (const n of 'left right instr locate mod power pow ifnull nullif date_format datediff date_add date_sub json_extract json_value'.split(' ')) COUNTS[n] = [2, 2];
for (const n of 'now current_timestamp sysdate curdate current_date rand uuid version database user'.split(' ')) COUNTS[n] = [0, 0];

export function typeOf(n: Node, cols: Col[]): string {
  const of = (x: Node) => typeOf(x, cols);
  const wide = (all: Node[]) => {
    const types = all.filter((x) => !(x.t === 'lit' && x.v === null)).map(of);
    if (!types.length || !types.every(isNumber)) return types.every((x) => /date/.test(x)) && types.length ? types[0] : 'text';
    return types.some((x) => scaleOf(x) === null) ? 'double' : types.every((x) => /int/.test(x)) ? 'bigint' : `decimal(65,${Math.max(...types.map((x) => scaleOf(x)!))})`;
  };
  switch (n.t) {
    case 'lit': return n.type ?? (n.v !== null && typeof n.v === 'object' ? 'blob' : 'text');
    case 'col': return cols[n.i!].type;
    case 'case': return wide([...n.when.map((x) => x[1]), ...(n.other ? [n.other] : [])]);
    case 'un': return n.op === '-' ? wide([n.a]) === 'text' ? 'double' : of(n.a) : 'bigint';
    case 'bin': {
      if (!'+-*/%div'.includes(n.op)) return 'bigint';
      if ([n.a, n.b].some((x) => x.t === 'interval')) return 'datetime';
      if (n.op === 'div') return 'bigint';
      const [a, b] = [n.a, n.b].map((x) => (isNumber(of(x)) ? scaleOf(of(x)) : null));
      if (a === null || b === null) return 'double';
      const s = n.op === '*' ? a + b : n.op === '/' ? a + 4 : Math.max(a, b);
      return s === 0 ? 'bigint' : `decimal(65,${Math.min(30, s)})`;
    }
    case 'fn': {
      if (n.n === 'count') return 'bigint';
      if (n.n === 'group_concat') return 'text';
      if (n.n === 'min' || n.n === 'max') return of(n.args[0]);
      if (n.n === 'sum' || n.n === 'avg') { const s = isNumber(of(n.args[0])) ? scaleOf(of(n.args[0])) : null; return s === null ? 'double' : `decimal(65,${n.n === 'sum' ? s : s + 4})`; }
      if (n.n === 'if') return wide(n.args.slice(1));
      if (n.n === 'cast') { const to = str((n.args[1] as { v: Raw }).v); return to === 'char' ? 'text' : /signed/.test(to) ? 'bigint' : to; }
      if (n.n === 'round') { const s = n.args[1]; return `decimal(65,${s?.t === 'lit' ? Math.max(0, num(s.v)) : 0})`; }
      return FUNCTIONS[n.n][0] === 'first' ? wide(n.args) : FUNCTIONS[n.n][0];
    }
    default: return 'bigint';
  }
}

type Eval = (r: Row) => Raw;
const pattern = (p: string, esc: string) => {
  let out = '';
  for (let i = 0; i < p.length; i++) {
    const c = p[i];
    if (c === esc && i + 1 < p.length) out += p[++i].replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    else out += c === '%' ? '.*' : c === '_' ? '.' : c.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  }
  return new RegExp(`^${out}$`, 'isu');
};

/** Turns a bound node into a function of a row. */
export function compile(n: Node, cols: Col[]): Eval {
  const go = (x: Node) => compile(x, cols);
  /** Text the way the server would write it, so a price of 79.10 keeps its last zero. */
  const words = (x: Node): Eval => {
    const type = typeOf(x, cols);
    if (x.t === 'col') return (r) => shown(r[x.i!], type);
    const f = go(x);
    return (r) => shown(f(r), type);
  };
  switch (n.t) {
    case 'lit': return () => n.v;
    case 'col': { const i = n.i!; return isNumber(cols[i].type) ? (r) => (typeof r[i] === 'string' ? Number(r[i]) : r[i]) : (r) => r[i]; }
    case 'interval': throw new Unsupported('INTERVAL');
    case 'un': {
      const a = go(n.a);
      return n.op === '-' ? (r) => { const v = a(r); return v === null ? null : -num(v); } : (r) => { const v = truth(a(r)); return v === null ? null : bit(!v); };
    }
    case 'is': { const a = go(n.a); const want = n.v; return want === null ? (r) => bit(a(r) === null) : (r) => bit(truth(a(r)) === want); }
    case 'in': {
      const a = go(n.a);
      const list = n.list.map(go);
      return (r) => {
        const v = a(r);
        if (v === null) return null;
        let unknown = false;
        for (const f of list) { const x = f(r); if (x === null) unknown = true; else if (compare(v, x) === 0) return 1; }
        return unknown ? null : 0;
      };
    }
    case 'between': { const [a, lo, hi] = [n.a, n.lo, n.hi].map(go); return (r) => { const [v, x, y] = [a(r), lo(r), hi(r)]; return v === null || x === null || y === null ? null : bit(compare(v, x) >= 0 && compare(v, y) <= 0); }; }
    case 'like': {
      const [a, b] = [words(n.a), words(n.b)];
      const make = (p: Raw) => { try { return n.re ? new RegExp(str(p), 'iu') : pattern(str(p), n.esc); } catch { throw new SqlError(`Got error from regexp in '${str(p)}'`, 1139); } };
      const ready = n.b.t === 'lit' && n.b.v !== null ? make(n.b.v) : null;
      return (r) => { const [v, p] = [a(r), ready ? '' : b(r)]; return v === null || p === null ? null : bit((ready ?? make(p)).test(str(v))); };
    }
    case 'case': {
      const of = n.of && go(n.of);
      const when = n.when.map(([c, v]) => [go(c), go(v)]);
      const other = n.other && go(n.other);
      return (r) => {
        const v = of?.(r);
        for (const [c, to] of when) { const x = c(r); if (v === undefined ? truth(x) : v !== null && x !== null && compare(v, x) === 0) return to(r); }
        return other ? other(r) : null;
      };
    }
    case 'bin': {
      const { op } = n;
      if (n.b.t === 'interval' && (op === '+' || op === '-')) {
        const [a, by, unit] = [go(n.a), go(n.b.a), n.b.unit];
        return (r) => { const k = by(r); return shift(a(r), k === null ? null : op === '-' ? -num(k) : num(k), unit); };
      }
      const [a, b] = [go(n.a), go(n.b)];
      if (op === 'and') return (r) => { const x = truth(a(r)); if (x === false) return 0; const y = truth(b(r)); return y === false ? 0 : x === null || y === null ? null : 1; };
      if (op === 'or') return (r) => { const x = truth(a(r)); if (x) return 1; const y = truth(b(r)); return y ? 1 : x === null || y === null ? null : 0; };
      if (op === '<=>') return (r) => { const [x, y] = [a(r), b(r)]; return bit(x === null || y === null ? x === y : compare(x, y) === 0); };
      const test = { '=': (d: number) => d === 0, '!=': (d: number) => d !== 0, '<': (d: number) => d < 0, '<=': (d: number) => d <= 0, '>': (d: number) => d > 0, '>=': (d: number) => d >= 0 }[op];
      if (test) return (r) => { const x = a(r); const y = x === null ? null : b(r); return x === null || y === null ? null : bit(test(compare(x, y))); };
      const math = { '+': (x: number, y: number) => x + y, '-': (x: number, y: number) => x - y, '*': (x: number, y: number) => x * y, '/': (x: number, y: number) => (y ? x / y : null), '%': (x: number, y: number) => (y ? x % y : null), div: (x: number, y: number) => (y ? Math.trunc(x / y) : null) }[op]!;
      // Decimals are exact on a server, so 0.1 + 0.2 has to equal 0.3 here too.
      const scale = scaleOf(typeOf(n, cols));
      return (r) => { const [x, y] = [a(r), b(r)]; const v = x === null || y === null ? null : math(num(x), num(y)); return v === null || !scale ? v : Number(fixed(v, scale)); };
    }
    case 'fn': {
      const [least, most] = COUNTS[n.n] ?? [1, 1];
      if (n.n !== 'cast' && (n.args.length < least || n.args.length > most)) throw new SqlError(`Incorrect parameter count in the call to native function '${n.n}'`, 1582);
      if (n.n === 'date_add' || n.n === 'date_sub') {
        const [v, by] = n.args;
        if (by.t !== 'interval') throw new Unsupported(n.n);
        return go({ t: 'bin', op: n.n === 'date_add' ? '+' : '-', a: v, b: by });
      }
      if (n.n === 'if') { const [c, x, y] = n.args.map(go); return (r) => (truth(c(r)) ? x(r) : y(r)); }
      if (n.n === 'cast') {
        const to = typeOf(n, cols);
        const a = words(n.args[0]);
        return (r) => {
          const v = a(r);
          if (v === null || to === 'text') return v;
          if (isNumber(to)) return round(num(v), scaleOf(to) ?? 0);
          const d = toDate(v);
          return d && (to === 'date' ? stamp(d).slice(0, 10) : stamp(d));
        };
      }
      const [type, run, nulls] = FUNCTIONS[n.n];
      const args = n.args.map(/text|json/.test(type) ? words : go);
      return (r) => { const v = args.map((f) => f(r)); return !nulls && v.includes(null) ? null : run(v); };
    }
  }
}
export const test = (n: Node | undefined, cols: Col[]): ((r: Row) => boolean) => {
  if (!n) return () => true;
  const f = compile(bind(n, cols), cols);
  return (r) => truth(f(r)) === true;
};

function groupBy<T>(list: T[], key: (x: T) => string) {
  const groups = new Map<string, T[]>();
  for (const x of list) { const k = key(x); const g = groups.get(k); if (g) g.push(x); else groups.set(k, [x]); }
  return groups;
}

/** NULL comes first, as in MySQL. */
export function sorted<T>(rows: T[], by: { value: (r: T) => Raw; desc: boolean }[]): T[] {
  if (!by.length) return rows;
  const keyed = rows.map((r) => ({ r, k: by.map((x) => x.value(r)) }));
  keyed.sort((x, y) => {
    for (let i = 0; i < by.length; i++) {
      const [a, b] = [x.k[i], y.k[i]];
      const d = a === null || b === null ? Number(b === null) - Number(a === null) : compare(a, b);
      if (d) return by[i].desc ? -d : d;
    }
    return 0;
  });
  return keyed.map((x) => x.r);
}

function joined(from: Source[], find: (table: string) => TableRows): TableRows {
  const load = (s: Source) => { const t = find(s.table); return { columns: t.columns.map((c) => ({ ...c, of: s.as })), rows: t.rows }; };
  let { columns, rows } = load(from[0]);
  for (const s of from.slice(1)) {
    const right = load(s);
    const all = [...columns, ...right.columns];
    const on = bind(s.on!, all, 'ON');
    const parts: Node[] = [];
    const split = (n: Node) => { if (n.t === 'bin' && n.op === 'and') { split(n.a); split(n.b); } else parts.push(n); };
    split(on);
    const width = columns.length;
    // One equality between the two sides finds the partners. Comparing every pair of rows would freeze the page.
    const pair = parts.flatMap((p) => (p.t === 'bin' && p.op === '=' && p.a.t === 'col' && p.b.t === 'col' ? [[p.a.i!, p.b.i!].sort((a, b) => a - b)] : [])).find(([a, b]) => a < width && b >= width);
    if (!pair) throw new Unsupported('JOIN ... ON');
    const key = (v: Raw) => str(v).toLowerCase();
    const index = groupBy(right.rows.filter((r) => r[pair[1] - width] !== null), (r) => key(r[pair[1] - width]));
    const fits = parts.length > 1 ? test(on, all) : () => true;
    const none: Row = right.columns.map(() => null);
    rows = rows.flatMap((r) => {
      const hits = r[pair[0]] === null ? [] : (index.get(key(r[pair[0]])) ?? []).map((x) => [...r, ...x]).filter(fits);
      return hits.length || !s.left ? hits : [[...r, ...none]];
    });
    columns = all;
  }
  return { columns, rows };
}

function aggregate(f: Fn, cols: Col[]): (g: Row[]) => Raw {
  if (f.star) return (g) => g.length;
  const type = typeOf(f.args[0], cols);
  const one = compile(f.args[0], cols);
  const values = (g: Row[]) => {
    const all = g.map(one).filter((v) => v !== null);
    return f.distinct ? [...new Map(all.map((v) => [str(v).toLowerCase(), v])).values()] : all;
  };
  const scale = scaleOf(typeOf(f, cols));
  const best = (sign: number) => (g: Row[]) => values(g).reduce<Raw>((a, b) => (a === null || sign * compare(b, a) > 0 ? b : a), null);
  switch (f.n) {
    case 'count': return (g) => values(g).length;
    case 'min': return best(-1);
    case 'max': return best(1);
    case 'group_concat': return (g) => values(g).map((v) => str(shown(v, type))).join(f.sep ?? ',') || null;
    default: return (g) => { const all = values(g); const total = all.reduce<number>((a, v) => a + num(v), 0); const v = f.n === 'sum' ? total : total / all.length; return !all.length ? null : scale === null ? v : Number(fixed(v, scale)); };
  }
}

export function select(q: Select, find: (table: string) => TableRows, most: number) {
  let { columns: cols, rows } = q.from.length ? joined(q.from, find) : { columns: [] as Col[], rows: [[]] as Row[] };
  rows = rows.filter(test(q.where, cols));
  let items = q.items.flatMap(({ star, node, name }) => {
    if (!star) return [{ name, node: bind(node!, cols, 'SELECT') }];
    const hits = cols.flatMap((c, i) => (star === true || c.of?.toLowerCase() === star.toLowerCase() ? [{ name: c.name, node: { t: 'col', n: '', i } as Node }] : []));
    if (!hits.length) throw star === true ? new SqlError('No tables used', 1096) : new SqlError(`Unknown table '${star}'`, 1051);
    return hits;
  });
  /** A number means the item at that place, and a name can be one given in the list. */
  const named = (n: Node, where: string): Node => {
    if (n.t === 'lit' && typeof n.v === 'number') { const at = items[n.v - 1]; if (!at) throw new SqlError(`Unknown column '${n.v}' in '${where}'`, 1054); return at.node; }
    return bind(walk(n, (x) => (x.t === 'col' && !x.q ? items.find((y) => y.name.toLowerCase() === x.n.toLowerCase())?.node : undefined)), cols, where);
  };
  let order = q.order.map((o) => ({ by: named(o.by, 'ORDER BY'), desc: o.desc }));
  let having = q.having && named(q.having, 'HAVING');
  const keys = q.group.map((g) => named(g, 'GROUP BY'));
  if (keys.some(isAggregate)) throw new SqlError("Can't group on an aggregate", 1056);

  if (keys.length || having || [...items.map((x) => x.node), ...order.map((o) => o.by)].some(isAggregate)) {
    // Each group becomes one row, made of what it is grouped by and what is counted in it.
    const made: Col[] = [];
    const fill: ((g: Row[]) => Raw)[] = [];
    const seen = new Map<string, number>();
    const add = (n: Node, value: (g: Row[]) => Raw) => {
      const id = JSON.stringify(n);
      if (!seen.has(id)) { seen.set(id, made.length); made.push({ name: '', type: typeOf(n, cols) }); fill.push(value); }
      return { t: 'col', n: '', i: seen.get(id)! } as Node;
    };
    const first = (n: Node) => { const f = compile(n, cols); return (g: Row[]) => (g.length ? f(g[0]) : null); };
    for (const k of keys) add(k, first(k));
    // Grouping by the key of a table settles all its other columns.
    const settled = new Set(cols.filter((c) => c.key).map((c) => c.of).filter((of) => cols.every((c, i) => c.of !== of || !c.key || seen.has(JSON.stringify({ t: 'col', n: '', i })))));
    const turn = (node: Node) => walk(node, (n) => {
      if (seen.has(JSON.stringify(n))) return add(n, () => null);
      if (n.t === 'fn' && AGGREGATES.has(n.n)) return add(n, aggregate(n, cols));
      if (n.t !== 'col') return undefined;
      const c = cols[n.i!];
      if (settled.has(c.of)) return add(n, first(n));
      throw new SqlError(`'${c.of}.${c.name}' isn't in GROUP BY`, 1055);
    });
    items = items.map((x) => ({ ...x, node: turn(x.node) }));
    order = order.map((o) => ({ ...o, by: turn(o.by) }));
    having = having && turn(having);
    const values = keys.map((k) => compile(k, cols));
    const groups = keys.length ? [...groupBy(rows, (r) => JSON.stringify(values.map((f) => { const v = f(r); return typeof v === 'string' ? v.toLowerCase() : v; }))).values()] : [rows];
    rows = groups.map((g) => fill.map((f) => f(g)));
    cols = made;
    if (having) rows = rows.filter(test(having, cols));
  }

  const types = items.map((x) => typeOf(x.node, cols));
  const cells = items.map((x) => compile(x.node, cols));
  rows = sorted(rows, order.map((o) => ({ value: compile(o.by, cols), desc: o.desc })));
  const project = (r: Row): Row => cells.map((f, i) => { const n = items[i].node; return shown(n.t === 'col' ? r[n.i!] : f(r), types[i]); });
  if (q.distinct) rows = [...new Map(rows.map(project).map((r) => [JSON.stringify(r).toLowerCase(), r] as const)).values()];
  rows = rows.slice(q.offset, q.limit === undefined ? undefined : q.offset + q.limit);
  const page = rows.slice(0, most);
  return { columns: items.map((x) => x.name), types, rows: q.distinct ? page : page.map(project), truncated: rows.length > most };
}
