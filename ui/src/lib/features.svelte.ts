// Which optional server endpoints exist. The debug tools of the stream page (input probe, capture,
// ECM log) depend on endpoints older servers do not have: the page asks once, a 404 or 405 hides
// the tool, and the answer is kept for the rest of the session.

import { api, ApiFailure } from './api';

export type Feature = 'probe' | 'ecm' | 'capture';

class Features {
  /** A missing key means "not asked yet". */
  private known = $state<Partial<Record<Feature, boolean>>>({});
  private asking = new Set<Feature>();

  has(feature: Feature): boolean | undefined {
    return this.known[feature];
  }

  private set(feature: Feature, value: boolean) {
    this.known = { ...this.known, [feature]: value };
  }

  /** Asks the server whether an endpoint exists, with a request that cannot do anything. */
  async detect(feature: Feature, streamId?: string): Promise<boolean> {
    const known = this.known[feature];
    if (known !== undefined) return known;
    if (this.asking.has(feature)) return false;
    this.asking.add(feature);
    try {
      if (feature === 'probe') {
        // An empty body is refused (400 or 422) when the endpoint exists and not found when it does not.
        await api.post('/inputs/probe', {});
      } else if (feature === 'ecm') {
        await api.get(`/streams/${encodeURIComponent(streamId ?? '')}/ecm`);
      } else {
        // `seconds=0` is refused by a server that has the endpoint.
        await api.get(`/streams/${encodeURIComponent(streamId ?? '')}/capture?seconds=0`);
      }
      this.set(feature, true);
      return true;
    } catch (e) {
      const missing = e instanceof ApiFailure && (e.status === 404 || e.status === 405) && !/not_found/.test(e.code ?? '');
      this.set(feature, !missing);
      return !missing;
    } finally {
      this.asking.delete(feature);
    }
  }
}

export const features = new Features();
