<script setup lang="ts">
// Seeding memory from the existing project: source selection + estimate, progress of the running run, failed batches
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { ArrowRight, LoaderCircle, Pause, Play, RotateCcw, Sprout } from 'lucide-vue-next'
import { api, type SeedView } from '@/api'
import { t } from '@/i18n'
import { waitReasonKey } from '@/lib/memory'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import QueueError from './QueueError.vue'

const props = defineProps<{
  projectId: string
  enabled: boolean
  /** Panel card: shown when first offered (closes with "Not now"), while running and while awaiting approval */
  offer?: boolean
}>()
const emit = defineEmits<{ pending: [number] }>()

const view = ref<SeedView | null>(null)
const estimating = ref(false)
const busy = ref(false)
const docs = ref(true)
const git = ref(true)
const limit = ref<number | null>(null)

const run = computed(() => view.value?.run ?? null)
const open = computed(() => !!run.value && run.value.state !== 'done')
const visible = computed(() => !props.offer || (!!view.value && props.enabled && (view.value.run ? open.value || view.value.pending > 0 : !view.value.dismissed)))
const showForm = computed(() => !open.value && !(props.offer && run.value))
const est = computed(() => view.value?.estimate ?? null)
const maxLimit = computed(() => (view.value?.usesPrs ? 200 : 500))
const limitOk = computed(() => Number.isInteger(limit.value) && limit.value! >= 10 && limit.value! <= maxLimit.value)
const packages = computed(() => (docs.value ? est.value?.docPackages ?? 0 : 0) + (git.value ? est.value?.gitPackages ?? 0 : 0))
const failed = computed(() => (view.value?.packages ?? []).map((p, i) => ({ ...p, no: i + 1 })).filter(p => p.state === 'failed' || p.state === 'skipped'))
const waiting = computed(() => view.value?.packages.find(p => p.state === 'queued' && p.waitReason)?.waitReason ?? null)
const working = computed(() => view.value?.packages.some(p => p.state === 'running') ?? false)
const cost = computed(() => (view.value?.packages ?? []).reduce((n, p) => n + (p.costUsd ?? 0), 0))
const finished = computed(() => (run.value ? run.value.done + run.value.failed : 0))
const percent = computed(() => (run.value?.total ? Math.round((finished.value / run.value.total) * 100) : 0))

function apply(v: SeedView) {
  // The estimate comes only when requested; a refresh keeps the one we have
  view.value = { ...v, estimate: v.estimate ?? view.value?.estimate }
  if (limit.value == null) limit.value = v.usesPrs ? 50 : 200
  emit('pending', v.pending)
}

async function load() {
  const id = props.projectId
  try {
    const v = await api.memorySeed(id)
    if (id === props.projectId) apply(v)
  } catch (e) {
    if (!props.offer) toast.error((e as Error).message)
  }
}

async function estimate() {
  if (!limitOk.value) return
  const [id, n] = [props.projectId, limit.value!]
  estimating.value = true
  try {
    const v = await api.memorySeed(id, n)
    if (id === props.projectId && n === limit.value) apply(v)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    estimating.value = false
  }
}

let timer: ReturnType<typeof setTimeout> | null = null
let alive = true
function schedule() {
  if (timer) clearTimeout(timer)
  timer = alive && open.value ? setTimeout(async () => { await load(); schedule() }, 5000) : null
}
watch(() => props.projectId, async () => {
  view.value = null
  limit.value = null
  await load()
  schedule()
}, { immediate: true })
watch(open, schedule)
// When the form appears (and when a run finishes) new sources are counted
watch(() => !!view.value && visible.value && props.enabled && showForm.value, (show) => { if (show) estimate() }, { immediate: true })
onBeforeUnmount(() => {
  alive = false
  if (timer) clearTimeout(timer)
})

