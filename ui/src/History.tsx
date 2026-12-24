import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { Trash2, Undo2, X } from 'lucide-react';
import { api, toApiError, type ApiError, type Change, type OldRows, type Session } from './api';
import { Button } from './Button';
import { Grid, useHeights, type At } from './Grid';
import { dayText, errorText, fullTime, reasonText, timeText, useText, type Text } from './i18n';
import { EmptyState, Skeleton } from './Empty';
import { useBack } from './back';
import { useNarrow } from './narrow';
import { useLate } from './useLoad';
import { Conflict, UndoError, useUndo, Warnings, type OnUndone } from './useUndo';

const PAGE = 50;

function stateLine(t: Text, c: Change) {
  if (c.kind === 'undo' || c.kind === 'orphan') return null;
  if (c.state === 'undoable') return <span className="can">{c.expiresAt ? t.undoableUntil(timeText(t, c.expiresAt)) : t.undoableNow}</span>;
  if (c.state === 'partial') return <span className="part">{t.partlyUndone(c.conflicts ?? 0)}</span>;
  if (c.state === 'undone') return <span className="quiet">{t.undoneBy(c.undoneBy ?? '')}</span>;
  if (c.state === 'expired' || c.state === 'deleted') return <span className="quiet">{c.state === 'deleted' ? t.backupDeleted : t.backupExpired}</span>;
  if (c.state === 'pending') return <span className="quiet">{t.pendingShort}</span>;
  return <span className="quiet">{t.notUndoable}</span>;
}

interface Props { session: Session; active: boolean; start?: string; version: number; onUndone: OnUndone; onRefresh: () => void }

export function History({ session, active, start, version, onUndone, onRefresh }: Props) {
  const t = useText();
  const narrow = useNarrow();
  const [list, setList] = useState<Change[] | null>(null);
  const [end, setEnd] = useState(false);
  const [seen, setSeen] = useState('');
  const [error, setError] = useState<ApiError | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [picked, setPicked] = useState<string | null>(null);
  useEffect(() => { if (start) setPicked(start.split(' ')[0]); }, [start]);
  const abort = useRef<AbortController | null>(null);
  const box = useRef<HTMLDivElement>(null);
  const panel = useRef<HTMLElement>(null);
  const stamp = `${version}/${attempt}`;
  const slow = useLate(active && !list && !error);

  useEffect(() => {
    if (!active || seen === stamp) return;
    const mine = (abort.current = new AbortController());
    (async () => {
      // A refresh reads as far as the reader had scrolled, within reason.
      const want = Math.min(list?.length ?? 0, 500);
      let all = await api.changes(undefined, mine.signal);
      let last = all.length < PAGE;
      while (!last && all.length < want && !mine.signal.aborted) {
        const more = await api.changes(all.at(-1)!.id, mine.signal);
        all = all.concat(more);
        last = more.length < PAGE;
      }
      if (mine.signal.aborted) return;
      setList(all);
      setEnd(last);
      setSeen(stamp);
      setError(null);
    })().catch((e) => { if (!mine.signal.aborted) setError(toApiError(e)); })
      .finally(() => { if (abort.current === mine) abort.current = null; });
    return () => { mine.abort(); if (abort.current === mine) abort.current = null; };
  }, [active, stamp]);

  function more() {
    if (abort.current || end || error || !list?.length) return;
    const mine = (abort.current = new AbortController());
    api.changes(list.at(-1)!.id, mine.signal).then(
      (next) => { if (!mine.signal.aborted) { setList((old) => old && old.concat(next)); setEnd(next.length < PAGE); } },
      (e) => { if (!mine.signal.aborted) setError(toApiError(e)); },
    ).finally(() => { if (abort.current === mine) abort.current = null; });
  }

  const at = list?.findIndex((c) => c.id === picked) ?? -1;
  const change = at >= 0 ? list![at] : undefined;
  useBack(active && !!change, () => setPicked(null));

  function pick(i: number) {
    const c = list![Math.max(0, Math.min(list!.length - 1, i))];
    setPicked(c.id);
    if (i >= list!.length - 10) more();
    document.getElementById(`change-${c.id}`)?.scrollIntoView({ block: 'nearest' });
  }
  function onKey(e: KeyboardEvent) {
    if (!list?.length || e.metaKey || e.ctrlKey || e.altKey) return;
    const page = Math.max(1, Math.floor(box.current!.clientHeight / box.current!.querySelector<HTMLElement>('.event')!.offsetHeight) - 2);
    const to: Record<string, number> = { ArrowDown: at + 1, ArrowUp: at - 1, PageDown: at + page, PageUp: at - page, Home: 0, End: list.length - 1 };
    if (e.key in to) pick(to[e.key]);
    else if (e.key === 'Enter' && change) panel.current?.focus();
    else return;
    e.preventDefault();
  }

  const days: { day: string; items: Change[] }[] = [];
  for (const c of list ?? []) {
    const day = dayText(t, c.at);
    if (days.at(-1)?.day !== day) days.push({ day, items: [] });
    days.at(-1)!.items.push(c);
  }

  return (
    <div className="data">
      <div
        ref={box} className="history" role="listbox" aria-label={t.history} tabIndex={0}
        aria-activedescendant={change && `change-${change.id}`} onKeyDown={onKey}
        onFocus={(e) => { if (!narrow && e.target === e.currentTarget && at < 0 && list?.length) setPicked(list[0].id); }}
        onScroll={(e) => { const el = e.currentTarget; if (el.scrollTop + el.clientHeight > el.scrollHeight - 400) more(); }}
      >
        {!list && slow && <Skeleton />}
        {!session.undoReady && <p className="bad pad">{t.historyOff} {reasonText(t, session.undoReason)}</p>}
        {session.undoReady && list?.length === 0 && <EmptyState title={t.history} text={t.noHistory} />}
        {days.map(({ day, items }) => (
          <div key={day} role="group" aria-label={day}>
            <h2>{day}</h2>
            {items.map((c) => (
              <div
                key={c.id} id={`change-${c.id}`} role="option" aria-selected={c.id === picked}
                className={c.id === picked ? 'event now' : 'event'} onPointerDown={(e) => { if (e.button === 0 && !narrow) setPicked(c.id); }} onClick={() => setPicked(c.id)}
              >
                <time dateTime={c.at}>{timeText(t, c.at, true)}</time>
                <span className="what" title={c.sql}>{t.did(c.kind, c.table, c.rows, c.sql)}</span>
                <span className="actor">{c.actor}</span>
                {stateLine(t, c)}
              </div>
            ))}
          </div>
        ))}
        {error && <p className="bad pad" role="alert">{errorText(t, error)} <button className="plain" onClick={() => { setError(null); setAttempt((n) => n + 1); }}>{t.retry}</button></p>}
      </div>
      {(!narrow || change) && <aside
        ref={panel} className="details wide" tabIndex={-1} aria-label={t.details}
        onKeyDown={(e) => { if (e.key === 'Escape') box.current?.focus(); }}
      >
        {narrow && <button className="x" aria-label={t.close} onClick={() => setPicked(null)}><X size={18} /></button>}
        {change
          ? <Reader key={change.id} change={change} original={list!.find((c) => c.id === change.undoOf)} version={version}
              onUndone={onUndone} onRefresh={onRefresh} onShow={(id) => pick(list!.findIndex((c) => c.id === id))} />
          : !!list?.length && <p className="quiet">{t.pickChange}</p>}
      </aside>}
    </div>
  );
}

