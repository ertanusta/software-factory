import { nextTick, onMounted } from 'vue'

/**
 * Focuses the first field after a step transition. Done programmatically because the `autofocus`
 * attribute is unreliable on elements added to the DOM later.
 * Only with mouse/trackpad, so the keyboard doesn't pop up on touch devices.
 */
export function useAutoFocus(id: string, delay = 340) {
  onMounted(async () => {
    if (!window.matchMedia('(pointer: fine)').matches) return
    await nextTick()
    // Focus after the transition animation so the cursor doesn't jump during the slide
    setTimeout(() => (document.getElementById(id) as HTMLInputElement | null)?.focus({ preventScroll: true }), delay)
  })
}
