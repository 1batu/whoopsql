import { useSyncExternalStore } from 'react';

// The same width as the phone part of style.css.
const phone = matchMedia('(max-width: 700px)');
export const isNarrow = () => phone.matches;
const watch = (done: () => void) => { phone.addEventListener('change', done); return () => phone.removeEventListener('change', done); };
export const useNarrow = () => useSyncExternalStore(watch, isNarrow);
