<script setup lang="ts">
// Chat view of the Claude Code session (from the server transcript, live over SSE).
// User on the right, Claude on the left as one turn block: text + work log (reads, commands, file diffs).
// Factory's automatic messages to the agent sit in the middle as small system notes.
import { computed, nextTick, onMounted, ref, useTemplateRef, watch } from 'vue'
import { useTextareaAutosize } from '@vueuse/core'
import { toast } from 'vue-sonner'
import {
  ArrowUp, Bot, Check, ChevronDown, ChevronRight, FilePen, FilePlus, FileSearch, Globe, MessageCircleQuestion,
  Search, ShieldAlert, ShieldQuestion, Split, Square, SquareTerminal, TriangleAlert, Undo2, Users, Wrench,
} from 'lucide-vue-next'
import { api, type AuditVerdict, type Job, type PermissionRequest, type QuarantinedNote, type Question, type TranscriptItem } from '@/api'
import { t } from '@/i18n'
import { formatCost, pathLabel, relativeTime, sessionModelLabel } from '@/lib/format'
import { appState } from '@/stores/app'
import { jobsState, loadTranscript, upsertJob } from '@/stores/jobs'
import { questionStage } from '@/lib/questions'
import { runsWithoutAgent } from '@/lib/chain'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import MarkdownDoc from '@/components/analysis/MarkdownDoc.vue'
import ConfirmDialog from '@/components/memory/ConfirmDialog.vue'
import RevealText from '@/components/common/RevealText.vue'

const props = defineProps<{ job: Job }>()
const running = computed(() => props.job.state === 'running')
const asking = computed(() => props.job.state === 'question')
const finished = computed(() => props.job.stage === 'done')
// Handoff threshold (0 = off); context of a session over the threshold is shown in amber
const noAgent = computed(() => runsWithoutAgent(props.job, appState.projects.find(p => p.id === props.job.projectId)?.pipeline))
const workingLabel = computed(() => (noAgent.value ? t('jobs.stepRunning') : t('jobs.claudeWorking')))
const handoffThreshold = computed(() => appState.projects.find(p => p.id === props.job.projectId)?.pipeline.handoffContextTokens ?? 0)
const overThreshold = (n: number) => handoffThreshold.value > 0 && n > handoffThreshold.value

// ---------- transcript ----------
const MAX = 500
const STEP = 200
const limit = ref(STEP)
const loading = ref(false)
const items = computed(() => jobsState.transcripts[props.job.id] ?? [])
const canLoadMore = computed(() => items.value.length >= limit.value && limit.value < MAX)

async function load() {
  loading.value = true
  try {
    await loadTranscript(props.job.id, limit.value)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    loading.value = false
  }
}
async function loadMore() {
  limit.value = Math.min(MAX, limit.value + STEP)
  await load()
}
onMounted(async () => { await load(); scrollEnd(false) })

type ToolItem = Extract<TranscriptItem, { kind: 'tool' }>
type SubItem = Extract<TranscriptItem, { kind: 'subagent' }>
type UserItem = Extract<TranscriptItem, { kind: 'user' }>
type Part =
  | { id: number; kind: 'text'; text: string }
  | { id: number; kind: 'tools'; calls: { id: number; c: ToolItem }[] }
  | { id: number; kind: 'subagents'; agents: SubItem[] }
type Block =
  | { id: number; kind: 'user' | 'system'; text: string; at: string }
  | { id: number; kind: 'turn'; at: string | null; parts: Part[] }

// Old records have no `system` field: Factory's known message patterns
const SYSTEM_RE = /^(The user answered your questions|You ended your turn|Analyze job|Plan job|Develop (task|job)|Continue job|Message from the user:|You are continuing)/
const isSystem = (it: UserItem) => it.system ?? SYSTEM_RE.test(it.text)

const blocks = computed<Block[]>(() => {
  // Drop the "running" record of a finished subagent (both arrive)
  const doneKeys = new Set(items.value.filter(x => x.kind === 'subagent' && x.status === 'done').map(x => `${(x as SubItem).name}|${(x as SubItem).task}`))
  const out: Block[] = []
  items.value.forEach((it, id) => {
    if (it.kind === 'user') {
      out.push({ id, kind: isSystem(it) ? 'system' : 'user', text: it.text, at: it.at })
      return
    }
    if (it.kind === 'subagent' && it.status === 'running' && doneKeys.has(`${it.name}|${it.task}`)) return
    // Consecutive agent items are gathered into one Claude turn
    let b = out[out.length - 1]
    if (b?.kind !== 'turn') {
      b = { id, kind: 'turn', at: null, parts: [] }
      out.push(b)
    }
    const last = b.parts[b.parts.length - 1]
    if (it.kind === 'assistant') {
      b.at ??= it.at
      b.parts.push({ id, kind: 'text', text: it.text })
    } else if (it.kind === 'tool') {
      if (last?.kind === 'tools') last.calls.push({ id, c: it })
      else b.parts.push({ id, kind: 'tools', calls: [{ id, c: it }] })
    } else {
      if (last?.kind === 'subagents') last.agents.push(it)
      else b.parts.push({ id, kind: 'subagents', agents: [it] })
    }
  })
  return out
})

