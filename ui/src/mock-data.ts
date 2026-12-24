// The sample shop. Made up while the page loads, always the same shop, with dates that end today.
import { localNow, type Raw, type Row } from './mock-sql';

export interface Table {
  columns: [name: string, type: string, extra?: string][];
  /** How many of the first columns make the primary key. */
  keys: number; rows: Row[]; view?: boolean; next?: number;
  /** Pretend row count, so a huge table costs no memory. */
  claims?: number;
  /** Someone else edits a few rows right after our update, which makes undo conflict. */
  busy?: boolean;
}

let seed = 20;
/** The same numbers on every load. */
function random() {
  seed = (seed + 0x6d2b79f5) | 0;
  let x = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  x = (x + Math.imul(x ^ (x >>> 7), 61 | x)) ^ x;
  return ((x ^ (x >>> 14)) >>> 0) / 4294967296;
}
const pick = <T,>(list: T[]) => list[Math.floor(random() * list.length)];
const whole = (from: number, to: number) => from + Math.floor(random() * (to - from + 1));
/** Picks by weight. */
const often = <T,>(list: [T, number][]) => { let x = random() * list.reduce((n, [, w]) => n + w, 0); return list.find(([, w]) => (x -= w) < 0)![0]; };
const make = (n: number, row: (i: number) => Row) => Array.from({ length: n }, (_, i) => row(i + 1));

const DAY = 864e5;
const now = Date.parse(localNow().replace(' ', 'T') + 'Z');
const today = Math.floor(now / DAY) * DAY;
const stamp = (t: number) => new Date(t).toISOString().slice(0, 19).replace('T', ' ');
/** The share of a day's orders that has come in by each hour. Few at night, most in the evening. */
const HOURS = [0, .015, .02, .023, .025, .028, .035, .05, .08, .13, .19, .25, .31, .37, .425, .475, .525, .58, .64, .71, .785, .86, .925, .97, 1];
const share = (t: number) => { const h = t / 36e5; const i = Math.min(23, Math.floor(h)); return HOURS[i] + (h - i) * (HOURS[i + 1] - HOURS[i]); };
const hour = (s: number) => { const i = Math.max(0, HOURS.findIndex((x) => x > s) - 1); return (i + (s - HOURS[i]) / (HOURS[i + 1] - HOURS[i])) * 36e5; };
/** Rising moments over the last days, more of them lately, and none after now. */
function moments(n: number, days: number, growth = 1.5) {
  const end = days + share(now - today);
  const all = Array.from({ length: n }, () => end * random() ** (1 / growth)).sort((a, b) => a - b);
  return all.map((x) => today - (days - Math.floor(x)) * DAY + hour(x % 1));
}

const PEOPLE: [first: string[], last: string[], places: [string, string][], streets: string[], letters: string, weight: number][] = [
  [['Ayşe', 'Elif', 'Zeynep', 'Merve', 'Deniz', 'Selin', 'Can', 'Emre', 'Kerem', 'Burak', 'Mert', 'Ozan'], ['Demir', 'Yıldız', 'Şahin', 'Aydın', 'Arslan', 'Koç', 'Çelik', 'Kaya', 'Öztürk', 'Polat', 'Aksoy', 'Güneş'], [['İzmir', '35'], ['Ankara', '06'], ['İstanbul', '34'], ['Bursa', '16']], ['Lale Sokak', 'Çınar Caddesi', 'Deniz Sokak'], 'tr', 4],
  [['Jonas', 'Lena', 'Felix', 'Hannah', 'Paul', 'Greta', 'Moritz', 'Clara', 'Tim', 'Nele'], ['Weber', 'Schneider', 'Becker', 'Vogel', 'Krause', 'Lorenz', 'Brandt', 'Seidel', 'Hartmann', 'Busch'], [['Berlin', '10'], ['Hamburg', '20'], ['Leipzig', '04'], ['Köln', '50']], ['Gartenstraße', 'Lindenweg', 'Bahnhofstraße'], 'de', 3],
  [['Mia', 'Luca', 'Giulia', 'Marco', 'Chiara', 'Paolo', 'Elisa', 'Davide'], ['Rossi', 'Ferrari', 'Conti', 'Greco', 'Marino', 'Gallo', 'Fontana', 'Costa'], [['Milano', '20'], ['Torino', '10'], ['Bologna', '40']], ['Via Roma', 'Via Verdi', 'Corso Italia'], 'it', 2],
  [['Léa', 'Hugo', 'Chloé', 'Louis', 'Manon', 'Théo', 'Camille', 'Jules'], ['Martin', 'Laurent', 'Moreau', 'Fournier', 'Girard', 'Bonnet', 'Lambert', 'Faure'], [['Lyon', '69'], ['Nantes', '44'], ['Lille', '59']], ['Rue des Lilas', 'Rue Pasteur', 'Avenue Foch'], 'fr', 2],
  [['Noah', 'Olivia', 'Ethan', 'Grace', 'Owen', 'Ruby', 'Isaac', 'Maya', 'Leo', 'Nora'], ['Clark', 'Bennett', 'Foster', 'Hughes', 'Palmer', 'Reid', 'Walsh', 'Barnes', 'Doyle', 'Webb'], [['Leeds', '31'], ['Bristol', '42'], ['Dublin', '12']], ['Mill Lane', 'Station Road', 'Park Street'], 'en', 3],
];
const PLAIN: Record<string, string> = { ı: 'i', ş: 's', ğ: 'g', ç: 'c', ö: 'o', ü: 'u', ß: 'ss' };
const mail = (s: string) => s.toLocaleLowerCase('tr').normalize('NFC').replace(/[ışğçöüß]/g, (c) => PLAIN[c]).normalize('NFD').replace(/[^a-z]/g, '');
const NOTES = ['Invoice by e-mail', 'Prefers delivery after 18:00', 'Leave with the neighbour', 'Gift wrap every order', 'Asked for a paper invoice', 'Doorbell is broken, please call'];
const taken = new Map<string, number>();

