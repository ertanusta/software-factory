<script setup lang="ts">
import { t } from '@/i18n'
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { ChevronDown, ChevronRight, CircleCheck, CircleX, LoaderCircle, Sparkles } from 'lucide-vue-next'
import { api, type MemoryAudit, type Project, type Proposal, type ProposalStatus } from '@/api'
import { relativeTime } from '@/lib/format'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'

const props = defineProps<{ project: Project }>()

const audit = ref<MemoryAudit | null>(null)
const loading = ref(true)
const starting = ref(false)
const busy = ref<string | null>(null) // id of the proposal being processed
const confirming = ref<string | null>(null) // proposal waiting for inline confirm
const open = ref<Set<string>>(new Set()) // open "Changes" sections
const applied = ref(false)
const acceptLoss = ref(false) // "I accept the loss" in the confirm box

const running = computed(() => audit.value?.state === 'running')

let timer: ReturnType<typeof setInterval> | null = null
function stopPolling() {
  if (timer) { clearInterval(timer); timer = null }
}
function startPolling() {
  if (timer) return
  timer = setInterval(async () => {
    try {
      audit.value = await api.memoryAudit(props.project.id)
    } catch { /* try again next round */ }
    if (audit.value?.state !== 'running') stopPolling()
  }, 3000)
}
watch(running, r => (r ? startPolling() : stopPolling()))
onBeforeUnmount(stopPolling)

async function load() {
  loading.value = true
  applied.value = false
  try {
    audit.value = await api.memoryAudit(props.project.id)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    loading.value = false
  }
}
watch(() => props.project.id, load, { immediate: true })

async function run() {
  starting.value = true
  try {
    audit.value = await api.startMemoryAudit(props.project.id)
    applied.value = false
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    starting.value = false
  }
}

async function apply(p: Proposal) {
  busy.value = p.id
  confirming.value = null
  try {
    audit.value = await api.applyProposal(props.project.id, p.id, acceptLoss.value)
    applied.value = true
    toast.success(t('audit.applied'))
  } catch (e) {
    toast.error((e as Error).message)
    // the error marks the proposal Failed; fetch the current state
    try { audit.value = await api.memoryAudit(props.project.id) } catch { /* ignore */ }
  } finally {
    busy.value = null
    acceptLoss.value = false
  }
}

function startConfirm(p: Proposal) {
  acceptLoss.value = false
  confirming.value = p.id
}
const hasLoss = (p: Proposal) => (p.coveredBy ?? []).some(c => !c.found)
const deletesFiles = (p: Proposal) => p.ops.some(o => o.op === 'delete')

async function reject(p: Proposal) {
  busy.value = p.id
  try {
    audit.value = await api.rejectProposal(props.project.id, p.id)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = null
  }
}

function toggleOpen(id: string) {
  const s = new Set(open.value)
  if (s.has(id)) s.delete(id); else s.add(id)
  open.value = s
}

const statusTones: Record<ProposalStatus, string> = {
  pending: 'bg-muted/40 text-muted-foreground',
  applied: 'border-green-500/40 bg-green-500/10 text-green-600 dark:text-green-400',
  rejected: 'bg-muted/40 text-muted-foreground',
  failed: 'border-red-500/40 bg-red-500/10 text-red-600 dark:text-red-400',
}

