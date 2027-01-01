import { nextTick, onMounted, type Ref, watch } from 'vue'

/** Tab bar that scrolls sideways on a phone: keeps the selected tab in view */
export function useTabBar(bar: Readonly<Ref<HTMLElement | null>>, tab: () => string) {
  async function show() {
    await nextTick()
    const active = bar.value?.querySelector('[aria-selected="true"]')
    if (!bar.value || !active) return
    // Not scrollIntoView: that also scrolls the page
    const b = bar.value.getBoundingClientRect()
    const a = active.getBoundingClientRect()
    bar.value.scrollLeft += a.left + a.width / 2 - (b.left + b.width / 2)
  }
  onMounted(show)
  watch(tab, show)
}
