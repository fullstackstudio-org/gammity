// Shaka Player in headless Chromium plays gammity's encrypted outputs with ClearKey: DASH with
// `cenc` and HLS-fMP4 with `cbcs`, with one key and with key rotation. The licences come from
// gammity's ClearKey test endpoint, so a pass means the CDM decrypted the samples with the
// keys the signalling named.
import { expect, test } from '@playwright/test';

const port = Number(process.env.GAMMITY_DRM_PORT ?? 18090);
const origin = `http://127.0.0.1:${port}`;
// The key ids in base64url, as a ClearKey licence request names them.
const KID1 = 'ASNFZ4mrze8BI0VniavN7w';
const KID2 = '_ty6mHZUMhD-3LqYdlQyEA';

const cases = [
  { name: 'DASH cenc', manifest: '/dash/plain/manifest.mpd', licence: '/dash/plain/clearkey', kids: [KID1] },
  { name: 'HLS-fMP4 cbcs', manifest: '/hls/plain/index.m3u8', licence: '/hls/plain/clearkey', kids: [KID1] },
  { name: 'DASH cenc, rotating keys', manifest: '/dash/rot/manifest.mpd', licence: '/dash/rot/clearkey', kids: [KID1, KID2] },
  { name: 'HLS-fMP4 cbcs, rotating keys', manifest: '/hls/rot/index.m3u8', licence: '/hls/rot/clearkey', kids: [KID1, KID2] },
];

for (const c of cases) {
  test(c.name, async ({ page }) => {
    const messages = [];
    page.on('console', (m) => messages.push(m.text()));
    await page.goto(process.env.DRM_DEBUG ? '/?debug' : '/');
    // Ten seconds of media: with rotate_s 4 that spans at least two key periods.
    const r = await page.evaluate(
      ([manifest, licence]) => window.play(manifest, licence, 10),
      [`${origin}${c.manifest}`, `${origin}${c.licence}`],
    );
    console.log(c.name, JSON.stringify(r));
    if (process.env.DRM_DEBUG) console.log(messages.filter((m) => /key|drm|pssh|licen|session|encrypt|waiting|error/i.test(m)).join('\n'));
    expect(r.errors, messages.join('\n')).toEqual([]);
    expect(r.keySystem).toBe('org.w3.clearkey');
    expect(r.played).toBeGreaterThanOrEqual(10);
    expect(r.frames).toBeGreaterThan(200);
    for (const kid of c.kids) expect(r.kids).toContain(kid);
  });
}

// Not vacuous: with a licence that hands out a wrong key the player must not decode the
// pictures (the ClearKey CDM decrypts to garbage, which the decoder refuses).
test('DASH cenc with a wrong key does not play', async ({ page }) => {
  await page.route(`${origin}/dash/plain/clearkey`, (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      headers: { 'access-control-allow-origin': '*' },
      body: JSON.stringify({ keys: [{ kty: 'oct', kid: KID1, k: 'AAAAAAAAAAAAAAAAAAAAAA' }], type: 'temporary' }),
    }),
  );
  await page.goto('/');
  const r = await page.evaluate(
    ([manifest, licence]) => window.play(manifest, licence, 6),
    [`${origin}/dash/plain/manifest.mpd`, `${origin}/dash/plain/clearkey`],
  );
  console.log('wrong key', JSON.stringify(r));
  expect(r.errors.length > 0 || r.frames < 25, JSON.stringify(r)).toBe(true);
});
