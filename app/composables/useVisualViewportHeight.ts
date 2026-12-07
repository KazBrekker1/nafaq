// A virtual keyboard shrinks the visual viewport by at least this much.
const KEYBOARD_THRESHOLD_PX = 120;

// Tracks the visual viewport so full-height chat layouts keep their input
// visible above the on-screen keyboard. `offsetTop` is how far the browser
// scrolled the visual viewport inside the layout viewport (iOS does this
// when focusing an input); a layout pinned to the top must shift by it or
// its header slides off-screen. Falls back to `fallback` where
// visualViewport is unavailable.
export function useVisualViewport(fallback: string, onResize?: () => void) {
  const height = ref(fallback);
  const offsetTop = ref(0);
  const keyboardOpen = ref(false);
  const viewport = import.meta.client ? window.visualViewport : null;
  if (viewport) {
    const update = () => {
      height.value = `${viewport.height}px`;
      offsetTop.value = Math.max(0, viewport.offsetTop);
      keyboardOpen.value = window.innerHeight - viewport.height > KEYBOARD_THRESHOLD_PX;
      onResize?.();
    };
    useEventListener(viewport, "resize", update);
    useEventListener(viewport, "scroll", update);
    update();
  }
  return { height, offsetTop, keyboardOpen };
}

// Height of the visual viewport as a CSS length.
export function useVisualViewportHeight(fallback: string, onResize?: () => void) {
  return useVisualViewport(fallback, onResize).height;
}
