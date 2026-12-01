// Unit test of the rename bookkeeping used when a Settings form is re-applied on a newer config.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { pendingRenames, restoreIds, type IdRename } from '../src/lib/form/renames.ts';

test('after a re-apply an edited id stays a rename of the entry it was', () => {
  const renames: IdRename[] = [{ kind: 'softcam', old: 'cam-a', new: 'cam-main' }];
  // The merged draft: the renamed entry plus an entry another writer added meanwhile.
  const draft = { softcam: [{ id: 'cam-main' }, { id: 'cam-b' }] };
  const originals = new WeakMap<object, string>();
  restoreIds(draft, originals, renames);
  assert.deepEqual(pendingRenames(draft, originals), renames);
  // Editing the other entry afterwards is a rename of its own id, not of the first one.
  draft.softcam[1].id = 'cam-second';
  assert.deepEqual(pendingRenames(draft, originals), [...renames, { kind: 'softcam', old: 'cam-b', new: 'cam-second' }]);
});
