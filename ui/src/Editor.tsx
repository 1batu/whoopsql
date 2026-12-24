import { useEffect, useRef } from 'react';
import { autocompletion, completionKeymap } from '@codemirror/autocomplete';
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands';
import { MySQL, sql } from '@codemirror/lang-sql';
import { HighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { Compartment, EditorState } from '@codemirror/state';
import { drawSelection, EditorView, keymap, lineNumbers, placeholder } from '@codemirror/view';
import { tags } from '@lezer/highlight';

// Blue and red are reserved for undo, so values get two muted earth tones.
const highlight = HighlightStyle.define([
  { tag: tags.keyword, fontWeight: '600' },
  { tag: tags.string, color: 'var(--text-value)' },
  { tag: [tags.number, tags.bool, tags.null], color: 'var(--number-value)' },
  { tag: tags.comment, color: 'var(--quiet)', fontStyle: 'italic' },
]);

const theme = EditorView.theme({
  '&': { height: '100%', color: 'var(--ink)', backgroundColor: 'transparent' },
  '&.cm-focused': { outline: 'none' },
  '.cm-scroller': { fontFamily: 'var(--mono)', fontSize: '13px', lineHeight: '20px' },
  '.cm-content': { padding: '8px 0', caretColor: 'var(--ink)' },
  '.cm-gutters': { backgroundColor: 'transparent', color: 'var(--quiet)', border: 'none', paddingLeft: '4px' },
  '.cm-cursor': { borderLeftColor: 'var(--ink)' },
  '.cm-placeholder': { color: 'var(--quiet)' },
  '&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground': { background: 'var(--select)' },
  '.cm-tooltip': { backgroundColor: 'var(--card)', color: 'var(--ink)', border: 'none', borderRadius: '9px', overflow: 'hidden', boxShadow: '0 0 0 1px var(--ring), 0 10px 30px #0003' },
  '.cm-tooltip.cm-tooltip-autocomplete > ul': { fontFamily: 'var(--mono)', fontSize: '13px' },
  '.cm-tooltip.cm-tooltip-autocomplete > ul > li[aria-selected]': { backgroundColor: 'var(--ink)', color: 'var(--ground)' },
});

interface Props {
  /** Only the starting text. Typing never flows back in, so fast typing cannot be overwritten. */
  initial: string;
  schema: Record<string, string[]>;
  /** One line, holding a condition on this table. Enter runs it. */
  line?: boolean;
  table?: string;
  readOnly: boolean;
  label: string;
  hint: string;
  onChange: (text: string) => void;
  onRun: () => void;
}

export default function Editor(props: Props) {
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const latest = useRef(props);
  latest.current = props;
  const parts = useRef({ language: new Compartment(), lock: new Compartment(), words: new Compartment() }).current;

  const language = () => sql({ dialect: MySQL, schema: props.schema, defaultTable: props.table, upperCaseKeywords: true });
  const lock = () => EditorState.readOnly.of(props.readOnly);
  const words = () => [placeholder(props.hint), EditorView.contentAttributes.of({ 'aria-label': props.label, 'data-1p-ignore': 'true', 'data-lpignore': 'true', 'data-bwignore': 'true' })];

  useEffect(() => {
    const nonce = document.querySelector<HTMLMetaElement>('meta[property=csp-nonce]')?.nonce;
    const v = new EditorView({
      parent: host.current!,
      state: EditorState.create({
        doc: props.initial,
        extensions: [
          nonce ? EditorView.cspNonce.of(nonce) : [],
          keymap.of([{ key: 'Mod-Enter', run: () => { latest.current.onRun(); return true; } }]),
          keymap.of([...completionKeymap, ...historyKeymap,
            // Escape is left to whatever holds the line, which closes with it.
            props.line ? { key: 'Enter', run: () => { latest.current.onRun(); return true; } }
              : { key: 'Escape', run: (x) => { x.contentDOM.blur(); return true; } }, ...defaultKeymap]),
          history(), drawSelection(), props.line ? EditorView.clipboardInputFilter.of((text) => text.replace(/\s*\n\s*/g, ' ')) : [lineNumbers(), EditorView.lineWrapping],
          autocompletion({ icons: false }), syntaxHighlighting(highlight), theme,
          parts.language.of(language()), parts.lock.of(lock()), parts.words.of(words()),
          EditorView.updateListener.of((u) => { if (u.docChanged) latest.current.onChange(u.state.doc.toString()); }),
        ],
      }),
    });
    view.current = v;
    if (!props.line || !props.initial) v.focus();
    return () => v.destroy();
  }, []);

  useEffect(() => { view.current!.dispatch({ effects: parts.language.reconfigure(language()) }); }, [props.schema]);
  useEffect(() => { view.current!.dispatch({ effects: parts.lock.reconfigure(lock()) }); }, [props.readOnly]);
  useEffect(() => { view.current!.dispatch({ effects: parts.words.reconfigure(words()) }); }, [props.label, props.hint]);
  return <div ref={host} className="editor" />;
}
