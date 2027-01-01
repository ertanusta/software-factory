<script setup lang="ts">
// Finished job whose work was not found in the project folder's branch. Small label in lists, full line in the job.
import { computed } from 'vue'
import { toast } from 'vue-sonner'
import { Copy, GitBranch } from 'lucide-vue-next'
import type { Job } from '@/api'
import { t } from '@/i18n'
import { jobsState } from '@/stores/jobs'

const props = defineProps<{ job: Job; full?: boolean }>()
const info = computed(() => (props.job.stage === 'done' ? jobsState.unmerged[props.job.id] : undefined))
const overlap = (o: { key: string; count: number; files: string[] }) =>
  `${o.key} (${t('jobs.unmerged.files', { n: o.count })}): ${o.files.join(', ')}${o.count > o.files.length ? ', …' : ''}`
const hint = computed(() => info.value && [t('jobs.unmerged.notFound', { branch: info.value.into }), ...(info.value.overlaps.length ? [t('jobs.unmerged.overlaps'), ...info.value.overlaps.map(overlap)] : [])].join('\n'))

async function copy() {
  try {
    await navigator.clipboard.writeText(info.value!.branch)
    toast.success(t('jobs.unmerged.copied'))
  } catch {
    toast.error(t('jobs.unmerged.copyFailed'))
  }
}
</script>

<template>
  <span v-if="info && !full" class="inline-flex max-w-full shrink-0 items-center gap-0.5 rounded bg-warning/10 px-1.5 text-[10px] text-warning" :title="hint">
    <GitBranch class="size-2.5 shrink-0" /><span class="truncate">{{ t('jobs.unmerged.label') }}<template v-if="info.overlaps.length"> · {{ info.overlaps.map(o => o.key).slice(0, 2).join(', ') }}{{ info.overlaps.length > 2 ? '…' : '' }}</template></span>
  </span>
  <div v-else-if="info" class="rounded-lg border border-warning/40 bg-warning/5 px-2.5 py-1.5 text-xs" data-testid="unmerged">
    <p class="flex flex-wrap items-center gap-x-1.5 gap-y-1">
      <span class="text-warning">{{ t('jobs.unmerged.notFound', { branch: info.into }) }}</span>
      <button type="button" class="touch-area relative inline-flex min-w-0 items-center gap-1 rounded border bg-background px-1.5 py-0.5 font-mono text-[11px] hover:bg-accent" :aria-label="t('jobs.unmerged.copy', { branch: info.branch })" :title="t('jobs.unmerged.copy', { branch: info.branch })" @click="copy">
        <span class="truncate">{{ info.branch }}</span><Copy class="size-3 shrink-0" />
      </button>
    </p>
    <template v-if="info.overlaps.length">
      <p class="mt-1 text-muted-foreground">{{ t('jobs.unmerged.overlaps') }}</p>
      <ul class="text-muted-foreground"><li v-for="o in info.overlaps" :key="o.jobId" class="break-words">{{ overlap(o) }}</li></ul>
    </template>
  </div>
</template>
