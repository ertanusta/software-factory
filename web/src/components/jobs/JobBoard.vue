<script setup lang="ts">
// Board: one column per stage. The user moves cards only out of the Backlog (into their first stage) and
// back into it; every drag has a button that does the same.
import { computed, nextTick, ref, watch } from 'vue'
import { Check, MessageCircleQuestion, Play, Undo2 } from 'lucide-vue-next'
import type { Job, PipelineSettings, Stage } from '@/api'
import { t } from '@/i18n'
import UnmergedLabel from './UnmergedLabel.vue'
import { joinMeta, relativeTime } from '@/lib/format'
import { stateLabel } from '@/lib/chain'
import { needsAnswer } from '@/lib/questions'
import { canBacklog, firstStage } from '@/lib/board'

const props = defineProps<{
  /** In display order */
  jobs: Job[]
  stages: Stage[]
  pipeline?: PipelineSettings
  selected?: string | null
  /** Ids of cards with a request on its way */
  busy: Set<string>
  dot: Record<Job['state'], string>
  /** The jobs are search results */
  searching?: boolean
}>()
const emit = defineEmits<{ select: [id: string]; start: [job: Job]; byHand: [job: Job]; toBacklog: [job: Job] }>()

/** Finished jobs pile up: the column starts with the latest ones */
const DONE_SHOWN = 15
const allDone = ref(false)
const columns = computed(() => props.stages.map((stage) => {
  const list = props.jobs.filter(j => j.stage === stage)
  if (stage === 'done') list.sort((a, b) => b.updatedAt.localeCompare(a.updatedAt))
  return { stage, shown: stage === 'done' && !allDone.value ? list.slice(0, DONE_SHOWN) : list, total: list.length }
}))

// The hits may be in a column that is not in view
const scroller = ref<HTMLElement | null>(null)
const firstHit = computed(() => (props.searching ? columns.value.find(c => c.total)?.stage : undefined))
watch(firstHit, async (stage) => {
  if (!stage) return
  await nextTick()
  const box = scroller.value
  const column = box?.querySelector<HTMLElement>(`[data-stage="${stage}"]`)
  if (!box || !column) return
  const left = column.getBoundingClientRect().left - box.getBoundingClientRect().left
  if (left < 0 || left + column.offsetWidth > box.clientWidth) box.scrollBy({ left, behavior: 'smooth' })
}, { immediate: true })

const target = (j: Job): Stage | null => (j.stage === 'backlog' ? firstStage(j) : canBacklog(j) ? 'backlog' : null)
const dragged = ref<Job | null>(null)
const over = ref<Stage | null>(null)
const dropStage = computed(() => (dragged.value ? target(dragged.value) : null))
function onDragStart(e: DragEvent, j: Job) {
  if (!target(j) || props.busy.has(j.id)) return e.preventDefault()
  dragged.value = j
  e.dataTransfer?.setData('text/plain', j.key)
  if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move'
}
function onDragOver(e: DragEvent, stage: Stage) {
  if (dropStage.value !== stage) return
  e.preventDefault()
  over.value = stage
}
function onLeave(e: DragEvent, stage: Stage) {
  if (over.value === stage && !(e.currentTarget as HTMLElement).contains(e.relatedTarget as Node | null)) over.value = null
}
function onDrop(e: DragEvent, stage: Stage) {
  const j = dragged.value
  end()
  if (!j || target(j) !== stage) return
  e.preventDefault()
  if (stage === 'backlog') emit('toBacklog', j)
  else emit('start', j)
}
function end() {
  dragged.value = null
  over.value = null
}
const meta = (j: Job) => joinMeta([j.stage === 'backlog' ? '' : stateLabel(j, props.pipeline), j.note, relativeTime(j.updatedAt)])
const act = 'touch-area relative flex outline-none focus-visible:ring-2 focus-visible:ring-ring/50 h-6 items-center gap-1 rounded px-1.5 text-[11px] font-medium transition-colors disabled:opacity-50 pointer-coarse:h-8 pointer-coarse:px-2 pointer-coarse:text-xs'
const quiet = 'text-muted-foreground hover:bg-accent hover:text-foreground'
</script>

