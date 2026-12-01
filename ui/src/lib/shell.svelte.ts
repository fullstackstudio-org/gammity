// State of the icon rail: collapsed to icons or expanded with labels (remembered per browser),
// and, on a narrow screen, whether the rail is open over the page.

function read(): boolean {
  try {
    return window.localStorage.getItem('gammity-rail') === 'wide';
  } catch {
    return false;
  }
}

class Shell {
  expanded = $state(read());
  /** Narrow screens: the rail is a drawer. */
  drawer = $state(false);
  /**
   * Asks the two-factor enrolment dialog to open (user menu). The dialog itself belongs to the
   * two-factor package; the menu entry only shows when the server reports two-factor support.
   */
  twoFactorOpen = $state(false);

  toggle() {
    this.expanded = !this.expanded;
    try {
      window.localStorage.setItem('gammity-rail', this.expanded ? 'wide' : 'narrow');
    } catch {
      // The choice then lasts for this page view only.
    }
  }
}

export const shell = new Shell();
