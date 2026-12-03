// Countries of client addresses: flags, names and the viewers-by-country figures.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { countryLabel, countryName, countryShares, flag, isCountry } from '../src/lib/countries.ts';

test('a code becomes a flag, anything else becomes nothing', () => {
  assert.equal(flag('NL'), '\u{1F1F3}\u{1F1F1}');
  assert.equal(countryLabel('BE'), '\u{1F1E7}\u{1F1EA} BE');
  for (const bad of ['', 'n', 'nl', 'NLD', null, undefined]) {
    assert.equal(isCountry(bad), false);
    assert.equal(flag(bad), '');
    assert.equal(countryLabel(bad), '');
  }
});

test('the name is English, and the code when it is not known', () => {
  assert.equal(countryName('NL'), 'Netherlands');
  assert.equal(countryName('DE'), 'Germany');
  assert.equal(countryName('??'), '??');
});

test('viewers per country add the open sessions to the finished ones and keep the unknown apart', () => {
  const { shares, unknown } = countryShares(
    [
      { country: 'NL', sessions: 5 },
      { country: 'BE', sessions: 2 },
      { country: '', sessions: 4 },
    ],
    ['NL', 'DE', 'DE', null, undefined],
  );
  assert.deepEqual(shares, [
    { code: 'NL', n: 6 },
    { code: 'BE', n: 2 },
    { code: 'DE', n: 2 },
  ]);
  assert.equal(unknown, 6);
});
