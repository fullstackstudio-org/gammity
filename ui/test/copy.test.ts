// Copy rule 2.11 of the dashboard plan: no config paths in UI text. The test scans the string
// literals and the markup text of the UI source for something that reads like a path into the
// config (`epg.sources.id`, `users[].totp`) inside a sentence. The JSON editor and the schema and
// type code are exempt: they speak about the config on purpose. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { plain, wordsOfPath } from '../src/lib/plainhint.ts';

const src = join(fileURLToPath(new URL('.', import.meta.url)), '..', 'src');

/** Files that speak about the config itself. */
const EXEMPT = new Set([
  'lib/api-types.ts',
  'lib/config-types.ts',
  'lib/schema.ts',
  'lib/pathlabel.ts',
  'lib/components/JsonEditor.svelte',
  'lib/components/AdvancedJson.svelte',
  'pages/Config.svelte',
  'pages/DevComponents.svelte',
  'lib/cm.ts',
  // Owned by other packages of the redesign (DVR programmes 10.5, transcoders P5): their notices
  // still name a config key; remove these two lines when those packages reword them.
  'lib/components/DvrPanel.svelte',
  'lib/components/transcode/CapabilitiesPanel.svelte',
]);

// The pattern of the plan, applied to prose only.
const PATH = /\w+\.\w+\.\w+|\[\]\.|\b(?:ui|epg|settings|auth|http|rtmp|link|cluster|monitoring|logging|users|streams|adapters|softcam|api_tokens)\.[a-z_]+/;
// A dotted name that is not a config path: a host name, a file name, a version number.
const BENIGN = /(?:www|example|cdn|\d+|[a-z]+\d*)\.(?:com|org|nl|net|io|xml|json|gz|ts|js|svg|png|woff2?|css|html|md)\b|\b\d+\.\d+\.\d+/gi;

function files(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const full = join(dir, name);
    return statSync(full).isDirectory() ? files(full) : /\.(svelte|ts)$/.test(name) ? [full] : [];
  });
}

/** String literals and template text that contain a space (prose, not an identifier). */
function prose(code: string): string[] {
  const out: string[] = [];
  // Strip comments first, so documentation of the code does not count.
  const bare = code.replace(/\/\*[\s\S]*?\*\//g, '').replace(/<!--[\s\S]*?-->/g, '').replace(/^\s*\/\/.*$/gm, '');
  for (const m of bare.matchAll(/'((?:[^'\\\n]|\\.)*)'|"((?:[^"\\\n]|\\.)*)"|`((?:[^`\\]|\\.)*)`/g)) {
    const text = (m[1] ?? m[2] ?? m[3] ?? '').replace(/\$\{[^}]*\}/g, '');
    if (/\s/.test(text.trim())) out.push(text);
  }
  // Markup text between tags (not inside {expressions}).
  const markup = bare.replace(/<script[\s\S]*?<\/script>/g, '').replace(/<style[\s\S]*?<\/style>/g, '');
  for (const m of markup.matchAll(/>([^<>{}]*)</g)) if (/\s/.test(m[1].trim())) out.push(m[1]);
  return out;
}

test('no UI text contains a config path', () => {
  const hits: string[] = [];
  for (const file of files(src)) {
    const rel = relative(src, file);
    if (EXEMPT.has(rel)) continue;
    for (const text of prose(readFileSync(file, 'utf8'))) {
      // Code that slipped through the crude literal scan, and SVG path data, is not prose.
      if (/[{};\n]|=>|^[MmLlHhVvCcSsQqTtAaZz0-9 .,-]+$/.test(text.trim())) continue;
      const clean = text.replace(BENIGN, '');
      if (PATH.test(clean)) hits.push(`${rel}: ${text.trim().slice(0, 120)}`);
    }
  }
  assert.deepEqual(hits, [], `config paths in UI text:\n${hits.join('\n')}`);
});

test('config paths in a help text become words', () => {
  assert.equal(wordsOfPath('streams[].epg.source'), 'epg source');
  assert.equal(wordsOfPath('settings.failover'), 'failover');
  assert.equal(wordsOfPath('link.upstreams[]'), 'upstreams');
  assert.equal(plain('Per-stream overrides of settings.failover: every field is optional.'), 'Per-stream overrides of failover: every field is optional.');
  // Host names and file names are not paths.
  assert.equal(plain('Use smtp.example.com or hooks.slack.com/services/x.'), 'Use smtp.example.com or hooks.slack.com/services/x.');
});

test('no help text from the config schema shows a config path', () => {
  const schema = JSON.parse(readFileSync(join(src, '..', '..', 'schema', 'gammity.schema.json'), 'utf8'));
  const hits: string[] = [];
  // The same cut the form makes (hintOf in lib/schema.ts): the first sentence, without backticks.
  const hint = (d: string) => {
    const flat = d.replace(/`/g, '').replace(/\s*\n\s*/g, ' ').trim();
    const end = flat.search(/[.!?](\s|$)/);
    return plain(end >= 0 && end < 200 ? flat.slice(0, end + 1) : flat.slice(0, 200));
  };
  const walk = (node: unknown, at: string) => {
    if (Array.isArray(node)) return node.forEach((n, i) => walk(n, `${at}[${i}]`));
    if (!node || typeof node !== 'object') return;
    const n = node as Record<string, unknown>;
    if (typeof n.description === 'string') {
      const text = hint(n.description);
      if (PATH.test(text.replace(BENIGN, ''))) hits.push(`${at}: ${text}`);
    }
    for (const [k, v] of Object.entries(n)) walk(v, `${at}/${k}`);
  };
  walk(schema, '');
  assert.deepEqual(hits, [], `config paths in help texts:\n${hits.join('\n')}`);
});
