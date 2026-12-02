// Short messages that disappear by themselves.

export type ToastKind = 'info' | 'ok' | 'warn' | 'bad';

/** A button in a message: Undo, Details. */
export interface ToastAction {
  label: string;
  run: () => void;
}

export interface Toast {
  id: number;
  kind: ToastKind;
  text: string;
  actions?: ToastAction[];
}

class ToastState {
  items = $state<Toast[]>([]);
  private next = 1;

  show(kind: ToastKind, text: string, ms = 6000, actions?: ToastAction[]) {
    const id = this.next++;
    this.items = [...this.items, { id, kind, text, actions }].slice(-5);
    window.setTimeout(() => this.dismiss(id), ms);
    return id;
  }

  dismiss(id: number) {
    this.items = this.items.filter((t) => t.id !== id);
  }
}

export const toasts = new ToastState();
