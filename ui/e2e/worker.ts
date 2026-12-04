// Where the gammity of this Playwright worker lives: its port and its run directory. Playwright sets
// TEST_PARALLEL_INDEX (0 .. workers-1) in each worker process, so these are plain constants that the
// specs can use at module level; e2e/test.ts starts the server on exactly these.
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));

/** The slot of this worker (0 when not run by Playwright). */
export const SLOT = Number(process.env.TEST_PARALLEL_INDEX ?? 0);
/** Ports per worker: the server itself and the extra ones a spec may bind (PORT + 1 .. PORT + 19). */
export const PORT_STRIDE = 20;
/** The first port; worker N gets BASE_PORT + 20 * N. */
export const BASE_PORT = Number(process.env.GAMMITY_E2E_PORT ?? 18080);
export const PORT = BASE_PORT + PORT_STRIDE * SLOT;
export const BASE_URL = `http://127.0.0.1:${PORT}`;
/** The parent of all run directories (GAMMITY_E2E_RUN_DIR overrides ui/e2e/.run). */
export const RUN_ROOT = process.env.GAMMITY_E2E_RUN_DIR ? resolve(process.env.GAMMITY_E2E_RUN_DIR) : join(here, '.run');
/** The run directory of this worker's server: config.json, data/, the DVB scenario, gammity.log. */
export const RUN_DIR = join(RUN_ROOT, `w${SLOT}`);
export const CONFIG = join(RUN_DIR, 'config.json');
/**
 * A directory of this worker for a spec that runs a server of its own. It is outside RUN_DIR,
 * which is emptied whenever the shared server restarts.
 */
export const sideDir = (name: string) => join(RUN_ROOT, `w${SLOT}-${name}`);
