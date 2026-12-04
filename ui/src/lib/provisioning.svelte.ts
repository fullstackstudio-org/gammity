// The provisioning sources of the running server (`GET /provisioning`) and their proposals. One
// shared copy, kept fresh by the `provisioning` WebSocket topic (`provisioning.changed` only says
// that something changed, so the page reads again). Nothing here holds an address, an answer or
// a secret: the API leaves them out.

import type {
  ProvisioningApplyResult,
  ProvisioningOverview,
  ProvisioningProposal,
  ProvisioningSourceStatus,
} from './api-types';
import { api, ApiFailure, errorText } from './api';

class Provisioning {
  sources = $state.raw<ProvisioningSourceStatus[]>([]);
  /** Whether this node runs the schedule (`refresh_s`). */
  schedules = $state(true);
  loaded = $state(false);
  failure = $state<string | null>(null);
  /** Proposals by source id, as last read. */
  proposals = $state.raw<Record<string, ProvisioningProposal>>({});
  private inflight: Promise<void> | null = null;
  private again = false;

  /** Reads the sources (and the proposal of each that has something pending); calls while one read runs share it. */
  load(): Promise<void> {
    if (this.inflight) {
      // A change arrived while reading: read once more when this read is done.
      this.again = true;
      return this.inflight;
    }
    this.inflight = (async () => {
      try {
        do {
          this.again = false;
          const reply = await api.get<ProvisioningOverview>('/provisioning');
          this.sources = reply.sources;
          this.schedules = reply.schedules;
          this.failure = null;
          await this.loadProposals();
        } while (this.again);
      } catch (e) {
        // An older server has no /provisioning: nothing to show, nothing to warn about.
        if (e instanceof ApiFailure && (e.status === 404 || e.status === 405)) {
          this.sources = [];
          this.failure = null;
        } else {
          this.failure = errorText(e);
        }
      } finally {
        this.loaded = true;
        this.inflight = null;
      }
    })();
    return this.inflight;
  }

  /** Reads the proposal of every enabled source; a source that fails keeps its last proposal out of the list. */
  private async loadProposals() {
    const next: Record<string, ProvisioningProposal> = {};
    await Promise.all(
      this.sources
        .filter((s) => s.enabled)
        .map(async (s) => {
          try {
            next[s.id] = await api.get<ProvisioningProposal>(`/provisioning/${encodeURIComponent(s.id)}`);
          } catch {
            /* the source card shows its own state */
          }
        }),
    );
    this.proposals = next;
  }

  /** The proposal of a source for the keys ticked: the change plan of applying just those. */
  planFor(id: string, keys: string[]): Promise<ProvisioningProposal> {
    const query = keys.length > 0 ? `?keys=${keys.map(encodeURIComponent).join(',')}` : '';
    return api.get<ProvisioningProposal>(`/provisioning/${encodeURIComponent(id)}${query}`);
  }

  /** Asks the hook now. */
  async run(id: string): Promise<ProvisioningSourceStatus> {
    const status = await api.post<ProvisioningSourceStatus>(`/provisioning/${encodeURIComponent(id)}/run`, {});
    await this.load();
    return status;
  }

  /** Applies the keys (all items when empty) as one config change on the running revision. */
  async apply(id: string, keys: string[]): Promise<ProvisioningApplyResult> {
    const result = await api.post<ProvisioningApplyResult>(`/provisioning/${encodeURIComponent(id)}/apply`, keys.length > 0 ? { keys } : {});
    await this.load();
    return result;
  }
}

export const provisioning = new Provisioning();
