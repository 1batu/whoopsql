import { Layers } from 'lucide-react';
import type { ReactNode } from 'react';

export function EmptyState({ title, text, children }: { title: string; text?: string; children?: ReactNode }) {
  return (
    <div className="empty">
      <div><Layers size={72} className="art" aria-hidden="true" /><h3>{title}</h3>{text && <p>{text}</p>}{children}</div>
    </div>
  );
}

/** Stands where the rows will be, so nothing moves when they arrive. */
export function Skeleton() {
  return (
    <div className="bones" aria-hidden="true">
      {Array.from({ length: 24 }, (_, r) => (
        <div key={r}>{[60, 150, 110, 90, 130].map((w, c) => <i key={c} style={{ width: w * (0.65 + ((r * 7 + c * 5) % 8) / 20) }} />)}</div>
      ))}
    </div>
  );
}
