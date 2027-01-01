<script setup lang="ts">
// New job: started at once (by default with the analysis, whose agent reads the code and asks questions) or
// kept in the Backlog, where a title is enough.
import { computed, nextTick, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { toast } from 'vue-sonner'
import { CornerDownLeft, Inbox, LoaderCircle, Play } from 'lucide-vue-next'
import { api, type Job } from '@/api'
import { t } from '@/i18n'
import { firstStage, requirementOf, type JobDraft } from '@/lib/board'
import { usageHolds } from '@/lib/usage'
import { useNow } from '@/composables/useNow'
import { appState } from '@/stores/app'
import { announceStart, jobsState, upsertJob } from '@/stores/jobs'
import { newJob, newJobTyped } from '@/stores/drafts'
import { Button } from '@/components/ui/button'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'
import JobFields from './JobFields.vue'

const open = defineModel<boolean>('open', { default: false })
const emit = defineEmits<{ created: [job: Job] }>()

const route = useRoute()
const project = computed(() => appState.projects.find(p => p.id === route.params.id))
const repoNames = computed(() => project.value?.git.repos.map(r => r.name) ?? [])

// ---------- form ----------
const empty = (): JobDraft => ({
  kind: 'feature', priority: 'normal', title: '', text: '', criteria: [''], repos: [...repoNames.value], labels: [],
  runAnalysis: project.value?.pipeline.runAnalysis !== false, runPlanning: project.value?.pipeline.runPlanning !== false,
})
// Closing the dialog keeps what was typed (`stores/drafts`)
const draft = computed({ get: () => (newJob.draft ??= empty()), set: (v) => { newJob.draft = v } })
function reset() {
  newJob.projectId = (route.params.id as string | undefined) ?? ''
  newJob.draft = empty()
  tried.value = false
}
/** Start was pressed with something missing */
const tried = ref(false)
/** Which of the two buttons is at work */
const busy = ref<'backlog' | 'start' | null>(null)

const now = useNow(30000)
const usageHeld = computed(() => usageHolds(appState.usage, appState.settings?.usageHoldPercent ?? 0, now.value))

watch(open, (v) => { if (v && (!newJobTyped() || newJob.projectId !== route.params.id)) reset() }, { immediate: true, flush: 'sync' })

const hasTitle = computed(() => !!draft.value.title.trim())
/** What a start still needs: name and id of the field */
const missing = computed(() => [
  ...(hasTitle.value ? [] : [{ name: t('jobs.new.titleLabel'), id: 'nj-title' }]),
  ...(draft.value.text.trim() ? [] : [{ name: t('jobs.new.requirement'), id: 'nj-text' }]),
  ...(draft.value.repos.length || !repoNames.value.length ? [] : [{ name: t('jobs.new.repos'), id: 'nj-repos' }]),
])
const valid = computed(() => !missing.value.length)
const freeSlot = computed(() => jobsState.slots.find(s => !s.lease) ?? null)
const hint = computed(() => {
  if (!valid.value) return t('jobs.new.missing', { fields: missing.value.map(m => m.name).join(', ') })
  if (usageHeld.value) return t('jobs.new.usageHeld')
  const first = firstStage(draft.value)
  if (first === 'planning') return t('jobs.new.planningFirst')
  if (first === 'development') return t('jobs.new.developmentFirst')
  return freeSlot.value ? t('jobs.new.slotFree', { id: freeSlot.value.id }) : t('jobs.new.slotNone')
})

async function submit(backlog: boolean) {
  const pid = jobsState.projectId ?? (route.params.id as string)
  if (busy.value || !pid) return
  if (backlog ? !hasTitle.value : !valid.value) {
    tried.value = true
    await nextTick()
    return document.getElementById(missing.value[0]!.id)?.focus()
  }
  busy.value = backlog ? 'backlog' : 'start'
  const d = draft.value
  try {
    const job = await api.createJob(pid, {
      title: d.title.trim(), kind: d.kind, priority: d.priority, requirement: requirementOf(d), labels: [...d.labels],
      runAnalysis: d.runAnalysis, runPlanning: d.runPlanning, backlog,
    })
    upsertJob(job)
    open.value = false
    reset()
    if (backlog) toast.success(t('jobs.toast.added', { key: job.key }))
    else {
      emit('created', job)
      await announceStart(job.id, t('jobs.toast.begun'))
    }
  } catch (e) {
    // The form stays filled; the user fixes it and retries
    toast.error((e as Error).message)
  } finally {
    busy.value = null
  }
}
function onKey(e: KeyboardEvent) {
  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); submit(false) }
}
</script>

<template>
  <ResponsiveDialog v-model:open="open" wide :title="t('jobs.new.title')" :description="t('jobs.new.desc')" focus="nj-title">
    <form class="flex min-h-0 flex-1 flex-col" @submit.prevent="submit(false)" @keydown="onKey">
      <div class="min-h-0 flex-1 overflow-y-auto px-5 pb-4">
        <JobFields v-model="draft" prefix="nj" :repo-names="repoNames" />
      </div>

      <!-- Bottom bar -->
      <div class="flex flex-wrap items-center gap-2 border-t bg-card px-5 py-2.5 pb-[max(0.625rem,env(safe-area-inset-bottom))]">
        <p class="min-w-0 flex-1 text-[11px] max-sm:basis-full" :class="tried && !valid ? 'text-destructive' : 'text-muted-foreground'" aria-live="polite">
          {{ hint }}
          <button v-if="newJobTyped()" type="button" class="touch-area relative ml-1 rounded text-primary outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring/50" @click="reset">{{ t('jobs.new.clear') }}</button>
        </p>
        <Button type="button" variant="outline" size="sm" class="h-8 max-sm:flex-1 pointer-coarse:h-9" :disabled="!!busy" @click="submit(true)">
          <LoaderCircle v-if="busy === 'backlog'" class="size-3.5 animate-spin" /><Inbox v-else class="size-3.5" /> {{ t('jobs.new.addToBacklog') }}
        </Button>
        <Button type="submit" size="sm" class="h-8 max-sm:flex-1 pointer-coarse:h-9" :disabled="!!busy">
          <LoaderCircle v-if="busy === 'start'" class="size-3.5 animate-spin" /><Play v-else class="size-3.5" /> {{ t('jobs.new.start') }}
          <kbd class="ml-0.5 hidden items-center gap-0.5 rounded bg-primary-foreground/15 px-1 font-sans text-[10px] lg:inline-flex">⌘<CornerDownLeft class="size-2.5" /></kbd>
        </Button>
      </div>
    </form>
  </ResponsiveDialog>
</template>
