import { useEffect, useRef, useState } from 'react';
import { ChevronsUpDown, LogIn, Plug, X } from 'lucide-react';
import wordmark from './assets/whoopsql.svg?raw';
import { api, TLS, type ApiError, type Auth, type Session, type Tls } from './api';
import { errorText, noFill, useText } from './i18n';
import { Button } from './Button';
import { MenuButton } from './Menu';
import { LookPicker, type Look } from './Settings';

interface Saved { host: string; port: string; user: string; database: string; tls?: Tls }
// 1045 is a refused login, 1049 an unknown database. A server that does not answer is a driver error.
const fieldOf = (e: ApiError) => (e.code.startsWith('tls_') ? 'tls' : e.mysqlCode === 1045 ? 'password' : e.mysqlCode === 1049 ? 'database' : e.code === 'db_error' ? 'host' : undefined);
const same = (a: Saved, b: Saved) => a.host === b.host && a.port === b.port && a.user === b.user && a.database === b.database;

function readSaved(): Saved[] {
  try { return JSON.parse(localStorage.getItem('connections') ?? '[]'); } catch { return []; }
}

const isLocal = (host: string) => /^(localhost|127(\.\d+){3}|\[?::1\]?)$/i.test(host.trim());

/** The panel's own password. It has nothing to do with the database's. */
export function SignIn({ look, onDone }: { look: Look; onDone: () => void }) {
  const t = useText();
  const [error, setError] = useState<ApiError | null>(null);
  const box = useRef<HTMLInputElement>(null);
  return (
    <main className="connect">
      <div className="window">
        <form onSubmit={(e) => e.preventDefault()}>
          <h1 dangerouslySetInnerHTML={{ __html: wordmark }} />
          <label>{t.password}<input ref={box} type="password" required autoFocus autoComplete="current-password" aria-invalid={error ? true : undefined} aria-describedby="sign-in-note" /></label>
          <Button
            kind="prime" type="submit" icon={LogIn} label={t.signIn} busy={t.signingIn} done={t.signedIn} onDone={onDone}
            onError={(e) => { setError(e); if (e) box.current!.select(); }}
            action={async () => { if (!box.current!.reportValidity()) return false; await api.login(box.current!.value); }}
          />
          <p id="sign-in-note" className={error ? 'bad' : 'quiet'} role={error ? 'alert' : undefined}>{error ? errorText(t, error) : t.signInNote}</p>
        </form>
      </div>
      <LookPicker look={look} />
    </main>
  );
}

