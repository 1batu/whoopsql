import { useEffect, useRef, useState, type PointerEvent, type ReactNode } from 'react';
import { Undo2 } from 'lucide-react';
import { api, type Session } from './api';
import { Button, STAY } from './Button';
import { errorText, useText } from './i18n';
import { useLoad } from './useLoad';
import { Conflict, UndoError, useUndo, type OnUndone } from './useUndo';

interface Props { session: Session; version: number; onUndone: OnUndone }

export function UndoBar({ session, version, onUndone }: Props) {
  const t = useText();
  const [attempt, setAttempt] = useState(0);
  const [closing, setClosing] = useState(false);
  const [left, setLeft] = useState(0);
  const spot = useRef<{ x: number; y: number } | null>(null);
  // The finished undo that the pointer has come to, if any.
  const over = useRef(0);
  const { data, error: loadError, loading } = useLoad((s) => (session.undoReady ? api.changes(undefined, s) : Promise.resolve([])), [version, attempt]);

  // Only a change made here can be undone from the bar. Other people's changes are never one click away.
  const latest = data?.find((c) => c.mine && c.kind !== 'undo' && c.kind !== 'orphan');
  const { undo, held, release, error, conflict, triggers, others } = useUndo(latest, version, onUndone, () => setAttempt((n) => n + 1));
  const change = held?.change ?? latest;
  const done = held?.done ?? 0;

  useEffect(() => {
    if (!done) return;
    let gone: ReturnType<typeof setTimeout>;
    const timer = setTimeout(() => {
      if (over.current === done) return;
      setClosing(true);
      gone = setTimeout(release, 220);
    }, Math.max(0, done + STAY - performance.now()));
    return () => { clearTimeout(timer); clearTimeout(gone); setClosing(false); };
  }, [done, left]);
  // The pointer that pressed the button is still on it, so only moving afterwards counts. A hand that trembles does not.
  function move(e: PointerEvent) {
    const from = spot.current;
    if (!done) spot.current = { x: e.clientX, y: e.clientY };
    else if (!from || Math.hypot(e.clientX - from.x, e.clientY - from.y) > 4) over.current = done;
  }
  function leave() {
    over.current = 0;
    if (!closing) setLeft((n) => n + 1);
  }

  if (loadError && !held) {
    return (
      <div className="undobar"><p className="bad">{t.changesFailed} {errorText(t, loadError)}</p>
        <button className="btn second" onClick={() => setAttempt((n) => n + 1)}>{t.retry}</button></div>
    );
  }
  if (!change || (change.state !== 'undoable' && change.state !== 'partial')) return null;

  // While a newer record is loading, this button would undo the wrong change.
  const press = async () => (loading ? false : undo(!!conflict));
  const did = t.did(change.kind, change.table, change.rows, change.sql);
  const undone = <b>{t.undone(change.kind, change.table, change.rows)}</b>;
  let words: ReactNode = <><b>{did}</b><small>{change.expiresAt ? t.untilDays(change.expiresAt) : t.undoableNow}</small></>;
  if (conflict) words = <Conflict result={conflict} />;
  else if (change.state === 'partial') words = <p className="part">{t.partial(change.table, change.restored ?? 0, change.conflicts ?? 0)}</p>;
  return (
    <div
      className={closing ? 'undobar bye' : 'undobar'} role="group" aria-label={t.lastChange}
      onPointerDown={move} onPointerMove={move} onPointerLeave={leave}
    >
      <div role="status" className="said">
        <div className={done ? 'unseen' : ''}>{words}{error && <p className="bad"><UndoError key={change.id + error.message} error={error} /></p>}</div>
        {/* Laid out from the start, so the bar does not change its width at the end. */}
        <div className="unseen" aria-hidden="true">{undone}</div>
        {done > 0 && undone}
      </div>
      {(!conflict || others > 0) && (
        <Button
          key={change.id} id="undo" kind="undo" icon={Undo2} busy={t.undoing} done={t.undoneNow} onError={() => {}} action={press}
          label={triggers ? t.undoAnyway : conflict ? t.undoOthers(others) : change.state === 'partial' ? t.tryRest : t.undo}
        />
      )}
    </div>
  );
}
