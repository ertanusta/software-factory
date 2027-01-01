<script setup lang="ts">
// Panel of the selected job: analysis, chat, slot app, summary, plan (tasks), event history
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { ArrowLeftRight, Check, ChevronDown, ChevronRight, Circle, CircleCheck, CircleDot, CircleX, ExternalLink, GitBranch, LogOut, Maximize2, MessageCircleQuestion, MessageSquare, Minimize2, Play, ShieldAlert, Square, X } from 'lucide-vue-next'
import { api, type Job, type JobMemory, type SlotView, type Stage } from '@/api'
import { t } from '@/i18n'
import { compactNumber, formatCost, relativeTime, sessionModelLabel } from '@/lib/format'
import { byStage, byTask, totalTokens, type CostSum } from '@/lib/cost'
import { announceStart, jobsState, refreshSlots, upsertJob } from '@/stores/jobs'
import { DraftConflict, hasDraft, saveFirst } from '@/stores/drafts'
import { appState } from '@/stores/app'
import { canRetryNode, canRework, visibleStages, untestedItems } from '@/lib/stages'
import { analysisQuestions, answerTab, defaultTab, needsAnswer } from '@/lib/questions'
import { canBacklog, firstStage, isCard } from '@/lib/board'
import { nodeName, runsWithoutAgent, stateLabel } from '@/lib/chain'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import MarkdownDoc from '@/components/analysis/MarkdownDoc.vue'
import CardPanel from './CardPanel.vue'
import ChatPanel from './ChatPanel.vue'
import BrowserPanel from './BrowserPanel.vue'
import DiffPanel from './DiffPanel.vue'
import AnalysisPanel from './AnalysisPanel.vue'
import AutoApprovals from './AutoApprovals.vue'
import DeleteJobDialog from './DeleteJobDialog.vue'
import ReleaseSlotDialog from './ReleaseSlotDialog.vue'
import TestReportPanel from './TestReportPanel.vue'
import ChainPanel from './ChainPanel.vue'
import ExternalLinkDialog from './ExternalLinkDialog.vue'
import JobMemoryPanel from './JobMemoryPanel.vue'
import UnmergedLabel from './UnmergedLabel.vue'
import JobSummaryCard from './JobSummaryCard.vue'
import { hasSummary } from '@/lib/summary'
import { memoryEnabled } from '@/lib/memory'

const props = defineProps<{ job: Job; slot: SlotView | null; expanded?: boolean }>()
const tab = defineModel<string>('tab', { default: 'chat' })
const emit = defineEmits<{ close: []; toggleExpand: [] }>()