async function act(f: () => Promise<SeedView | void>, done?: string) {
  busy.value = true
  try {
    const v = await f()
    if (v) apply(v)
    if (done) toast.success(done)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}
const start = () => act(() => api.startSeed(props.projectId, { docs: docs.value, git: git.value, limit: limit.value! }), t(props.offer ? 'memory.seed.startedOffer' : 'memory.seed.started'))
const setPaused = (on: boolean) => act(() => api.seedAction(props.projectId, on ? 'pause' : 'resume'))
const retry = (pid: number) => act(() => api.retrySeed(props.projectId, pid), t('memory.queue.retried'))
const dismiss = () => act(async () => {
  await api.dismissSeed(props.projectId)
  if (view.value) view.value.dismissed = true
})
defineExpose({ reload: load })
</script>

<template>
  <Card v-if="visible" class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <div class="border-b px-3 py-2.5 sm:px-4">
      <h2 class="flex items-center gap-1.5 text-sm font-semibold">
        <Sprout class="size-3.5 text-primary" /> {{ t('memory.seed.title') }}
        <span v-if="working" class="flex items-center gap-1 text-[11px] font-normal text-primary"><LoaderCircle class="size-3 animate-spin" />{{ t('memory.queue.distilling') }}</span>
      </h2>
      <p class="text-[11px] text-muted-foreground">{{ t('memory.seed.desc') }}</p>
    </div>
    <div v-if="!view" class="p-3"><Skeleton class="h-12 w-full" /></div>
    <template v-else>
      <RouterLink
        v-if="view.pending" :to="{ path: `/projects/${projectId}/memory`, query: { tab: 'proposals' } }"
        class="flex items-center gap-1.5 border-b bg-primary/5 px-3 py-1.5 text-xs font-medium text-primary hover:underline sm:px-4"
      >{{ t('memory.seed.pending', { n: view.pending }) }} <ArrowRight class="size-3" /></RouterLink>

      <div v-if="run" class="space-y-1.5 px-3 py-2 text-xs sm:px-4" :class="showForm && 'border-b'">
        <div class="flex items-center gap-2">
          <p class="min-w-0 flex-1">
            <span class="font-medium">{{ t(`memory.seed.states.${run.state}`) }}</span>
            <span class="text-muted-foreground tabular-nums"> · {{ t('memory.seed.progress', { n: run.done, m: run.total }) }}<template v-if="cost"> · ${{ cost.toFixed(2) }}</template></span>
            <span v-if="run.failed" class="text-red-600 tabular-nums dark:text-red-400"> · {{ t('memory.seed.failedCount', { n: run.failed }) }}</span>
          </p>
          <Button v-if="open" variant="outline" size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="setPaused(run.state === 'running')">
            <Pause v-if="run.state === 'running'" class="size-3" /><Play v-else class="size-3" />
            {{ t(run.state === 'running' ? 'memory.queue.backfillPause' : 'memory.seed.resume') }}
          </Button>
        </div>
        <div
          v-if="open" class="h-1 overflow-hidden rounded-full bg-muted" role="progressbar" :aria-label="t('memory.seed.title')"
          :aria-valuenow="percent" aria-valuemin="0" aria-valuemax="100"
        ><div class="h-full bg-primary transition-[width]" :style="{ width: `${percent}%` }" /></div>
        <p v-if="run.state === 'running' && !working && waiting" class="text-[11px] text-amber-700 dark:text-amber-400">{{ t(waitReasonKey(waiting)) }}</p>
        <p v-else-if="run.state === 'running' && !working" class="text-[11px] text-muted-foreground">{{ t('memory.seed.waiting') }}</p>
        <div v-for="p in failed" :key="p.id" class="flex items-start gap-2">
          <span class="shrink-0 text-[11px] text-muted-foreground">{{ t('memory.seed.package', { n: p.no }) }}</span>
          <QueueError :item="p" />
          <Button variant="outline" size="sm" class="h-6 shrink-0 px-1.5 text-[11px]" :disabled="busy || !enabled" @click="retry(p.id)">
            <RotateCcw class="size-3" /> {{ t('memory.queue.retry') }}
          </Button>
        </div>
      </div>

      <form v-if="showForm" class="space-y-1.5 px-3 py-2 text-xs sm:px-4" @submit.prevent="start">
        <label class="flex items-center gap-2">
          <input v-model="docs" type="checkbox" class="size-3.5 shrink-0 accent-primary" :disabled="!enabled">
          <span class="flex-1">{{ t('memory.seed.docs') }}</span>
          <span v-if="est" class="text-[11px] text-muted-foreground tabular-nums">{{ t('memory.seed.docsCount', { n: est.docs, p: est.docPackages }) }}</span>
        </label>
        <div class="flex items-center gap-2">
          <label class="flex flex-1 items-center gap-2">
            <input v-model="git" type="checkbox" class="size-3.5 shrink-0 accent-primary" :disabled="!enabled">
            <span>{{ t(view.usesPrs ? 'memory.seed.prs' : 'memory.seed.commits') }}</span>
          </label>
          <input
            v-model.number="limit" type="number" min="10" :max="maxLimit" :disabled="!enabled || !git" :aria-label="t('memory.seed.limit')" :title="t('memory.seed.limit')"
            :aria-invalid="!limitOk" class="h-6 w-16 rounded-md border bg-transparent px-1.5 text-right text-xs tabular-nums aria-invalid:border-destructive" @change="estimate"
          >
          <span v-if="est" class="text-[11px] text-muted-foreground tabular-nums">{{ t('memory.seed.gitCount', { n: est.git, p: est.gitPackages }) }}</span>
        </div>
        <p v-if="!limitOk" class="text-[11px] text-destructive">{{ t('memory.seed.limitRange', { max: maxLimit }) }}</p>
        <p v-if="est?.gitError && git" class="text-[11px] break-words text-destructive">{{ t('memory.seed.gitError', { e: est.gitError }) }}</p>
        <div class="flex items-center gap-1.5 pt-0.5">
          <p class="min-w-0 flex-1 text-[11px] text-muted-foreground">
            <template v-if="!docs && !git">{{ t('memory.seed.noSource') }}</template>
            <template v-else-if="estimating">{{ t('memory.seed.counting') }}</template>
            <template v-else-if="est && limitOk">{{ packages ? t('memory.seed.calls', { n: packages }) : t('memory.seed.nothing') }}</template>
          </p>
          <Button v-if="offer" type="button" variant="ghost" size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="dismiss">{{ t('memory.seed.notNow') }}</Button>
          <Button type="submit" size="sm" class="h-7 px-2 text-xs" :disabled="busy || estimating || !enabled || !limitOk || !packages">
            <LoaderCircle v-if="busy" class="size-3 animate-spin" /><Play v-else class="size-3" /> {{ t('memory.queue.backfillStart') }}
          </Button>
        </div>
      </form>
    </template>
  </Card>
</template>
