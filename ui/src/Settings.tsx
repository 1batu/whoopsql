import { useState } from 'react';
import { ChevronsUpDown } from 'lucide-react';
import { Dialog } from './Dialog';
import { MenuButton } from './Menu';
import { useNarrow } from './narrow';
import { SIZES, usualSize } from './Pager';
import { keyRows, reasonText, useText, type Lang } from './i18n';
import type { Session } from './api';

export interface Look { lang: Lang; setLang: (v: Lang) => void; theme: string; setTheme: (v: string) => void }

export function LookPicker({ look }: { look: Look }) {
  const t = useText();
  const pick = <T extends string>(label: string, now: string, all: [T, string][], set: (v: T) => void) => (
    <div className="choice" role="group" aria-label={label}>
      {all.map(([v, text]) => <button key={v} type="button" aria-pressed={v === now} onClick={() => set(v)}>{text}</button>)}
    </div>
  );
  return (
    <div className="look">
      {pick(t.theme, look.theme, [['auto', t.themeAuto], ['light', t.themeLight], ['dark', t.themeDark]], look.setTheme)}
      {pick<Lang>(t.language, t.locale, [['en', 'English'], ['tr', 'Türkçe']], look.setLang)}
    </div>
  );
}

interface Props { look: Look; session: Session; singleKeys: boolean; onSingleKeys: (on: boolean) => void; onClose: () => void }

export function Settings({ look, session, singleKeys, onSingleKeys, onClose }: Props) {
  const t = useText();
  const narrow = useNarrow();
  const [size, setSize] = useState(usualSize);
  return (
    <Dialog label={t.settings} className="small" onClose={onClose}>
      {(close) => (
        <div className="ask">
          <h2>{t.settings}</h2>
          <LookPicker look={look} />
          <div className="setting">
            <span>{t.usualSize}</span>
            <MenuButton className="pop" label={`${t.usualSize}, ${t.num(size)}`} items={SIZES.map((x) => ({ text: t.num(x), checked: x === size, run: () => { localStorage.setItem('pageSize', String(x)); setSize(x); } }))}><span>{t.num(size)}</span><ChevronsUpDown size={16} /></MenuButton>
          </div>
          {!narrow && <>
          <h3>{t.keys}</h3>
          <dl>{keyRows(t).map(([key, what]) => <div key={key}><dt>{key}</dt><dd>{what}</dd></div>)}</dl>
          <label className="check"><input type="checkbox" checked={singleKeys} onChange={(e) => onSingleKeys(e.target.checked)} />{t.singleKeys}</label>
          </>}
          <p className="quiet">{session.server} {session.version}</p>
          {!session.undoReady && <p className="bad">{t.undoOff} {reasonText(t, session.undoReason)}</p>}
          <footer><button className="btn prime" data-first onClick={() => close()}>{t.close}</button></footer>
        </div>
      )}
    </Dialog>
  );
}
