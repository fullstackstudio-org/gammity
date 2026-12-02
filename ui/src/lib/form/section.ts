// The form design of a settings screen (docs/dashboard.md, "Form sections"): fields drawn inside a
// FormSection show their help line all the time, name their unit as a suffix and read their
// label and option words from form/labels.ts. Fields outside one keep the older compact style
// until their screen moves over.

/** Context key: set by FormSection, read by Field. */
export const FORM_SECTION = Symbol('form-section');
