<script setup lang="ts">
// Jobs: stage strip, slots, job list and the selected job's panel (chat / browser / …).
// Data comes from stores/jobs.ts (server + SSE).
import { computed, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { onKeyStroke, useMediaQuery } from '@vueuse/core'
import { toast } from 'vue-sonner'
import { Activity, Ban, X, CircleCheck, MessageCircleQuestion, MessageSquare, Plus } from 'lucide-vue-next'
import { t } from '@/i18n'
import { joinMeta, relativeTime } from '@/lib/format'
import type { Job, Stage } from '@/api'
import { jobsState, openProject } from '@/stores/jobs'
import { appState } from '@/stores/app'
import { visibleStages } from '@/lib/stages'
import { nodeName, prStateLabel, stateLabel } from '@/lib/chain'
import { Button } from '@/components/ui/button'
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet'
import AppShell from '@/components/layout/AppShell.vue'
import PipelineStrip from '@/components/jobs/PipelineStrip.vue'
import SlotBar from '@/components/jobs/SlotBar.vue'
import JobDetail from '@/components/jobs/JobDetail.vue'
import NewJobDialog from '@/components/jobs/NewJobDialog.vue'
import { answerTab, defaultTab, needsAnswer } from '@/lib/questions'

const route = useRoute()
const router = useRouter()
const jobs = computed(() => jobsState.jobs)
const slots = computed(() => jobsState.slots)
const pipeline = computed(() => appState.projects.find(p => p.id === jobsState.projectId)?.pipeline)
/** Last read value of a job at a Wait node (card row) */
function waitValue(j: Job): string {
  const n = pipeline.value?.chain?.find(x => x.id === j.chainNode)
  const v = j.wait && n?.kind.type === 'wait' && j.wait.node === n.id ? j.wait.value : null
  if (!v || n?.kind.type !== 'wait') return ''
  return n.kind.source === 'prState' ? prStateLabel(v) : v
}
/** Part of the card row after the status label; an empty note etc. leaves no separator */
const cardMeta = (j: Job) =>
  joinMeta([
    t(`jobs.stages.${j.stage}`),
    j.stage === 'chain' && j.chainNode ? nodeName(pipeline.value, j.chainNode, j.checks) : '',
    j.stage === 'chain' && j.chainNode ? waitValue(j) : '',
    j.note,
    relativeTime(j.updatedAt),
  ])
const stages = computed(() => visibleStages(pipeline.value, jobs.value))
const totalCost = computed(() => jobs.value.reduce((n, j) => n + (j.costUsd ?? 0), 0))
async function load() {
  const id = route.params.id as string | undefined
  if (!id) return
  try {
    await openProject(id)
  } catch (e) {
    toast.error((e as Error).message)
  }
}
onMounted(load)
watch(() => route.params.id, load)
const wide = useMediaQuery('(min-width: 1280px)')

const order: Record<Job['state'], number> = { question: 0, approval: 1, blocked: 2, running: 3, waiting: 4, failed: 5, done: 6 }
// Running ones on top, then those waiting for action, then the rest (update order within a group)
const rank = (s: Job['state']) => (s === 'running' ? 0 : s === 'question' || s === 'approval' || s === 'blocked' ? 1 : 2)
const stageFilter = ref<Stage | null>(null)
const visible = computed(() => stageFilter.value
  ? jobs.value.filter(j => j.stage === stageFilter.value && (j.stage === 'done' || j.state !== 'done'))
  : jobs.value)
const sorted = computed(() => [...visible.value].sort((a, b) => rank(a.state) - rank(b.state) || order[a.state] - order[b.state] || b.updatedAt.localeCompare(a.updatedAt)))
const blocked = computed(() => jobs.value.filter(j => j.state === 'blocked' || j.state === 'failed'))
const asking = computed(() => jobs.value.filter(needsAnswer))
const approving = computed(() => jobs.value.filter(j => j.state === 'approval'))
const newOpen = ref(false)

const selectedId = computed(() => (route.query.job as string | undefined) ?? null)
const selected = computed(() => jobs.value.find(j => j.id === selectedId.value) ?? null)
const selectedSlot = computed(() => slots.value.find(s => s.lease?.jobId === selectedId.value) ?? null)
const tab = computed({
  get: () => (route.query.tab as string | undefined) ?? 'chat',
  set: (v) => router.replace({ query: { ...route.query, tab: v } }),
})

function select(id: string, tabId?: string) {
  const job = jobs.value.find(j => j.id === id)
  const fallback = job ? defaultTab(job) : 'chat'
  router.replace({ query: { job: id, tab: tabId ?? fallback } })
}
function close() {
  expanded.value = false
  router.replace({ query: {} })
}
// Full-screen panel: more room for chat and browser
const expanded = ref(false)
onKeyStroke('Escape', (e) => {
  if (!expanded.value || document.querySelector('[role="dialog"]')) return
  e.preventDefault()
  expanded.value = false
})
const sheetOpen = computed({
  get: () => !wide.value && !!selected.value && !expanded.value,
  set: (v) => { if (!v) close() },
})

const dot: Record<Job['state'], string> = {
  running: 'bg-primary animate-pulse', question: 'bg-warning ring-2 ring-warning/25', approval: 'bg-warning', waiting: 'border border-muted-foreground', blocked: 'bg-destructive', failed: 'bg-destructive', done: 'bg-success',
}
</script>

<template>
  <AppShell>
    <div class="xl:grid xl:h-[calc(100dvh-3rem)]" :class="selected && wide && !expanded ? 'xl:grid-cols-[minmax(0,1fr)_minmax(480px,46%)]' : ''">
      <!-- Left: jobs -->
      <div class="min-w-0 space-y-3 px-3 py-4 sm:px-5 xl:overflow-y-auto">
        <header class="flex flex-wrap items-start gap-x-3 gap-y-2">
          <div class="min-w-0 flex-1">
            <h1 class="text-lg font-semibold tracking-tight sm:text-xl">{{ t('jobs.title') }}</h1>
            <p class="text-xs text-muted-foreground">{{ t('jobs.subtitle') }}</p>
          </div>
          <div class="flex gap-1.5">
            <Button variant="outline" size="sm" class="h-8"><Activity /> <span class="hidden sm:inline">{{ t('jobs.events') }}</span></Button>
            <Button size="sm" class="h-8" @click="newOpen = true"><Plus /> {{ t('jobs.newJob') }}</Button>
          </div>
          <SlotBar class="w-full justify-end" :slots="slots" :jobs="jobs" :cost="totalCost" :selected="selectedId" @select="(id) => select(id)" />
        </header>

        <PipelineStrip :jobs="jobs" :stages="stages" :selected="selectedId" :stage-filter="stageFilter" @select="(id) => select(id)" @filter="(s) => (stageFilter = s)" />

        <!-- Jobs awaiting an answer -->
        <section v-if="asking.length" class="rounded-xl border border-warning/30 bg-warning/5 px-3 py-2">
          <p class="flex items-center gap-1.5 text-xs font-medium"><MessageCircleQuestion class="size-3.5 text-warning" /> {{ t('jobs.askingTitle') }} <span class="text-muted-foreground">{{ asking.length }}</span></p>
          <button v-for="j in asking" :key="j.id" type="button" class="mt-1 block w-full truncate text-left text-[13px] hover:underline" @click="select(j.id, answerTab(j))">
            <span class="font-mono text-primary">{{ j.key }}</span> {{ j.title }} <span v-if="j.note.trim()" class="text-muted-foreground">· {{ j.note }}</span>
          </button>
        </section>

        <!-- Jobs awaiting approval -->
        <section v-if="approving.length" class="rounded-xl border border-primary/25 bg-brand-soft/40 px-3 py-2">
          <p class="flex items-center gap-1.5 text-xs font-medium"><CircleCheck class="size-3.5 text-primary" /> {{ t('jobs.approvalTitle') }} <span class="text-muted-foreground">{{ approving.length }}</span></p>
          <button v-for="j in approving" :key="j.id" type="button" class="mt-1 block w-full truncate text-left text-[13px] hover:underline" @click="select(j.id, j.guardrail ? 'chat' : undefined)">
            <span class="font-mono text-primary">{{ j.key }}</span> {{ j.title }}
            <span v-if="j.guardrail" class="text-warning">· {{ t('jobs.guard.review') }}</span>
            <span v-else class="text-muted-foreground">· {{ t(`jobs.stages.${j.stage}`) }}</span>
          </button>
        </section>

        <!-- Blocked jobs -->
        <section v-if="blocked.length" class="rounded-xl border border-destructive/20 bg-destructive/5 px-3 py-2">
          <p class="flex items-center gap-1.5 text-xs font-medium"><Ban class="size-3.5 text-destructive" /> {{ t('jobs.blockedTitle') }} <span class="text-muted-foreground">{{ blocked.length }}</span></p>
          <button v-for="j in blocked" :key="j.id" type="button" class="mt-1 block w-full truncate text-left text-[13px] hover:underline" @click="select(j.id)">
            <span class="font-mono text-primary">{{ j.key }}</span> {{ j.title }} <span v-if="j.note.trim()" class="text-muted-foreground">· {{ j.note }}</span>
          </button>
        </section>

        <!-- Empty state -->
        <section v-if="!jobs.length && !jobsState.loading" class="grid place-items-center rounded-xl border border-dashed px-4 py-10 text-center">
          <div class="max-w-xs">
            <p class="text-sm font-medium">{{ t('jobs.empty.title') }}</p>
            <p class="mt-1 text-xs text-muted-foreground">{{ t('jobs.empty.hint') }}</p>
            <Button size="sm" class="mt-3 h-8" @click="newOpen = true"><Plus /> {{ t('jobs.newJob') }}</Button>
          </div>
        </section>

        <!-- All jobs -->
        <section v-else>
          <div class="mb-1.5 flex items-center gap-1.5">
            <h2 class="text-xs font-medium text-muted-foreground">{{ t('jobs.allTitle') }}</h2>
            <button
              v-if="stageFilter" type="button"
              class="flex h-5 items-center gap-1 rounded-full bg-primary/10 pr-1 pl-2 text-[11px] font-medium text-primary hover:bg-primary/20"
              :title="t('jobs.clearFilter')" @click="stageFilter = null"
            >
              {{ t(`jobs.stages.${stageFilter}`) }} · {{ sorted.length }} <X class="size-3" />
            </button>
          </div>
          <p v-if="stageFilter && !sorted.length" class="rounded-xl border border-dashed px-3 py-4 text-center text-xs text-muted-foreground">{{ t('jobs.filterEmpty') }}</p>
          <ul v-else class="divide-y overflow-hidden rounded-xl border bg-card shadow-xs">
            <li v-for="j in sorted" :key="j.id">
              <div
                role="button" tabindex="0"
                class="group flex cursor-pointer items-center gap-2.5 px-3 py-2 transition-colors hover:bg-accent/40"
                :class="selectedId === j.id && 'bg-brand-soft/60 hover:bg-brand-soft/60'"
                @click="select(j.id)" @keydown.enter="select(j.id)"
              >
                <span class="size-2 shrink-0 rounded-full" :class="dot[j.state]" />
                <div class="min-w-0 flex-1">
                  <p class="truncate text-[13px]"><span class="font-mono text-muted-foreground">{{ j.key }}</span> {{ j.title }}</p>
                  <p class="truncate text-[11px] text-muted-foreground">
                    <span :class="j.state === 'running' ? 'text-primary' : j.state === 'question' ? 'text-warning' : ''">{{ stateLabel(j, pipeline) }}</span>
                    · {{ cardMeta(j) }}
                  </p>
                </div>
                <span v-if="j.slot" class="grid size-5 shrink-0 place-items-center rounded bg-primary font-mono text-[10px] font-semibold text-primary-foreground" :title="slots.find(s => s.id === j.slot)?.name">{{ j.slot.slice(0, 2) }}</span>
                <Button
                  v-if="needsAnswer(j)" variant="ghost" size="sm"
                  class="h-7 shrink-0 bg-warning/10 px-2 text-xs text-warning hover:bg-warning/20 hover:text-warning"
                  @click.stop="select(j.id, answerTab(j))"
                >
                  <MessageCircleQuestion class="size-3.5" /> <span class="hidden md:inline">{{ t('jobs.answer') }}</span>
                </Button>
                <Button
                  v-else-if="j.state === 'running'" variant="ghost" size="sm"
                  class="h-7 shrink-0 bg-primary/10 px-2 text-xs text-primary hover:bg-primary/20 hover:text-primary"
                  @click.stop="select(j.id, 'chat')"
                >
                  <MessageSquare class="size-3.5" /> <span class="hidden md:inline">{{ t('jobs.openChat') }}</span>
                </Button>
              </div>
            </li>
          </ul>
        </section>
      </div>

      <!-- Right: side panel on wide screens -->
      <aside v-if="selected && wide && !expanded" class="min-h-0 border-l">
        <JobDetail v-model:tab="tab" :job="selected" :slot="selectedSlot" @close="close" @toggle-expand="expanded = true" />
      </aside>
    </div>

    <NewJobDialog v-model:open="newOpen" @created="(j) => select(j.id, 'analysis')" />

    <!-- Full-screen panel on narrow screens -->
    <Sheet v-model:open="sheetOpen">
      <SheetContent side="right" class="w-full gap-0 p-0 sm:max-w-3xl [&>button:last-child]:hidden">
        <SheetTitle class="sr-only">{{ selected?.title }}</SheetTitle>
        <SheetDescription class="sr-only">{{ selected?.note }}</SheetDescription>
        <JobDetail v-if="selected" v-model:tab="tab" :job="selected" :slot="selectedSlot" class="pt-[env(safe-area-inset-top)]" @close="close" @toggle-expand="expanded = true" />
      </SheetContent>
    </Sheet>

    <!-- Full-screen panel -->
    <Teleport to="body">
      <Transition name="fade">
        <div v-if="selected && expanded" class="fixed inset-0 z-50 bg-background pt-[env(safe-area-inset-top)]">
          <JobDetail v-model:tab="tab" :job="selected" :slot="selectedSlot" expanded class="mx-auto max-w-[1600px] border-x" @close="close" @toggle-expand="expanded = false" />
        </div>
      </Transition>
    </Teleport>
  </AppShell>
</template>
