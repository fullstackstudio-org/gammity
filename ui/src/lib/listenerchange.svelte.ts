// A change of the listener this page uses, waiting for its confirmation (lock-out protection):
// any config write whose answer carries `listener_change` puts it here, and the reconnect dialog
// (ListenerReconnect.svelte) asks to open the new address within the window. On the new address
// the dialog confirms (`POST /config/listeners/confirm`); without that the server restores the
// previous listeners by itself.
import type { ListenerChange } from './tlsview';

export type { ListenerChange } from './tlsview';

class ListenerChangeState {
  /** The change this page made, or one the server says is waiting. */
  change = $state.raw<ListenerChange | null>(null);
  /** The change came from this page's write (else it was found waiting on load). */
  own = $state(false);

  show(change: ListenerChange, own = true) {
    // The server's countdown, measured from now in this browser.
    this.change = { ...change, expires_at_ms: Date.now() + change.expires_in_ms };
    this.own = own;
  }

  dismiss() {
    this.change = null;
  }
}

export const listenerChange = new ListenerChangeState();
