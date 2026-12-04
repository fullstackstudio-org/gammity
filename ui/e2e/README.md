# Dashboard end-to-end tests

Playwright specs that drive the dashboard against a real `gammity run`. Opt-in:

```sh
cd ui
npx playwright install chromium   # once (or GAMMITY_E2E_CHANNEL=chrome for an installed Chrome)
npm run test:e2e                  # builds the UI, then runs every spec with 4 workers
GAMMITY_E2E_WORKERS=1 npm run test:e2e   # one after another
npx playwright test e2e/dvb.spec.ts      # one file (the UI must have been built)
```

## How a run is put together

- `global-setup.ts` builds the binary once (`cargo build -p gammity`) and clears the run directories
  of an earlier run. `npm run test:e2e` builds the UI before that.
- `test.ts` is the `test` every spec imports (it re-exports `@playwright/test`). Its worker fixture
  `gammity` starts one server per Playwright worker, with `server.mjs`:
  - port `GAMMITY_E2E_PORT` (18080) + 20 x the worker slot (`TEST_PARALLEL_INDEX`); a spec that
    needs more ports uses `PORT + 1` .. `PORT + 19` (remember: +1, embed: +10 and +11, the extra
    listener of settings: +19);
  - run directory `e2e/.run/w<slot>` (`GAMMITY_E2E_RUN_DIR` moves `e2e/.run`): `config.json`,
    `data/`, the fake DVB scenario with its transponder files, and `gammity.log`;
  - `baseURL` follows the worker's port.
- Every spec file starts on a fresh server: when a worker moves on to the next file, the server is
  stopped, the run directory emptied (the log stays) and the initial config written again. The
  server counts as up once the initial streams have left `starting`. So a spec never sees what
  another spec changed, whatever the order or the worker.
- Files run in parallel; the tests inside one file run in order, on that file's server
  (`fullyParallel: false`), and may build on each other.
- `worker.ts` holds the worker's `PORT`, `RUN_DIR` and `CONFIG` as plain constants (also exported
  by `helpers.ts`), so a spec can use them at module level. A spec that runs a server of its own
  puts it in `sideDir(name)` (`e2e/.run/w<slot>-<name>`), outside the directory that is emptied.
- `global-teardown.ts` stops any server whose worker was killed (each run directory holds a
  `gammity.pid` while its server runs).

## Writing a spec

- Import from `./test`, not from `@playwright/test`.
- Read the config file through `CONFIG` (or the helpers), never through a path of your own.
- A `beforeAll` that talks to the server first calls `await gammity.forFile(testInfo.file)`:
  `test.beforeAll(async ({ playwright, gammity }, testInfo) => { await gammity.forFile(testInfo.file); ... })`.
  Tests get the fresh server on their own; a `beforeAll` runs before them.
- Never bind a fixed port: use `PORT + n` with n from 1 to 19, one that no other spec uses.
  The exception are the specs that start servers of their own for the Nodes pages (`nodes-page`,
  `nodes-wizard`, `nodes-sharing`, `nodes-recording`): they share `PORT + 2` .. `+ 7` and `+ 12` .. `+ 17`.
  That is safe because a worker runs one spec file at a time and each of them stops its servers in
  `afterAll`; they stay clear of the ports the other specs bind.

`node e2e/serve.mjs` starts the same server by hand on port 18080 in `e2e/.run/manual`.
