<script setup lang="ts">
// Project home page: runs, cost, token usage and short status of the project.
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { toast } from 'vue-sonner'
import {
  Activity, ArrowRight, CircleCheck, CircleDashed, CircleX, Coins, FileText, FolderGit2, Hourglass, LoaderCircle,
  RotateCcw, Settings, Sparkles,
} from 'lucide-vue-next'
import { api, type ClaudeFile, type Run, type RunStatus } from '@/api'
import { t } from '@/i18n'
import { appState, upsertProject } from '@/stores/app'
import { compactNumber, formatCost, prettyPath, prettyRemote, relativeTime } from '@/lib/format'
import { sumSessions } from '@/lib/cost'
import { memoryEnabled } from '@/lib/memory'
import { formatDuration, useNow } from '@/composables/useNow'
import { jobsState, openProject } from '@/stores/jobs'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import AppShell from '@/components/layout/AppShell.vue'
import AnalysisLive from '@/components/analysis/AnalysisLive.vue'
import SeedCard from '@/components/memory/SeedCard.vue'
import ResourcePanel from '@/components/dashboard/ResourcePanel.vue'

const route = useRoute()
const router = useRouter()
const id = computed(() => route.params.id as string)
const project = computed(() => appState.projects.find(p => p.id === id.value))
const a = computed(() => project.value?.analysis)

watch(id, async (v) => {
  openProject(v).catch(() => {})
  try {
    upsertProject(await api.getProject(v))
  } catch {
    router.replace('/projects')
  }
}, { immediate: true })

// ---------- project documents ----------
const finishedJobs = ref(0)
const doneCount = computed(() => jobsState.projectId !== id.value ? 0 : jobsState.jobs.filter(j => j.stage === 'done').length)
watch([id, () => a.value?.status, doneCount], async ([v]) => {
  const s = await api.docRefresh(v).catch(() => null)
  if (v === id.value) finishedJobs.value = s?.offer ? s.jobs : 0
}, { immediate: true })

// ---------- runs ----------
const runs = computed(() => [...(project.value?.runs ?? [])].reverse())
const runningRuns = computed(() => runs.value.filter(r => r.status === 'running'))
// Job agents: their sessions are kept inside the job, not written to `project.runs`
const runningAgents = computed(() => jobsState.projectId !== id.value ? [] : jobsState.jobs.flatMap((j) => {
  const s = [...j.sessions].reverse().find(x => x.status === 'running')
  return s ? [{ job: j, session: s, task: j.tasks.find(x => x.state === 'active') ?? null }] : []
}))
const running = computed(() => [...runningRuns.value, ...runningAgents.value])
const now = useNow()
const queued = computed(() => runs.value.filter(r => r.status === 'queued'))
const history = computed(() => runs.value.filter(r => r.status === 'done' || r.status === 'failed').slice(0, 8))

// Cost/tokens: project analysis runs + sessions of all jobs in the project (deleted jobs drop out)
const jobSessions = computed(() => jobsState.projectId !== id.value ? [] : jobsState.jobs.flatMap(j => j.sessions))
const totals = computed(() => {
  const u = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }
  let cost = 0
  let measured = 0
  const s = sumSessions(jobSessions.value)
  cost += s.cost
  u.input += s.input
  u.output += s.output
  u.cacheRead += s.cacheRead
  u.cacheWrite += s.cacheWrite
  measured += jobSessions.value.filter(x => x.usage).length
  for (const r of runs.value) {
    cost += r.costUsd ?? 0
    if (r.usage) {
      measured++
      u.input += r.usage.input
      u.output += r.usage.output
      u.cacheRead += r.usage.cacheRead
      u.cacheWrite += r.usage.cacheWrite
    }
  }
  const total = u.input + u.output + u.cacheRead + u.cacheWrite
  const prompt = u.input + u.cacheRead + u.cacheWrite
  const count = runs.value.length + jobSessions.value.length
  return { ...u, total, cost, measured, count, cacheHit: prompt ? Math.round((u.cacheRead / prompt) * 100) : 0 }
})
const usageRows = computed(() => {
  const x = totals.value
  return [
    { key: 'input', label: t('dashboard.input'), value: x.input, color: 'bg-primary' },
    { key: 'output', label: t('dashboard.output'), value: x.output, color: 'bg-success' },
    { key: 'cacheRead', label: t('dashboard.cacheRead'), value: x.cacheRead, color: 'bg-primary/40' },
    { key: 'cacheWrite', label: t('dashboard.cacheWrite'), value: x.cacheWrite, color: 'bg-warning' },
  ]
})

