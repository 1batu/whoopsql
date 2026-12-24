import { useState, type KeyboardEvent } from 'react';
import { ArrowUpRight, Undo2 } from 'lucide-react';
import { api, type Change } from './api';
import { Button } from './Button';
import { errorText, timeText, useText } from './i18n';
import { useLoad } from './useLoad';
import { UndoError, useUndo, type OnUndone } from './useUndo';

const MOST = 16;
const size = (c: Change) => Math.min(34, Math.round(13 + 2.6 * Math.sqrt(c.rows)));

interface Props { db: string; table: string; version: number; onUndone: OnUndone; onRefresh: () => void; onAll: (id?: string) => void }

/** The latest changes of one table, side by side. They stand at equal steps, so a busy minute stays readable. */
export function Timeline({ db, table, version, onUndone, onRefresh, onAll }: Props) {
  const t = useText();
  const [picked, setPicked] = useState<string | null>(null);
  const { data, error: loadError } = useLoad(async (s) => {
    let found: Change[] = [];
    let before: string | undefined;
    for (let page = 0; page < 4 && found.length < MOST; page++) {
      const all = await api.changes(before, s);
      found = found.concat(all.filter((c) => c.db === db && c.table === table && c.kind !== 'undo' && c.kind !== 'orphan'));
      before = all.at(-1)?.id;
      if (all.length < 50) break;
    }
    return found.slice(0, MOST).reverse();
  }, [db, table, version]);

  const live = (c: Change) => c.state === 'undoable' || c.state === 'partial';
  const at = data?.findIndex((c) => c.id === picked) ?? -1;
  const cur = data && (data[at] ?? data.findLast(live) ?? data.at(-1));
  const { undo, held, release, error, conflict, triggers, others } = useUndo(cur, version, onUndone, onRefresh);

  const shown = held && !held.done ? held.change : cur;

  function onKey(e: KeyboardEvent) {
    const by = e.key === 'ArrowLeft' ? -1 : e.key === 'ArrowRight' ? 1 : 0;
    const next = by && data![data!.indexOf(cur!) + by];
    if (!next) return;
    e.preventDefault();
    setPicked(next.id);
    document.getElementById(`mark-${next.id}`)?.focus();
  }
  const place = (i: number) => (100 * (i + 1)) / (data!.length + 1);
  const x = cur ? place(data!.indexOf(cur)) : 0;

  return (
    <section className="band" aria-label={t.pastOf(table)}>
      <button className="plain all" onClick={() => onAll()}>{t.wholeHistory}</button>
      {loadError && <p className="bad">{errorText(t, loadError)}</p>}
      {data?.length === 0 && <p className="quiet">{t.noPast}</p>}
      {cur && (
        <>
          <div className="axis" role="group" onKeyDown={onKey}>
            {data!.map((c, i) => (
              <button
                key={c.id} id={`mark-${c.id}`} tabIndex={c === cur ? 0 : -1} aria-pressed={c === cur}
                aria-label={`${timeText(t, c.at)}, ${c.actor}, ${t.did(c.kind, c.table, c.rows, c.sql)}`}
                className={'mark' + (c === cur ? ' on' : '') + (c.kind === 'delete' ? ' del' : '') + (live(c) ? '' : ' past')}
                style={{ left: `${place(i)}%` }} onPointerEnter={() => setPicked(c.id)} onFocus={() => setPicked(c.id)} onClick={() => setPicked(c.id)}
              ><i style={live(c) ? { width: size(c), height: size(c) } : undefined} /><time>{timeText(t, c.at)}</time></button>
            ))}
            <b className="end">{t.now}</b>
          </div>
          <div className="tip" style={{ left: `clamp(12px, calc(${x}% - ${x / 100} * var(--tip)), calc(100% - var(--tip) - 12px))` }}>
            <div role="status">
              <b>{t.did(cur.kind, cur.table, cur.rows, cur.sql)}</b>
              <small>{error ? <UndoError key={cur.id} error={error} /> : conflict && !held?.done ? t.conflict(conflict.conflicts) : shown!.state === 'undone' ? t.undoneBy(shown!.undoneBy ?? '') : shown!.state === 'partial' ? t.partlyUndone(shown!.conflicts ?? 0) : live(shown!) ? `${timeText(t, cur.at)}, ${cur.actor}` : t.notUndoable}</small>
            </div>
            {(live(cur) || held) && (!cur.mine
              // Undoing another person's work is asked about on the history screen.
              ? <button className="btn second" onClick={() => onAll(cur.id)}>{t.show}<ArrowUpRight size={16} /></button>
              : (!conflict || others > 0) && <Button key={cur.id} kind="undo" icon={Undo2} label={triggers ? t.undoAnyway : conflict ? t.undoOthers(others) : (held?.change ?? cur).state === 'partial' ? t.tryRest : t.undo} busy={t.undoing} done={t.undoneNow} onDone={release} onError={() => {}} action={() => { setPicked(cur.id); return undo(!!conflict); }} />)}
          </div>
        </>
      )}
    </section>
  );
}