interface ReaderProps {
  change: Change; original?: Change; version: number;
  onUndone: OnUndone; onRefresh: () => void; onShow: (id: string) => void;
}

function Reader({ change, original, version, onUndone, onRefresh, onShow }: ReaderProps) {
  const t = useText();
  const { undo, held, release, error, conflict, triggers, others } = useUndo(change, version, onUndone, onRefresh);
  const c = held && !held.done ? held.change : change;
  const [asking, setAsking] = useState<'undo' | 'delete' | null>(null);
  const [deleteError, setDeleteError] = useState<ApiError | null>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  const live = c.state === 'undoable' || c.state === 'partial';
  const mine = c.mine;

  useEffect(() => { if (asking) cancel.current?.focus(); }, [asking]);
  useEffect(() => { if (!held) setAsking(null); }, [version]);

  return (
    <>
      <h2>{t.did(c.kind, c.table, c.rows, c.sql)}</h2>
      <dl>
        <dt>{t.time}</dt><dd>{fullTime(t, c.at)}</dd>
        <dt>{t.actor}</dt><dd>{c.actor}</dd>
        {c.db && <><dt>{t.database}</dt><dd>{c.db}</dd></>}
      </dl>

      <div className="fate">
        {c.kind === 'undo' && original && <button className="plain" onClick={() => onShow(original.id)}>{t.showOriginal}</button>}
        {c.kind === 'orphan' && <p>{t.orphan}</p>}
        {c.kind !== 'undo' && c.kind !== 'orphan' && (
          <>
            {conflict && !held?.done ? <Conflict result={conflict} />
              : c.state === 'undoable' ? <p className="can">{c.expiresAt ? t.until(fullTime(t, c.expiresAt)) : t.undoableNow}</p>
              : c.state === 'partial' ? <p className="part">{t.partial(c.table, c.restored ?? 0, c.conflicts ?? 0)}</p>
              : c.state === 'undone' ? <p>{t.undoneAt(c.undoneBy ?? '', c.undoneAt ? fullTime(t, c.undoneAt) : '')}</p>
              : c.state === 'expired' || c.state === 'deleted' ? <p>{c.state === 'deleted' ? t.deletedLong : t.expired}</p>
              : c.state === 'pending' ? <p>{t.pending}</p>
              : <p className="bad">{t.cannotUndo} {reasonText(t, c.reason)}</p>}
            {live && <Warnings of={c.warnings} />}
            {(error || deleteError) && <p className="bad" role="alert">{error ? <UndoError key={c.id} error={error} /> : errorText(t, deleteError!)}</p>}
          </>
        )}

        {(live || held) && asking === null && (!conflict || others > 0) && (
          <div className="actions">
            {mine || conflict || triggers
              ? <Button kind="undo" icon={Undo2} label={triggers ? t.undoAnyway : conflict ? t.undoOthers(others) : (held?.change ?? c).state === 'partial' ? t.tryRest : t.undo} busy={t.undoing} done={t.undoneNow} onDone={release} onError={() => {}} action={() => undo(!!conflict)} />
              : <button className="btn second" onClick={() => setAsking('undo')}>{t.undo}</button>}
          </div>
        )}
        {(live || held) && asking === 'undo' && (
          <div role="group" aria-label={t.undo}>
            <p>{t.notYours(c.actor)}</p>
            <div className="actions">
              <Button kind="undo" icon={Undo2} label={t.undoTheirs(c.actor)} busy={t.undoing} done={t.undoneNow} onError={() => {}} onDone={() => { setAsking(null); release(); }} action={() => undo(false)} />
              <button ref={cancel} className="btn second" onClick={() => setAsking(null)}>{t.cancel}</button>
            </div>
          </div>
        )}
      </div>

      {live && <OldValues key={`${held?.version ?? version} ${c.state}`} id={c.id} />}
      {c.sql && <><h3 className="quiet">SQL</h3><pre>{c.sql}</pre></>}

      {live && (
        <div className="fate last">
          {asking === 'delete' ? (
            <div role="group" aria-label={t.deleteBackup}>
              <p className="bad">{t.deleteBackupAsk}</p>
              <div className="actions">
                <Button kind="forever" icon={Trash2} label={t.permanently(t.deleteBackup)} busy={t.deleting} onError={(e) => { setDeleteError(e); if (e) setAsking(null); }} action={() => api.deleteBackup(c.id)} onDone={onRefresh} />
                <button ref={cancel} className="btn second" onClick={() => setAsking(null)}>{t.cancel}</button>
              </div>
            </div>
          ) : <button className="plain" onClick={() => { setDeleteError(null); setAsking('delete'); }}>{t.deleteBackup}</button>}
        </div>
      )}
    </>
  );
}

