<script setup lang="ts">
// The card of a job: in the Backlog everything can be edited and the job is started or closed here;
// later the title, type, priority, labels and notes, and the choices of stages that have not started.
import { computed, onActivated, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Check, LoaderCircle, Play, Undo2 } from 'lucide-vue-next'
import { api, type Job, type UpdateJobInput } from '@/api'
import { t } from '@/i18n'
import { appState } from '@/stores/app'
import { upsertJob } from '@/stores/jobs'
import { canBacklog, canChooseAnalysis, canChoosePlanning, draftOf, requirementOf, type JobDraft } from '@/lib/board'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import JobFields from './JobFields.vue'

const props = defineProps<{ job: Job }>()

const repoNames = computed(() => appState.projects.find(p => p.id === props.job.projectId)?.git.repos.map(r => r.name) ?? [])
const inBacklog = computed(() => props.job.stage === 'backlog')
const norm = (d: JobDraft) => JSON.stringify({ ...d, ...requirementOf(d), title: d.title.trim() })
const differs = (a: unknown, b: unknown) => JSON.stringify(a) !== JSON.stringify(b)
const draft = ref(draftOf(props.job))
/** What the form was last filled with */
let base = draftOf(props.job)
const dirty = computed(() => norm(draft.value) !== norm(draftOf(props.job)))
// Changes from the server come in as long as nothing is being edited here
watch(() => props.job, (j) => {
  const untouched = norm(draft.value) === norm(base)
  base = draftOf(j)
  if (untouched) draft.value = draftOf(j)
})

// The user's own notes come from their own endpoint. Until they have loaded there is no field and nothing to save.
const stored = ref<string | null>(null)
const notes = ref('')
const notesFailed = ref(false)
const notesDirty = computed(() => stored.value !== null && notes.value !== stored.value)
async function loadNotes() {
  if (notesDirty.value) return
  try {
    const { text } = await api.userNotes(props.job.projectId, props.job.id)
    notesFailed.value = false
    // Typed while the answer was on its way: keep that
    if (notesDirty.value) return
    stored.value = text
    notes.value = text
  } catch {
    notesFailed.value = stored.value === null
  }
}
// Also runs at the first mount (the panel is kept alive)
onActivated(loadNotes)

const changed = computed(() => dirty.value || notesDirty.value)
const busy = ref(false)
async function run(fn: () => Promise<Job>, okMsg: string) {
  if (busy.value) return
  busy.value = true
  try {
    upsertJob(await fn())
    toast.success(okMsg)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}
/** Only what differs is sent: a choice or a request that can no longer change must not block the rest */
function patch(): UpdateJobInput {
  const d = draft.value
  const j = draftOf(props.job)
  const out: UpdateJobInput = {}
  if (d.title.trim() !== j.title) out.title = d.title.trim()
  if (d.kind !== j.kind) out.kind = d.kind
  if (d.priority !== j.priority) out.priority = d.priority
  if (differs(d.labels, j.labels)) out.labels = [...d.labels]
  if (d.runAnalysis !== j.runAnalysis) out.runAnalysis = d.runAnalysis
  if (d.runPlanning !== j.runPlanning) out.runPlanning = d.runPlanning
  if (inBacklog.value && differs(requirementOf(d), requirementOf(j))) out.requirement = requirementOf(d)
  return out
}
async function write(): Promise<Job> {
  if (notesDirty.value) {
    const text = notes.value
    await api.saveUserNotes(props.job.projectId, props.job.id, text)
    stored.value = text
  }
  if (!dirty.value) return props.job
  const saved = await api.updateJob(props.job.projectId, props.job.id, patch())
  base = draftOf(saved)
  draft.value = draftOf(saved)
  upsertJob(saved)
  return saved
}
/** Saves what was typed first, so the step works with it */
const step = (fn: () => Promise<Job>, okMsg: string) => run(async () => { await write(); return fn() }, okMsg)
const ids = () => [props.job.projectId, props.job.id] as const
const save = () => run(write, t('jobs.toast.saved'))
const start = () => step(() => api.startJob(...ids()), t('jobs.toast.begun'))
const byHand = () => step(() => api.moveJob(...ids(), 'done'), t('jobs.toast.byHand'))
const toBacklog = () => step(() => api.moveJob(...ids(), 'backlog'), t('jobs.toast.backlog'))
const btn = 'h-7 px-2 text-xs max-sm:flex-1 pointer-coarse:h-9'
</script>

<template>
  <form class="flex h-full min-h-0 flex-col" @submit.prevent="changed && draft.title.trim() && save()">
    <div class="min-h-0 flex-1 overflow-y-auto px-3 py-3 sm:px-4">
      <JobFields
        v-model="draft" prefix="jc" :repo-names="repoNames"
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
            <button type="button" class="touch-area relative text-primary hover:underline" @click="loadNotes">{{ t('common.retry') }}</button>
          </p>
          <textarea
            v-else id="jc-notes" v-model="notes" rows="3" maxlength="20000" :disabled="stored === null"
            class="block w-full resize-y rounded-md border bg-background px-3 py-2 text-base leading-relaxed outline-none focus-visible:border-primary/50 focus-visible:ring-2 focus-visible:ring-primary/10 disabled:opacity-70 sm:text-[13px]"
          />
        </div>
      </JobFields>
    </div>
    <div class="flex flex-wrap items-center gap-1.5 border-t bg-card px-3 py-2 pb-[max(0.5rem,env(safe-area-inset-bottom))] sm:px-4">
      <p class="min-w-0 flex-1 truncate text-[11px] text-muted-foreground max-sm:hidden">{{ changed ? t('jobs.card.unsaved') : inBacklog ? t('jobs.card.backlogHint') : '' }}</p>
      <Button v-if="inBacklog" type="button" variant="outline" size="sm" :class="btn" :disabled="busy || !draft.title.trim()" @click="byHand"><Check class="size-3.5" /> {{ t('jobs.card.byHand') }}</Button>
      <Button v-else-if="canBacklog(job)" type="button" variant="outline" size="sm" :class="btn" :disabled="busy || !draft.title.trim()" @click="toBacklog"><Undo2 class="size-3.5" /> {{ t('jobs.card.toBacklog') }}</Button>
      <Button type="submit" :variant="inBacklog ? 'outline' : 'default'" size="sm" :class="btn" :disabled="busy || !changed || !draft.title.trim()">{{ t('common.save') }}</Button>
      <Button v-if="inBacklog" type="button" size="sm" :class="btn" :disabled="busy || !draft.title.trim()" @click="start">
        <LoaderCircle v-if="busy" class="size-3.5 animate-spin" /><Play v-else class="size-3.5" /> {{ t('jobs.card.start') }}
      </Button>
    </div>
  </form>
</template>
