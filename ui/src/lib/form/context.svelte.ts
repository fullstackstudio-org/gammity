// Shared state of a form: the schema, the problems to show at their fields and lists for pickers.

import type { SchemaModel, Issue } from '../schema';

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
  /** Called when a field wants a list filled (for example the channels of an EPG source). */
  onWant: ((name: string, hint: string) => void) | undefined;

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
