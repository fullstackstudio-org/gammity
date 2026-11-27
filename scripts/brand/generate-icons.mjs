// Generates the favicons and app icons in ui/public from docs/brand/gammity-mark.svg.
// Run: `cd ui && npm run brand:icons`.
import { createRequire } from 'node:module';
import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const require = createRequire(new URL('../../ui/package.json', import.meta.url));
const sharp = require('sharp');
const pngToIcoModule = require('png-to-ico');
const pngToIco = pngToIcoModule.default ?? pngToIcoModule;

const root = fileURLToPath(new URL('../../', import.meta.url));
const pub = root + 'ui/public/';
const mark = readFileSync(root + 'docs/brand/gammity-mark.svg', 'utf8');

// favicon.svg: the mark without fixed size, so it scales with the tab.
const favicon = mark.replace(' width="32" height="32"', '');
writeFileSync(pub + 'favicon.svg', favicon);

// iOS applies its own corner mask, so the touch icon is a full-bleed square.
const bleed = mark.replace(' rx="7"', '');

const png = (svg, size) => sharp(Buffer.from(svg), { density: (72 * size) / 32 }).resize(size, size).png({ compressionLevel: 9 }).toBuffer();

writeFileSync(pub + 'apple-touch-icon.png', await png(bleed, 180));
writeFileSync(pub + 'icon-192.png', await png(mark, 192));
writeFileSync(pub + 'icon-512.png', await png(mark, 512));

const ico = await pngToIco(await Promise.all([16, 32, 48].map((s) => png(mark, s))));
writeFileSync(pub + 'favicon.ico', ico);

writeFileSync(
  pub + 'site.webmanifest',
  JSON.stringify(
    {
      name: 'gammity',
      short_name: 'gammity',
      description: 'MPEG-TS restreamer',
      start_url: '/',
      display: 'standalone',
      theme_color: '#0B6577',
      background_color: '#F1F3F2',
      icons: [
        { src: '/icon-192.png', sizes: '192x192', type: 'image/png' },
        { src: '/icon-512.png', sizes: '512x512', type: 'image/png' },
        { src: '/favicon.svg', sizes: 'any', type: 'image/svg+xml' },
      ],
    },
    null,
    2,
  ) + '\n',
);
console.log('icons written');
