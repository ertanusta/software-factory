<script setup lang="ts">
// Memory health: status counters, last 30 days' measurement and retired notes (restore)
import { ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { api, type MemoryHealth, type MemoryNote, type NoteStatus } from '@/api'
import { t } from '@/i18n'
import { formatPercent } from '@/lib/format'
import { NOTE_STATUSES, STATUS_TONE, statusLabelKey } from '@/lib/memory'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import NoteRow from './NoteRow.vue'

const props = defineProps<{ projectId: string }>()
const emit = defineEmits<{ changed: [] }>()
const health = ref<MemoryHealth | null>(null)

async function load() {
  try {
    health.value = await api.memoryHealth(props.projectId)
  } catch (e) {
    toast.error((e as Error).message)
  }
}
watch(() => props.projectId, load, { immediate: true })

async function restore(n: MemoryNote) {
  try {
    await api.restoreNote(props.projectId, n.id)
    toast.success(t('memory.health.restored'))
    await load()
    emit('changed')
  } catch (e) {
    toast.error((e as Error).message)
  }
}

const rate = (r: number | null) => (r == null ? '—' : formatPercent(Math.round(r * 100)))
const count = (s: NoteStatus) => health.value?.counts[s] ?? 0
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <div class="border-b px-3 py-2.5 sm:px-4">
      <h2 class="text-sm font-semibold">{{ t('memory.health.title') }}</h2>
      <p class="text-[11px] text-muted-foreground">{{ t('memory.health.desc') }}</p>
    </div>
    <div v-if="!health" class="space-y-2 p-3"><Skeleton class="h-10 w-full" /><Skeleton class="h-24 w-full" /></div>
    <template v-else>
      <dl class="grid grid-cols-2 gap-px border-b bg-border sm:grid-cols-4">
        <div v-for="s in NOTE_STATUSES" :key="s" class="bg-card px-3 py-2">
          <dt class="text-[11px]"><span class="rounded border px-1.5 py-px text-[10px]" :class="STATUS_TONE[s]">{{ t(statusLabelKey(s)) }}</span></dt>
          <dd class="mt-1 text-lg font-semibold tabular-nums">{{ count(s) }}</dd>
        </div>
      </dl>
      <p class="flex flex-wrap gap-x-4 gap-y-1 border-b px-3 py-2 text-xs sm:px-4">
        <span>{{ t('memory.health.total') }}: <b class="tabular-nums">{{ health.metrics.total }}</b></span>
        <span>{{ t('memory.health.shown30') }}: <b class="tabular-nums">{{ health.metrics.shown30 }}</b></span>
        <span>{{ t('memory.health.usefulRate') }}: <b class="tabular-nums">{{ rate(health.metrics.usefulRate) }}</b>
          <span v-if="health.metrics.usefulRate != null" class="text-muted-foreground"> ({{ health.metrics.useful30 }}/{{ health.metrics.useful30 + health.metrics.irrelevant30 }})</span>
        </span>
      </p>
      <h3 class="px-3 pt-2 text-xs font-medium sm:px-4">{{ t('memory.health.withdrawn') }}</h3>
      <p v-if="!health.withdrawn.length" class="px-3 py-2 text-xs text-muted-foreground sm:px-4">{{ t('memory.health.withdrawnEmpty') }}</p>
      <div v-else class="max-h-[32rem] divide-y overflow-y-auto">
        <NoteRow v-for="n in health.withdrawn" :key="n.id" :note="n" :project-id="projectId" restorable @restore="restore" />
      </div>
    </template>
  </Card>
</template>
