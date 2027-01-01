import type { Ref } from 'vue'
import { ref, watch } from 'vue'
import { api, type PathInspection } from '@/api'

/**
 * Inspects the typed path, debounced. Each request gets a sequence number
 * so that an older request's result doesn't overwrite a newer one.
 */
export function usePathInspection(path: Ref<string>, delay = 350) {
  const result = ref<PathInspection | null>(null)
  const loading = ref(false)
  let seq = 0
  let timer: ReturnType<typeof setTimeout> | undefined

  async function run(value: string) {
    const id = ++seq
    loading.value = true
    try {
      const r = await api.inspect(value)
      if (id === seq) result.value = r
    } catch {
      if (id === seq) result.value = null
    } finally {
      if (id === seq) loading.value = false
    }
  }

  watch(path, (value) => {
    clearTimeout(timer)
    if (!value.trim()) {
      seq++
      result.value = null
      loading.value = false
      return
    }
    loading.value = true
    timer = setTimeout(() => run(value), delay)
  }, { immediate: true })

  return { result, loading, refresh: () => run(path.value) }
}
