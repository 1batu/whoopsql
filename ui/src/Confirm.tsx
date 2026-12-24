import { useEffect, useRef, useState } from 'react';
import { Play } from 'lucide-react';
import { deleteNotes, type Statement } from './api';
import { Button } from './Button';
import { Grid, useHeights, type At } from './Grid';
import { reasonText, useText } from './i18n';
import { Warnings } from './useUndo';

interface Props { statement: Statement; again?: boolean; showSql: boolean; running: boolean; onRun: (withUndo: boolean) => Promise<unknown>; onCancel: () => void; onDone: () => void }

export function Confirm({ statement: s, again, showSql, running, onRun, onCancel, onDone }: Props) {
  const t = useText();
  const { ROW, HEAD } = useHeights();
  const [keep, setKeep] = useState(true);
  const sample = t.sample(s.sample?.rows.length ?? 0, s.sample?.rows.length === s.rows);
  const [at, setAt] = useState<At | null>(null);
  const panel = useRef<HTMLElement>(null);
  const read = s.kind === 'read';
  const safe = s.undoable && keep;
  const table = s.table ?? '';
  const action = t.act(s.kind, table, s.rows, s.rowsExact);
  const reason = s.undoable ? t.reasons.turned_off : reasonText(t, s.reason);

  useEffect(() => {
    panel.current!.querySelector<HTMLElement>((s.undoable || read) && !again && !s.noWhere && !s.large ? '.go' : '.cancel')!.focus();
    panel.current!.scrollIntoView({ block: 'nearest' });
  }, []);

  return (
    <section
      ref={panel} className="confirm" role="alertdialog" aria-labelledby="ask" aria-describedby="ask-more"
      onKeyDown={(e) => { if (e.key === 'Escape' && !running) { e.stopPropagation(); onCancel(); } }}
    >
      <h2 id="ask">{t.ask(s.kind, table, s.rows, s.rowsExact)}</h2>
      {(showSql || s.kind === 'other' || read) && <pre>{s.sql}</pre>}
      <div id="ask-more">
        {again && <p className="part">{t.planUsed}</p>}
        {s.noWhere && (s.kind === 'delete' || s.kind === 'update') && <p>{t.noWhere(table)}</p>}
        {s.rows === 0 && s.rowsExact && (s.kind === 'delete' || s.kind === 'update') && <p>{t.noneMatch}</p>}
        {s.large && s.undoable && <p>{t.large}</p>}
        {read ? null : safe ? <><p className="can">{t.canUndo}</p><Warnings of={s.warnings} /></> : <p className="bad"><strong>{t.cannotUndo}</strong> {reason}</p>}
        {s.kind === 'delete' && <Warnings of={deleteNotes()} />}
      </div>
      {s.large && s.undoable && (
        <label className="check"><input type="checkbox" checked={keep} disabled={running} onChange={(e) => setKeep(e.target.checked)} />{t.keepBackup}</label>
      )}
      <div className="actions">
        <Button key={String(safe)} className="go" kind={safe || read ? 'prime' : 'forever'} icon={Play} label={safe || read ? action : t.permanently(action)} busy={t.running} done={t.done} onError={() => {}} onDone={onDone} action={() => onRun(safe)} />
        <button className="btn second cancel" disabled={running} onClick={onCancel}>{t.cancel}</button>
      </div>
      {!!s.sample?.rows.length && (
        <div className="sample">
          <p className="quiet">{sample}</p>
          <div style={{ height: HEAD + s.sample.rows.length * ROW + 10 }}>
            <Grid label={sample} columns={s.sample.columns} kinds={s.sample.types} rows={s.sample.rows} cur={at} onCur={setAt} onOpen={() => {}} onPeek={() => {}} />
          </div>
        </div>
      )}
    </section>
  );
}
