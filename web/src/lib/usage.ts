import type { Usage } from '@/api/types'
import { locale, t } from '@/i18n'
import { relativeTime } from '@/lib/format'

export interface UsageRow { key: string; label: string; percent: number; hint: string }

const LABELS: Record<string, string> = { five_hour: 'usage.fiveHour', seven_day: 'usage.sevenDay' }

const day = (ms: number) => new Date(ms).toDateString()

/** Rows to show; a window that has reset since the report is left out (its real value is not known) */
export function usageWindows(usage: Usage | null, now: number): UsageRow[] {
  return Object.entries(usage?.windows ?? {}).flatMap(([key, w]) => {
    const resets = w.resetsAt ? Date.parse(w.resetsAt) : null
    if (!LABELS[key] || (resets !== null && resets <= now)) return []
    const when = resets === null ? '' : new Intl.DateTimeFormat(locale(), {
      hour: '2-digit', minute: '2-digit', ...(day(resets) === day(now) ? {} : { day: 'numeric', month: 'short' }),
    }).format(resets)
    const hint = [when && t('usage.resets', { when }), usage?.at && t('usage.measured', { when: relativeTime(usage.at) })].filter(Boolean).join(' · ')
    return [{ key, label: t(LABELS[key]), percent: Math.round(w.utilization * 100), hint }]
  })
}

/** Whether new jobs wait because of usage (same rule as the server: `usage.rs` `hold_until`, `limitedUntil`) */
export function usageHolds(usage: Usage | null, percent: number, now: number): boolean {
  if (usage?.limitedUntil && Date.parse(usage.limitedUntil) > now) return true
  return percent > 0 && usageWindows(usage, now).some(w => w.percent >= percent)
}
