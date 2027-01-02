<script setup lang="ts">
// The card of a job: in the Backlog everything can be edited and the job is started or closed here;
// later the title, type, priority, labels and notes, and the choices of stages that have not started.
import { computed, nextTick, onMounted, ref, useTemplateRef, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Check, LoaderCircle, Play, RotateCcw, Undo2 } from 'lucide-vue-next'
import { api, type Job } from '@/api'
import { t } from '@/i18n'
import { appState } from '@/stores/app'
import { announceStart, upsertJob } from '@/stores/jobs'
import { draftFor, dropDraft, loadNotes, lockedFields, notesChanged, saveDraft, saveFirst } from '@/stores/drafts'
import { canBacklog, canChooseAnalysis, canChoosePlanning, draftOf } from '@/lib/board'
import { changedFields, rebase, resolve, type Field } from '@/lib/draft'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import JobFields from './JobFields.vue'

const props = defineProps<{ job: Job }>()

const repoNames = computed(() => appState.projects.find(p => p.id === props.job.projectId)?.git.repos.map(r => r.name) ?? [])
const inBacklog = computed(() => props.job.stage === 'backlog')

// ---------- draft ----------
const draft = ref(draftFor(props.job))
/** Changed here and elsewhere, to different values */
const both = ref<Field[]>([])
function refresh() {
  draft.value = draftFor(props.job)
  both.value = rebase(draft.value, draftOf(props.job))
}
watch(() => props.job, refresh, { immediate: true })
const locked = computed(() => lockedFields(props.job))
const conflicts = computed(() => both.value.filter(f => !locked.value.includes(f)))
const conflictBox = useTemplateRef<HTMLElement>('conflictBox')
// It is at the top of the form, the button that reveals it at the bottom
watch(() => conflicts.value.length + (draft.value.otherNotes === null ? 0 : 1), async (n, before) => {
  if (n <= before) return
  await nextTick()
  conflictBox.value?.scrollIntoView({ block: 'nearest', behavior: 'smooth' })
})
const changes = computed(() => changedFields(draft.value))
/** Typed, but the job has moved on and it can no longer be saved */
const stuck = computed(() => changes.value.filter(f => locked.value.includes(f)))
const notesDirty = computed(() => notesChanged(draft.value))
const savable = computed(() => notesDirty.value || changes.value.length > stuck.value.length)

const names = computed<Record<Field, string>>(() => ({
  title: t('jobs.new.titleLabel'), kind: t('jobs.new.kind'), priority: t('jobs.new.priority'), text: t('jobs.new.requirement'),
  criteria: t('jobs.new.criteria'), repos: t('jobs.new.repos'), labels: t('jobs.card.labels'),
  runAnalysis: t('jobs.stages.analysis'), runPlanning: t('jobs.stages.planning'),
}))
function shown(f: Field, d = draftOf(props.job)): string {
  const v = d[f]
  if (f === 'kind') return t(`jobs.kinds.${d.kind}`)
  if (f === 'priority') return t(`jobs.priorities.${d.priority}`)
  if (typeof v === 'boolean') return t(v ? 'jobs.card.on' : 'jobs.card.off')
  return (Array.isArray(v) ? v.join(', ') : v).trim() || t('jobs.card.empty')
}
function choose(f: Field, mine: boolean) {
  resolve(draft.value, draftOf(props.job), f, mine)
  refresh()
}
function chooseNotes(mine: boolean) {
  const d = draft.value
  d.stored = d.otherNotes ?? ''
  if (!mine) d.notes = d.stored
  d.otherNotes = null
}
function drop(fields: Field[]) {
  for (const f of fields) resolve(draft.value, draftOf(props.job), f, false)
}
function discard() {
  dropDraft(props.job.id)
  refresh()
  readNotes()
}
async function copyStuck() {
  try {
    await navigator.clipboard.writeText(stuck.value.map(f => shown(f, draft.value.draft)).join('\n\n'))
    toast.success(t('jobs.card.copied'))
  } catch {
    toast.error(t('jobs.card.copyFailed'))
  }
}

// The user's own notes come from their own endpoint. Until they have loaded there is no field and nothing to save.
const notesFailed = ref(false)
async function readNotes() {
  try {
    await loadNotes(props.job)
    notesFailed.value = false
  } catch {
    notesFailed.value = draft.value.stored === null
  }
}
onMounted(readNotes)

// ---------- actions ----------
const busy = ref(false)
async function run(fn: () => Promise<Job>, done: (j: Job) => unknown) {
  if (busy.value) return
  busy.value = true
  try {
    const j = await fn()
    upsertJob(j)
    await done(j)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    refresh()
    busy.value = false
  }
}
const ok = (msg: string) => () => toast.success(msg)
const ids = () => [props.job.projectId, props.job.id] as const
const save = () => run(() => saveDraft(props.job), () => (stuck.value.length ? toast.warning(t('jobs.card.partlySaved')) : toast.success(t('jobs.toast.saved'))))
const start = () => run(() => saveFirst(props.job, () => api.startJob(...ids())), j => announceStart(j.id, t('jobs.toast.begun')))
const byHand = () => run(() => saveFirst(props.job, () => api.moveJob(...ids(), 'done')), ok(t('jobs.toast.byHand')))
const toBacklog = () => run(() => saveFirst(props.job, () => api.moveJob(...ids(), 'backlog')), ok(t('jobs.toast.backlog')))
const link = 'shrink-0 rounded text-primary outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring/50 pointer-coarse:py-1.5'
const btn = 'h-7 px-2 text-xs max-sm:flex-1 pointer-coarse:h-9'
</script>