// Recent edits start expanded: the code being developed should show in the stream
const recentEdits = computed(() => {
  const ids: number[] = []
  items.value.forEach((it, id) => { if (it.kind === 'tool' && it.preview) ids.push(id) })
  return new Set(ids.slice(-3))
})
const toggled = ref(new Map<number, boolean>())
const isOpen = (id: number, def: boolean) => toggled.value.get(id) ?? def
function toggle(id: number, def: boolean) {
  const m = new Map(toggled.value)
  m.set(id, !isOpen(id, def))
  toggled.value = m
}

const toolIcon: Record<string, typeof Wrench> = {
  Read: FileSearch, Edit: FilePen, Write: FilePlus, Bash: SquareTerminal, Grep: Search, Glob: Search, Task: Users, WebFetch: Globe,
}
const KNOWN_VERBS = ['Read', 'Edit', 'Write', 'Bash', 'Grep', 'Glob']
const verb = (tool: string) => KNOWN_VERBS.includes(tool) ? t(`jobs.toolVerbs.${tool}`) : tool.replace(/^mcp__sf__/, '')
const diffLines = (p: string) => p.split('\n').map(l => ({ sign: l[0], text: l.slice(1) }))
const clock = (iso: string | null) => iso ? new Date(iso).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) : ''

// ---------- sessions ----------
const sessions = computed(() => [...props.job.sessions].reverse())
const current = computed(() => sessions.value[0] ?? null)
const modelLabel = computed(() => sessionModelLabel(props.job.sessions))

// ---------- composer: always open like Claude Code; if a question is pending it becomes the answer ----------
const composer = useTemplateRef<HTMLTextAreaElement>('composer')
const { input } = useTextareaAutosize({ element: composer })
const scroller = ref<HTMLElement>()
const scrollEnd = (smooth = true) => nextTick(() => scroller.value?.scrollTo({ top: scroller.value.scrollHeight, behavior: smooth ? 'smooth' : 'auto' }))
watch(() => items.value.length, () => {
  const el = scroller.value
  // Don't pull the stream if the user has scrolled up
  if (!el || el.scrollHeight - el.scrollTop - el.clientHeight < 160) scrollEnd()
})

// Unanswered questions asked during planning/development, at the end of the stream (analysis questions are in the Analysis tab)
const pendingQs = computed(() => asking.value && props.job.stage !== 'analysis'
  ? props.job.questions.filter(q => !q.answer?.length && questionStage(q) === props.job.stage)
  : [])
const permissions = computed(() => props.job.permissions ?? [])
// Guardrail: suspicious external comments in quarantine and the audit awaiting approval
const quarantined = computed(() => (props.job.quarantine ?? []).filter(e => e.state === 'pending'))
const audit = computed(() => props.job.guardrail ?? null)
const hasPending = computed(() => !!(permissions.value.length || pendingQs.value.length || quarantined.value.length || audit.value))
watch(() => pendingQs.value.length + permissions.value.length + quarantined.value.length + (audit.value ? 1 : 0), n => n && scrollEnd())
const multiPick = ref<Record<string, string[]>>({})
const picked = (q: Question, label: string) => (multiPick.value[q.id] ?? []).includes(label)

const busy = ref(false)
async function guarded(fn: (pid: string) => Promise<Job>) {
  const pid = jobsState.projectId
  if (!pid || busy.value) return false
  busy.value = true
  try {
    upsertJob(await fn(pid))
    return true
  } catch (e) {
    toast.error((e as Error).message)
    return false
  } finally {
    busy.value = false
  }
}
const answer = (q: Question, value: string[]) => value.length && asking.value
  ? guarded(pid => api.answerJob(pid, props.job.id, [{ id: q.id, answer: value }]))
  : Promise.resolve(false)
function choose(q: Question, label: string) {
  if (!q.multi) return answer(q, [label])
  const cur = multiPick.value[q.id] ?? []
  multiPick.value = { ...multiPick.value, [q.id]: cur.includes(label) ? cur.filter(x => x !== label) : [...cur, label] }
}
const decide = (p: PermissionRequest, decision: 'once' | 'always' | 'deny') =>
  guarded(pid => api.decidePermission(pid, props.job.id, p.id, decision))