function customer(i: number): Row {
  const [first, last, places, streets, country] = often(PEOPLE.map((p) => [p, p[5]]));
  const [a, b] = [pick(first), pick(last)];
  const [city, zip] = pick(places);
  const base = `${mail(a)}.${mail(b)}`;
  const n = (taken.get(base) ?? 0) + 1;
  taken.set(base, n);
  return [i, `${a} ${b}`, `${base}${n > 1 ? n : ''}@example.com`,
    `{"street": "${pick(streets)} ${whole(1, 140)}", "city": "${city}", "zip": "${zip}${String(whole(0, 999)).padStart(3, '0')}", "country": "${country}", "ref": ${i % 5 ? 100_000 + i : `90071992547409${String(i % 100).padStart(2, '0')}`}}`,
    i === 3 ? 'Calls before every order and likes to talk about the weather. '.repeat(50) : random() < .12 ? pick(NOTES) : null,
    i === 2 || random() < .02 ? { hex: '89504e470d0a1a0a0000000d49484452' + Array.from({ length: whole(200, 900) }, () => whole(0, 255).toString(16).padStart(2, '0')).join('') } : null];
}

const ITEMS: [string, number][] = [
  ['Linen shirt', 49.9], ['Wool socks', 11.5], ['Canvas tote', 18], ['Rain jacket', 119], ['Knit beanie', 22.5], ['Cotton scarf', 27], ['Apron', 32.9], ['Beach towel', 29.5], ['Bath towel', 24.9], ['Throw blanket', 64],
  ['Cushion cover', 19.9], ['Table runner', 26], ['Napkins, set of 4', 21], ['Desk lamp', 74.5], ['Table clock', 38], ['Pen holder', 14.9], ['Notebook A5', 9.8], ['Notebook A4', 13.4], ['Letter tray', 23], ['Travel mug', 26.5],
  ['Coffee cup', 12.9], ['Teapot', 44], ['Dinner plate', 16.5], ['Soup bowl', 14.2], ['Water jug', 34.9], ['Lunch box', 21.9], ['Storage jar', 12.4], ['Plant pot', 17.8], ['Watering can', 31.5], ['Candle holder', 15.6], ['Picture frame', 20.4],
];
const COLORS = ['white', 'black', 'grey', 'sand', 'navy', 'sky blue', 'olive', 'sage', 'forest green', 'mustard', 'terracotta', 'rust', 'burgundy', 'blush', 'lilac', 'teal', 'ivory', 'charcoal', 'cream', 'brick red'];
const goods = ITEMS.flatMap(([name, price]) => COLORS.map((c): [number, string, number] => [random(), `${name}, ${c}`, price])).sort((a, b) => a[0] - b[0]);