const showAnalysis = computed(() => props.job.stage === 'analysis' || analysisQuestions(props.job).length > 0 || (!!props.job.spec && props.job.runAnalysis !== false))
/** In the Backlog or closed by hand: only the card and its events */
const card = computed(() => isCard(props.job))
const modelLabel = computed(() => sessionModelLabel(props.job.sessions))
const events = computed(() => [...props.job.events].reverse())
const project = computed(() => appState.projects.find(p => p.id === jobsState.projectId))
const pipeline = computed(() => project.value?.pipeline)
const externalOpen = ref(false)
const maxRounds = computed(() => pipeline.value?.testFixRounds ?? 3)
const checks = computed(() => props.job.checks ?? [])
const testChecks = computed(() => checks.value.filter(c => c.stage === 'test'))
const chainChecks = computed(() => checks.value.filter(c => c.stage === 'chain'))
const showTest = computed(() => props.job.stage === 'test' || testChecks.value.length > 0)
const showChain = computed(() => props.job.stage === 'chain' || chainChecks.value.length > 0)
const lastTest = computed(() => testChecks.value[testChecks.value.length - 1] ?? null)
const lastChain = computed(() => chainChecks.value[chainChecks.value.length - 1] ?? null)
/** Job that failed in test / a chain step and is waiting: the primary action is "Send to development" */
const untested = computed(() => untestedItems(props.job))
const testFailed = computed(() => canRework(props.job))
const chainRetry = computed(() => canRetryNode(props.job))
// Memory tab: when project memory is on and the job is done, or the job has a memory record
const memoryOn = computed(() => !!project.value && memoryEnabled(project.value))
const jobMemory = ref<JobMemory | null>(null)
async function loadMemory() {
  const id = props.job.id
  if (!memoryOn.value) { jobMemory.value = null; return }
  try {
    const m = await api.jobMemory(props.job.projectId, id)
    if (props.job.id === id) jobMemory.value = m
  } catch { /* the tab stays hidden */ }
}
watch(() => [props.job.id, props.job.stage, memoryOn.value] as const, ([id], old) => {
  if (old && old[0] !== id) jobMemory.value = null
  loadMemory()
}, { immediate: true })
const showMemory = computed(() => memoryOn.value && (props.job.stage === 'done' || !!jobMemory.value?.notes.length || !!jobMemory.value?.used.length || !!jobMemory.value?.queue))
const detailsTab = computed(() => ({ id: 'details', label: t('jobs.tabs.details'), badge: hasDraft(props.job.id) ? '!' : undefined }))
const eventsTab = computed(() => ({ id: 'events', label: t('jobs.tabs.events'), badge: props.job.events.length || undefined }))
const tabs = computed(() => card.value ? [detailsTab.value, eventsTab.value] : [
  ...(showAnalysis.value ? [{ id: 'analysis', label: t('jobs.tabs.analysis'), badge: needsAnswer(props.job) && answerTab(props.job) === 'analysis' ? '!' : undefined }] : []),
  { id: 'chat', label: t('jobs.tabs.chat'), badge: needsAnswer(props.job) && answerTab(props.job) === 'chat' ? '!' : undefined },
  { id: 'browser', label: t('jobs.tabs.browser'), badge: props.slot?.app ? 1 : undefined },
  { id: 'summary', label: t('jobs.tabs.summary'), badge: props.job.state === 'approval' && hasSummary(props.job) ? '!' : undefined },
  { id: 'plan', label: t('jobs.tabs.plan'), badge: props.job.tasks.length || undefined },
  ...(props.job.branch ? [{ id: 'diff', label: t('jobs.tabs.diff'), badge: undefined }] : []),
  ...(showTest.value ? [{ id: 'test', label: t('jobs.tabs.test'), badge: lastTest.value && !lastTest.value.passed ? '!' : undefined }] : []),
  ...(showChain.value ? [{ id: 'chain', label: t('jobs.tabs.chain'), badge: lastChain.value && !lastChain.value.passed ? '!' : undefined }] : []),
  ...(showMemory.value ? [{ id: 'memory', label: t('memory.job.tab'), badge: jobMemory.value?.notes.filter((n) => n.status === 'active').length || undefined }] : []),
  detailsTab.value,
  eventsTab.value,
])
// A card has no chat or plan, whatever the address says
const shownTab = computed(() => (card.value && tab.value !== 'events' ? 'details' : tab.value))
// Started from the card: on to the tab where the work shows, unless something is still unsaved (started elsewhere)
watch(() => [props.job.id, card.value] as const, ([id, now], [oldId, before]) => {
  if (id === oldId && before && !now && tab.value !== 'events' && !hasDraft(id)) tab.value = defaultTab(props.job)
})
const toneClass = { ok: 'bg-success', warn: 'bg-warning', info: 'bg-primary', error: 'bg-destructive' } as const
// Move menu: Test only if the setting is on / the project has test history (always if the job is in Test)
const STAGES = computed<Stage[]>(() => {
  if (props.job.stage === 'backlog') return [firstStage(props.job), 'done']
  if (props.job.byHand) return ['backlog']
  return visibleStages(pipeline.value, [props.job, ...jobsState.jobs]).filter(s => s !== 'backlog' || canBacklog(props.job))
})
const moveLabel = (s: Stage) => (props.job.stage === 'backlog' && s === 'done' ? t('jobs.card.byHand') : t('jobs.moveToStage', { stage: t(`jobs.stages.${s}`) }))

