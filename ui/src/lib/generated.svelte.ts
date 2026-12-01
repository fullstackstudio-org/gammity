// Secrets the server generated for a config write (`data.generated` of `PUT /config`): a new
// link peer saved without a key, a new cluster section without a secret. They are shown once, in
// a dialog with copy buttons, and never again (every later read shows the placeholder).
import type { GeneratedSecret } from './generated';

export { generatedOf, generatedLabel, type GeneratedSecret } from './generated';

class GeneratedState {
  items = $state<GeneratedSecret[]>([]);

  show(list: GeneratedSecret[]) {
    if (list.length > 0) this.items = list;
  }

  dismiss() {
    this.items = [];
  }
}

export const generated = new GeneratedState();