<template>
  <div ref="scroller" class="overflow-x-auto pb-2" role="group" :aria-label="t('jobs.view.board')">
    <div class="flex min-w-max items-start gap-2">
      <section
        v-for="c in columns" :key="c.stage" :data-stage="c.stage" :aria-label="t(`jobs.stages.${c.stage}`)"
        class="flex w-52 flex-1 flex-col rounded-xl border bg-muted/40 p-1.5 transition-colors"
        :class="[dropStage === c.stage && 'border-dashed border-primary/60', over === c.stage && 'bg-brand-soft']"
        @dragover="onDragOver($event, c.stage)" @dragleave="onLeave($event, c.stage)" @drop="onDrop($event, c.stage)"
      >
        <h3 class="flex items-center gap-1.5 px-1 pb-1.5 text-xs font-medium">
          {{ t(`jobs.stages.${c.stage}`) }} <span class="font-normal text-muted-foreground tabular-nums">{{ c.total }}</span>
        </h3>
        <ul class="space-y-1.5">
          <li v-for="j in c.shown" :key="j.id">
            <div
              role="button" tabindex="0" :draggable="!!target(j)" :data-job="j.key" :data-row="j.id"
              class="w-full cursor-pointer rounded-lg border bg-card px-2 py-1.5 text-left shadow-xs transition-colors outline-none hover:border-primary/40 focus-visible:ring-2 focus-visible:ring-ring/50"
              :class="[selected === j.id && 'border-primary/50 ring-2 ring-primary/15', dragged?.id === j.id && 'opacity-50']"
              @click="emit('select', j.id)" @keydown.enter.self="emit('select', j.id)" @keydown.space.self.prevent="emit('select', j.id)"
              @dragstart="onDragStart($event, j)" @dragend="end"
            >
              <p class="flex items-center gap-1.5 text-[11px] text-muted-foreground">
                <span v-if="j.stage !== 'backlog'" class="size-2 shrink-0 rounded-full" :class="dot[j.state]" />
                <span class="font-mono">{{ j.key }}</span>
                <span v-if="j.priority === 'high'" class="rounded bg-destructive/10 px-1 text-[10px] text-destructive">{{ t('jobs.priorities.high') }}</span>
                <span v-if="j.slot" class="ml-auto rounded bg-primary px-1 font-mono text-[10px] font-semibold text-primary-foreground">{{ j.slot.slice(0, 2) }}</span>
              </p>
              <p class="mt-0.5 line-clamp-2 text-[13px] leading-snug break-words">{{ j.title }}</p>
              <p v-if="j.labels?.length" class="mt-1 flex flex-wrap gap-1">
                <span v-for="l in j.labels" :key="l" class="max-w-full truncate rounded bg-muted px-1 text-[10px] text-muted-foreground">{{ l }}</span>
              </p>
              <p class="mt-0.5 truncate text-[11px] text-muted-foreground" :title="j.note">{{ meta(j) }}</p>
              <UnmergedLabel :job="j" />
              <div v-if="j.stage === 'backlog' || canBacklog(j) || needsAnswer(j)" class="mt-1 flex flex-wrap items-center gap-1 pointer-coarse:gap-3">
                <template v-if="j.stage === 'backlog'">
                  <button type="button" :class="act" class="bg-primary/10 text-primary hover:bg-primary/20" :disabled="busy.has(j.id)" :aria-label="`${t('jobs.card.start')}: ${j.key}`" @click.stop="emit('start', j)"><Play class="size-3" /> {{ t('jobs.card.start') }}</button>
                  <button type="button" :class="[act, quiet]" :disabled="busy.has(j.id)" :aria-label="`${t('jobs.card.byHand')}: ${j.key}`" @click.stop="emit('byHand', j)"><Check class="size-3" /> {{ t('jobs.card.byHand') }}</button>
                </template>
                <button v-else-if="canBacklog(j)" type="button" :class="[act, quiet]" :disabled="busy.has(j.id)" :aria-label="`${t('jobs.card.toBacklog')}: ${j.key}`" @click.stop="emit('toBacklog', j)"><Undo2 class="size-3" /> {{ t('jobs.card.toBacklog') }}</button>
                <span v-else class="flex items-center gap-1 text-[11px] text-warning"><MessageCircleQuestion class="size-3" /> {{ t('jobs.answer') }}</span>
              </div>
            </div>
          </li>
        </ul>
        <p v-if="!c.total" class="px-1 pb-1 text-[11px] text-muted-foreground">{{ t('jobs.stageEmpty') }}</p>
        <button v-if="c.total > c.shown.length" type="button" class="mt-1.5 h-7 rounded text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground pointer-coarse:h-9" @click="allDone = true">{{ t('jobs.view.showAll', { n: c.total }) }}</button>
      </section>
    </div>
  </div>
</template>
