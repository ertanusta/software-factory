<script setup lang="ts">
// Every command and edit that autonomous mode allowed for the job; the events below have only the latest ones.
import { ref, watch } from 'vue'
import { api, type Approval, type Job } from '@/api'
import { t } from '@/i18n'
import { relativeTime } from '@/lib/format'

const props = defineProps<{ job: Job }>()
const open = ref(false)
const list = ref<Approval[]>([])
const error = ref('')
watch([open, () => props.job.autoApprovals], async () => {
  if (!open.value) return
  try {
    list.value = (await api.approvals(props.job.projectId, props.job.id)).reverse()
    error.value = ''
  } catch (e) {
    error.value = (e as Error).message
  }
})
</script>

<template>
  <details class="mb-3 rounded-lg border px-2.5 py-1.5" data-testid="approvals" @toggle="open = ($event.target as HTMLDetailsElement).open">
    <summary class="cursor-pointer text-xs font-medium">{{ t('jobs.approvals', { n: job.autoApprovals ?? 0 }) }}</summary>
    <p v-if="error" class="mt-1.5 text-xs text-destructive">{{ error }}</p>
    <ol v-else class="mt-1.5 max-h-80 space-y-1.5 overflow-y-auto border-t pt-1.5">
      <li v-for="(a, i) in list" :key="list.length - i" class="text-[11px]">
        <pre class="font-mono break-words whitespace-pre-wrap">{{ a.command }}</pre>
        <span class="text-muted-foreground">{{ t(`jobs.stages.${a.stage}`) }} · {{ relativeTime(a.at) }}</span>
      </li>
    </ol>
  </details>
</template>