const pending = computed(() => (audit.value?.proposals ?? []).filter(p => p.status === 'pending'))
const totalAlways = computed(() => pending.value.reduce((a, p) => a + p.savedAlways, 0))
const totalOnDemand = computed(() => pending.value.reduce((a, p) => a + p.savedOnDemand, 0))
const savedText = (a: number, o: number) => t('audit.saved', { always: a, onDemand: o })
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <CardHeader class="flex flex-row items-start justify-between gap-2 border-b px-4 py-3 sm:px-5">
      <div class="min-w-0">
        <CardTitle class="text-base">{{ t('audit.title') }}</CardTitle>
        <CardDescription class="text-xs">{{ t('audit.desc') }}</CardDescription>
      </div>
      <Button size="sm" class="h-7 shrink-0 px-2 text-xs" :disabled="running || starting || loading" @click="run">
        <LoaderCircle v-if="running || starting" class="size-3 animate-spin" />
        <Sparkles v-else class="size-3" />
        {{ running ? t('audit.running') : audit ? t('audit.rerun') : t('audit.run') }}
      </Button>
    </CardHeader>
    <CardContent class="space-y-3 p-3 sm:p-4">
      <div v-if="loading && !audit" class="space-y-2"><Skeleton class="h-6 w-full" /><Skeleton class="h-16 w-full" /></div>
      <p v-else-if="!audit" class="text-xs text-muted-foreground">{{ t('audit.none') }}</p>
      <template v-else>
        <div class="space-y-1 text-xs">
          <p class="flex flex-wrap items-center gap-x-2 text-muted-foreground">
            <span v-if="audit.finishedAt">{{ relativeTime(audit.finishedAt) }}</span>
            <span v-if="audit.costUsd != null">{{ t('audit.cost', { cost: audit.costUsd.toFixed(2) }) }}</span>
            <span v-if="audit.state === 'done' && pending.length" class="font-medium text-foreground">{{ t('audit.total') }}{{ savedText(totalAlways, totalOnDemand) }}</span>
          </p>
          <p v-if="audit.state === 'failed'" class="text-red-600 dark:text-red-400">{{ t('audit.failed') }}: {{ audit.error }}</p>
          <p v-if="audit.summary">{{ audit.summary }}</p>
        </div>
        <p v-if="audit.state === 'done' && !audit.proposals.length" class="text-xs text-muted-foreground">{{ t('audit.noProposals') }}</p>

        <article v-for="p in audit.proposals" :key="p.id" class="space-y-1.5 rounded-lg border p-2.5 text-xs" :class="p.status !== 'pending' && 'opacity-80'">
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="rounded bg-muted px-1.5 py-0.5 font-mono text-[10px]">{{ p.id }}</span>
            <span class="rounded-full border px-1.5 py-0.5 text-[10px] text-muted-foreground">{{ t(`audit.kinds.${p.kind}`) }}</span>
            <span class="min-w-0 flex-1 break-words font-medium">{{ p.title }}</span>
            <span class="rounded-full border px-1.5 py-0.5 text-[10px]" :class="statusTones[p.status]">{{ t(`audit.status.${p.status}`) }}</span>
          </div>
          <dl class="space-y-0.5">
            <div><dt class="inline font-medium">{{ t('audit.fields.what') }}: </dt><dd class="inline break-words">{{ p.what }}</dd></div>
            <div><dt class="inline font-medium">{{ t('audit.fields.outcome') }}: </dt><dd class="inline break-words">{{ p.outcome }}</dd></div>
            <div><dt class="inline font-medium">{{ t('audit.fields.benefit') }}: </dt><dd class="inline break-words">{{ p.benefit }}</dd></div>
          </dl>
          <p class="text-[11px] text-muted-foreground">{{ savedText(p.savedAlways, p.savedOnDemand) }}</p>
          <p v-if="p.files.length" class="break-words font-mono text-[11px] text-muted-foreground">{{ t('audit.fields.files') }}: {{ p.files.join(', ') }}</p>

          <div v-if="p.coveredBy?.length" class="space-y-0.5">
            <p class="text-[11px] font-medium">{{ t('audit.coverage.title') }}</p>
            <ul class="space-y-0.5">
              <li v-for="(c, i) in p.coveredBy" :key="i" class="flex items-start gap-1">
                <CircleCheck v-if="c.found" class="mt-0.5 size-3 shrink-0 text-green-600 dark:text-green-400" :aria-label="t('audit.coverage.found')" />
                <CircleX v-else class="mt-0.5 size-3 shrink-0 text-red-600 dark:text-red-400" :aria-label="t('audit.coverage.missing')" />
                <div class="min-w-0">
                  <span class="break-all font-mono text-[11px]">{{ c.file }}</span>
                  <p class="line-clamp-2 break-words text-[11px] text-muted-foreground">{{ c.quote }}</p>
                </div>
              </li>
            </ul>
          </div>
          <p v-else-if="deletesFiles(p)" class="text-[11px] text-muted-foreground">{{ t('audit.coverage.none') }}</p>

          <div v-if="p.ops.length">
            <button type="button" class="flex items-center gap-1 text-[11px] text-muted-foreground hover:text-foreground" :aria-expanded="open.has(p.id)" @click="toggleOpen(p.id)">
              <component :is="open.has(p.id) ? ChevronDown : ChevronRight" class="size-3" />{{ t('audit.fields.changes') }} ({{ p.ops.length }})
            </button>
            <ul v-if="open.has(p.id)" class="mt-1 space-y-1">
              <li v-for="(op, i) in p.ops" :key="i">
                <p class="font-mono text-[11px]">{{ op.op === 'delete' ? t('audit.opDelete', { file: op.file }) : t('audit.opWrite', { file: op.file }) }}</p>
                <pre v-if="op.op === 'write'" class="mt-0.5 max-h-48 overflow-auto rounded bg-muted/40 p-1.5 text-[11px]">{{ op.content }}</pre>
              </li>
            </ul>
          </div>

          <p v-if="p.status === 'failed' && p.error" class="text-[11px] text-red-600 dark:text-red-400">{{ p.error }}</p>
          <p v-else-if="p.error" class="text-[11px] text-amber-600 dark:text-amber-400">{{ p.error }}</p>

          <div v-if="p.status === 'pending'" class="flex flex-wrap items-center gap-1.5 pt-0.5">
            <span v-if="!p.ops.length" class="rounded-full border bg-muted/40 px-1.5 py-0.5 text-[10px] text-muted-foreground">{{ t('audit.manual') }}</span>
            <template v-if="confirming === p.id">
              <span class="text-[11px]">{{ t('audit.confirm', { count: new Set(p.ops.map(o => o.file)).size }) }}</span>
              <label v-if="hasLoss(p)" class="flex w-full items-start gap-1.5 rounded border border-amber-500/40 bg-amber-500/10 p-1.5 text-[11px] text-amber-700 dark:text-amber-400">
                <input v-model="acceptLoss" type="checkbox" class="mt-0.5" />
                <span>{{ t('audit.coverage.warn') }}</span>
              </label>
              <Button size="sm" class="h-6 px-2 text-[11px]" :disabled="busy === p.id || (hasLoss(p) && !acceptLoss)" @click="apply(p)">{{ t('audit.yes') }}</Button>
              <Button variant="ghost" size="sm" class="h-6 px-2 text-[11px]" @click="confirming = null">{{ t('audit.cancel') }}</Button>
            </template>
            <template v-else>
              <Button v-if="p.ops.length" size="sm" class="h-6 px-2 text-[11px]" :disabled="busy !== null" @click="startConfirm(p)">
                <LoaderCircle v-if="busy === p.id" class="size-3 animate-spin" />{{ t('audit.approve') }}
              </Button>
              <Button variant="outline" size="sm" class="h-6 px-2 text-[11px]" :disabled="busy !== null" @click="reject(p)">{{ t('audit.reject') }}</Button>
            </template>
          </div>
        </article>

        <p v-if="applied" class="text-[11px] text-muted-foreground">{{ t('audit.refreshNote') }}</p>
      </template>
    </CardContent>
  </Card>
</template>