const runTokens = (r: Run) => (r.usage ? r.usage.input + r.usage.output + r.usage.cacheRead + r.usage.cacheWrite : null)
const statusIcon: Record<RunStatus, typeof CircleCheck> = {
  queued: CircleDashed, running: LoaderCircle, done: CircleCheck, failed: CircleX,
}
const statusClass: Record<RunStatus, string> = {
  queued: 'text-muted-foreground', running: 'animate-spin text-primary', done: 'text-success', failed: 'text-destructive',
}

// ---------- Claude files ----------
const claudeFiles = ref<ClaudeFile[] | null>(null)
watch(() => [id.value, a.value?.finishedAt] as const, async ([pid]) => {
  try {
    claudeFiles.value = (await api.claudeFiles(pid)).files
  } catch {
    claudeFiles.value = []
  }
}, { immediate: true })
const claudeStats = computed(() => {
  const f = claudeFiles.value ?? []
  const n = (k: ClaudeFile['kind']) => f.filter(x => x.kind === k).length
  return { memory: n('memory') > 0, command: n('command'), skill: n('skill'), agent: n('agent') }
})

const rerunning = ref(false)
async function rerun() {
  rerunning.value = true
  try {
    // The new state comes with the events; the reply could overwrite a newer one
    await api.analyze(id.value)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    rerunning.value = false
  }
}
</script>