// Guardrail decisions: the error (409 included) is reported and the job is re-read (the shown record may be stale)
async function guardDecision(fn: (pid: string) => Promise<Job>) {
  const pid = jobsState.projectId
  if (!pid || busy.value) return null
  busy.value = true
  try {
    const job = await fn(pid)
    upsertJob(job)
    return job
  } catch (e) {
    toast.error((e as Error).message)
    try { upsertJob(await api.getJob(pid, props.job.id)) } catch { /* the toast is enough */ }
    return null
  } finally {
    busy.value = false
  }
}
const decideQuarantine = (e: QuarantinedNote, action: 'forward' | 'dismiss') =>
  guardDecision(pid => api.decideQuarantine(pid, props.job.id, e.note.id, action, e.key))

const VERDICT_TONE: Record<AuditVerdict, string> = {
  aligned: 'border-success/40 bg-success/10 text-success',
  outOfScope: 'border-warning/40 bg-warning/10 text-warning',
  risky: 'border-warning/40 bg-warning/10 text-warning',
  harmful: 'border-destructive/40 bg-destructive/10 text-destructive',
  failed: 'border-destructive/40 bg-destructive/10 text-destructive',
}
// Revert was attempted but couldn't be completed (the job is still held)
const revertAttempted = computed(() => !!audit.value?.revertAttempted)
// "Finish revert anyway" only when there is no turn-start snapshot at all and after a revert was attempted (the server accepts it only then)
const canForce = computed(() => !!audit.value?.snapshotError && !props.job.taint?.snapshot && revertAttempted.value)
const revertOpen = ref(false)
const forceOpen = ref(false)
async function approveAudit() {
  const a = audit.value
  if (!a) return
  const job = await guardDecision(pid => api.decideGuardrail(pid, props.job.id, a.id, 'approve'))
  // If the slot changed after the audit it is audited again: the event list says so
  if (!job || job.guardrail) return
  if (job.taint) toast.info(t('jobs.guard.recheck'))
  else toast.success(t('jobs.guard.approved'))
}
async function revertAudit(force: boolean) {
  const a = audit.value
  if (!a) return
  const job = await guardDecision(pid => api.decideGuardrail(pid, props.job.id, a.id, 'revert', force))
  revertOpen.value = false
  forceOpen.value = false
  if (!job) return
  if (job.guardrail?.id === a.id) toast.warning(t('jobs.guard.revertIncomplete'))
  else toast.success(t('jobs.guard.reverted'))
}

