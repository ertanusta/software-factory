<script setup lang="ts">
// Distillation queue: list grouped by status, wait reason, error + retry, history backfill
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { LoaderCircle, Pause, Play, RotateCcw } from 'lucide-vue-next'
import { api, type MemoryQueue, type MemoryQueueItem, type QueueState } from '@/api'
import { t } from '@/i18n'
import { queueStateKey, waitReasonKey } from '@/lib/memory'
import { relativeTime } from '@/lib/format'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import QueueError from './QueueError.vue'

const props = defineProps<{ projectId: string; enabled: boolean }>()

const queue = ref<MemoryQueue | null>(null)
const busy = ref<string | null>(null)

async function load() {
  try {
    queue.value = await api.memoryQueue(props.projectId)
  } catch (e) {
    toast.error((e as Error).message)
  }
}

// Refreshes often while distilling, while history backfill is on, or while there are pending/running records
const fast = computed(() => !!queue.value && (queue.value.distilling || queue.value.backfill.on || queue.value.items.some(i => i.state === 'queued' || i.state === 'running')))

// If the component closes while loading, no new timer is set
let timer: ReturnType<typeof setTimeout> | null = null
let alive = true
function schedule() {
  if (timer) clearTimeout(timer)
  timer = null
  if (!alive) return
  timer = setTimeout(async () => { await load(); schedule() }, fast.value ? 5000 : 30000)
}
watch(() => props.projectId, async () => { queue.value = null; await load(); schedule() }, { immediate: true })
watch(fast, schedule)
onBeforeUnmount(() => {
  alive = false
  if (timer) clearTimeout(timer)
  timer = null
})

type Group = 'running' | 'queued' | 'failed' | 'done'
const GROUPS: Group[] = ['running', 'queued', 'failed', 'done']
const groupOf = (s: QueueState): Group => (s === 'skipped' ? 'done' : s)
const groups = computed(() => GROUPS.map(g => ({ g, items: (queue.value?.items ?? []).filter(i => groupOf(i.state) === g) })).filter(x => x.items.length))

async function retry(i: MemoryQueueItem) {
  busy.value = i.jobId
  try {
    await api.retryDistill(props.projectId, i.jobId)
    toast.success(t('memory.queue.retried'))
    await load()
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = null
  }
}

async function backfill(action: 'start' | 'pause') {
  busy.value = 'backfill'
  try {
    queue.value = await api.memoryBackfill(props.projectId, action)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = null
  }
}

const tone: Record<Group, string> = {
  running: 'text-primary',
  queued: 'text-muted-foreground',
  failed: 'text-red-600 dark:text-red-400',
  done: 'text-green-700 dark:text-green-400',
}
defineExpose({ reload: load })
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <div class="flex items-start gap-2 border-b px-3 py-2.5 sm:px-4">
      <div class="min-w-0">
        <h2 class="flex items-center gap-1.5 text-sm font-semibold">
          {{ t('memory.queue.title') }}
          <span v-if="queue?.distilling" class="flex items-center gap-1 text-[11px] font-normal text-primary"><LoaderCircle class="size-3 animate-spin" />{{ t('memory.queue.distilling') }}</span>
        </h2>
        <p class="text-[11px] text-muted-foreground">{{ t('memory.queue.desc') }}</p>
      </div>
    </div>
    <div class="flex flex-wrap items-center gap-2 border-b px-3 py-2 text-xs sm:px-4">
      <div class="min-w-0 flex-1">
        <p class="font-medium">{{ t('memory.queue.backfill') }}</p>
        <p class="text-[11px] text-muted-foreground">
          {{ t('memory.queue.backfillDesc') }}
          <template v-if="queue?.backfill.on"> · {{ t('memory.queue.backfillRemaining', { n: queue.backfill.remaining }) }}</template>
        </p>
      </div>
      <Button
        v-if="queue?.backfill.on" variant="outline" size="sm" class="h-7 px-2 text-xs" :disabled="busy === 'backfill'" @click="backfill('pause')"
      ><Pause class="size-3" /> {{ t('memory.queue.backfillPause') }}</Button>
      <Button
        v-else variant="outline" size="sm" class="h-7 px-2 text-xs" :disabled="busy === 'backfill' || !enabled || !queue" @click="backfill('start')"
      ><Play class="size-3" /> {{ t('memory.queue.backfillStart') }}</Button>
    </div>
    <div v-if="!queue" class="space-y-2 p-3"><Skeleton class="h-8 w-full" /><Skeleton class="h-8 w-full" /></div>
    <p v-else-if="!queue.items.length" class="px-4 py-4 text-xs text-muted-foreground">{{ t('memory.queue.empty') }}</p>
    <div v-else class="max-h-[32rem] overflow-y-auto">
      <section v-for="grp in groups" :key="grp.g">
        <h3 class="sticky top-0 bg-card/95 px-3 py-1 text-[11px] font-medium backdrop-blur sm:px-4" :class="tone[grp.g]">
          {{ t(`memory.queue.groups.${grp.g}`) }} · {{ grp.items.length }}
        </h3>
        <ul class="divide-y">
          <li v-for="i in grp.items" :key="i.jobId" class="space-y-0.5 px-3 py-1.5 text-xs sm:px-4">
            <div class="flex items-center gap-1.5">
              <RouterLink :to="{ path: `/projects/${projectId}/jobs`, query: { job: i.jobId } }" class="font-mono text-[11px] text-primary hover:underline">{{ i.jobKey }}</RouterLink>
              <span class="min-w-0 flex-1 truncate">{{ i.title ?? t('memory.queue.deletedJob') }}</span>
              <span class="shrink-0 text-[10px] text-muted-foreground">{{ t(queueStateKey(i.state)) }}</span>
            </div>
            <p class="flex flex-wrap gap-x-2 text-[10px] text-muted-foreground">
              <span>{{ t(`memory.queue.sources.${i.source}`) }}</span>
              <span>{{ relativeTime(i.finishedAt ?? i.startedAt ?? i.queuedAt) }}</span>
              <span v-if="i.attempts">{{ t('memory.queue.attempts', { n: i.attempts }) }}</span>
              <span v-if="i.costUsd != null">${{ i.costUsd.toFixed(2) }}</span>
            </p>
            <p v-if="i.state === 'queued' && i.waitReason" class="text-[11px] text-amber-700 dark:text-amber-400">{{ t(waitReasonKey(i.waitReason)) }}</p>
            <div v-if="i.state === 'failed' || i.state === 'skipped'" class="flex items-start gap-2">
              <QueueError :item="i" />
              <Button v-if="i.state === 'failed'" variant="outline" size="sm" class="h-6 shrink-0 px-1.5 text-[11px]" :disabled="busy === i.jobId" @click="retry(i)">
                <RotateCcw class="size-3" /> {{ t('memory.queue.retry') }}
              </Button>
            </div>
          </li>
        </ul>
      </section>
    </div>
  </Card>
</template>
