import { useEffect, useRef, useState } from 'react';
import { api, toApiError, type ApiError, type Change, type UndoResult } from './api';
import { pause, wave } from './Button';
import { cellText } from './Grid';
import { useText } from './i18n';

/** `lit` is when the button turns green, in the time of performance.now(). What came back glows from then on. */
export type OnUndone = (db: string, table: string, lit: number) => void;
/** The engine answers in a blink, and a ring that short is not seen at all. */
const SPIN = 450;
interface Flow { change: Change; version: number; conflict: UndoResult | null; triggers: boolean; done: number }

/** One undo flow, shared by the strip and the history. */
export function useUndo(change: Change | undefined, version: number, onUndone: OnUndone, onStale: () => void) {
  const [error, setError] = useState<ApiError | null>(null);
  const [conflict, setConflict] = useState<UndoResult | null>(null);
  const [flow, setFlow] = useState<Flow | null>(null);
  const current = useRef(change?.id);
  current.current = change?.id;

  // Kept until the change is another one, so a conflict that follows does not bring the same question back.
  const accepted = useRef(false);
  useEffect(() => {
    setError(null);
    setConflict(null);
    accepted.current = false;
    setFlow((f) => (f && change && f.change.id !== change.id ? null : f));
  }, [change?.id, version]);
  // The lists are read again at once, so what was pressed is kept here until its last step has been seen.
  const held = flow && (!change || flow.change.id === change.id) ? flow : null;

  const triggers = error?.code === 'triggers_added';

  /** True when all of it came back. A partial or refused undo explains itself instead. */
  async function undo(skipConflicts: boolean) {
    if (!change) return;
    // Pressing again after being told about the triggers is the answer to it.
    accepted.current ||= triggers;
    const mine: Flow = { change, version, conflict, triggers, done: 0 };
    const lit = performance.now() + SPIN;
    const spun = () => pause(Math.max(0, lit - performance.now()));
    const end = (to: Flow | null) => setFlow((f) => (f === mine ? to : f));
    setFlow(mine);
    setError(null);
    try {
      const r = await api.undo(change.id, skipConflicts, accepted.current);
      if (r.applied) {
        const whole = r.conflicts === 0;
        onUndone(change.db, change.table, Math.max(lit, performance.now()));
        await spun();
        wave(whole);
        end(whole ? { ...mine, done: performance.now() } : null);
        return whole;
      }
      await spun();
      end(null);
      // The reader may have moved to another change while waiting.
      if (current.current === change.id) setConflict(r);
    } catch (e) {
      const err = toApiError(e);
      await spun();
      end(null);
      if (current.current === change.id) setError(err);
      if (err.code === 'already_undone' || err.code === 'not_undoable') onStale();
    }
  }

  const release = () => setFlow((f) => (f?.done ? null : f));
  const of = held?.change ?? change;
  const clash = held ? held.conflict : conflict;
  const total = of?.state === 'partial' ? of.conflicts ?? 0 : of?.rows ?? 0;
  return { undo, held, release, error, conflict: clash, triggers: held ? held.triggers : triggers, others: clash ? total - clash.conflicts : 0 };
}

/** Says what happened in plain words. What the server itself wrote waits behind a button. */
export function UndoError({ error: e }: { error: ApiError }) {
  const t = useText();
  const [open, setOpen] = useState(false);
  const n = e.mysqlCode ?? 0;
  const known = e.code !== 'sql' && (t.errors[e.code] ?? t.reasons[e.code]);
  const plain = known || (e.code !== 'sql' ? t.undoBroken : [1205, 1213].includes(n) ? t.undoLocked : [1044, 1142, 1143, 1227].includes(n) ? t.undoDenied : t.undoRefused);
  const raw = known && e.code !== 'db_error' && e.code !== 'triggers_added' ? '' : e.code === 'sql' ? t.sqlError(e.message, e.mysqlCode, e.line) : `${e.code}: ${e.message}`;
  return (
    <>
      {plain} {raw && <button className="plain" aria-expanded={open} onClick={() => setOpen(!open)}>{t.details}</button>}
      {open && <span className="raw">{raw}</span>}
    </>
  );
}

export function Warnings({ of }: { of?: string[] }) {
  const t = useText();
  return of?.map((w) => <p key={w} className={w === 'other_databases_hidden' ? 'quiet' : 'part'}>{t.warnings[w] ?? t.unknownReason(w)}</p>);
}

export function Conflict({ result }: { result: UndoResult }) {
  const t = useText();
  const [open, setOpen] = useState(false);
  const { conflicts, conflictKeys } = result;
  return (
    <>
      <p className="part">{t.conflict(conflicts)} <button className="plain" aria-expanded={open} onClick={() => setOpen(!open)}>{open ? t.hideConflicts : t.showConflicts}</button></p>
      {open && (
        <p className="keys">
          {t.conflictKeys}: {conflictKeys.map((k) => k.map(cellText).join('/')).join(', ')}
          {conflictKeys.length < conflicts && ` (${t.firstKeys(conflictKeys.length, conflicts)})`}
        </p>
      )}
    </>
  );
}