export function sample(busy: boolean): Record<string, Table> {
  const products = goods.map(([, name, price], i): Row => [i + 1, name, (random() < .15 ? Math.round(price * 8) / 10 : price).toFixed(2), random() < .07 ? 0 : Math.round(random() ** 2 * 240) + 1]);
  const items: Row[] = [];
  const customers = 9140;
  const times = moments(48_200, 420);
  const orders = times.map((t, n): Row => {
    const id = n + 1;
    let cents = 0;
    const lines = often<number>([[1, 34], [2, 27], [3, 20], [4, 11], [5, 5], [6, 3]]);
    for (let line = 1; line <= lines; line++) {
      // Low numbers sell best, as in most shops.
      const product = products[Math.floor(random() ** 1.6 * products.length)];
      const many = often([[1, 70], [2, 20], [3, 6], [4, 4]]);
      items.push([id, line, product[0], many, product[2]]);
      cents += many * Math.round(Number(product[2]) * 100);
    }
    const age = (now - t) / DAY;
    const status = age < .5 ? often([['pending', 5], ['paid', 5]]) : age < 3 ? often([['paid', 6], ['shipped', 3], ['pending', 1]]) : often([['shipped', 90], ['refunded', 6], ['cancelled', 4]]);
    // Later customers cannot have ordered early.
    return [id, 1 + Math.floor(random() * customers * Math.min(1, .25 + .75 * (n / times.length))), (cents / 100).toFixed(2), status, stamp(t)];
  });
  const paths: [string, number][] = [['/', 20], ['/products?page=2', 9], ['/products/214', 12], ['/cart', 14], ['/checkout', 6], ['/search?q=lamp', 8], ['/account/orders', 5], ['/favicon.ico', 7], ['/robots.txt', 3]];
  const logs = moments(5200, 30, 1);
  const visits = moments(18_400, 14, 1);
  const audit = moments(1240, 400, 1);
  const said = [() => `Price list ${whole(100, 999)} exported`, () => `Stock count for product ${whole(1, 620)} corrected`, () => `Refund for order ${whole(1, 48_000)} approved`, () => 'Nightly backup finished', () => `Password reset for customer ${whole(1, customers)}`, () => 'Newsletter list synchronised'];
  const tables: Record<string, Table> = {
    audit_log: { columns: [['at', 'datetime'], ['message', 'varchar(200)']], keys: 0, rows: audit.map((t) => [stamp(t), pick(said)()]) },
    customers: { columns: [['id', 'bigint', 'auto_increment'], ['name', 'varchar(120)'], ['email', 'varchar(190)'], ['address', 'json'], ['notes', 'text'], ['avatar', 'blob']], keys: 1, rows: make(customers, customer) },
    old_logs: { columns: [['id', 'bigint', 'auto_increment'], ['line', 'text']], keys: 1, rows: logs.map((t, i) => [i + 1, `${stamp(t - 400 * DAY)} ${often([['GET', 9], ['POST', 1]])} ${often(paths)} ${often([[200, 90], [304, 6], [404, 3], [500, 1]])}`]) },
    order_items: { columns: [['order_id', 'bigint'], ['line_no', 'int'], ['product_id', 'bigint'], ['quantity', 'int'], ['unit_price', 'decimal(10,2)']], keys: 2, rows: items },
    orders: { columns: [['id', 'bigint', 'auto_increment'], ['customer_id', 'bigint'], ['total', 'decimal(10,2)'], ['status', "enum('pending','paid','shipped','refunded','cancelled')"], ['created_at', 'datetime']], keys: 1, rows: orders },
    products: { columns: [['id', 'bigint', 'auto_increment'], ['name', 'varchar(120)'], ['price', 'decimal(10,2)'], ['stock', 'int']], keys: 1, rows: products, busy },
    sessions: { columns: [['id', 'bigint', 'auto_increment'], ['customer_id', 'bigint'], ['seen_at', 'datetime']], keys: 1, rows: visits.map((t, i) => [i + 1, whole(1, customers), stamp(t)]), claims: busy ? 2_400_000 : undefined },
  };
  // A view has no rows of its own, so it always agrees with the orders.
  let of: Row[] | undefined;
  let days: Row[] = [];
  tables.v_sales = {
    columns: [['day', 'date'], ['orders', 'bigint'], ['revenue', 'decimal(32,2)']], keys: 0, view: true,
    get rows() {
      const live: Row[] = tables.orders?.rows ?? [];
      if (live === of) return days;
      const sums = new Map<string, [number, number]>();
      for (const r of live) {
        const day = String(r[4]).slice(0, 10);
        const s = sums.get(day) ?? [0, 0];
        sums.set(day, [s[0] + 1, s[1] + Math.round(Number(r[2]) * 100)]);
      }
      of = live;
      return (days = [...sums].sort(([a], [b]) => (a < b ? -1 : 1)).map(([day, [n, cents]]): Raw[] => [day, n, (cents / 100).toFixed(2)]));
    },
    set rows(_) { /* Nothing writes to a view. */ },
  };
  for (const t of Object.values(tables)) if (t.columns[0][2]) t.next = t.rows.length + 1;
  return tables;
}
