// Generates docs/brand/gammity-{wordmark,lockup}[-dark].svg as outlined paths (no <text>), so they render
// anywhere, including GitHub. Run: `cd ui && npm run brand:wordmark`.
import { createRequire } from 'node:module';
import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const require = createRequire(new URL('../../ui/package.json', import.meta.url));
const opentype = require('opentype.js');

const root = fileURLToPath(new URL('../../', import.meta.url));
const fontFile = require.resolve('@fontsource/barlow-condensed/files/barlow-condensed-latin-600-normal.woff');
const buf = readFileSync(fontFile);
const font = opentype.parse(buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength));

const INK = '#1A2321';
const INK_DARK = '#E3E9E7';
const TALLY = '#3DDC84';

const SIZE = 100; // font size in SVG units; everything is scaled from here
const TEXT = 'gammity';
const DOT_SCALE = 1.08; // the tally light is a touch larger than the original i-dot so it reads as a light

const scale = SIZE / font.unitsPerEm;
const glyphFor = (ch) => font.charToGlyph(ch);

function subpaths(commands) {
  const out = [];
  let cur = [];
  // A new subpath starts at every moveto (closepath is not always emitted).
  for (const c of commands) {
    if (c.type === 'M' && cur.length) {
      out.push(cur);
      cur = [];
    }
    cur.push(c);
  }
  if (cur.length) out.push(cur);
  return out;
}

function bbox(cmds) {
  let x1 = Infinity;
  let y1 = Infinity;
  let x2 = -Infinity;
  let y2 = -Infinity;
  for (const c of cmds) {
    for (const [x, y] of [
      [c.x, c.y],
      [c.x1, c.y1],
      [c.x2, c.y2],
    ]) {
      if (x === undefined) continue;
      x1 = Math.min(x1, x);
      x2 = Math.max(x2, x);
      y1 = Math.min(y1, y);
      y2 = Math.max(y2, y);
    }
  }
  return { x1, y1, x2, y2 };
}

const letterCmds = [];
let dot = null;
let x = 0;
const chars = [...TEXT];
chars.forEach((ch, i) => {
  const g = glyphFor(ch);
  let cmds = g.getPath(x, 0, SIZE).commands; // baseline at y = 0, y grows downward
  if (ch === 'i') {
    // Drop the dot subpath (the topmost one) and remember its geometry for the tally light.
    const sorted = subpaths(cmds).sort((a, b) => bbox(a).y1 - bbox(b).y1);
    const d = bbox(sorted[0]);
    dot = {
      cx: (d.x1 + d.x2) / 2,
      cy: (d.y1 + d.y2) / 2,
      r: ((d.x2 - d.x1) / 2) * DOT_SCALE,
    };
    cmds = sorted.slice(1).flat();
  }
  letterCmds.push(...cmds);
  const next = chars[i + 1];
  const kern = next ? font.getKerningValue(g, glyphFor(next)) : 0;
  x += (g.advanceWidth + kern) * scale;
});

const fmt = (n) => Number(n.toFixed(2));
const path = new opentype.Path();
path.commands = letterCmds;
const all = bbox(letterCmds);
const bounds = { x1: all.x1, x2: all.x2, y1: Math.min(all.y1, dot.cy - dot.r), y2: all.y2 };
const d = path.toPathData(2);
const xHeight = (font.tables.os2.sxHeight || 0) * scale;

const letters = (ink) =>
  `<path fill="${ink}" d="${d}"/><circle cx="${fmt(dot.cx)}" cy="${fmt(dot.cy)}" r="${fmt(dot.r)}" fill="${TALLY}"/>`;

function wordmarkSvg(ink, pad = 2) {
  const w = fmt(bounds.x2 - bounds.x1 + pad * 2);
  const h = fmt(bounds.y2 - bounds.y1 + pad * 2);
  const vx = fmt(bounds.x1 - pad);
  const vy = fmt(bounds.y1 - pad);
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${vx} ${vy} ${w} ${h}" width="${Math.round(w)}" height="${Math.round(h)}" role="img" aria-label="gammity">` +
    letters(ink) +
    `</svg>\n`
  );
}

// Lockup: the 32-unit mark scaled to MARK px, the wordmark's x-height band centred on the mark.
function lockupSvg(ink) {
  const markSrc = readFileSync(root + 'docs/brand/gammity-mark.svg', 'utf8');
  const inner = markSrc.replace(/^[\s\S]*?<svg[^>]*>/, '').replace(/<\/svg>\s*$/, '').trim();
  const MARK = 64;
  const gap = 18;
  const wmScale = 0.64;
  const wmW = (bounds.x2 - bounds.x1) * wmScale;
  const baselineY = MARK / 2 + (xHeight * wmScale) / 2;
  const wmX = MARK + gap - bounds.x1 * wmScale;
  const top = Math.min(0, baselineY + bounds.y1 * wmScale);
  const bottom = Math.max(MARK, baselineY + bounds.y2 * wmScale);
  const width = MARK + gap + wmW;
  const height = bottom - top;
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 ${fmt(top)} ${fmt(width)} ${fmt(height)}" width="${Math.round(width)}" height="${Math.round(height)}" role="img" aria-label="gammity">` +
    `<g transform="scale(${MARK / 32})">${inner}</g>` +
    `<g transform="translate(${fmt(wmX)} ${fmt(baselineY)}) scale(${wmScale})">${letters(ink)}</g>` +
    `</svg>\n`
  );
}

const out = root + 'docs/brand/';
writeFileSync(out + 'gammity-wordmark.svg', wordmarkSvg(INK));
writeFileSync(out + 'gammity-wordmark-dark.svg', wordmarkSvg(INK_DARK));
writeFileSync(out + 'gammity-lockup.svg', lockupSvg(INK));
writeFileSync(out + 'gammity-lockup-dark.svg', lockupSvg(INK_DARK));
// The same outlines for the dashboard, so the top bar wordmark is identical to the SVG asset.
const pad = 2;
const ts =
  `// Generated by scripts/brand/generate-wordmark.mjs. Do not edit.\n` +
  `export const wordmark = {\n` +
  `  viewBox: '${fmt(bounds.x1 - pad)} ${fmt(bounds.y1 - pad)} ${fmt(bounds.x2 - bounds.x1 + pad * 2)} ${fmt(bounds.y2 - bounds.y1 + pad * 2)}',\n` +
  `  width: ${fmt(bounds.x2 - bounds.x1 + pad * 2)},\n` +
  `  height: ${fmt(bounds.y2 - bounds.y1 + pad * 2)},\n` +
  `  letters: '${d}',\n` +
  `  dot: { cx: ${fmt(dot.cx)}, cy: ${fmt(dot.cy)}, r: ${fmt(dot.r)} },\n` +
  `} as const;\n`;
writeFileSync(root + 'ui/src/lib/brand-wordmark.ts', ts);
