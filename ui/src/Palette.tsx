import { useEffect, useState, type KeyboardEvent } from 'react';
import { Search, type LucideIcon } from 'lucide-react';
import { Dialog } from './Dialog';
import { noFill, useText } from './i18n';

export interface Command { group: string; text: string; icon: LucideIcon; note?: string; run: () => void }

export function Palette({ commands, onClose }: { commands: Command[]; onClose: () => void }) {
  const t = useText();
  const [text, setText] = useState('');
  const [at, setAt] = useState(0);
  const low = (s: string) => s.toLocaleLowerCase(t.locale);
  const found = commands.filter((c) => low(c.text).includes(low(text.trim()))).slice(0, 200);
  useEffect(() => { document.getElementById(`hit-${at}`)?.scrollIntoView({ block: 'nearest' }); }, [at]);

  return (
    <Dialog label={t.find} className="palette" onClose={onClose}>
      {(close) => {
        const go = (c?: Command) => { if (c) close(c.run); };
        const onKey = (e: KeyboardEvent) => {
          if (e.key === 'Enter') go(found[at]);
          else if (!found.length) return;
          else if (e.key === 'ArrowDown') setAt((at + 1) % found.length);
          else if (e.key === 'ArrowUp') setAt((at - 1 + found.length) % found.length);
          else return;
          e.preventDefault();
        };
        return (
          <>
            <label>
              <Search size={18} />
              <input
                autoFocus value={text} placeholder={t.findHint} aria-label={t.find} role="combobox" aria-expanded="true" aria-controls="hits"
                aria-activedescendant={found.length ? `hit-${at}` : undefined} spellCheck={false} {...noFill}
                onChange={(e) => { setText(e.target.value); setAt(0); }} onKeyDown={onKey}
              />
            </label>
            <div id="hits" role="listbox" aria-label={t.find}>
              {!found.length && <p>{t.nothingFound(text)}</p>}
              {found.map((c, i) => (
                <div key={`${c.group}/${c.text}`}>
                  {c.group !== found[i - 1]?.group && <p>{c.group}</p>}
                  <div id={`hit-${i}`} role="option" aria-selected={i === at} className="hit" onPointerMove={() => { if (i !== at) setAt(i); }} onClick={() => go(c)}>
                    <c.icon size={16} /><span>{c.text}</span><small>{c.note}</small>
                  </div>
                </div>
              ))}
            </div>
          </>
        );
      }}
    </Dialog>
  );
}
