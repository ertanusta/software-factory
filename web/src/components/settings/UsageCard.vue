<script setup lang="ts">
// Claude usage and the level at which new jobs wait
import { computed, ref } from 'vue'
import { toast } from 'vue-sonner'
import { Gauge } from 'lucide-vue-next'
import { t } from '@/i18n'
import { usageWindows } from '@/lib/usage'
import { appState, updateSettings } from '@/stores/app'
import { useNow } from '@/composables/useNow'

const LEVELS = [0, 70, 80, 90, 95]
const now = useNow(30000)
const windows = computed(() => usageWindows(appState.usage, now.value))
const saving = ref(false)
const current = computed(() => appState.settings?.usageHoldPercent ?? 0)
const levels = computed(() => [...new Set([...LEVELS, current.value])].sort((a, b) => a - b))

async function choose(e: Event) {
  const select = e.target as HTMLSelectElement
  saving.value = true
  try {
    await updateSettings({ usageHoldPercent: Number(select.value) })
  } catch (err) {
    select.value = String(current.value)
    toast.error((err as Error).message)
  } finally {
    saving.value = false
  }
}
const tone = (p: number) => (p >= 95 ? 'bg-destructive' : p >= 80 ? 'bg-warning' : 'bg-primary')
</script>

<template>
  <section class="rounded-xl border bg-card p-3 shadow-xs sm:p-4">
    <h2 class="flex items-center gap-1.5 text-[13px] font-medium"><Gauge class="size-3.5" /> {{ t('usage.title') }}</h2>
    <p class="mt-0.5 text-xs text-muted-foreground">{{ t('usage.hint') }}</p>
    <ul v-if="windows.length" class="mt-2.5 space-y-2 lg:max-w-xl">
      <li v-for="w in windows" :key="w.key">
        <div class="flex items-baseline gap-2 text-xs">
          <span class="font-medium">{{ w.label }}</span>
          <span class="min-w-0 flex-1 truncate text-[11px] text-muted-foreground">{{ w.hint }}</span>
          <span class="tabular-nums">{{ t('usage.percent', { n: w.percent }) }}</span>
        </div>
        <div class="mt-1 h-1 overflow-hidden rounded-full bg-muted" role="progressbar" :aria-valuenow="w.percent" aria-valuemin="0" aria-valuemax="100" :aria-label="w.label">
          <div class="h-full" :class="tone(w.percent)" :style="{ width: `${w.percent}%` }" />
        </div>
      </li>
    </ul>
    <p v-else class="mt-2 text-[11px] text-muted-foreground">{{ t('usage.none') }}</p>
    <div class="mt-3 flex items-center gap-3 border-t pt-2.5">
      <label for="usage-hold" class="flex min-w-0 flex-1 flex-col gap-0.5">
        <span class="text-[13px] font-medium">{{ t('usage.hold') }}</span>
        <span class="text-[11px] leading-snug text-muted-foreground">{{ t('usage.holdHint') }}</span>
      </label>
      <select id="usage-hold" :value="current" :disabled="saving" class="h-7 rounded-md border bg-transparent px-1.5 text-xs" @change="choose">
        <option v-for="l in levels" :key="l" :value="l">{{ l ? t('usage.percent', { n: l }) : t('usage.off') }}</option>
      </select>
    </div>
  </section>
</template>
