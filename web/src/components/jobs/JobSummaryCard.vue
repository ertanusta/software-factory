<script setup lang="ts">
// Approval summary: plain summaries of finished tasks (what changed, where to look, caveats). Text comes from the agent, shown as plain text.
import { computed } from 'vue'
import type { Job } from '@/api'
import { t } from '@/i18n'
import { untestedItems } from '@/lib/stages'
import { summaryItems } from '@/lib/summary'

const props = defineProps<{ job: Job }>()
const sections = computed(() => {
  const s = summaryItems(props.job)
  return (['changes', 'checks', 'cautions'] as const).map(id => ({ id, items: s[id] })).filter(x => x.items.length)
})
const untested = computed(() => untestedItems(props.job))
</script>

<template>
  <div class="space-y-2 rounded-lg border px-3 py-2">
    <div v-if="untested.length">
      <p class="text-[11px] font-medium text-warning">{{ t('jobs.test.untested', { n: untested.length }) }}</p>
      <ul class="mt-0.5 list-disc space-y-0.5 pl-4 text-[13px]">
        <li v-for="(u, i) in untested" :key="i" class="break-words">{{ u.what }} <span class="text-muted-foreground">({{ u.why }})</span></li>
      </ul>
    </div>
    <div v-for="s in sections" :key="s.id">
      <p class="text-[11px] font-medium" :class="s.id === 'cautions' ? 'text-warning' : 'text-muted-foreground'">{{ t(`jobs.approvalSummary.${s.id}`) }}</p>
      <ul class="mt-0.5 list-disc space-y-0.5 pl-4 text-[13px]">
        <li v-for="(x, i) in s.items" :key="i" class="break-words">{{ x }}</li>
      </ul>
    </div>
  </div>
</template>
