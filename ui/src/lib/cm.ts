// CodeMirror 6 set-up for the JSON config editor. This module is only ever loaded with a dynamic
// import (from JsonEditor.svelte), so the editor stays out of the main bundle.

import { defaultKeymap, history, historyKeymap } from '@codemirror/commands';
import { json, jsonParseLinter } from '@codemirror/lang-json';
import {
  HighlightStyle,
  bracketMatching,
  indentOnInput,
  syntaxHighlighting,
  syntaxTree,
} from '@codemirror/language';
import { forceLinting, lintGutter, linter, type Diagnostic } from '@codemirror/lint';
import { EditorState, type Extension } from '@codemirror/state';
import { EditorView, drawSelection, highlightActiveLine, keymap, lineNumbers } from '@codemirror/view';
import { tags } from '@lezer/highlight';
import { parsePath } from './schema';

export interface EditorIssue {
  path: string;
  message: string;
  severity?: 'error' | 'warning';
}

export interface EditorHandle {
  getText(): string;
  setText(text: string): void;
  setIssues(issues: EditorIssue[]): void;
  /** Moves the cursor to the setting at `path` and scrolls it into view. */
  reveal(path: string): void;
  focus(): void;
  destroy(): void;
}

/** The range of the setting at a config path: its key when it is an object member, else its value. */
export function locate(state: EditorState, path: string): { from: number; to: number } | null {
  const segments = parsePath(path);
  let node = syntaxTree(state).topNode.firstChild;
  let found: { from: number; to: number } | null = node ? { from: node.from, to: Math.min(node.to, node.from + 1) } : null;
  for (const seg of segments) {
    if (!node) break;
    let next = null;
    let mark: { from: number; to: number } | null = null;
    if (typeof seg === 'string' && node.name === 'Object') {
      for (let c = node.firstChild; c; c = c.nextSibling) {
        if (c.name !== 'Property') continue;
        const key = c.getChild('PropertyName');
        if (!key) continue;
        let name = '';
        try {
          name = JSON.parse(state.sliceDoc(key.from, key.to));
        } catch {
          continue;
        }
        if (name === seg) {
          next = c.lastChild;
          mark = { from: key.from, to: key.to };
          break;
        }
      }
    } else if (typeof seg === 'number' && node.name === 'Array') {
      let n = 0;
      for (let c = node.firstChild; c; c = c.nextSibling) {
        if (c.name === '[' || c.name === ']' || c.name === ',' || c.name === '⚠') continue;
        if (n === seg) {
          next = c;
          const line = state.doc.lineAt(c.from);
          mark = { from: c.from, to: Math.min(c.to, line.to) };
          break;
        }
        n += 1;
      }
    }
    if (!next || !mark) break;
    found = mark;
    node = next;
  }
  return found;
}

function diagnose(state: EditorState, issues: EditorIssue[]): Diagnostic[] {
  const out: Diagnostic[] = [];
  for (const issue of issues) {
    const range = locate(state, issue.path);
    if (!range) continue;
    out.push({
      from: range.from,
      to: Math.max(range.to, range.from + 1),
      severity: issue.severity ?? 'error',
      message: issue.path ? `${issue.path}: ${issue.message}` : issue.message,
    });
  }
  return out;
}

const highlight = HighlightStyle.define([
  { tag: tags.propertyName, color: 'var(--accent)' },
  { tag: tags.string, color: 'var(--ink)' },
  { tag: [tags.number, tags.bool, tags.null], color: 'var(--caution)' },
  { tag: [tags.brace, tags.squareBracket, tags.separator], color: 'var(--muted)' },
]);

const theme = EditorView.theme({
  '&': {
    fontSize: '12.5px',
    color: 'var(--ink)',
    backgroundColor: 'var(--surface)',
    height: '100%',
  },
  '.cm-scroller': { fontFamily: 'var(--font-mono)', lineHeight: '1.55', overflow: 'auto' },
  '.cm-content': { caretColor: 'var(--ink)', padding: '8px 0' },
  '.cm-gutters': {
    backgroundColor: 'var(--surface-2)',
    color: 'var(--muted)',
    border: 'none',
    borderRight: '1px solid var(--line)',
  },
  '.cm-activeLine': { backgroundColor: 'color-mix(in srgb, var(--accent) 6%, transparent)' },
  '.cm-activeLineGutter': { backgroundColor: 'color-mix(in srgb, var(--accent) 10%, transparent)' },
  '&.cm-focused': { outline: '2px solid var(--accent)', outlineOffset: '-2px' },
  '.cm-selectionBackground, &.cm-focused .cm-selectionBackground': {
    backgroundColor: 'color-mix(in srgb, var(--accent) 24%, transparent)',
  },
  '.cm-tooltip': {
    border: '1px solid var(--line)',
    backgroundColor: 'var(--surface)',
    color: 'var(--ink)',
    boxShadow: 'var(--shadow-pop)',
  },
  '.cm-diagnostic-error': { borderLeft: '3px solid var(--alarm)' },
  '.cm-diagnostic-warning': { borderLeft: '3px solid var(--caution)' },
});

export function createEditor(opts: {
  parent: HTMLElement;
  doc: string;
  readOnly: boolean;
  label: string;
  onChange: (text: string) => void;
}): EditorHandle {
  let issues: EditorIssue[] = [];
  const parseLint = jsonParseLinter();

  const extensions: Extension[] = [
    lineNumbers(),
    history(),
    drawSelection(),
    indentOnInput(),
    bracketMatching(),
    highlightActiveLine(),
    json(),
    syntaxHighlighting(highlight),
    lintGutter(),
    linter((view) => [...parseLint(view), ...diagnose(view.state, issues)], { delay: 250 }),
    keymap.of([...defaultKeymap, ...historyKeymap]),
    theme,
    EditorView.contentAttributes.of({ 'aria-label': opts.label, 'aria-multiline': 'true' }),
    EditorState.readOnly.of(opts.readOnly),
    EditorView.editable.of(!opts.readOnly),
    EditorView.updateListener.of((u) => {
      if (u.docChanged) opts.onChange(u.state.doc.toString());
    }),
  ];

  const view = new EditorView({ parent: opts.parent, state: EditorState.create({ doc: opts.doc, extensions }) });

  return {
    getText: () => view.state.doc.toString(),
    setText(text) {
      if (text === view.state.doc.toString()) return;
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } });
    },
    setIssues(next) {
      issues = next;
      forceLinting(view);
    },
    reveal(path) {
      const range = locate(view.state, path);
      if (!range) return;
      view.dispatch({ selection: { anchor: range.from, head: range.to }, effects: EditorView.scrollIntoView(range.from, { y: 'center' }) });
      view.focus();
    },
    focus: () => view.focus(),
    destroy: () => view.destroy(),
  };
}
