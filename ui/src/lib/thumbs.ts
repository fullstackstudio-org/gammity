// The small picture that follows the pointer on the archive timeline: it asks the archive for
// the keyframe at the second under the pointer, but only once the pointer has rested a moment,
// drops the request of a second the pointer has left, and draws nothing when a request fails
// (no ffmpeg on the server, nothing recorded there, no right to see it).

/** What the loader needs of an image element (kept apart from the DOM so that it can be tested). */
export interface ThumbImage {
  onload: ((ev: Event) => unknown) | null;
  onerror: ((ev: Event) => unknown) | null;
  src: string;
}

export interface ThumbLoaderOptions {
  /** The address of the picture at Unix second `sec`. */
  url: (sec: number) => string;
  /** Called with the second and address of a picture that has loaded, or `null` to draw none. */
  show: (shown: { sec: number; src: string } | null) => void;
  /** A new image element. */
  make: () => ThumbImage;
  /** How long the pointer must rest before a picture is asked for, in milliseconds. */
  delay?: number;
  /** After a failure no picture is asked for during this time, in milliseconds. */
  pause?: number;
  /** Timer functions and the clock (replaced in tests). */
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (id: unknown) => void;
  now?: () => number;
}

export interface ThumbLoader {
  /** The second to show a picture for, or `null` for none. */
  want(sec: number | null): void;
  /** Cancels what is pending. */
  destroy(): void;
}

export const THUMB_DELAY_MS = 150;
export const THUMB_PAUSE_MS = 15_000;
/** Width of the picture on screen, in pixels (the server makes them 320 wide). */
export const THUMB_WIDTH = 160;

export function createThumbLoader(opts: ThumbLoaderOptions): ThumbLoader {
  const delay = opts.delay ?? THUMB_DELAY_MS;
  const pause = opts.pause ?? THUMB_PAUSE_MS;
  const setTimer = opts.setTimer ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const clearTimer = opts.clearTimer ?? ((id: unknown) => clearTimeout(id as ReturnType<typeof setTimeout>));
  const now = opts.now ?? (() => Date.now());

  let wanted: number | null = null;
  let timer: unknown = null;
  let pending: ThumbImage | null = null;
  let quietUntil = 0;

  function cancel() {
    if (timer !== null) {
      clearTimer(timer);
      timer = null;
    }
    if (pending) {
      // An empty source aborts a request that is still running.
      pending.onload = null;
      pending.onerror = null;
      pending.src = '';
      pending = null;
    }
  }

  function start(sec: number) {
    timer = null;
    if (now() < quietUntil) return;
    const img = opts.make();
    pending = img;
    img.onload = () => {
      if (pending !== img) return;
      pending = null;
      opts.show({ sec, src: opts.url(sec) });
    };
    img.onerror = () => {
      if (pending !== img) return;
      pending = null;
      quietUntil = now() + pause;
      opts.show(null);
    };
    img.src = opts.url(sec);
  }

  return {
    want(sec) {
      if (sec === wanted) return;
      wanted = sec;
      cancel();
      if (sec === null) {
        opts.show(null);
        return;
      }
      timer = setTimer(() => start(sec), delay);
    },
    destroy() {
      wanted = null;
      cancel();
    },
  };
}

/** Left edge of the picture in pixels: centred on the pointer, inside a surface `width` wide. */
export function thumbLeft(x: number, width: number, box: number = THUMB_WIDTH): number {
  return Math.round(Math.min(Math.max(x - box / 2, 0), Math.max(0, width - box)));
}
