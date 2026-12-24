import { useEffect, useRef, type KeyboardEvent } from 'react';
import { X, type LucideIcon } from 'lucide-react';
import { useText } from './i18n';
import { useNarrow } from './narrow';

interface TabInfo { id: number; text: string; icon: LucideIcon; loose: boolean; locked: boolean; waiting: boolean }
interface Props { tabs: TabInfo[]; active: number; onShow: (id: number) => void; onClose: (id: number) => void; onKeep: (id: number) => void }

export function Tabs({ tabs, active, onShow, onClose, onKeep }: Props) {
  const t = useText();
  const narrow = useNarrow();
  const strip = useRef<HTMLDivElement>(null);
  const at = tabs.findIndex((x) => x.id === active);
  useEffect(() => { strip.current?.querySelector('[aria-selected=true]')?.scrollIntoView({ block: 'nearest', inline: 'nearest' }); }, [active]);

  function onKey(e: KeyboardEvent, i: number) {
    const to = e.key === 'ArrowRight' ? tabs[i + 1] : e.key === 'ArrowLeft' ? tabs[i - 1] : undefined;
    if (e.key === 'Delete' || e.key === 'Backspace') onClose(tabs[i].id);
    else if (to) { onShow(to.id); document.getElementById(`tab-${to.id}`)?.focus(); }
    else return;
    e.preventDefault();
  }

  return (
    <div className={tabs.length < 2 ? 'tabs one' : 'tabs'}>
      <div ref={strip} role="tablist" aria-label={t.openTabs} style={{ minWidth: tabs.length * (narrow ? 160 : 112) }}>
        {at >= 0 && <i className="thumb" style={{ width: `${100 / tabs.length}%`, transform: `translateX(${at * 100}%)` }} />}
        {tabs.map((x, i) => (
          <div key={x.id} role="presentation" className={x.waiting ? 'tab waiting' : 'tab'} onAuxClick={(e) => { if (e.button === 1) onClose(x.id); }} onDoubleClick={() => onKeep(x.id)}>
            <button
              id={`tab-${x.id}`} role="tab" aria-selected={x.id === active} tabIndex={x.id === active ? 0 : -1} title={x.waiting ? `${x.text}, ${t.notSaved}` : x.text}
              className={x.loose ? 'loose' : ''} onClick={() => onShow(x.id)} onKeyDown={(e) => onKey(e, i)}
            ><x.icon size={16} /><span>{x.text}</span></button>
            <button className="x" tabIndex={-1} disabled={x.locked} aria-label={t.closeTab(x.text)} onClick={() => onClose(x.id)}><X size={16} /></button>
          </div>
        ))}
      </div>
    </div>
  );
}