// ---------- actions ----------
const busy = ref(false)
/** `step`: what is typed on the card is saved first */
async function run(fn: (pid: string) => Promise<Job>, okMsg?: string, { step = true, starts = false } = {}) {
  const pid = jobsState.projectId
  if (!pid || busy.value) return
  busy.value = true
  try {
    upsertJob(step ? await saveFirst(props.job, () => fn(pid)) : await fn(pid))
    if (starts && okMsg) await announceStart(props.job.id, okMsg)
    else if (okMsg) toast.success(okMsg)
  } catch (e) {
    if (e instanceof DraftConflict) tab.value = 'details'
    toast.error((e as Error).message)
  } finally {
    busy.value = false
    refreshSlots()
  }
}
const approve = () => run(pid => api.approveJob(pid, props.job.id), t('jobs.toast.approved'))
const resume = () => run(pid => api.startJob(pid, props.job.id), t('jobs.toast.started'), { starts: true })
const stop = () => run(pid => api.stopJob(pid, props.job.id), t('jobs.toast.stopped'), { step: false })
const rework = () => run(pid => api.reworkJob(pid, props.job.id), t('jobs.toast.reworked'))
const retry = () => run(pid => api.startJob(pid, props.job.id), t('jobs.toast.retried'), { starts: true })
const moveTo = (stage: Stage) => run(pid => api.moveJob(pid, props.job.id, stage))

const freeSlots = computed(() => jobsState.slots.filter(s => !s.lease))

// ---------- cost breakdown (from sessions) ----------
const taskCosts = computed(() => byTask(props.job))
const stageCosts = computed(() => {
  const st = byStage(props.job)
  return (['analysis', 'planning', 'development', 'test', 'chain'] as const).filter(s => st[s].sessions).map(s => ({ stage: s, cost: st[s].cost }))
})
const costLine = (c: CostSum) => `${formatCost(c.cost)} · ${compactNumber(totalTokens(c))} tok · ${t('jobs.costSessions', { n: c.sessions })}`
// Links to split jobs (key → id)
const jobIdByKey = (key: string) => jobsState.jobs.find(j => j.key === key)?.id
const jobLink = (key: string) => {
  const id = jobIdByKey(key)
  return id ? { query: { job: id } } : undefined
}
async function assign(slotId: string) {
  const pid = jobsState.projectId
  if (!pid) return
  try {
    await api.assignSlot(pid, slotId, props.job.id)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    refreshSlots()
  }
}
const releaseOpen = ref(false)
const deleteOpen = ref(false)
/** The server refuses while something runs */
const canDelete = computed(() => !['running', 'question'].includes(props.job.state))

// Plan: in the planning stage all tasks start expanded, later only the active one
const planToggled = ref(new Map<string, boolean>())
const defaultOpen = (tk: Job['tasks'][number]) => props.job.stage === 'planning' || tk.state === 'active'
const isPlanOpen = (tk: Job['tasks'][number]) => planToggled.value.get(tk.id) ?? defaultOpen(tk)
function togglePlan(id: string) {
  const tk = props.job.tasks.find(x => x.id === id)
  if (tk) planToggled.value.set(id, !isPlanOpen(tk))
}
const allPlansOpen = computed(() => props.job.tasks.filter(x => x.plan).every(isPlanOpen))
function toggleAllPlans() {
  const open = !allPlansOpen.value
  for (const tk of props.job.tasks) planToggled.value.set(tk.id, open)
}

const taskIcon = { todo: Circle, active: CircleDot, done: CircleCheck, failed: CircleX } as const
const taskTone = { todo: 'text-muted-foreground', active: 'animate-pulse text-primary', done: 'text-success', failed: 'text-destructive' } as const
</script>