/** The rows of the backup, as they were before the change. */
function OldValues({ id }: { id: string }) {
  const t = useText();
  const { ROW, HEAD } = useHeights();
  const [data, setData] = useState<OldRows | null>(null);
  const [error, setError] = useState<ApiError | null>(null);
  const [cur, setCur] = useState<At | null>(null);
  const abort = useRef<AbortController | null>(null);
  function load(after?: string) {
    if (abort.current) return;
    const mine = (abort.current = new AbortController());
    setError(null);
    api.oldRows(id, after, mine.signal).then(
      (next) => { if (!mine.signal.aborted) setData((old) => (old && after ? { ...next, rows: old.rows.concat(next.rows) } : next)); },
      (e) => { if (!mine.signal.aborted) setError(toApiError(e)); },
    ).finally(() => { if (abort.current === mine) abort.current = null; });
  }
  useEffect(() => {
    // Holding an arrow key should not ask for every change it passes.
    const timer = setTimeout(() => load(), 150);
    return () => { clearTimeout(timer); abort.current?.abort(); abort.current = null; };
  }, []);
  return (
    <div className="sample">
      <h3>{t.oldValues}</h3>
      {error && <p className="bad" role="alert">{errorText(t, error)} <button className="plain" onClick={() => load(data?.next ?? undefined)}>{t.retry}</button></p>}
      {data?.rows.length === 0 && <p className="quiet">{t.noOldValues}</p>}
      {!!data?.rows.length && (
        <div style={{ height: HEAD + Math.min(8, data.rows.length) * ROW + 10 }}>
          <Grid label={t.oldValues} columns={data.columns} kinds={data.types} keys={data.primaryKey} rows={data.rows} cur={cur} onCur={setCur} onOpen={() => {}} onPeek={() => {}} />
        </div>
      )}
      {data?.next && !error && <button className="plain" onClick={() => load(data.next!)}>{t.more}</button>}
    </div>
  );
}
