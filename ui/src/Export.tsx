import { useEffect, useRef, useState } from 'react';
import { Copy, Download } from 'lucide-react';
import { api, type ApiError, type Cell, type Format, type RowFilter, type Sort } from './api';
import { Button } from './Button';
import { Dialog } from './Dialog';
import { errorText, useText } from './i18n';

type Picker = (o: { suggestedName: string }) => Promise<{ createWritable: () => Promise<WritableStream> }>;
export interface Source { db: string; name: string; filter: RowFilter; sort: Sort[]; columns: string[] }

export const rowsAsText = async (s: Source, keys: Cell[][], format: Format, signal?: AbortSignal) =>
  (await api.export(s.db, s.name, { ...s.filter, sort: s.sort, columns: s.columns, format, keys, escapeFormulas: false }, signal)).text();

interface Props { source: Source; keys: Cell[][]; onClose: () => void }

export function Export({ source: s, keys, onClose }: Props) {
  const t = useText();
  const [format, setFormat] = useState<Format>('csv');
  const [picked, setPicked] = useState(keys.length > 1);
  const [safe, setSafe] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const abort = useRef<AbortController>(null);
  useEffect(() => () => abort.current?.abort(), []);

  async function save() {
    const { signal } = (abort.current = new AbortController());
    const name = `${s.name}.${format}`;
    const picker = (window as { showSaveFilePicker?: Picker }).showSaveFilePicker;
    let file;
    try {
      file = await picker?.({ suggestedName: name });
    } catch (e) {
      if ((e as Error).name === 'AbortError') return false;
      throw e;
    }
    const res = await api.export(s.db, s.name, { ...s.filter, sort: s.sort, columns: s.columns, format, escapeFormulas: safe && format === 'csv', ...(picked && { keys }) }, signal);
    if (file) return res.body!.pipeTo(await file.createWritable(), { signal });
    // shortcut: browsers without a file picker hold the whole file in memory, serve a plain download link if that hurts
    const url = URL.createObjectURL(await res.blob());
    Object.assign(document.createElement('a'), { href: url, download: name }).click();
    setTimeout(() => URL.revokeObjectURL(url), 60_000);
  }

  const choice = (on: boolean, text: string, run: () => void) => <button key={text} type="button" aria-pressed={on} onClick={run}>{text}</button>;
  return (
    <Dialog label={t.exportTable(s.name)} className="small" onClose={onClose}>
      {(close) => (
        <div className="ask">
          <h2>{t.exportTable(s.name)}</h2>
          {keys.length > 0 && <div className="choice">{choice(!picked, t.allMatching, () => setPicked(false))}{choice(picked, t.selectedRows(keys.length), () => setPicked(true))}</div>}
          <div className="choice">{(['csv', 'json', 'sql'] as const).map((f) => choice(f === format, f === 'sql' ? 'SQL INSERT' : f.toUpperCase(), () => setFormat(f)))}</div>
          {format === 'csv' && <label className="check"><input type="checkbox" checked={safe} onChange={(e) => setSafe(e.target.checked)} />{t.escapeFormulas}</label>}
          <p className="bad" role="alert">{error && errorText(t, error)}</p>
          <footer>
            {picked && <Button kind="second" icon={Copy} label={t.copy} busy={t.copying} done={t.copied} onError={setError} action={async () => navigator.clipboard.writeText(await rowsAsText(s, keys, format))} />}
            <Button kind="prime" icon={Download} label={t.export} busy={t.exporting} done={t.exported} onError={setError} onDone={() => close()} action={save} />
          </footer>
        </div>
      )}
    </Dialog>
  );
}
