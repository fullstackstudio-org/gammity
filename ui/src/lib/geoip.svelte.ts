// The state of the country database (`GET /geoip`), shared by the pages that show countries:
// whether there is one, and the credit its licence asks for (DB-IP, CC BY 4.0).
import { api } from './api';
import type { GeoIpStatus } from './api-types';

/** A page that opens again within this time does not ask again. */
const FRESH_MS = 30_000;

class GeoIpStore {
  status = $state.raw<GeoIpStatus | null>(null);
  #at = 0;

  /** Reads the state unless it was read a moment ago. A failure leaves the old state in place. */
  async load(force = false): Promise<void> {
    if (!force && Date.now() - this.#at < FRESH_MS) return;
    this.#at = Date.now();
    try {
      this.status = await api.get<GeoIpStatus>('/geoip');
    } catch {
      this.#at = 0;
    }
  }
}

export const geoip = new GeoIpStore();
