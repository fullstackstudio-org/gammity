// Whether the settings form on screen holds edits that are not saved. The category menu asks
// before it leaves such a form.

class SettingsGuard {
  dirty = $state(false);

  /** Asks before discarding edits; true when it is fine to leave. */
  leave(): boolean {
    if (!this.dirty) return true;
    const ok = window.confirm('Discard your unsaved changes?');
    if (ok) this.dirty = false;
    return ok;
  }
}

export const settingsGuard = new SettingsGuard();
