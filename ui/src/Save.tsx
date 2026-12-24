import { useState } from 'react';
import { Save as Disk } from 'lucide-react';
import { api, deleteNotes, type ApiError, type EditConflict, type EditPlan, type EditResult } from './api';
import { Button } from './Button';
import { Dialog } from './Dialog';
import { countEdits, revert, toBatch, toCell, writeOver, type Edits } from './edits';
import { cellText } from './Grid';
import { errorText, reasonText, useText } from './i18n';
import { Warnings } from './useUndo';

const SHOWN = 100;

interface Props {
  db: string; name: string; edits: Edits; plan: EditPlan;
  onEdits: (e: Edits) => void; onSaved: (r: EditResult) => void; onAgain: (e: Edits) => void; onClose: () => void;
}

/** Shows the SQL first, writes it in one transaction, and explains when someone else was faster. */
export function Save({ db, name, edits, plan, onEdits, onSaved, onAgain, onClose }: Props) {
  const t = useText();
  // The table behind is already up to date while the button still says so.
  const [batch] = useState(() => toBatch(edits).batch);
  const [n] = useState(() => countEdits(edits));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const [conflicts, setConflicts] = useState<EditConflict[] | null>(null);

  async function save() {
    setBusy(true);
    try {
      const r = await api.applyEdit(db, name, batch, plan.undoable);
      if (r.applied) { onSaved(r); return; }
      setConflicts(r.conflicts ?? []);
      return false;
    } finally { setBusy(false); }
  }

  const text = (v: Parameters<typeof cellText>[0]) => { const s = cellText(v); return s.length > 80 ? s.slice(0, 80) + '…' : s; };
  if (conflicts) {
    return (
      <Dialog key="conflict" label={t.saveConflict(conflicts.length)} className="wide" onClose={onClose}>
        {(close) => (
          <div className="ask">
            <h2>{t.saveConflict(conflicts.length)}</h2>
            <p>{t.saveConflictText}</p>
            <div className="diffs" tabIndex={0}>
              {conflicts.slice(0, SHOWN).map((c) => (
                <section key={c.op + c.index}>
                  <h3>{c.key.map(cellText).join(', ')}{c.missing && <span className="part"> {t.rowGone}</span>}</h3>
                  {c.diffs.length > 0 && (
                    <table>
                      <thead><tr>{[t.colName, t.wasRead, t.isNow, t.yours].map((h) => <th key={h} scope="col">{h}</th>)}</tr></thead>
                      <tbody>
                        {c.diffs.map((d) => {
                          const mine = c.op === 'update' ? batch.updates[c.index].set[d.column] : undefined;
                          return <tr key={d.column}><th scope="row">{d.column}</th><td>{text(toCellMaybe(d.expected))}</td><td className="part">{text(d.actual)}</td><td>{c.op === 'delete' ? t.deleteRow : mine === undefined ? t.unchanged : text(toCell(mine))}</td></tr>;
                        })}
                      </tbody>
                    </table>
                  )}
                </section>
              ))}
              {conflicts.length > SHOWN && <p className="quiet">{t.firstKeys(SHOWN, conflicts.length)}</p>}
            </div>
            <footer>
              <button className="btn second" onClick={() => close(() => { const { ids } = toBatch(edits); onEdits(revert(edits, conflicts.map((c) => ids[c.op][c.index]))); })}>{t.dropMine}</button>
              <button className="btn second" onClick={() => close(() => onAgain(writeOver(edits, conflicts)))}>{t.keepMine}</button>
              <button className="btn prime" data-first onClick={() => close()}>{t.close}</button>
            </footer>
          </div>
        )}
      </Dialog>
    );
  }
  return (
    <Dialog label={t.willSave(n)} className="wide" still={busy} onClose={onClose}>
      {(close) => (
        <div className="ask">
          <h2>{t.willSave(n)}</h2>
          {plan.undoable ? <><p className="quiet">{t.savesTogether}</p><Warnings of={plan.warnings} /></> : <p className="bad"><strong>{t.cannotUndo}</strong> {reasonText(t, plan.reason)}</p>}
          {batch.deletes.length > 0 && <Warnings of={deleteNotes()} />}
          <pre tabIndex={0}>{plan.sql.slice(0, SHOWN).join('\n')}{plan.sql.length > SHOWN && `\n${t.firstKeys(SHOWN, plan.sql.length)}`}</pre>
          <p className="bad" role="alert">{error && (error.code === 'network' ? t.outcomeUnknown : errorText(t, error))}</p>
          <footer>
            <button className="btn second" data-first={plan.undoable ? undefined : true} disabled={busy} onClick={() => close()}>{t.cancel}</button>
            <Button data-first={plan.undoable || undefined} kind={plan.undoable ? 'prime' : 'forever'} icon={Disk} label={plan.undoable ? t.save : t.permanently(t.save)} busy={t.saving} done={t.savedWord} action={save} onError={setError} onDone={() => close()} />
          </footer>
        </div>
      )}
    </Dialog>
  );
}
const toCellMaybe = (v: EditConflict['diffs'][0]['expected']) => (v !== null && typeof v === 'object' && 'hex' in v ? toCell(v) : v);

export function Discard({ n, label, onDiscard, onClose }: { n: number; label?: string; onDiscard: () => void; onClose: () => void }) {
  const t = useText();
  return (
    <Dialog label={t.discardAsk(n)} className="small" onClose={onClose}>
      {(close) => (
        <div className="ask">
          <h2>{t.discardAsk(n)}</h2>
          <p className="quiet">{t.discardText}</p>
          <footer>
            <button className="btn second" data-first onClick={() => close()}>{t.cancel}</button>
            <button className="btn forever" onClick={() => close(onDiscard)}>{label ?? t.discard}</button>
          </footer>
        </div>
      )}
    </Dialog>
  );
}
