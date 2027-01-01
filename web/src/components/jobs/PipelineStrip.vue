<script setup lang="ts">
// Analysis → Planning → Development → (Test) → (Chain) → Done strip; in development, breakdown by substep (dev/review/test)
import { computed } from 'vue'
import { t } from '@/i18n'
import type { Job, Phase, Stage } from '@/api'

const props = defineProps<{ jobs: Job[]; stages: Stage[]; selected?: string | null; stageFilter?: Stage | null }>()
const emit = defineEmits<{ select: [id: string]; filter: [stage: Stage | null] }>()

// Color: running → green, waiting for user action → yellow, others → gray
type Tone = 'running' | 'action' | 'idle'
const ACTION: Job['state'][] = ['question', 'approval', 'blocked', 'failed']
const toneOf = (j: Job): Tone => (j.state === 'running' ? 'running' : ACTION.includes(j.state) ? 'action' : 'idle')

const PHASES: Phase[] = ['dev', 'review', 'test']
// Grid by column count (Test and Chain are optional)
const GRID: Record<number, string> = { 5: 'min-w-[500px] grid-cols-5', 6: 'min-w-[600px] grid-cols-6', 7: 'min-w-[700px] grid-cols-7' }
const CIRCLE: Record<Tone, string> = {
  running: 'border-success bg-success-soft text-success ring-4 ring-success/10',
  action: 'border-warning bg-warning-soft text-warning ring-4 ring-warning/10',
  idle: 'bg-background text-muted-foreground',
}
const SUB: Record<Tone, string> = { running: 'text-success', action: 'text-warning', idle: 'text-muted-foreground' }
const CHIP: Record<Tone, string> = {
  running: 'bg-success/15 text-success hover:bg-success/25',
  action: 'bg-warning/15 text-warning hover:bg-warning/25',
  idle: 'bg-muted text-muted-foreground hover:text-foreground',
}

const columns = computed(() => props.stages.map((stage) => {
  const list = props.jobs.filter(j => j.stage === stage && (stage === 'done' || j.state !== 'done'))
  const running = list.filter(j => j.state === 'running').length
  const phases = stage === 'development'
    ? PHASES.map(p => ({ phase: p, n: list.filter(j => j.state === 'running' && j.phase === p).length })).filter(x => x.n)
    : []
  const action = list.filter(j => toneOf(j) === 'action').length
  const tone: Tone = running ? 'running' : action ? 'action' : 'idle'
  return { stage, list, running, action, tone, phases }
}))
</script>

<template>
  <div class="-mx-3 overflow-x-auto px-3 [scrollbar-width:none] sm:mx-0 sm:px-0">
    <ol class="relative grid rounded-xl border bg-card px-2 py-3 shadow-xs" :class="GRID[stages.length] ?? GRID[5]">
      <li
        v-for="(c, i) in columns" :key="c.stage" role="button" tabindex="0"
        class="relative flex cursor-pointer flex-col items-center rounded-lg px-1 py-1 text-center outline-none transition-colors hover:bg-accent/40 focus-visible:ring-2 focus-visible:ring-ring/50"
        :class="stageFilter === c.stage && 'bg-accent/50 ring-2 ring-primary/50 hover:bg-accent/50'"
        :aria-pressed="stageFilter === c.stage"
        :title="stageFilter === c.stage ? t('jobs.clearFilter') : t('jobs.filterStage')"
        @click="emit('filter', stageFilter === c.stage ? null : c.stage)"
        @keydown.enter.self="emit('filter', stageFilter === c.stage ? null : c.stage)"
      >
        <!-- connector line -->
        <span v-if="i < columns.length - 1" aria-hidden="true" class="absolute top-[18px] left-[calc(50%+16px)] h-px w-[calc(100%-32px)] bg-border" />
        <span
          class="relative grid size-7 place-items-center rounded-full border text-xs font-semibold tabular-nums transition-colors"
          :class="CIRCLE[c.tone]"
        >
          {{ c.list.length }}
          <span v-if="c.running" class="absolute -inset-1 animate-spin rounded-full border-2 border-transparent border-t-success/70 [animation-duration:2.4s]" />
        </span>
        <p class="mt-1.5 text-xs font-medium" :class="c.tone === 'idle' ? 'text-muted-foreground' : SUB[c.tone]">{{ t(`jobs.stages.${c.stage}`) }}</p>
        <p class="text-[11px]" :class="SUB[c.tone]">
          {{ c.running ? t('jobs.stageRunning', { n: c.running }) : c.action ? t('jobs.stageAction', { n: c.action }, c.action) : c.list.length ? (c.stage === 'done' ? t('jobs.stageCompleted') : t('jobs.stageWaiting')) : t('jobs.stageEmpty') }}
        </p>
        <div v-if="c.phases.length" class="mt-1 flex flex-wrap justify-center gap-0.5">
          <span v-for="p in c.phases" :key="p.phase" class="rounded bg-success/10 px-1 text-[10px] text-success">{{ t(`jobs.phases.${p.phase}`) }} {{ p.n }}</span>
        </div>
        <div class="mt-1.5 flex max-w-full flex-wrap justify-center gap-0.5">
          <button
            v-for="j in c.list.slice(0, 4)" :key="j.id" type="button"
            class="rounded px-1 font-mono text-[10px] tabular-nums transition-colors pointer-coarse:min-h-7 pointer-coarse:min-w-7 pointer-coarse:text-xs"
            :class="[
              CHIP[toneOf(j)],
              selected === j.id && 'ring-1 ring-primary',
            ]"
            @click.stop="emit('select', j.id)"
            @keydown.enter.stop
          >{{ j.key.split('-').pop() }}</button>
          <span v-if="c.list.length > 4" class="px-0.5 text-[10px] text-muted-foreground">+{{ c.list.length - 4 }}</span>
        </div>
      </li>
    </ol>
  </div>
</template>