export function Connect({ look, defaults, onConnect }: { look: Look; defaults: Auth['defaults']; onConnect: (s: Session, database: string) => void }) {
  const t = useText();
  const [all, setSaved] = useState(readSaved);
  const { locked } = defaults;
  const host = defaults.host || '127.0.0.1';
  const port = String(defaults.port ?? 3306);
  const saved = locked ? all.filter((c) => c.host === host && c.port === port) : all;
  const [error, setError] = useState<ApiError | null>(null);
  const field = error ? fieldOf(error) : undefined;
  const usual = defaults.tls ?? 'preferred';
  const floor = defaults.tlsFixed ? TLS.indexOf(usual) : 0;
  const [tls, setTls] = useState<Tls>(usual);
  const [where, setWhere] = useState(host);
  // On this computer there is nobody to listen in, so it is only asked about when it is what went wrong.
  const [tlsFailed, setTlsFailed] = useState(false);
  const askTls = !isLocal(where) || tlsFailed;
  const ready = useRef(() => {});
  const form = useRef<HTMLFormElement>(null);
  const input = (name: string) => form.current!.elements.namedItem(name) as HTMLInputElement;

  function keep(list: Saved[]) {
    localStorage.setItem('connections', JSON.stringify(list));
    setSaved(list);
  }

  function move(to: string) { setWhere(to); setTlsFailed(false); }
  function fill(c: Saved) {
    for (const name of ['host', 'port', 'user', 'database'] as const) input(name).value = c[name];
    move(c.host);
    setTls(TLS[Math.max(floor, TLS.indexOf(c.tls ?? usual))]);
    input('password').value = '';
    input('password').focus();
    setError(null);
  }

  async function connect() {
    if (!form.current!.reportValidity()) return false;
    const { password, ...typed } = Object.fromEntries(new FormData(form.current!)) as unknown as Saved & { password: string };
    const c = askTls ? { ...typed, tls } : typed;
    const session = await api.connect({ ...c, password, port: Number(c.port), database: c.database || undefined });
    keep([c, ...all.filter((x) => !same(x, c))].slice(0, 20));
    ready.current = () => onConnect(session, c.database);
  }
  function fail(e: ApiError | null) {
    setError(e);
    if (e?.code.startsWith('tls_')) setTlsFailed(true);
  }
  useEffect(() => { if (error) input(fieldOf(error) ?? 'host').focus(); }, [error]);

  const aria = (name: string) => (field === name ? { 'aria-invalid': true, 'aria-describedby': 'connect-error' } : {});
  return (
    <main className="connect">
      <div className="window">
        <form ref={form} onSubmit={(e) => e.preventDefault()}>
          <h1 dangerouslySetInnerHTML={{ __html: wordmark }} />
          <div className="pair">
            <label>{t.host}<input {...noFill} name="host" defaultValue={host} readOnly={locked} onChange={(e) => move(e.target.value)} required autoFocus={!locked} spellCheck={false} {...aria('host')} /></label>
            <label>{t.port}<input {...noFill} name="port" inputMode="numeric" pattern="[0-9]{1,5}" defaultValue={port} readOnly={locked} required /></label>
          </div>
          {locked && <p className="quiet">{t.hostLocked}</p>}
          <label>{t.user}<input name="user" defaultValue={defaults.user ?? ''} autoFocus={locked} required autoComplete="username" spellCheck={false} autoCapitalize="off" /></label>
          <label>{t.password}<input name="password" type="password" autoComplete="current-password" {...aria('password')} /></label>
          <div className={askTls ? 'pair even' : 'pair one'}>
            <label>{t.database}<input {...noFill} name="database" placeholder={t.optional} spellCheck={false} autoCapitalize="off" {...aria('database')} /></label>
            {askTls && (
              <div className="label">{t.encryption}
                <MenuButton
                  name="tls" className="pop" label={`${t.encryption}, ${t.tls[tls]}`} {...aria('tls')}
                  items={[...TLS.map((x, i) => ({ text: t.tls[x], checked: x === tls, disabled: i < floor, run: () => setTls(x) })), ...(floor ? [t.tlsFixed] : [])]}
                ><span>{t.tlsShort[tls]}</span><ChevronsUpDown size={16} /></MenuButton>
              </div>
            )}
          </div>
          <Button kind="prime" type="submit" icon={Plug} label={t.connect} busy={t.connecting} done={t.connected} onDone={() => ready.current()} onError={fail} action={connect} />
          {error ? <p className="bad" id="connect-error" role="alert">{field === 'password' ? t.badLogin : field === 'host' ? t.noServer : error.code === 'tls_unavailable' && floor > 1 ? t.tlsUnavailableFixed : error.code === 'tls_failed' && floor > 0 ? t.tlsFailed : errorText(t, error)}</p> : <p className="quiet">{t.passwordNote}</p>}
        </form>
        {saved.length > 0 && (
          <nav aria-label={t.saved}>
            <h2>{t.saved}</h2>
            <ul>
              {saved.map((c) => (
                <li key={JSON.stringify(c)}>
                  <button className="saved" onClick={() => fill(c)}>
                    <span>{c.database || c.host}</span>
                    <small>{c.user}@{c.host}{c.port !== '3306' && `:${c.port}`}</small>
                  </button>
                  <button className="x" aria-label={`${t.forget}, ${c.user}@${c.host} ${c.database}`} onClick={() => keep(all.filter((x) => !same(x, c)))}><X size={16} /></button>
                </li>
              ))}
            </ul>
          </nav>
        )}
      </div>
      <LookPicker look={look} />
    </main>
  );
}
