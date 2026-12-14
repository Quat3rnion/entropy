import {EditorState} from '@codemirror/state';
import {EditorView, keymap, lineNumbers, highlightActiveLine} from '@codemirror/view';
import {defaultKeymap, history, historyKeymap} from '@codemirror/commands';
import {HighlightStyle, StreamLanguage, bracketMatching, indentOnInput, syntaxHighlighting} from '@codemirror/language';
import {tags} from '@lezer/highlight';
import {javascript} from '@codemirror/lang-javascript';
import {rust} from '@codemirror/lang-rust';
import {markdown} from '@codemirror/lang-markdown';
import {python} from '@codemirror/legacy-modes/mode/python';
import {go} from '@codemirror/legacy-modes/mode/go';
import {css} from '@codemirror/legacy-modes/mode/css';
import {html, xml} from '@codemirror/legacy-modes/mode/xml';
import {c, cpp, java, csharp} from '@codemirror/legacy-modes/mode/clike';
import {yaml} from '@codemirror/legacy-modes/mode/yaml';
import {toml} from '@codemirror/legacy-modes/mode/toml';
import {shell} from '@codemirror/legacy-modes/mode/shell';

const modes = new Map(Object.entries({py: python, go, css, html, xml, c, h: c, cpp, hpp: cpp, java, cs: csharp,
  yaml, yml: yaml, toml, sh: shell, bash: shell, zsh: shell}));
function language(path) {
  const ext = path.split('.').pop().toLowerCase();
  if (ext === 'rs') return rust();
  if (ext === 'md' || ext === 'markdown') return markdown();
  if (/^([cm]?[jt]sx?|jsonc?)$/.test(ext)) return javascript({typescript: ext.includes('ts'), jsx: ext.endsWith('x')});
  return modes.has(ext) ? StreamLanguage.define(modes.get(ext)) : [];
}

const syntax = HighlightStyle.define([
  {tag: [tags.keyword, tags.modifier, tags.heading], color: 'var(--accent)', fontWeight: '600'},
  {tag: [tags.string, tags.regexp, tags.link], color: 'var(--ok)'},
  {tag: [tags.number, tags.bool, tags.null, tags.atom], color: 'var(--warn)'},
  {tag: [tags.propertyName, tags.typeName, tags.tagName, tags.function(tags.variableName)], color: 'var(--info)'},
  {tag: tags.comment, color: 'var(--text-2)', fontStyle: 'italic'}
]);

export function editorState(path, doc, change, save) {
  const separator = doc.match(/\r\n?|\n/)?.[0] ?? '\n';
  // CodeMirror normalizes mixed line endings. Never silently rewrite the rest of the file.
  if (/[\r\n]/.test(doc.replaceAll(separator, ''))) throw new Error('Files with mixed line endings are read-only.');
  return EditorState.create({doc, extensions: [
    EditorState.lineSeparator.of(separator),
    EditorView.contentAttributes.of({'aria-label': `Edit ${path}`, spellcheck: 'false'}),
    lineNumbers(), highlightActiveLine(), history(), bracketMatching(), indentOnInput(), language(path), syntaxHighlighting(syntax),
    keymap.of([{key: 'Mod-s', run: () => { save(); return true; }}, ...defaultKeymap, ...historyKeymap]),
    EditorView.updateListener.of(update => { if (update.docChanged) change(update.state.sliceDoc()); })
  ]});
}

export function createEditor(parent, path, doc, change, save) {
  return new EditorView({parent, state: editorState(path, doc, change, save)});
}
