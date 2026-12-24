import { useRef, type PointerEvent } from 'react';

interface Props {
  label: string; value: number; min: number; max: number; onChange: (value: number) => void; vertical?: boolean;
  /** The pane is on the right, so moving left makes it larger. */
  flip?: boolean;
  /** Dragging far past the smallest size closes the pane. It keeps the size it had for next time. */
  onShut?: () => void;
}

/** A drag line between two panes. It also moves with the arrow keys. */
export function Split({ label, value, min, max, onChange, vertical, flip, onShut }: Props) {
  const before = useRef(value);
  const set = (v: number) => onChange(Math.min(max, Math.max(min, Math.round(v))));
  function drag(e: PointerEvent<HTMLElement>) {
    if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
    const box = e.currentTarget.getBoundingClientRect();
    const moved = vertical ? e.clientY - box.top - box.height / 2 : e.clientX - box.left - box.width / 2;
    const next = value + (flip ? -moved : moved);
    if (onShut && next < min / 2) {
      e.currentTarget.releasePointerCapture(e.pointerId);
      onChange(before.current);
      onShut();
    } else set(next);
  }
  return (
    <div
      className={(vertical ? 'split across' : 'split') + (flip ? ' left' : '')} role="separator" aria-orientation={vertical ? 'horizontal' : 'vertical'}
      aria-label={label} aria-valuenow={value} aria-valuemin={min} aria-valuemax={max} tabIndex={0}
      onPointerDown={(e) => { e.preventDefault(); before.current = value; e.currentTarget.setPointerCapture(e.pointerId); }} onPointerMove={drag}
      onKeyDown={(e) => {
        const step = { ArrowLeft: -16, ArrowUp: -16, ArrowRight: 16, ArrowDown: 16 }[e.key];
        if (step) { e.preventDefault(); set(value + (flip ? -step : step)); }
      }}
    />
  );
}