<template>
  <form class="flex h-full min-h-0 flex-col" data-drafts @submit.prevent="savable && draft.draft.title.trim() && save()">
    <div class="min-h-0 flex-1 overflow-y-auto px-3 py-3 sm:px-4">
      <div v-if="conflicts.length || draft.otherNotes !== null" ref="conflictBox" role="alert" class="mb-3 rounded-lg border border-warning/40 bg-warning/5 px-3 py-2 text-xs" data-testid="conflict">
        <p class="font-medium text-warning">{{ t('jobs.card.conflict') }}</p>
        <ul class="mt-1 space-y-1">
          <li v-for="f in conflicts" :key="f" class="flex flex-wrap items-baseline gap-x-2">
            <span class="min-w-0 flex-1 basis-48 break-words"><span class="text-muted-foreground">{{ names[f] }}:</span> <span class="line-clamp-4 whitespace-pre-wrap">{{ shown(f) }}</span></span>
            <span class="flex gap-3">
              <button type="button" :class="link" @click="choose(f, true)">{{ t('jobs.card.keepMine') }}</button>
              <button type="button" :class="link" @click="choose(f, false)">{{ t('jobs.card.takeTheirs') }}</button>
            </span>
          </li>
          <li v-if="draft.otherNotes !== null" class="flex flex-wrap items-baseline gap-x-2">
            <span class="min-w-0 flex-1 basis-48 break-words"><span class="text-muted-foreground">{{ t('jobs.card.notes') }}:</span> <span class="line-clamp-4 whitespace-pre-wrap">{{ draft.otherNotes || t('jobs.card.empty') }}</span></span>
            <span class="flex gap-3">
              <button type="button" :class="link" @click="chooseNotes(true)">{{ t('jobs.card.keepMine') }}</button>
              <button type="button" :class="link" @click="chooseNotes(false)">{{ t('jobs.card.takeTheirs') }}</button>
            </span>
          </li>
        </ul>
      </div>
      <div v-if="stuck.length" role="alert" class="mb-3 rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs" data-testid="stuck">
        <p class="break-words">{{ t('jobs.card.stuck', { fields: stuck.map(f => names[f]).join(', ') }) }}</p>
        <div class="mt-1 flex gap-3">
          <button type="button" :class="link" @click="copyStuck">{{ t('jobs.card.copyText') }}</button>
          <button type="button" :class="link" @click="drop(stuck)">{{ t('jobs.card.discard') }}</button>
        </div>
      </div>
      <JobFields
        v-model="draft.draft" prefix="jc" :repo-names="repoNames"
        :request="inBacklog ? 'edit' : job.byHand ? 'locked' : 'hidden'" :choices="!job.byHand"
        :analysis-locked="!canChooseAnalysis(job)" :planning-locked="!canChoosePlanning(job)"
      >
        <div class="space-y-1">
          <div class="flex items-baseline justify-between gap-2">
            <Label for="jc-notes" class="text-xs">{{ t('jobs.card.notes') }}</Label>
            <span class="text-[11px] text-muted-foreground">{{ t('jobs.card.notesHint') }}</span>
          </div>
          <p v-if="notesFailed" class="flex items-center gap-2 rounded-md border border-dashed px-3 py-2 text-xs text-muted-foreground">
            {{ t('jobs.card.notesFailed') }}
            <button type="button" class="touch-area relative text-primary hover:underline" @click="readNotes">{{ t('common.retry') }}</button>
          </p>
          <textarea
            v-else id="jc-notes" v-model="draft.notes" rows="3" maxlength="20000" :disabled="draft.stored === null"
            class="block w-full resize-y rounded-md border bg-background px-3 py-2 text-base leading-relaxed outline-none focus-visible:border-primary/50 focus-visible:ring-2 focus-visible:ring-primary/10 disabled:opacity-70 sm:text-[13px]"
          />
        </div>
      </JobFields>
    </div>
    <div class="flex flex-wrap items-center gap-1.5 border-t bg-card px-3 py-2 pb-[max(0.5rem,env(safe-area-inset-bottom))] sm:px-4">
      <p class="min-w-0 flex-1 truncate text-[11px] text-muted-foreground max-sm:hidden">{{ changes.length || notesDirty ? t('jobs.card.unsaved') : inBacklog ? t('jobs.card.backlogHint') : '' }}</p>
      <Button v-if="savable" type="button" variant="ghost" size="sm" class="h-7 px-2 text-xs text-muted-foreground pointer-coarse:h-9" :disabled="busy" :aria-label="t('jobs.card.discard')" :title="t('jobs.card.discard')" @click="discard"><RotateCcw class="size-3.5 sm:hidden" /><span class="max-sm:hidden">{{ t('jobs.card.discard') }}</span></Button>
      <Button v-if="inBacklog" type="button" variant="outline" size="sm" :class="btn" :disabled="busy || !draft.draft.title.trim()" @click="byHand"><Check class="size-3.5" /> {{ t('jobs.card.byHand') }}</Button>
      <Button v-else-if="canBacklog(job)" type="button" variant="outline" size="sm" :class="btn" :disabled="busy || !draft.draft.title.trim()" @click="toBacklog"><Undo2 class="size-3.5" /> {{ t('jobs.card.toBacklog') }}</Button>
      <Button type="submit" :variant="inBacklog ? 'outline' : 'default'" size="sm" :class="btn" :disabled="busy || !savable || !draft.draft.title.trim()">{{ t('common.save') }}</Button>
      <Button v-if="inBacklog" type="button" size="sm" :class="btn" :disabled="busy || !draft.draft.title.trim()" @click="start">
        <LoaderCircle v-if="busy" class="size-3.5 animate-spin" /><Play v-else class="size-3.5" /> {{ t('jobs.card.start') }}
      </Button>
    </div>
  </form>
</template>
