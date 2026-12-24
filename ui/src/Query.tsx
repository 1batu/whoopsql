import { lazy, Suspense, useId, useMemo, useRef, useState } from 'react';
import { Play } from 'lucide-react';
import { api, ApiError, toApiError, type Plan, type RunResult, type Statement, type TableInfo } from './api';
import { Button } from './Button';
import { Confirm } from './Confirm';
import { Data } from './Data';
import { Split } from './Split';
import { errorText, runKey, useText } from './i18n';
import { useLate, useLoad, useStored } from './useLoad';

const Editor = lazy(() => import('./Editor'));

interface Line { statement: Statement; status: 'idle' | 'running' | 'done' | 'failed'; result?: RunResult; error?: ApiError }

interface Props {
  db: string;
  tables?: TableInfo[];
  initial: string;
  onText: (text: string) => void;
  onLock: (locked: boolean) => void;
  onChanged: () => void;
  details: boolean;
  onDetails: (open: boolean) => void; panelWidth: number; onPanelWidth: (width: number) => void;
}

export function Query({ db, tables, initial, onText, onLock, onChanged, details, onDetails, panelWidth, onPanelWidth }: Props) {
  const t = useText();
  const [text, setText] = useState(initial);
  const [locked, setLocked] = useState(false);
  const [editorHeight, setEditorHeight] = useStored('editor', '200');
  const [lines, setLines] = useState<Line[]>([]);
  const [pending, setPending] = useState<{ plan: Plan; at: number; again?: boolean } | null>(null);
  const [active, setActive] = useState<{ planId: string; statementId: string } | null>(null);
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  // The last result stays on screen until something replaces it.
  const [shown, setShown] = useState<{ at: number; run: number; result: RunResult } | null>(null);
  const runs = useRef(0);
  const [altered, setAltered] = useState(0);
  const runId = useId();

  // Completion is a convenience, so a failed lookup only means no column names.
  const found = useLoad((s) => api.schema(db, s), [db, altered, tables?.map((x) => x.name).join('\n')]);
  const schema = useMemo(() => Object.fromEntries(found.data?.tables.map((x) => [x.name, x.columns]) ?? tables?.map((x) => [x.name, []]) ?? []), [found.data, tables]);

  function lock(on: boolean) { setLocked(on); onLock(on); }

  const patch = (at: number, change: Partial<Line>) =>
    setLines((all) => all.map((l, i) => (i === at ? { ...l, ...change } : l)));

  async function advance(plan: Plan, at: number, answer?: { withUndo: boolean }) {
    lock(true);
    try {
      while (plan.statements.length) {
        const s = plan.statements[0];
        const writes = s.kind !== 'read';
        patch(at, { statement: s });
        if (writes && !answer) {
          setShown(null);
          setPending({ plan, at });
          return false;
        }
        patch(at, { status: 'running' });
        setActive({ planId: plan.planId, statementId: s.id });
        try {
          const result = await api.run({
            db, planId: plan.planId, statementId: s.id, withUndo: answer?.withUndo ?? false, accepted: writes,
          });
          patch(at, { status: 'done', result });
          if (s.kind === 'other') setAltered((n) => n + 1);
          setShown(result.rows ? { at, run: ++runs.current, result } : null);
        } catch (e) {
          if (toApiError(e).code === 'plan_used') {
            // The first attempt may have gone through, so nothing runs again without being asked for, not even a read.
            patch(at, { status: 'idle' });
            const again = await api.plan(db, plan.statements.map((x) => x.sql).join('\n;\n'));
            if (again.statements.length !== plan.statements.length) throw new ApiError(0, 'plan_not_found');
            setShown(null);
            setPending({ plan: again, at, again: true });
            return false;
          }
          patch(at, { status: 'failed', error: toApiError(e) });
          setShown((v) => (v && at > 0 ? v : null));
          setPending(null);
          return false;
        } finally {
          setActive(null);
          setStopping(false);
          if (writes) onChanged();
        }
        answer = undefined;
        at++;
        const rest = plan.statements.slice(1);
        if (writes && rest.length) {
          // The newline protects the separator from a trailing line comment.
          plan = await api.plan(db, rest.map((x) => x.sql).join('\n;\n'));
          if (plan.statements.length !== rest.length) throw new ApiError(0, 'plan_not_found');
        } else {
          plan = { ...plan, statements: rest };
        }
      }
    } catch (e) {
      setError(toApiError(e));
      setPending(null);
      return false;
    } finally {
      lock(false);
    }
  }

  /** False when nothing was finished, so the button does not claim it. */
  async function start() {
    if (locked || !text.trim()) return false;
    setPending(null);
    lock(true);
    try {
      const plan = await api.plan(db, text);
      setError(null);
      setLines(plan.statements.map((statement) => ({ statement, status: 'idle' })));
      return await advance(plan, 0);
    } catch (e) {
      setLines([]);
      setShown(null);
      setError(toApiError(e));
      lock(false);
      return false;
    }
  }

  async function stop() {
    if (!active || stopping) return;
    setStopping(true);
    try {
      await api.cancel(active.planId, active.statementId);
    } catch (e) {
      setStopping(false);
      setError(toApiError(e));
    }
  }

  const lost = (l: Line) => l.error?.code === 'network' && l.statement.kind !== 'read';
  function summary(l: Line, i: number) {
    if (l.status === 'running') return t.running;
    if (l.status === 'failed') return lost(l) ? t.failedUnknown : t.failed;
    if (l.status === 'idle') return pending?.at === i ? t.waiting : t.notRun;
    if (l.result!.rows) return t.took(l.result!.rows.length, l.result!.ms);
    if (l.statement.kind === 'other' || l.statement.kind === 'read') return t.done;
    return t.did(l.statement.kind, l.statement.table ?? '', l.result!.affected, l.statement.sql);
  }

  const unrecorded = lines.some((l) => l.result?.historyMissing);
  const failed = lines.find((l) => l.status === 'failed');
  const result = shown?.result;
  const running = useLate(!!active);
  const checking = useLate(locked && !active);
  const note = lines.length === 1 && lines[0].result?.rows ? summary(lines[0], 0) : '';
  return (
    <div className="query">
      <div className="editor-box" style={{ height: `${editorHeight}px` }}>
        <Suspense fallback={null}>
          <Editor
            initial={initial} schema={schema} readOnly={locked} label={t.editorLabel} hint={t.editorHint}
            onChange={(x) => {
              setText(x);
              onText(x);
              // The question belongs to the exact text that was checked.
              setPending(null);
            }} onRun={() => document.getElementById(runId)?.click()}
          />
        </Suspense>
      </div>
      <div className="runbar">
        <Split label={t.editorSize} value={Number(editorHeight) || 200} min={72} max={600} onChange={(v) => setEditorHeight(String(v))} vertical />
        <Button id={runId} kind={pending ? 'second' : 'prime'} icon={Play} label={t.run} busy={t.running} done={t.ran} onError={() => {}} action={start} disabled={!text.trim() || !!pending && locked} />
        {running && <button className="btn second" disabled={stopping} onClick={stop}>{stopping ? t.stopping : t.stop}</button>}
        <kbd>{runKey}</kbd>
        <span className="quiet status" role="status">
          {checking ? t.checking : note}{!running && !checking && result?.truncated && `. ${t.truncated}`}
        </span>
        <span className="quiet">{db}</span>
      </div>

      {error && <p className="bad pad" role="alert">{errorText(t, error)}</p>}
      {lines.length > 1 && (
        <ol className="lines" aria-label={t.results}>
          {lines.map((l, i) => (
            <li key={i}>
              <button disabled={!l.result?.rows} aria-pressed={shown?.at === i} onClick={() => setShown({ at: i, run: ++runs.current, result: l.result! })}>
                <code>{l.statement.sql}</code><span className={l.status === 'failed' ? 'bad' : 'quiet'}>{summary(l, i)}</span>
              </button>
            </li>
          ))}
        </ol>
      )}
      {unrecorded && <p className="bad pad" role="alert">{t.unrecorded}</p>}
      {failed && <p className="bad pad" role="alert">{lost(failed) ? t.outcomeUnknown : errorText(t, failed.error!)}</p>}
      {pending && (
        <Confirm
          key={pending.plan.planId + pending.at} statement={pending.plan.statements[0]} again={pending.again} showSql={lines.length > 1} running={locked}
          onRun={(withUndo) => advance(pending.plan, pending.at, { withUndo })} onCancel={() => setPending(null)} onDone={() => setPending((p) => (p === pending ? null : p))}
        />
      )}
      {!pending && result?.columns && result.rows && (result.rows.length
        ? <Data key={shown!.run} label={t.results} columns={result.columns} kinds={result.types} rows={result.rows} details={details} onDetails={onDetails} panelWidth={panelWidth} onPanelWidth={onPanelWidth} />
        : <p className="quiet pad">{t.noRows}</p>)}
    </div>
  );
}