// Split proposal: decision card if the plan splits into independent groups
const splitGroups = computed(() => props.job.state === 'approval' && props.job.splitProposal?.length ? props.job.splitProposal : [])
const taskTitle = (key: string) => props.job.tasks.find(x => x.key === key)?.title ?? ''
watch(() => splitGroups.value.length, n => n && scrollEnd())
async function decideSplit(split: boolean) {
  const pid = jobsState.projectId
  if (!pid || busy.value) return
  busy.value = true
  try {
    const jobs = await api.splitJob(pid, props.job.id, split)
    jobs.forEach(upsertJob)
    if (jobs.length > 1) toast.success(t('jobs.split.done', { n: jobs.length - 1 }))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}

const hint = computed(() => finished.value ? t('jobs.chatDone') : asking.value ? t('jobs.answerHint') : running.value ? t('jobs.chatHintLive') : t('jobs.chatHintResume'))
async function send() {
  const text = input.value.trim()
  if (!text || finished.value) return
  const q = asking.value ? props.job.questions.find(x => !x.answer?.length) : undefined
  const ok = q ? await answer(q, [text]) : await guarded(pid => api.messageJob(pid, props.job.id, text))
  if (ok) {
    input.value = ''
    scrollEnd()
  }
}
const stop = () => guarded(pid => api.stopJob(pid, props.job.id))
function onKey(e: KeyboardEvent) {
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); send() }
}
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <!-- Session bar -->
    <div class="flex items-center gap-2 border-b bg-background px-3 py-1.5 text-xs">
      <DropdownMenu>
        <DropdownMenuTrigger class="flex min-w-0 items-center gap-1 rounded px-1.5 py-1 hover:bg-accent">
          <span class="truncate font-medium">{{ job.key }}<template v-if="current"> · {{ t(`jobs.stages.${current.stage}`) }}</template></span>
          <ChevronDown class="size-3 shrink-0 text-muted-foreground" />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" class="w-72">
          <p v-if="!sessions.length" class="px-2 py-1.5 text-xs text-muted-foreground">{{ t('jobs.noSessions') }}</p>
          <DropdownMenuItem v-for="s in sessions" :key="s.id" class="text-xs" @select.prevent>
            <span class="flex-1 truncate">{{ t(`jobs.stages.${s.stage}`) }}</span>
            <span class="text-muted-foreground">{{ relativeTime(s.startedAt) }}<template v-if="s.costUsd"> · {{ formatCost(s.costUsd) }}</template><template v-if="s.contextTokens"> · <span :class="overThreshold(s.contextTokens) && 'text-amber-600 dark:text-amber-400'">≈{{ s.contextTokens.toLocaleString() }} ctx</span></template></span>
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      <span v-if="running" class="ml-auto flex min-w-0 shrink items-center gap-1.5 rounded-full bg-primary/10 px-2 py-0.5 text-primary">
        <span class="size-1.5 shrink-0 animate-pulse rounded-full bg-primary" /> <span class="hidden sm:inline">{{ workingLabel }}</span>
        <span v-if="modelLabel && !noAgent" class="truncate font-mono text-[11px] text-primary/70">{{ modelLabel }}</span>
      </span>
    </div>

    <!-- Stream: recessed background, messages as cards on top -->
    <div ref="scroller" class="min-h-0 flex-1 overflow-y-auto bg-muted/50 dark:bg-muted/30">
      <div class="mx-auto max-w-3xl space-y-4 px-3 py-4 text-[13px] leading-relaxed sm:px-4">
        <div v-if="canLoadMore" class="flex justify-center">
          <Button variant="ghost" size="sm" class="h-7 text-xs" :disabled="loading" @click="loadMore">{{ t('jobs.loadOlder') }}</Button>
        </div>
        <p v-if="!blocks.length && !loading" class="py-10 text-center text-xs text-muted-foreground">{{ t('jobs.chatEmpty') }}</p>

        <template v-for="b in blocks" :key="b.id">
          <!-- User -->
          <div v-if="b.kind === 'user'" class="flex flex-col items-end gap-0.5 pl-10">
            <p class="max-w-full rounded-2xl rounded-br-md bg-primary px-3 py-2 whitespace-pre-wrap text-primary-foreground shadow-sm">{{ b.text }}</p>
            <span class="px-1 text-[10px] text-muted-foreground">{{ clock(b.at) }}</span>
          </div>

          <!-- Factory → Claude system note -->
          <div v-else-if="b.kind === 'system'" class="flex justify-center">
            <button
              type="button"
              class="max-w-[90%] min-w-0 rounded-lg border border-dashed bg-background/60 px-2.5 py-1 text-left text-[11px] text-muted-foreground hover:bg-background"
              @click="toggle(b.id, false)"
            >
              <span class="flex min-w-0 items-center gap-1.5">
                <component :is="isOpen(b.id, false) ? ChevronDown : ChevronRight" class="size-3 shrink-0" />
                <span class="shrink-0 font-medium">{{ t('jobs.systemNote') }}</span>
                <span v-if="!isOpen(b.id, false)" class="truncate">{{ b.text.split('\n')[0] }}</span>
              </span>
              <span v-if="isOpen(b.id, false)" class="mt-1 block whitespace-pre-wrap">{{ b.text }}</span>
            </button>
          </div>

          <!-- Claude turn -->
          <div v-else-if="b.kind === 'turn'" class="flex gap-2.5">
            <span class="mt-0.5 grid size-6 shrink-0 place-items-center rounded-full bg-primary text-[13px] text-primary-foreground shadow-sm select-none">✻</span>
            <div class="min-w-0 flex-1 space-y-2">
              <p class="flex items-baseline gap-2 text-xs">
                <span class="font-semibold">Claude</span>
                <span class="text-[10px] text-muted-foreground">{{ clock(b.at) }}</span>
              </p>
              <template v-for="p in b.parts" :key="p.id">
                <div v-if="p.kind === 'text'" class="rounded-2xl rounded-tl-md border bg-card px-3 py-2 shadow-xs">
                  <MarkdownDoc compact :source="p.text" class="text-[13px]!" />
                </div>

                <!-- Work log: reads, commands, file diffs -->
                <div v-else-if="p.kind === 'tools'" class="overflow-hidden rounded-xl border bg-background/80">
                  <div v-for="{ id, c } in p.calls" :key="id" class="border-b last:border-b-0">
                    <button
                      type="button" class="flex w-full min-w-0 items-center gap-2 px-2.5 py-1.5 text-left text-xs enabled:hover:bg-accent/50"
                      :disabled="!c.preview && !c.output" @click="toggle(id, recentEdits.has(id))"
                    >
                      <component :is="toolIcon[c.tool] ?? Wrench" class="size-3.5 shrink-0" :class="c.status === 'error' ? 'text-destructive' : c.preview ? 'text-primary' : 'text-muted-foreground'" />
                      <span class="shrink-0 font-medium">{{ verb(c.tool) }}</span>
                      <span class="min-w-0 truncate font-mono text-[11px] text-muted-foreground">{{ c.target }}</span>
                      <component :is="isOpen(id, recentEdits.has(id)) ? ChevronDown : ChevronRight" v-if="c.preview || c.output" class="ml-auto size-3 shrink-0 text-muted-foreground" />
                    </button>
                    <template v-if="isOpen(id, recentEdits.has(id))">
                      <pre v-if="c.preview" class="max-h-72 overflow-auto border-t bg-muted/40 py-1 font-mono text-[11px] leading-snug"><span
                        v-for="(l, k) in diffLines(c.preview)" :key="k" class="block px-2.5 whitespace-pre"
                        :class="l.sign === '+' ? 'bg-success/10 text-success' : l.sign === '-' ? 'bg-destructive/10 text-destructive' : ''"
                      ><span class="mr-2 opacity-60 select-none">{{ l.sign }}</span>{{ l.text }}</span></pre>
                      <pre v-else-if="c.output" class="max-h-56 overflow-auto border-t bg-muted/40 px-2.5 py-1.5 font-mono text-[11px] whitespace-pre-wrap" :class="c.status === 'error' ? 'text-destructive' : 'text-muted-foreground'">{{ c.output }}</pre>
                    </template>
                  </div>
                </div>

                <!-- Subagents -->
                <div v-else class="grid gap-1.5 sm:grid-cols-2">
                  <div v-for="(a, k) in p.agents" :key="k" class="flex items-start gap-2 rounded-xl border bg-card px-2.5 py-1.5 text-xs shadow-xs">
                    <Bot class="mt-0.5 size-3.5 shrink-0" :class="a.status === 'running' ? 'text-primary' : 'text-success'" />
                    <div class="min-w-0">
                      <p class="truncate font-mono font-medium">{{ a.name }}</p>
                      <p class="truncate text-muted-foreground">{{ a.task }}</p>
                    </div>
                    <span v-if="a.status === 'running'" class="mt-1 ml-auto size-1.5 shrink-0 animate-pulse rounded-full bg-primary" />
                    <Check v-else class="ml-auto size-3.5 shrink-0 text-success" />
                  </div>
                </div>
              </template>
            </div>
          </div>
        </template>

        <!-- Split proposal -->
        <div v-if="splitGroups.length" class="flex gap-2.5">
          <span class="mt-0.5 grid size-6 shrink-0 place-items-center rounded-full bg-primary text-[13px] text-primary-foreground shadow-sm select-none">✻</span>
          <article class="min-w-0 flex-1 rounded-2xl rounded-tl-md border border-primary/40 bg-card px-3 py-2.5 shadow-sm ring-2 ring-primary/10">
            <p class="flex items-center gap-1.5 text-xs font-medium">
              <Split class="size-3.5 text-primary" /> {{ t('jobs.split.title', { n: splitGroups.length }) }}
            </p>
            <p class="mt-0.5 text-[11px] text-muted-foreground">{{ t('jobs.split.hint') }}</p>
            <ol class="mt-2 space-y-1">
              <li v-for="(g, i) in splitGroups" :key="i" class="rounded-lg border px-2.5 py-1.5 text-xs">
                <span class="font-medium">{{ t('jobs.split.group', { i: i + 1 }) }}</span>
                <span v-for="k in g" :key="k" class="block min-w-0 truncate"><span class="font-mono text-muted-foreground">{{ k }}</span> {{ taskTitle(k) }}</span>
              </li>
            </ol>
            <div class="mt-2 flex flex-wrap gap-1.5">
              <Button size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="decideSplit(true)"><Split class="size-3.5" /> {{ t('jobs.split.confirm') }}</Button>
              <Button size="sm" variant="outline" class="h-7 px-2 text-xs" :disabled="busy" @click="decideSplit(false)">{{ t('jobs.split.keep') }}</Button>
            </div>
          </article>
        </div>

        <!-- Non-risky ignored files that changed in the last passed tainted-round audit (names escaped) -->
        <details v-if="!audit && job.ignoredChanges?.length" class="ml-8 text-[11px]">
          <summary class="cursor-pointer text-muted-foreground hover:text-foreground">{{ t('jobs.guard.ignoredChanges', { n: job.ignoredChanges.length }) }}</summary>
          <p class="mt-0.5 flex flex-wrap gap-1">
            <span v-for="f in job.ignoredChanges" :key="f" class="rounded bg-muted px-1 font-mono text-[10px] break-all"><RevealText :text="pathLabel(f)" /></span>
          </p>
        </details>

        <!-- Pending from Claude: permissions and questions -->
        <div v-if="hasPending" class="flex gap-2.5">
          <span class="mt-0.5 grid size-6 shrink-0 place-items-center rounded-full bg-warning text-[13px] text-white shadow-sm select-none">✻</span>
          <div class="min-w-0 flex-1 space-y-2">
            <!-- Guardrail audit: change made from external feedback -->
            <article v-if="audit" class="rounded-2xl rounded-tl-md border border-destructive/40 bg-card px-3 py-2.5 shadow-sm ring-2 ring-destructive/10">
              <p class="flex flex-wrap items-center gap-1.5 text-xs font-medium">
                <ShieldAlert class="size-3.5 text-destructive" /> {{ t('jobs.guard.auditTitle') }}
                <span class="rounded border px-1.5 py-px text-[10px] font-normal" :class="VERDICT_TONE[audit.verdict]">{{ t(`jobs.guard.verdicts.${audit.verdict}`) }}</span>
              </p>
              <ul v-if="audit.reasons.length" class="mt-1 list-disc space-y-0.5 pl-4 text-xs" lang="en">
                <li v-for="(r, i) in audit.reasons" :key="i" class="break-words whitespace-pre-wrap"><RevealText :text="r" /></li>
              </ul>
              <div v-if="audit.protectedChanges.length" class="mt-1.5">
                <p class="text-[11px] text-muted-foreground">{{ t('jobs.guard.protectedChanges') }}</p>
                <p class="mt-0.5 flex flex-wrap gap-1">
                  <span v-for="f in audit.protectedChanges" :key="f" class="rounded bg-muted px-1 font-mono text-[10px] break-all"><RevealText :text="pathLabel(f)" /></span>
                </p>
              </div>
              <p v-if="audit.outsideGit.length" class="mt-1.5 flex items-start gap-1 text-[11px] text-warning"><TriangleAlert class="mt-0.5 size-3 shrink-0" /> <span class="break-words">{{ t('jobs.guard.outsideGit', { list: audit.outsideGit.join(', ') }) }}</span></p>
              <details v-if="audit.ignoredChanges?.length" class="mt-1 text-[11px]">
                <summary class="cursor-pointer text-muted-foreground hover:text-foreground">{{ t('jobs.guard.ignoredChanges', { n: audit.ignoredChanges.length }) }}</summary>
                <p class="mt-0.5 flex flex-wrap gap-1">
                  <span v-for="f in audit.ignoredChanges" :key="f" class="rounded bg-muted px-1 font-mono text-[10px] break-all"><RevealText :text="pathLabel(f)" /></span>
                </p>
              </details>
              <p v-if="audit.unverifiedDirs?.length" class="mt-1 flex items-start gap-1 text-[11px] text-warning"><TriangleAlert class="mt-0.5 size-3 shrink-0" /> <span class="break-words">{{ t('jobs.guard.unverifiedDirs', { list: audit.unverifiedDirs.join(', ') }) }}</span></p>
              <p v-if="audit.snapshotError" class="mt-1 flex items-start gap-1 text-[11px] text-warning"><TriangleAlert class="mt-0.5 size-3 shrink-0" /> {{ t('jobs.guard.snapshotError') }}</p>
              <p v-if="revertAttempted" class="mt-1 flex items-start gap-1 text-[11px] text-destructive"><TriangleAlert class="mt-0.5 size-3 shrink-0" /> {{ t('jobs.guard.revertIncomplete') }}</p>
              <details v-if="audit.diffStat.trim()" class="mt-1.5 text-[11px]">
                <summary class="cursor-pointer text-muted-foreground hover:text-foreground">{{ t('jobs.guard.diffStat') }}</summary>
                <pre class="mt-1 max-h-56 overflow-auto rounded-md bg-muted px-2 py-1.5 font-mono text-[11px] whitespace-pre">{{ audit.diffStat }}</pre>
              </details>
              <!-- The diff the audit saw: plain text (not HTML/markdown), invisible characters escaped -->
              <details v-if="audit.diff?.trim()" class="mt-1 text-[11px]">
                <summary class="cursor-pointer text-muted-foreground hover:text-foreground">{{ t('jobs.guard.showDiff') }}</summary>
                <pre class="mt-1 max-h-96 overflow-auto rounded-md bg-muted px-2 py-1.5 font-mono text-[11px] break-words whitespace-pre-wrap"><RevealText :text="audit.diff" /></pre>
                <p v-if="audit.diffTruncated" class="mt-0.5 flex items-start gap-1 text-warning"><TriangleAlert class="mt-0.5 size-3 shrink-0" /> {{ t('jobs.guard.diffTruncated') }}</p>
              </details>
              <div class="mt-2 flex flex-wrap gap-1.5">
                <Button size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="approveAudit"><Check class="size-3.5" /> {{ t('jobs.guard.approve') }}</Button>
                <Button size="sm" variant="outline" class="h-7 px-2 text-xs text-destructive hover:text-destructive" :disabled="busy" @click="revertOpen = true"><Undo2 class="size-3.5" /> {{ t('jobs.guard.revert') }}</Button>
                <Button v-if="canForce" size="sm" variant="ghost" class="h-7 px-2 text-xs text-destructive hover:text-destructive" :disabled="busy" @click="forceOpen = true">{{ t('jobs.guard.forceRevert') }}</Button>
              </div>
            </article>

            <!-- Quarantine: suspicious external comments held by the Wait screen -->
            <article v-for="e in quarantined" :key="e.note.id" class="rounded-2xl rounded-tl-md border border-warning/50 bg-card px-3 py-2.5 shadow-sm ring-2 ring-warning/10">
              <p class="flex flex-wrap items-center gap-1.5 text-xs font-medium">
                <ShieldAlert class="size-3.5 text-warning" /> {{ t('jobs.guard.quarantineTitle') }}
                <span class="font-normal text-muted-foreground">· <RevealText :text="e.note.author" /> <span class="text-[10px]">({{ t(`jobs.guard.trust.${e.note.trust}`) }})</span></span>
              </p>
              <p class="mt-1 max-h-56 overflow-auto rounded-md bg-muted px-2 py-1.5 text-xs break-words whitespace-pre-wrap"><RevealText :text="e.note.text" /></p>
              <p v-if="e.reason" class="mt-1 text-[11px] break-words whitespace-pre-wrap text-muted-foreground" lang="en"><RevealText :text="e.reason" /></p>
              <p class="mt-0.5 text-[11px] text-muted-foreground">{{ t('jobs.guard.quarantineHint') }}</p>
              <div class="mt-2 flex flex-wrap gap-1.5">
                <Button size="sm" variant="outline" class="h-7 px-2 text-xs" :disabled="busy" @click="decideQuarantine(e, 'forward')">{{ t('jobs.guard.forward') }}</Button>
                <Button size="sm" variant="ghost" class="h-7 px-2 text-xs" :disabled="busy" @click="decideQuarantine(e, 'dismiss')">{{ t('jobs.guard.dismiss') }}</Button>
              </div>
            </article>

            <article v-for="p in permissions" :key="p.id" class="rounded-2xl rounded-tl-md border border-warning/50 bg-card px-3 py-2.5 shadow-sm ring-2 ring-warning/10">
              <p v-if="p.tainted" class="mb-1 flex items-start gap-1 text-[11px] text-warning"><TriangleAlert class="mt-0.5 size-3 shrink-0" /> {{ t('jobs.permission.tainted') }}</p>
              <p class="flex flex-wrap items-center gap-1.5 text-xs font-medium">
                <ShieldQuestion class="size-3.5 text-warning" /> {{ t('jobs.permission.title') }}
                <span v-if="p.outsideSlot" class="rounded border border-destructive/40 bg-destructive/10 px-1.5 py-px text-[10px] font-normal text-destructive">{{ t('jobs.permission.outsideSlot') }}</span>
              </p>
              <p v-if="p.description" class="mt-1 text-xs break-words whitespace-pre-wrap text-muted-foreground"><RevealText :text="p.description" /></p>
              <pre class="mt-1.5 overflow-x-auto rounded-md bg-muted px-2 py-1.5 font-mono text-[11px] whitespace-pre-wrap">{{ p.tool === 'Bash' ? '$ ' : p.tool + ': ' }}{{ p.command }}</pre>
              <div class="mt-2 flex flex-wrap gap-1.5">
                <Button size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="decide(p, 'once')">{{ t('jobs.permission.once') }}</Button>
                <Button v-if="p.prefix && !p.tainted" size="sm" variant="outline" class="h-7 max-w-full px-2 text-xs" :disabled="busy" @click="decide(p, 'always')">
                  <span class="truncate">{{ t('jobs.permission.always') }} <code class="font-mono">{{ p.prefix }}</code></span>
                </Button>
                <Button size="sm" variant="ghost" class="h-7 px-2 text-xs text-destructive hover:text-destructive" :disabled="busy" @click="decide(p, 'deny')">{{ t('jobs.permission.deny') }}</Button>
              </div>
              <p v-if="p.prefix && !p.tainted" class="mt-1.5 text-[11px] text-muted-foreground">{{ t('jobs.permission.alwaysHint', { p: p.prefix }) }}</p>
            </article>

            <article v-for="q in pendingQs" :key="q.id" class="rounded-2xl rounded-tl-md border border-warning/50 bg-card px-3 py-2.5 shadow-sm ring-2 ring-warning/10">
              <p class="flex items-center gap-1.5 text-[11px] text-muted-foreground">
                <MessageCircleQuestion class="size-3.5 text-warning" />
                <span v-if="q.topic" class="rounded bg-muted px-1">{{ q.topic }}</span>
                <span v-if="q.multi">{{ t('jobs.analysis.multi') }}</span>
              </p>
              <p class="mt-1 font-medium text-pretty">{{ q.question }}</p>
              <p v-if="q.why" class="mt-0.5 text-xs text-pretty text-muted-foreground">{{ q.why }}</p>
              <div v-if="q.options.length" class="mt-2 space-y-1">
                <button
                  v-for="o in q.options" :key="o.label" type="button" :disabled="busy"
                  class="flex w-full items-start gap-2 rounded-lg border px-2.5 py-1.5 text-left text-xs transition-colors disabled:opacity-60"
                  :class="picked(q, o.label) ? 'border-primary/50 bg-brand-soft' : 'hover:bg-accent/60'"
                  @click="choose(q, o.label)"
                >
                  <span v-if="q.multi" class="mt-0.5 grid size-3.5 shrink-0 place-items-center rounded-[3px] border" :class="picked(q, o.label) && 'border-primary bg-primary text-primary-foreground'">
                    <Check v-if="picked(q, o.label)" class="size-2.5" />
                  </span>
                  <span class="min-w-0 flex-1">
                    <span class="font-medium">{{ o.label }}</span>
                    <span v-if="o.recommended" class="ml-1.5 rounded bg-success/15 px-1 text-[10px] text-success">{{ t('jobs.analysis.recommended') }}</span>
                    <span v-if="o.detail" class="block text-[11px] text-muted-foreground">{{ o.detail }}</span>
                  </span>
                </button>
                <div v-if="q.multi" class="flex justify-end pt-1">
                  <Button size="sm" class="h-7 px-2 text-xs" :disabled="busy || !multiPick[q.id]?.length" @click="answer(q, multiPick[q.id] ?? [])">
                    <ArrowUp class="size-3.5" /> {{ t('jobs.send') }}
                  </Button>
                </div>
              </div>
            </article>
          </div>
        </div>

        <!-- Live: what Claude is doing right now -->
        <div v-else-if="running" class="flex items-center gap-2.5">
          <span class="grid size-6 shrink-0 place-items-center rounded-full bg-primary/15 text-[13px] text-primary select-none"><span class="claude-spin">✻</span></span>
          <p class="flex min-w-0 items-center gap-2 rounded-full border bg-card px-3 py-1 text-xs shadow-xs">
            <span class="min-w-0 truncate">{{ job.note || workingLabel + '…' }}</span>
            <span class="typing flex shrink-0 gap-0.5"><i /><i /><i /></span>
          </p>
        </div>
      </div>
    </div>

    <ConfirmDialog
      v-model:open="revertOpen" destructive :busy="busy" :title="t('jobs.guard.revertTitle')" :description="t('jobs.guard.revertDesc')"
      :action="t('jobs.guard.revert')" @confirm="revertAudit(false)"
    />
    <ConfirmDialog
      v-model:open="forceOpen" destructive :busy="busy" :title="t('jobs.guard.forceTitle')" :description="t('jobs.guard.forceDesc')"
      :action="t('jobs.guard.forceRevert')" @confirm="revertAudit(true)"
    />

    <!-- Composer -->
    <div class="border-t bg-background p-2">
      <div class="mx-auto max-w-3xl rounded-xl border bg-background shadow-sm focus-within:border-primary/50 focus-within:ring-2 focus-within:ring-primary/10" :class="finished && 'opacity-70'">
        <textarea
          ref="composer" v-model="input" rows="1" :disabled="finished"
          class="block max-h-40 w-full resize-none bg-transparent px-3 pt-2 text-base outline-none placeholder:text-muted-foreground sm:text-[13px]"
          :placeholder="asking ? t('jobs.answerPlaceholder') : t('jobs.chatPlaceholder')"
          @keydown="onKey"
        />
        <div class="flex items-center gap-1 px-1.5 pb-1.5">
          <span class="min-w-0 truncate text-[11px] text-muted-foreground">{{ hint }}</span>
          <div class="ml-auto flex gap-1">
            <Button v-if="running" variant="outline" size="sm" class="h-7 gap-1 border-warning/40 px-2 text-xs text-warning hover:bg-warning/10 hover:text-warning" @click="stop">
              <Square class="size-3 fill-current" /> {{ t('jobs.stop') }}
            </Button>
            <Button size="sm" class="h-7 px-2 text-xs" :disabled="finished || !input.trim() || busy" :aria-label="t('jobs.send')" @click="send">
              <ArrowUp class="size-3.5" /> <span class="hidden sm:inline">{{ t('jobs.send') }}</span>
            </Button>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.claude-spin { display: inline-block; animation: claude-spin 2.4s linear infinite; }
@keyframes claude-spin { to { transform: rotate(360deg); } }
.typing i { display: block; width: 3px; height: 3px; border-radius: 9999px; background: currentColor; opacity: .35; animation: typing 1.2s infinite; }
.typing i:nth-child(2) { animation-delay: .2s; }
.typing i:nth-child(3) { animation-delay: .4s; }
@keyframes typing { 0%, 60%, 100% { opacity: .25; } 30% { opacity: 1; } }
@media (prefers-reduced-motion: reduce) {
  .claude-spin, .typing i { animation: none; }
}
</style>
