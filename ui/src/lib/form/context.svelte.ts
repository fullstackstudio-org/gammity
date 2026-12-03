// Shared state of a form: the schema, the problems to show at their fields and lists for pickers.

import type { SchemaModel, Issue } from '../schema';
import type { Choice } from './SearchableSelect.svelte';

export class FormContext {
  readonly model: SchemaModel;
  /** Problems by config path (relative to the form's root), client-side and from the server. */
  issues = $state.raw<Issue[]>([]);
  /** The form cannot be changed (read-only config or no rights). */
  readonly = $state(false);
  /**
   * Show values as plain text instead of disabled controls (a viewer who may not edit): unset
   * settings are left out and lists lose their add, move and remove buttons.
   */
  plain = $state(false);
  /** Values for suggestion lists, by name (`pids`, `epg_sources`, `epg_channels`, `backends`). */
  lists = $state.raw<Record<string, string[]>>({});
  /** Options of the searchable selects by list name (`epg-channels`, `dvb-pnrs`, ...); the others come from the config. */
  options = $state.raw<Record<string, Choice[]>>({});
  /** The stream whose live PIDs the PID selector builder reads (set by the Processing tab); none: no builder. */
  pidStream = $state<string | undefined>(undefined);
  /** The `from` of every `processing.pid_map` rule, for the "an earlier rule already maps this PID" note. */
  pidRules: () => unknown[] = () => [];
  /** The page can save new EPG sources together with the settings (a stream page), so a source field may add one. */
  canAddSource = $state(false);
  /** The id of the stream being edited (a stream page only), for a new source that reads its EIT. */
  selfId: (() => string | undefined) | undefined;
  /** EPG sources added in this edit, saved in the same change as the settings. */
  pendingSources = $state.raw<Record<string, unknown>[]>([]);
  /** Called when a field wants a list filled (for example the channels of an EPG source). */
  onWant: ((name: string, hint: string) => void) | undefined;
  /** The config being edited, when it differs from the saved one (the cluster form): lists such as zones follow the edit. */
  draftConfig: (() => unknown) | undefined;
  /** A placeholder of a number field from live state, by its path (the detected link speed of a cluster node). */
  placeholderFor: ((path: string) => string | undefined) | undefined;

  /** The element id of the control of each path, filled by the fields that are on screen. */
  readonly ids = new Map<string, string>();

  /** Scrolls to and focuses the control at `path` (or the nearest one above it); false when none is drawn. */
  focus(path: string): boolean {
    let at = path;
    for (;;) {
      const id = this.ids.get(at);
      const el = id ? document.getElementById(id) : null;
      if (el) {
        el.scrollIntoView({ block: 'center' });
        el.focus();
        return true;
      }
      const cut = Math.max(at.lastIndexOf('.'), at.lastIndexOf('['));
      if (cut < 0) return false;
      at = at.slice(0, cut);
    }
  }

  /** Adds an EPG source to save with the settings. */
  addSource(source: Record<string, unknown>) {
    this.pendingSources = [...this.pendingSources.filter((s) => s.id !== source.id), source];
  }

  constructor(model: SchemaModel) {
    this.model = model;
  }

  /** The messages for one path. */
  at(path: string): string[] {
    return this.issues.filter((i) => i.path === path).map((i) => i.message);
  }

  /** How many problems lie at or below `path` (`''` counts all). */
  under(path: string): number {
    if (path === '') return this.issues.length;
    return this.issues.filter(
      (i) => i.path === path || i.path.startsWith(`${path}.`) || i.path.startsWith(`${path}[`),
    ).length;
  }
}

export const FORM = Symbol('gammity-form');
