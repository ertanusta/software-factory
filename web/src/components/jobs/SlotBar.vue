<script setup lang="ts">
// Parallel development slots: status, job key, elapsed/remaining time and total cost
import { computed, ref } from 'vue'
import { TriangleAlert } from 'lucide-vue-next'
import { t } from '@/i18n'
import { formatCost } from '@/lib/format'
import { useNow } from '@/composables/useNow'
import type { Job, SlotView } from '@/api'
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import ReleaseSlotDialog from './ReleaseSlotDialog.vue'
import UsageMeter from './UsageMeter.vue'

const props = defineProps<{ slots: SlotView[]; jobs: Job[]; cost: number; selected?: string | null }>()
const emit = defineEmits<{ select: [jobId: string] }>()

const now = useNow(15000)
const free = computed(() => props.slots.filter(s => !s.lease).length)
const releasing = ref<string | null>(null)
const releaseOpen = ref(false)

const elapsedMin = (s: SlotView) => (s.lease ? Math.max(0, Math.floor((now.value - new Date(s.lease.acquiredAt).getTime()) / 60000)) : 0)
const leftMin = (s: SlotView) => (s.maxMinutes ? s.maxMinutes - elapsedMin(s) : null)
const jobOf = (s: SlotView) => props.jobs.find(j => j.id === s.lease?.jobId)

function cls(s: SlotView) {
  const st = s.lease?.status
  if (!st) return 'border border-dashed border-primary/50 text-primary'
  if (s.lease?.held || st === 'stale') return 'bg-warning text-white'
  if (st === 'preparing' || st === 'releasing') return 'animate-pulse bg-primary/70 text-primary-foreground'
  if (st === 'ready') return 'border border-primary bg-brand-soft text-primary'
  return 'bg-primary text-primary-foreground'
}
function tip(s: SlotView) {
  if (!s.lease) return `${s.name} · ${t('jobs.slotEmpty')}`
  const base = `${s.name} · ${s.lease.taskKey ?? s.lease.jobKey} ${jobOf(s)?.title ?? ''} · ${t(`jobs.slotStatus.${s.lease.status}`)}`
  return s.lease.held ? `${base} · ${t('jobs.slotHeld', { reason: s.lease.held })}` : base
}
function release(id: string) {
  releasing.value = id
  releaseOpen.value = true
}
</script>

<template>
  <div class="flex flex-wrap items-center gap-x-4 gap-y-2 text-xs">
    <UsageMeter />
    <div class="flex items-center gap-1.5 text-muted-foreground">
      {{ t('jobs.totalCost') }} <span class="tabular-nums text-foreground">{{ formatCost(cost) }}</span>
    </div>
    <div class="flex flex-wrap items-center gap-1.5">
      <span class="text-muted-foreground">{{ t('jobs.slots') }}</span>
      <template v-for="s in slots" :key="s.id">
        <DropdownMenu v-if="s.lease">
          <DropdownMenuTrigger as-child>
            <button
              type="button" :title="tip(s)"
              class="grid size-6 place-items-center rounded-md font-mono text-[11px] font-semibold transition-all hover:brightness-110"
              :class="[cls(s), selected && s.lease.jobId === selected && 'ring-2 ring-primary/40 ring-offset-1 ring-offset-background']"
            >{{ s.id.slice(0, 2) }}</button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" class="w-56">
            <p v-if="s.lease.held" class="flex items-start gap-1 px-2 py-1.5 text-[11px] text-warning"><TriangleAlert class="mt-0.5 size-3 shrink-0" /> <span class="break-words">{{ t('jobs.slotHeld', { reason: s.lease.held }) }}</span></p>
            <DropdownMenuItem class="text-xs" @select="emit('select', s.lease.jobId)">{{ s.lease.jobKey }} · {{ t('jobs.openJob') }}</DropdownMenuItem>
            <DropdownMenuItem class="text-xs text-destructive focus:text-destructive" @select="release(s.id)">{{ t('jobs.releaseSlot') }}</DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
        <span
          v-else :title="tip(s)"
          class="grid size-6 place-items-center rounded-md font-mono text-[11px] font-semibold" :class="cls(s)"
        >{{ s.id.slice(0, 2) }}</span>
        <span v-if="s.lease" class="-ml-0.5 mr-1 text-[11px] tabular-nums" :class="s.lease.held || s.lease.status === 'stale' || (leftMin(s) ?? 1) <= 0 ? 'text-warning' : 'text-muted-foreground'">
          <span class="font-mono">{{ s.lease.taskKey ? s.lease.taskKey.split('-').slice(1).join('-') : s.lease.jobKey.split('-').pop() }}</span>
          · {{ t('jobs.slotElapsed', { n: elapsedMin(s) }) }}<template v-if="leftMin(s) !== null">
            · {{ (leftMin(s) ?? 0) > 0 ? t('jobs.slotLeft', { n: leftMin(s) }) : t('jobs.slotOverdue') }}</template>
          <template v-if="s.lease.status === 'stale'"> · {{ t('jobs.slotStatus.stale') }}</template>
          <span v-if="s.lease.held" class="ml-1 rounded border border-warning/40 bg-warning/10 px-1 text-[10px] text-warning" :title="t('jobs.slotHeld', { reason: s.lease.held })">{{ t('jobs.slotHeldShort') }}</span>
        </span>
      </template>
      <span v-if="free" class="text-primary">{{ t('jobs.slotsFree', { n: free }) }}</span>
    </div>
    <ReleaseSlotDialog v-model:open="releaseOpen" :slot-id="releasing" />
  </div>
</template>
