import { onScopeDispose, ref } from 'vue'
import { t } from '@/i18n'

/** "Now", updated every second, for elapsed-time counters */
export function useNow(intervalMs = 1000) {
  const now = ref(Date.now())
  const t = setInterval(() => (now.value = Date.now()), intervalMs)
  onScopeDispose(() => clearInterval(t))
  return now
}

export function formatDuration(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000))
  const m = Math.floor(s / 60)
  return m ? t('time.minSec', { m, s: String(s % 60).padStart(2, '0') }) : t('time.sec', { s })
}