<template>
  <AppShell>
    <div v-if="project && a" class="w-full space-y-3 px-3 py-4 sm:px-5">
      <!-- Header -->
      <header class="flex flex-wrap items-center gap-3">
        <div class="min-w-0 flex-1">
          <h1 class="truncate text-lg font-semibold tracking-tight sm:text-xl">{{ project.name }}</h1>
          <p class="truncate font-mono text-[11px] text-muted-foreground">{{ prettyPath(project.path, appState.home?.home) }}</p>
        </div>
        <div class="flex gap-1.5">
          <Button
            v-if="a.status !== 'running'" variant="outline" size="sm" class="h-8"
            :disabled="rerunning" @click="rerun"
          >
            <LoaderCircle v-if="rerunning" class="animate-spin" /><RotateCcw v-else />
            <span class="hidden sm:inline">{{ a.status === 'idle' ? t('analysis.start') : t('analysis.rerun') }}</span>
          </Button>
          <Button variant="outline" size="icon-sm" class="size-8" as-child>
            <RouterLink :to="`/projects/${project.id}/settings`" :aria-label="t('nav.settings')"><Settings /></RouterLink>
          </Button>
        </div>
      </header>

      <div v-if="finishedJobs && a.status !== 'running'" class="flex items-center gap-2 rounded-lg border bg-card px-3 py-1.5" data-testid="doc-refresh">
        <FileText class="size-3.5 shrink-0 text-muted-foreground" />
        <p class="min-w-0 flex-1 text-xs text-muted-foreground">{{ t('dashboard.docsOld', { n: finishedJobs }) }}</p>
        <Button variant="outline" size="sm" class="h-7 shrink-0" :disabled="rerunning" @click="rerun">
          <LoaderCircle v-if="rerunning" class="animate-spin" /><RotateCcw v-else /> {{ t('dashboard.docsRefresh') }}
        </Button>
      </div>

      <SeedCard v-if="a.status === 'done'" offer :project-id="project.id" :enabled="memoryEnabled(project)" />

      <!-- Gauges -->
      <section class="grid grid-cols-2 gap-2 sm:gap-3 lg:grid-cols-4">
        <div class="kpi">
          <p class="kpi-label"><Activity class="size-3.5" /> {{ t('dashboard.running') }}</p>
          <p class="kpi-value" :class="running.length > 0 && 'text-primary'">{{ running.length }}</p>
          <p class="kpi-sub">{{ t('dashboard.activeNow') }}</p>
        </div>
        <div class="kpi">
          <p class="kpi-label"><Hourglass class="size-3.5" /> {{ t('dashboard.queued') }}</p>
          <p class="kpi-value">{{ queued.length }}</p>
          <p class="kpi-sub">{{ t('dashboard.inQueue') }}</p>
        </div>
        <div class="kpi">
          <p class="kpi-label"><Coins class="size-3.5" /> {{ t('dashboard.cost') }}</p>
          <p class="kpi-value">{{ formatCost(totals.cost) }}</p>
          <p class="kpi-sub">{{ t('dashboard.runsCount', { n: totals.count }, totals.count) }}</p>
        </div>
        <div class="kpi">
          <p class="kpi-label"><Sparkles class="size-3.5" /> {{ t('dashboard.tokens') }}</p>
          <p class="kpi-value">{{ totals.measured ? compactNumber(totals.total) : '—' }}</p>
          <p class="kpi-sub">{{ totals.measured ? t('dashboard.cacheHit', { p: totals.cacheHit }) : '—' }}</p>
        </div>
      </section>

      <div class="grid gap-3 xl:grid-cols-[minmax(0,1fr)_340px] 2xl:grid-cols-[minmax(0,1fr)_400px]">
        <!-- Left: runs -->
        <div class="min-w-0 space-y-3">
          <ResourcePanel :project="project" />

          <section class="panel">
            <h2 class="panel-title">
              {{ t('dashboard.queuedTitle') }}
              <span v-if="queued.length" class="count">{{ queued.length }}</span>
            </h2>
            <ul v-if="queued.length" class="divide-y">
              <li v-for="r in queued" :key="r.id" class="flex items-center gap-2 py-2 text-sm">
                <CircleDashed class="size-3.5 text-muted-foreground" />
                <span class="flex-1 truncate">{{ t(`dashboard.kind.${r.kind}`) }}</span>
                <span class="text-xs text-muted-foreground">{{ relativeTime(r.queuedAt) }}</span>
              </li>
            </ul>
            <p v-else class="empty">{{ t('dashboard.noQueued') }}</p>
          </section>

          <section class="panel p-0">
            <h2 class="panel-title px-3 pt-3 sm:px-4">{{ t('dashboard.historyTitle') }}</h2>
            <div v-if="history.length" class="overflow-x-auto">
              <table class="w-full text-[13px] sm:min-w-[520px]">
                <thead>
                  <tr class="border-y bg-muted/40 text-left text-[11px] text-muted-foreground">
                    <th class="px-3 py-1.5 font-medium sm:px-4">{{ t('dashboard.colProcess') }}</th>
                    <th class="px-2 py-1.5 font-medium">{{ t('dashboard.colStatus') }}</th>
                    <th class="px-2 py-1.5 text-right font-medium max-sm:hidden">{{ t('dashboard.colDuration') }}</th>
                    <th class="px-2 py-1.5 text-right font-medium max-sm:hidden">{{ t('dashboard.colTokens') }}</th>
                    <th class="px-2 py-1.5 text-right font-medium">{{ t('dashboard.colCost') }}</th>
                    <th class="px-3 py-1.5 text-right font-medium sm:px-4">{{ t('dashboard.colWhen') }}</th>
                  </tr>
                </thead>
                <tbody class="divide-y">
                  <tr v-for="r in history" :key="r.id" :title="r.error ?? undefined">
                    <td class="px-3 py-2 sm:px-4">
                      <span class="font-medium">{{ t(`dashboard.kind.${r.kind}`) }}</span>
                      <span v-if="r.model" class="ml-1.5 inline-block font-mono text-[11px] text-muted-foreground max-sm:ml-0">{{ r.model.replace(/^claude-/, '') }}</span>
                    </td>
                    <td class="px-2 py-2">
                      <span class="inline-flex items-center gap-1">
                        <component :is="statusIcon[r.status]" class="size-3.5" :class="statusClass[r.status]" />
                        {{ t(`dashboard.status.${r.status}`) }}
                      </span>
                    </td>
                    <td class="px-2 py-2 text-right tabular-nums text-muted-foreground max-sm:hidden">{{ r.durationMs != null ? formatDuration(r.durationMs) : '—' }}</td>
                    <td class="px-2 py-2 text-right tabular-nums text-muted-foreground max-sm:hidden">{{ runTokens(r) != null ? compactNumber(runTokens(r)!) : '—' }}</td>
                    <td class="px-2 py-2 text-right tabular-nums">{{ formatCost(r.costUsd) }}</td>
                    <td class="px-3 py-2 text-right text-muted-foreground sm:px-4">{{ relativeTime(r.finishedAt ?? r.queuedAt) }}</td>
                  </tr>
                </tbody>
              </table>
            </div>
            <p v-else class="empty px-3 pb-3 sm:px-4">{{ t('dashboard.noHistory') }}</p>
          </section>
        </div>

        <!-- Right: running processes, usage and project status -->
        <aside class="min-w-0 space-y-3">
          <section class="panel">
            <h2 class="panel-title">
              {{ t('dashboard.runningTitle') }}
              <span v-if="running.length" class="count">{{ running.length }}</span>
            </h2>
            <div v-if="running.length" class="space-y-2">
              <div v-for="r in runningRuns" :key="r.id" class="rounded-lg border border-primary/20 bg-brand-soft/30 p-2.5">
                <AnalysisLive v-if="r.kind === 'analysis'" :project="project" compact />
              </div>
              <RouterLink
                v-for="ag in runningAgents" :key="ag.session.id"
                :to="{ path: `/projects/${id}/jobs`, query: { job: ag.job.id } }"
                class="block rounded-lg border border-primary/20 bg-brand-soft/30 p-2.5 transition-colors hover:bg-brand-soft/50"
              >
                <div class="flex items-center gap-2 text-[13px]">
                  <LoaderCircle class="size-3.5 shrink-0 animate-spin text-primary" />
                  <span class="font-mono text-xs text-muted-foreground">{{ ag.job.key }}</span>
                  <span class="min-w-0 flex-1 truncate font-medium">{{ ag.job.title }}</span>
                </div>
                <p class="mt-1 flex gap-1 pl-5.5 text-xs text-muted-foreground">
                  <span class="min-w-0 truncate">
                    {{ t(`jobs.stages.${ag.job.stage}`) }}<template v-if="ag.task"> · {{ ag.task.key }}</template><template v-if="ag.job.phase"> · {{ t(`jobs.phases.${ag.job.phase}`) }}</template>
                    · {{ ag.session.model }}
                  </span>
                  <span class="shrink-0 tabular-nums">· {{ formatDuration(now - new Date(ag.session.startedAt).getTime()) }}</span>
                </p>
              </RouterLink>
            </div>
            <p v-else class="empty">{{ t('dashboard.noRunning') }}</p>
          </section>

          <section class="panel">
            <h2 class="panel-title">{{ t('dashboard.usageTitle') }}</h2>
            <template v-if="totals.measured">
              <div class="flex h-2 overflow-hidden rounded-full bg-muted">
                <span
                  v-for="u in usageRows" :key="u.key" :class="u.color" class="transition-all duration-500"
                  :style="{ width: `${(u.value / totals.total) * 100}%` }"
                />
              </div>
              <dl class="mt-3 space-y-1.5 text-[13px]">
                <div v-for="u in usageRows" :key="u.key" class="flex items-center gap-2">
                  <span class="size-2 rounded-full" :class="u.color" />
                  <dt class="flex-1 text-muted-foreground">{{ u.label }}</dt>
                  <dd class="font-mono tabular-nums">{{ compactNumber(u.value) }}</dd>
                </div>
              </dl>
            </template>
            <p v-else class="empty">{{ t('dashboard.noUsage') }}</p>
          </section>

          <section class="panel">
            <h2 class="panel-title">
              {{ t('dashboard.summaryTitle') }}
              <RouterLink v-if="a.docPath" :to="`/projects/${project.id}/doc`" class="link">
                {{ t('dashboard.openDoc') }} <ArrowRight class="size-3" />
              </RouterLink>
            </h2>
            <template v-if="a.summary">
              <p class="line-clamp-5 text-[13px] leading-relaxed text-pretty">{{ a.summary }}</p>
              <div v-if="a.stack.length" class="mt-2.5 flex flex-wrap gap-1">
                <span v-for="s in a.stack" :key="s" class="rounded bg-muted px-1.5 py-0.5 text-[11px] text-muted-foreground">{{ s }}</span>
              </div>
              <p v-if="a.subprojects.length" class="mt-2 text-xs text-muted-foreground">{{ t('dashboard.subprojects', { n: a.subprojects.length }) }}</p>
            </template>
            <AnalysisLive v-else-if="a.status !== 'running'" :project="project" compact />
            <p v-else class="empty">{{ t('analysis.runningHint') }}</p>
          </section>

          <section class="panel">
            <h2 class="panel-title">
              {{ t('dashboard.reposTitle') }}
              <span v-if="project.git.repos.length" class="count">{{ project.git.repos.length }}</span>
            </h2>
            <ul v-if="project.git.repos.length" class="space-y-2">
              <li v-for="r in project.git.repos" :key="r.root" class="flex min-w-0 items-center gap-2 text-[13px]">
                <FolderGit2 class="size-3.5 shrink-0 text-success" />
                <span class="min-w-0 flex-1">
                  <span class="block truncate font-medium">{{ r.name }}</span>
                  <span class="block truncate font-mono text-[11px] text-muted-foreground">{{ r.remoteUrl ? prettyRemote(r.remoteUrl) : t('git.noRemoteShort') }}</span>
                </span>
                <span class="flex shrink-0 items-center gap-1 font-mono text-[11px] text-muted-foreground">
                  <span v-if="r.dirty" class="size-1.5 rounded-full bg-warning" :title="t('git.dirty')" />
                  {{ r.branch ?? 'HEAD' }}
                </span>
              </li>
            </ul>
            <p v-else class="empty">{{ t('git.notFound') }}</p>
          </section>

          <section class="panel">
            <h2 class="panel-title">
              {{ t('dashboard.claudeTitle') }}
              <RouterLink :to="`/projects/${project.id}/settings?tab=claude`" class="link">{{ t('dashboard.manage') }} <ArrowRight class="size-3" /></RouterLink>
            </h2>
            <div v-if="claudeFiles" class="grid grid-cols-4 gap-1.5 text-center">
              <div class="rounded-md bg-muted/50 py-1.5">
                <FileText class="mx-auto size-3.5" :class="claudeStats.memory ? 'text-success' : 'text-muted-foreground/50'" />
                <p class="mt-0.5 text-[10px] text-muted-foreground">CLAUDE.md</p>
              </div>
              <div v-for="k in (['command', 'skill', 'agent'] as const)" :key="k" class="rounded-md bg-muted/50 py-1.5">
                <p class="text-sm font-semibold tabular-nums">{{ claudeStats[k] }}</p>
                <p class="text-[10px] text-muted-foreground">{{ t(`dashboard.${k}s`) }}</p>
              </div>
            </div>
            <Skeleton v-else class="h-12" />
          </section>
        </aside>
      </div>
    </div>

    <div v-else class="space-y-3 px-3 py-4 sm:px-5">
      <Skeleton class="h-8 w-56" />
      <div class="grid grid-cols-2 gap-3 lg:grid-cols-4"><Skeleton v-for="i in 4" :key="i" class="h-20 rounded-xl" /></div>
      <Skeleton class="h-64 rounded-xl" />
    </div>
  </AppShell>
</template>

<style scoped>
@reference "@/style.css";

.kpi { @apply rounded-xl border bg-card px-3 py-2.5 shadow-xs; }
.kpi-label { @apply flex items-center gap-1.5 text-[11px] font-medium text-muted-foreground; }
.kpi-value { @apply mt-1 text-xl font-semibold tracking-tight tabular-nums; }
.kpi-sub { @apply truncate text-[11px] text-muted-foreground; }
.panel { @apply rounded-xl border bg-card p-3 shadow-xs sm:p-4; }
.panel-title { @apply mb-2.5 flex items-center gap-2 text-[13px] font-medium; }
.count { @apply rounded-full bg-muted px-1.5 text-[11px] font-normal text-muted-foreground tabular-nums; }
.link { @apply ml-auto inline-flex items-center gap-0.5 text-xs font-normal text-primary hover:underline; }
.empty { @apply text-[13px] text-muted-foreground; }
</style>
