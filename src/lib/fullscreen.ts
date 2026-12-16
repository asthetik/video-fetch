/** Minimal window surface needed to mirror native fullscreen state into CSS. */
export interface FullscreenWindow {
  isFullscreen(): Promise<boolean>;
  onResized(handler: () => void): Promise<() => void>;
}

export interface FullscreenRoot {
  classList?: {
    add(name: string): void;
    remove(name: string): void;
  };
}

export interface WatchFullscreenOptions {
  root?: FullscreenRoot;
  onError?: (error: unknown) => void;
}

/** Reflect the window's native fullscreen state on `<html>` as
 * `is-fullscreen`, now and on every resize. On macOS the overlay titlebar
 * hides the traffic lights in fullscreen, so the CSS drops the 32px web strip
 * and its offset; `core:window:default` already grants `is_fullscreen` and
 * `core:event:default` grants the resize listener. */
export async function watchFullscreen(
  win: FullscreenWindow,
  { root = document.documentElement, onError }: WatchFullscreenOptions = {},
): Promise<() => void> {
  // Resize fires repeatedly during the fullscreen transition; only the most
  // recently started isFullscreen() read may write the class so a slower
  // earlier read cannot overwrite a newer one.
  let latest = 0;
  const sync = async (): Promise<void> => {
    const ticket = ++latest;
    const full = await win.isFullscreen();
    if (ticket !== latest) return;
    if (full) {
      root.classList?.add("is-fullscreen");
    } else {
      root.classList?.remove("is-fullscreen");
    }
  };
  try {
    await sync();
  } catch (error) {
    if (!onError) {
      throw error;
    }
    onError(error);
  }
  return win.onResized(() => {
    void sync().catch((error) => onError?.(error));
  });
}