<template>
  <div class="flex h-full min-h-0 flex-col bg-card">
    <!-- Header -->
    <div class="space-y-1.5 border-b px-3 pt-2.5 pb-2 sm:px-4">
      <div class="flex items-start gap-2">
        <h2 class="min-w-0 flex-1 text-sm leading-snug font-semibold">
          <span class="font-mono text-primary">{{ job.key }}</span> {{ job.title }}
        </h2>
        <Button
          variant="ghost" size="icon-sm" class="size-7 text-muted-foreground"
          :aria-label="expanded ? t('jobs.collapse') : t('jobs.expand')" :title="expanded ? t('jobs.collapse') : t('jobs.expand')"
          @click="emit('toggleExpand')"
        >
          <Minimize2 v-if="expanded" /><Maximize2 v-else />
        </Button>
        <Button variant="ghost" size="icon-sm" class="-mr-1 size-7" :aria-label="t('jobs.close')" @click="emit('close')"><X /></Button>
      </div>
      <div class="flex flex-wrap items-center gap-1.5 text-[11px]">
        <DropdownMenu>
          <DropdownMenuTrigger class="flex items-center gap-0.5 rounded bg-brand-soft px-1.5 py-0.5 font-medium text-primary" :disabled="busy" :title="t('jobs.moveTo')">
            {{ t(`jobs.stages.${job.stage}`) }}<template v-if="job.stage === 'development' && job.phase"> · {{ t(`jobs.phases.${job.phase}`) }}</template><template v-if="job.stage === 'chain' && job.chainNode"> · {{ nodeName(pipeline, job.chainNode, job.checks) }}</template>
            <ChevronDown class="size-3" />
          </DropdownMenuTrigger>
          <DropdownMenuContent align="start" class="w-44">
            <DropdownMenuItem v-for="s in STAGES.filter(x => x !== job.stage)" :key="s" class="text-xs" @select="moveTo(s)">{{ moveLabel(s) }}</DropdownMenuItem>
            <template v-if="canDelete">
              <DropdownMenuSeparator />
              <DropdownMenuItem variant="destructive" class="text-xs" @select="deleteOpen = true">{{ t('jobs.delete.action') }}</DropdownMenuItem>
            </template>
          </DropdownMenuContent>
        </DropdownMenu>
        <span v-if="job.stage !== 'backlog'" class="rounded bg-muted px-1.5 py-0.5 text-muted-foreground" :class="job.state === 'running' && 'bg-primary/10 text-primary'">{{ stateLabel(job, pipeline) }}<template v-if="job.state === 'running' && modelLabel && !runsWithoutAgent(job, pipeline)"> · <span class="font-mono">{{ modelLabel }}</span></template></span>
        <span v-for="l in job.labels ?? []" :key="l" class="max-w-40 truncate rounded border px-1.5 py-0.5 text-muted-foreground">{{ l }}</span>
        <span v-if="slot" class="rounded bg-primary px-1.5 py-0.5 font-mono font-semibold text-primary-foreground">slot {{ slot.id }}</span>
        <span v-if="job.branch" class="flex min-w-0 items-center gap-1 font-mono text-muted-foreground"><GitBranch class="size-3" /><span class="truncate">{{ job.branch }}</span></span>
        <span v-if="job.costUsd" class="text-muted-foreground">· {{ formatCost(job.costUsd) }}</span>
        <component :is="jobLink(job.splitFrom) ? 'RouterLink' : 'span'" v-if="job.splitFrom" :to="jobLink(job.splitFrom)" class="text-muted-foreground hover:text-foreground hover:underline">· {{ t('jobs.splitFrom', { key: job.splitFrom }) }}</component>
        <span v-if="job.splitInto?.length" class="text-muted-foreground">· {{ t('jobs.splitInto') }}
          <template v-for="(k, i) in job.splitInto" :key="k"><component :is="jobLink(k) ? 'RouterLink' : 'span'" :to="jobLink(k)" class="font-mono hover:text-foreground hover:underline">{{ k }}</component><template v-if="i < job.splitInto.length - 1">, </template></template>
        </span>
      </div>
      <div v-if="!card" class="flex flex-wrap items-center gap-1.5">
        <p class="flex min-w-0 flex-1 items-center gap-1.5 truncate text-xs text-muted-foreground">
          <span v-if="job.state === 'running'" class="size-1.5 shrink-0 animate-pulse rounded-full bg-primary" />
          <span class="truncate">{{ job.note }}</span>
        </p>
        <Button v-if="needsAnswer(job)" size="sm" class="h-7 bg-warning px-2 text-xs text-white hover:bg-warning/90" @click="tab = answerTab(job)"><MessageCircleQuestion class="size-3.5" /> {{ t('jobs.answer') }}</Button>
        <Button v-else-if="job.guardrail" size="sm" class="h-7 bg-warning px-2 text-xs text-white hover:bg-warning/90" @click="tab = 'chat'"><ShieldAlert class="size-3.5" /> {{ t('jobs.guard.review') }}</Button>
        <Button v-else-if="untested.length && tab !== 'test'" size="sm" class="h-7 bg-warning px-2 text-xs text-white hover:bg-warning/90" @click="tab = 'test'">{{ t('jobs.test.untested', { n: untested.length }) }}</Button>
        <Button v-else-if="job.state === 'approval' && !job.splitProposal?.length && !untested.length" size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="approve"><Check class="size-3.5" /> {{ t('jobs.approve') }}</Button>
        <template v-else-if="job.state === 'blocked' && testFailed">
          <Button size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="rework"><ArrowLeftRight class="size-3.5" /> {{ t('jobs.test.rework') }}</Button>
          <Button v-if="job.stage === 'chain'" variant="outline" size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="retry"><Play class="size-3.5" /> {{ t('jobs.chain.retry') }}</Button>
          <Button v-else variant="outline" size="sm" class="h-7 px-2 text-xs" :disabled="busy" :title="t('jobs.test.rerunHint')" @click="resume"><Play class="size-3.5" /> {{ t('jobs.resume') }}</Button>
        </template>
        <Button v-else-if="chainRetry" size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="retry"><Play class="size-3.5" /> {{ t('jobs.chain.retry') }}</Button>
        <Button v-else-if="job.state === 'blocked' || job.state === 'failed'" size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="resume"><Play class="size-3.5" /> {{ t('jobs.resume') }}</Button>
        <Button v-else size="sm" class="h-7 px-2 text-xs" @click="tab = 'chat'"><MessageSquare class="size-3.5" /> {{ t('jobs.openChat') }}</Button>
        <Button v-if="job.state === 'running' || job.state === 'question'" variant="outline" size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="stop"><Square class="size-3 fill-current" /> {{ t('jobs.stop') }}</Button>
        <Button v-if="slot" variant="outline" size="sm" class="h-7 px-2 text-xs" @click="releaseOpen = true"><LogOut class="size-3.5" /> {{ t('jobs.releaseSlot') }}</Button>
        <DropdownMenu v-else-if="job.state !== 'done'">
          <DropdownMenuTrigger as-child>
            <Button variant="outline" size="sm" class="h-7 px-2 text-xs" :disabled="!freeSlots.length">{{ t('jobs.assignSlot') }}</Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" class="w-44">
            <DropdownMenuItem v-for="s in freeSlots" :key="s.id" class="text-xs" @select="assign(s.id)">{{ s.name }}</DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
      <UnmergedLabel full :job="job" />
    </div>

    <!-- Tabs -->
    <div class="flex gap-3 overflow-x-auto border-b px-3 [scrollbar-width:none] sm:px-4" role="tablist">
      <button
        v-for="tb in tabs" :key="tb.id" type="button" role="tab" :aria-selected="shownTab === tb.id"
        class="-mb-px flex h-9 shrink-0 items-center gap-1 border-b-2 text-xs transition-colors"
        :class="shownTab === tb.id ? 'border-primary font-medium text-foreground' : 'border-transparent text-muted-foreground hover:text-foreground'"
        @click="tab = tb.id"
      >
        {{ tb.label }}
        <span v-if="tb.badge === '!'" class="size-1.5 rounded-full bg-warning" />
        <span v-else-if="tb.badge" class="rounded-full bg-muted px-1 text-[10px] tabular-nums text-muted-foreground">{{ tb.badge }}</span>
      </button>
    </div>

    <div class="min-h-0 flex-1">
      <CardPanel v-if="shownTab === 'details'" :key="job.id" :job="job" />
      <template v-if="shownTab !== 'details'">
      <AnalysisPanel v-if="tab === 'analysis' && showAnalysis" :key="job.id" :job="job" @open-chat="tab = 'chat'" />
      <ChatPanel v-else-if="tab === 'chat'" :key="job.id" :job="job" />
      <BrowserPanel v-else-if="tab === 'browser'" :slot="slot" />
      <DiffPanel v-else-if="tab === 'diff' && job.branch" :key="job.id" :job="job" @sent="(live) => live && (tab = 'chat')" />
      <TestReportPanel v-else-if="tab === 'test' && showTest" :job="job" :max-rounds="maxRounds" :busy="busy" @rework="rework" @approve="approve" @retest="resume" />
      <ChainPanel v-else-if="tab === 'chain' && showChain" :job="job" :chain="pipeline?.chain ?? []" :max-rounds="maxRounds" :busy="busy" :project-id="job.projectId" @rework="rework" @link-external="externalOpen = true" />
      <JobMemoryPanel v-else-if="tab === 'memory' && showMemory" :key="job.id" :job="job" :data="jobMemory" @reload="loadMemory" />
      <div v-else-if="tab === 'events'" class="h-full overflow-y-auto px-3 py-3 sm:px-4">
        <details v-if="job.handoff" class="mb-3 rounded-lg border px-2.5 py-1.5">
          <summary class="cursor-pointer text-xs font-medium">
            {{ t('jobs.handoff') }}
            <span class="font-normal text-muted-foreground">· {{ t(`jobs.stages.${job.handoff.stage}`) }} · {{ relativeTime(job.handoff.createdAt) }}</span>
          </summary>
          <div class="mt-1.5 border-t pt-1.5"><MarkdownDoc compact :source="job.handoff.text" /></div>
        </details>
        <AutoApprovals v-if="job.autoApprovals" :key="job.id" :job="job" />
        <p v-if="!events.length" class="text-[13px] text-muted-foreground">{{ t('jobs.noEvents') }}</p>
        <ol v-else class="relative space-y-2.5 border-l pl-4">
          <li v-for="(e, i) in events" :key="i" class="relative text-[13px]">
            <span class="absolute top-1.5 -left-[20.5px] size-2 rounded-full ring-2 ring-card" :class="toneClass[e.tone]" />
            <p>{{ e.text }}</p>
            <p class="text-[11px] text-muted-foreground">{{ relativeTime(e.at) }}</p>
          </li>
        </ol>
      </div>
      <div v-else-if="tab === 'plan'" class="h-full overflow-y-auto px-3 py-3 sm:px-4">
        <p v-if="!job.tasks.length" class="grid h-full place-items-center text-center text-[13px] text-muted-foreground"><span class="max-w-xs"><ExternalLink class="mx-auto mb-2 size-5 text-muted-foreground/50" />{{ t('jobs.planBody') }}</span></p>
        <template v-else>
          <div class="mb-2 flex items-center justify-between gap-2 text-[11px] text-muted-foreground">
            <span class="min-w-0">
              {{ t('jobs.planProgress', { done: job.tasks.filter(x => x.state === 'done').length, total: job.tasks.length }) }}
              <span v-if="stageCosts.length" class="tabular-nums"> · <template v-for="(s, i) in stageCosts" :key="s.stage">{{ t(`jobs.stages.${s.stage}`) }} {{ formatCost(s.cost) }}<template v-if="i < stageCosts.length - 1"> · </template></template></span>
            </span>
            <button type="button" class="rounded px-1.5 py-0.5 hover:bg-accent hover:text-foreground" @click="toggleAllPlans">{{ allPlansOpen ? t('jobs.collapseAll') : t('jobs.expandAll') }}</button>
          </div>
          <ul class="space-y-1.5">
            <li
              v-for="tk in job.tasks" :key="tk.id" class="rounded-lg border"
              :class="tk.state === 'active' ? 'border-primary/50 bg-brand-soft/60 ring-2 ring-primary/10' : 'bg-card'"
            >
              <button type="button" class="flex w-full items-start gap-2 px-2.5 py-2 text-left text-[13px]" :disabled="!tk.plan" @click="togglePlan(tk.id)">
                <component :is="taskIcon[tk.state]" class="mt-0.5 size-3.5 shrink-0" :class="taskTone[tk.state]" />
                <span class="min-w-0 flex-1"><span class="font-mono text-muted-foreground">{{ tk.key }}</span> <span :class="tk.state === 'done' && 'text-muted-foreground line-through'">{{ tk.title }}</span><span v-if="taskCosts[tk.key]" class="block text-[11px] text-muted-foreground tabular-nums">{{ costLine(taskCosts[tk.key]!) }}</span></span>
                <span v-if="tk.dependsOn.length" class="shrink-0 font-mono text-[11px] text-muted-foreground">← {{ tk.dependsOn.join(', ') }}</span>
                <span v-if="tk.commit" class="shrink-0 font-mono text-[11px] text-muted-foreground">{{ tk.commit.slice(0, 7) }}</span>
                <component :is="isPlanOpen(tk) ? ChevronDown : ChevronRight" v-if="tk.plan" class="mt-0.5 size-3.5 shrink-0 text-muted-foreground" />
              </button>
              <div v-if="tk.plan && isPlanOpen(tk)" class="border-t px-3 py-2 text-[13px]">
                <MarkdownDoc compact :source="tk.plan" />
              </div>
            </li>
          </ul>
          <p v-if="taskCosts['']" class="mt-1.5 flex justify-between gap-2 px-2.5 text-[11px] text-muted-foreground">
            <span>{{ t('jobs.untaskedSessions') }}</span>
            <span class="tabular-nums">{{ costLine(taskCosts['']!) }}</span>
          </p>
        </template>
      </div>
      <div v-else-if="tab === 'summary' && (job.spec || hasSummary(job))" class="h-full space-y-3 overflow-y-auto px-3 py-3 sm:px-4">
        <JobSummaryCard v-if="hasSummary(job) || untested.length" :job="job" />
        <MarkdownDoc v-if="job.spec" compact :source="job.spec" />
      </div>
      <div v-else class="grid h-full place-items-center p-6 text-center">
        <div class="max-w-xs">
          <ExternalLink class="mx-auto size-5 text-muted-foreground/50" />
          <p class="mt-2 text-[13px] text-muted-foreground">{{ t('jobs.summaryBody') }}</p>
        </div>
      </div>
      </template>
    </div>

    <DeleteJobDialog v-model:open="deleteOpen" :job="job" :slot-id="slot?.id ?? null" @deleted="emit('close')" />
    <ReleaseSlotDialog v-model:open="releaseOpen" :slot-id="slot?.id ?? null" />
    <ExternalLinkDialog v-if="project" v-model:open="externalOpen" :project="project" :job="job" @linked="upsertJob" />
  </div>
</template>
