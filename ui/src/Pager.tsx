import { useState } from 'react';
import { ChevronDown, ChevronLeft, ChevronRight, ChevronsLeft, ChevronsRight, Hash, Sigma } from 'lucide-react';
import type { Place, RowsPage } from './api';
import { Dialog } from './Dialog';
import { noFill, useText } from './i18n';
import { MenuButton } from './Menu';

export const SIZES = [50, 100, 300, 500, 1000];
/** The server never sends more than this at once. */
const MOST = 1000;
const valid = (n: unknown) => (Number.isInteger(n) && (n as number) >= 1 && (n as number) <= MOST ? n as number : null);
function sizes(): Record<string, number> {
  try { return JSON.parse(localStorage.getItem('pageSizes') ?? '{}'); } catch { return {}; }
}
export const usualSize = () => valid(Number(localStorage.getItem('pageSize'))) ?? 300;
export const sizeFor = (db: string, table: string) => valid(sizes()[`${db}.${table}`]) ?? usualSize();
export const keepSize = (db: string, table: string, n: number) => localStorage.setItem('pageSizes', JSON.stringify({ ...sizes(), [`${db}.${table}`]: n }));

/** Pages reached from the end count down from -1 until the total is known. */
export interface Spot extends Place { n: number }
export const FIRST: Spot = { n: 1 };

interface Props { page: RowsPage; spot: Spot; size: number; total: number | null; exact: boolean; onGo: (s: Spot) => void; onSize: (n: number) => void; onCount: () => void }

export function Pager({ page, spot, size, total, exact, onGo, onSize, onCount }: Props) {
  const t = useText();
  const [asking, setAsking] = useState<'page' | 'size' | null>(null);
  const pages = total === null ? null : Math.max(1, Math.ceil(total / size));
  const n = spot.n < 0 && exact && pages !== null ? Math.max(1, pages + 1 + spot.n) : spot.n;
  const words = n > 0 ? t.num(n) : t.fromEnd(-n);
  // An estimate can be lower than the page already on screen, and then it says nothing.
  const of = n > 0 && pages !== null && pages >= n ? ` / ${exact ? '' : '~'}${t.num(pages)}` : '';

  // Counted from the end, places are only known once the total is.
  const rows = page.rows.length;
  const from = spot.n > 0 ? (spot.n - 1) * size + 1 : exact ? total! + (spot.n + 1) * size - rows + 1 : null;
  const range = rows && from !== null ? `${t.num(from)}-${t.num(from + rows - 1)}${total !== null && total >= from + rows - 1 ? ` / ${exact ? '' : '~'}${t.num(total)}` : ''}` : '';

  return (
    <div className="pager">
      <MenuButton
        label={`${t.pageSize}, ${t.num(size)}`} title={t.pageSize}
        items={[t.pageSize, ...SIZES.map((x) => ({ text: t.num(x), checked: x === size, run: () => onSize(x) })), { text: SIZES.includes(size) ? t.custom : `${t.custom}, ${t.num(size)}`, checked: !SIZES.includes(size), run: () => setAsking('size') }]}
      >{t.rows(size)}<ChevronDown size={16} /></MenuButton>
      {range && <span className="range">{range}</span>}
      {!page.pageable && rows >= size && <span className="range" title={t.notPageable(rows)}>{t.noPaging}</span>}
      {page.pageable && <>
      <button aria-label={t.prevPage} disabled={!page.hasPrev} onClick={() => onGo({ n: spot.n - 1, before: page.prev! })}><ChevronLeft size={16} /></button>
      <MenuButton
        label={t.page(words)}
        items={[
          { text: t.firstPage, icon: ChevronsLeft, disabled: !page.hasPrev, run: () => onGo(FIRST) },
          { text: t.lastPage, icon: ChevronsRight, disabled: !page.hasMore, run: () => onGo({ n: -1, last: true }) },
          { text: t.goToPage, icon: Hash, run: () => setAsking('page') },
          { text: t.countRows, icon: Sigma, disabled: exact, run: onCount },
        ]}
      >{words}<span className="of">{of}</span></MenuButton>
      <button aria-label={t.nextPage} disabled={!page.hasMore} onClick={() => onGo({ n: spot.n + 1, after: page.next! })}><ChevronRight size={16} /></button>
      </>}
      {asking && (
        <Dialog label={asking === 'page' ? t.goToPage : t.pageSize} className="small" onClose={() => setAsking(null)}>
          {(close) => (
            <form className="ask" onSubmit={(e) => {
              e.preventDefault();
              const to = Number(new FormData(e.currentTarget).get('number'));
              close(() => (asking === 'size' ? onSize(to) : onGo(to === 1 ? FIRST : { n: to, page: to })));
            }}>
              <h2>{asking === 'page' ? t.goToPage : t.pageSize}</h2>
              <input
                {...noFill} name="number" type="number" min={1} max={asking === 'size' ? MOST : exact ? pages! : undefined} required data-first defaultValue={asking === 'size' ? size : n > 0 ? n : 1}
                aria-label={asking === 'page' ? t.goToPage : t.pageSize} onFocus={(e) => e.target.select()}
              />
              <footer><button type="button" className="btn second" onClick={() => close()}>{t.cancel}</button><button className="btn prime">{asking === 'page' ? t.go : t.apply}</button></footer>
            </form>
          )}
        </Dialog>
      )}
    </div>
  );
}
