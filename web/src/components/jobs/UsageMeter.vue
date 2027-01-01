<script setup lang="ts">
// How full the Claude usage limits are, as last reported while an agent ran
import { computed } from 'vue'
import { t } from '@/i18n'
import { usageWindows } from '@/lib/usage'
import { appState } from '@/stores/app'
import { useNow } from '@/composables/useNow'

const now = useNow(30000)
const windows = computed(() => usageWindows(appState.usage, now.value))
const tone = (p: number) => (p >= 95 ? 'text-destructive' : p >= 80 ? 'text-warning' : 'text-foreground')
</script>

<template>
  <div v-if="windows.length" class="flex items-center gap-2 text-muted-foreground" role="group" :aria-label="t('usage.title')">
    <span v-for="w in windows" :key="w.key" class="flex items-center gap-1" :title="w.hint">
      {{ w.label }} <span class="tabular-nums" :class="tone(w.percent)">{{ t('usage.percent', { n: w.percent }) }}</span>
    </span>
  </div>
</template>
