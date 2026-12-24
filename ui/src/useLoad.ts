import { useEffect, useState } from 'react';
import { toApiError, type ApiError } from './api';

/** Keeps the previous data while reloading, so nothing flickers. */
export function useLoad<T>(load: (signal: AbortSignal) => Promise<T>, deps: unknown[]) {
  const [state, setState] = useState<{ data?: T; error?: ApiError; loading: boolean }>({ loading: true });
  useEffect(() => {
    const abort = new AbortController();
    setState((s) => ({ ...s, loading: true }));
    load(abort.signal).then(
      (data) => { if (!abort.signal.aborted) setState({ data, loading: false }); },
      (e) => { if (!abort.signal.aborted) setState((s) => ({ data: s.data, error: toApiError(e), loading: false })); },
    );
    return () => abort.abort();
  }, deps);
  return state;
}

/** True only once a wait has lasted long enough to deserve an indicator. */
export function useLate(waiting: boolean, after = 150) {
  const [late, setLate] = useState(false);
  useEffect(() => {
    if (!waiting) return;
    const timer = setTimeout(() => setLate(true), after);
    return () => { clearTimeout(timer); setLate(false); };
  }, [waiting]);
  return waiting && late;
}

export function useStored(key: string, initial: string, store = localStorage) {
  const [value, set] = useState(() => store.getItem(key) ?? initial);
  useEffect(() => store.setItem(key, value), [key, value]);
  return [value, set] as const;
}
