// Short messages that disappear by themselves.

export type ToastKind = 'info' | 'ok' | 'warn' | 'bad';

export interface Toast {
  id: number;
  kind: ToastKind;
  text: string;
}

class ToastState {
  items = $state<Toast[]>([]);
  private next = 1;

  show(kind: ToastKind, text: string, ms = 6000) {
    const id = this.next++;
    this.items = [...this.items, { id, kind, text }].slice(-5);
    window.setTimeout(() => this.dismiss(id), ms);
  }

  dismiss(id: number) {
    this.items = this.items.filter((t) => t.id !== id);
  }
}

export const toasts = new ToastState();
