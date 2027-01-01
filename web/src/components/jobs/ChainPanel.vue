<script setup lang="ts">
// The job's chain tab: nodes in chain order (current one highlighted), each node's last run;
// clicking a row shows all runs of that node. Runs of deleted nodes are in a separate list.
import { computed, ref } from 'vue'
import { toast } from 'vue-sonner'
import { ArrowLeftRight, ChevronDown, ChevronRight, Hourglass, Link2, LoaderCircle } from 'lucide-vue-next'
import { api, type ChainNode, type CheckRun, type Job } from '@/api'
import { t } from '@/i18n'
import { relativeTime } from '@/lib/format'
import { canRework } from '@/lib/stages'
import { kindOf, prStateLabel } from '@/lib/chain'
import { upsertJob } from '@/stores/jobs'
import { Button } from '@/components/ui/button'
import MarkdownDoc from '@/components/analysis/MarkdownDoc.vue'
import ProviderMark from '@/components/settings/ProviderMark.vue'
import RemoteApprovalBox from '@/components/settings/RemoteApprovalBox.vue'

const props = defineProps<{ job: Job; chain: ChainNode[]; maxRounds: number; busy: boolean; projectId: string }>()
const emit = defineEmits<{ rework: []; linkExternal: [] }>()

// ---------- PRs, external record, Wait status ----------
const current = computed(() => (props.job.stage === 'chain' ? props.chain.find(n => n.id === props.job.chainNode) : undefined))
/** Read status of a job at a Wait node (only if it belongs to that node) */
const wait = computed(() => {
  const n = current.value
  const w = props.job.wait
  return n?.kind.type === 'wait' && w && w.node === n.id ? { w, n, kind: n.kind } : null
})
const showValue = (v: string) => (wait.value?.kind.source === 'prState' ? prStateLabel(v) : v)
const deadline = computed(() => {
  const x = wait.value
  if (!x?.kind.timeoutHours) return null
  return new Date(new Date(x.w.since).getTime() + x.kind.timeoutHours * 3600_000).toISOString()
})
/** Remote setting approval: when the chain stopped at a Merge/Open PR step */
const needsRemote = computed(() => props.job.stage === 'chain' && props.job.state === 'blocked' && (current.value?.kind.type === 'merge' || current.value?.kind.type === 'openPr'))
const unlinking = ref(false)
async function unlink() {
  unlinking.value = true
  try {
    upsertJob(await api.unlinkExternal(props.projectId, props.job.id))
    toast.success(t('jobs.toast.unlinked'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    unlinking.value = false
  }
}

const runs = computed(() => (props.job.checks ?? []).filter(c => c.stage === 'chain'))
const runsOf = (id: string) => runs.value.filter(c => c.node === id).reverse()
const lastOf = (id: string): CheckRun | null => runsOf(id)[0] ?? null
const orphans = computed(() => runs.value.filter(c => !props.chain.some(n => n.id === c.node)).reverse())
const isCurrent = (n: ChainNode) => props.job.stage === 'chain' && props.job.chainNode === n.id
const opened = ref<string | null>(null)
const toggle = (id: string) => (opened.value = opened.value === id ? null : id)
const badge = (c: CheckRun) => (c.passed ? 'bg-success/15 text-success' : 'bg-destructive/15 text-destructive')
// "Retry" and, on a blocked job, "Send to development" are in the job header; not repeated here
const rework = computed(() => props.job.stage === 'chain' && props.job.state !== 'blocked' && canRework(props.job))
</script>

<template>
  <div class="h-full overflow-y-auto px-3 py-3 sm:px-4">
    <div class="mb-2 flex flex-wrap items-center gap-2 text-[11px]">
      <span class="text-muted-foreground tabular-nums">{{ t('jobs.test.round', { n: job.fixRounds ?? 0, max: maxRounds }) }}</span>
      <span class="ml-auto flex gap-1.5">
        <Button v-if="rework" size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="emit('rework')">
          <LoaderCircle v-if="busy" class="size-3.5 animate-spin" /><ArrowLeftRight v-else class="size-3.5" /> {{ t('jobs.chain.rework') }}
        </Button>
      </span>
    </div>

    <div class="mb-2 space-y-1 text-[11px]">
      <div v-if="job.prs?.length" class="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span class="text-muted-foreground">{{ t('jobs.chain.prs') }}</span>
        <a v-for="pr in job.prs" :key="pr.repo" :href="pr.url" target="_blank" rel="noopener" class="inline-flex items-center gap-1 text-primary hover:underline">
          <ProviderMark :provider="pr.provider" size="sm" /> {{ pr.scope || pr.repo }} #{{ pr.number }}
        </a>
      </div>
      <div class="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span class="text-muted-foreground">{{ t('jobs.chain.external') }}</span>
        <template v-if="job.external">
          <a v-if="job.external.url" :href="job.external.url" target="_blank" rel="noopener" class="min-w-0 truncate text-primary hover:underline">
            <span class="font-mono">{{ job.external.key }}</span> {{ job.external.title }}
          </a>
          <span v-else class="min-w-0 truncate"><span class="font-mono">{{ job.external.key }}</span> {{ job.external.title }}</span>
          <Button variant="ghost" size="sm" class="h-6 px-1.5 text-[11px]" @click="emit('linkExternal')">{{ t('jobs.chain.externalChange') }}</Button>
          <Button variant="ghost" size="sm" class="h-6 px-1.5 text-[11px] text-destructive hover:text-destructive" :disabled="unlinking" @click="unlink">{{ t('jobs.chain.externalRemove') }}</Button>
        </template>
        <Button v-else variant="ghost" size="sm" class="h-6 px-1.5 text-[11px]" @click="emit('linkExternal')"><Link2 class="size-3.5" /> {{ t('jobs.chain.externalLink') }}</Button>
      </div>
      <div v-if="wait" class="rounded-md border border-primary/30 bg-brand-soft/40 px-2.5 py-1.5">
        <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5">
          <Hourglass class="size-3.5 text-primary" />
          <span>{{ t('jobs.chain.waitValue', { v: wait.w.value ? showValue(wait.w.value) : '—' }) }}</span>
          <span class="text-muted-foreground">· {{ wait.w.checkedAt ? t('jobs.chain.waitChecked', { when: relativeTime(wait.w.checkedAt) }) : t('jobs.chain.waitNotChecked') }}</span>
          <span v-if="deadline" class="text-muted-foreground">· {{ t('jobs.chain.waitDeadline', { when: relativeTime(deadline) }) }}</span>
        </div>
        <p v-if="wait.w.errors >= 3" class="text-[11px] break-words text-destructive">{{ t('jobs.chain.waitErrors', { n: wait.w.errors, error: wait.w.error ?? '' }) }}</p>
        <p v-if="wait.w.consumed" class="text-[11px] text-muted-foreground">{{ t('jobs.chain.waitConsumed', { v: showValue(wait.w.consumed.value) }) }}</p>
      </div>
      <RemoteApprovalBox v-if="needsRemote" :project-id="projectId" only-pending />
    </div>

    <p v-if="!chain.length && !runs.length" class="text-[13px] text-muted-foreground">{{ t('jobs.chain.empty') }}</p>
    <ol class="space-y-1.5">
      <li v-for="(n, i) in chain" :key="n.id" class="rounded-lg border" :class="isCurrent(n) ? 'border-primary/50 bg-brand-soft/60 ring-1 ring-primary/40' : 'bg-card'">
        <button type="button" class="flex w-full items-center gap-2 px-2.5 py-1.5 text-left" :disabled="!runsOf(n.id).length" @click="toggle(n.id)">
          <span class="w-4 shrink-0 text-right text-[11px] text-muted-foreground tabular-nums">{{ i + 1 }}</span>
          <LoaderCircle v-if="isCurrent(n) && job.state === 'running'" class="size-3.5 shrink-0 animate-spin text-primary" />
          <span class="min-w-0 flex-1 truncate text-[13px]">{{ n.name }}</span>
          <span class="shrink-0 rounded bg-muted px-1.5 py-px text-[11px] text-muted-foreground">{{ t(`pipeline.chainKinds.${kindOf(n)}`) }}</span>
          <template v-if="lastOf(n.id)">
            <span class="shrink-0 rounded px-1.5 py-px text-[11px] font-medium" :class="badge(lastOf(n.id)!)">{{ lastOf(n.id)!.passed ? t('jobs.chain.passed') : t('jobs.chain.failed') }}</span>
            <span class="hidden shrink-0 text-[11px] text-muted-foreground sm:inline">{{ relativeTime(lastOf(n.id)!.at) }}</span>
          </template>
          <span v-else-if="isCurrent(n)" class="shrink-0 text-[11px] text-primary">{{ t('jobs.chain.current') }}</span>
          <component :is="opened === n.id ? ChevronDown : ChevronRight" v-if="runsOf(n.id).length" class="size-3.5 shrink-0 text-muted-foreground" />
        </button>
        <ul v-if="opened === n.id" class="space-y-2 border-t px-3 py-2">
          <li v-for="c in runsOf(n.id)" :key="c.id" class="space-y-1.5">
            <div class="flex flex-wrap items-center gap-2 text-[11px]">
              <span class="rounded px-1.5 py-0.5 font-medium" :class="badge(c)">{{ c.passed ? t('jobs.chain.passed') : t('jobs.chain.failed') }}</span>
              <span class="text-muted-foreground tabular-nums">{{ t('jobs.chain.round', { n: c.round }) }}</span>
              <span class="text-muted-foreground">· {{ relativeTime(c.at) }}</span>
            </div>
            <ol v-if="c.failures.length" class="list-decimal space-y-1 pl-5 text-[13px]">
              <li v-for="(f, k) in c.failures" :key="k" class="break-words whitespace-pre-wrap">{{ f }}</li>
            </ol>
            <div class="rounded-md border px-2.5 py-1.5 text-[13px]"><MarkdownDoc compact :source="c.report" /></div>
          </li>
        </ul>
      </li>
    </ol>

    <details v-if="orphans.length" class="mt-2.5 rounded-lg border px-2.5 py-1.5">
      <summary class="cursor-pointer text-xs font-medium">{{ t('jobs.chain.previousNodes', { n: orphans.length }) }}</summary>
      <ul class="mt-1.5 space-y-1 border-t pt-1.5">
        <li v-for="c in orphans" :key="c.id" class="flex items-center gap-2 text-[11px]">
          <span class="shrink-0 rounded px-1.5 py-0.5 font-medium" :class="badge(c)">{{ c.passed ? t('jobs.chain.passed') : t('jobs.chain.failed') }}</span>
          <span class="shrink-0 font-medium">{{ c.nodeName ?? c.node }}</span>
          <span class="min-w-0 flex-1 truncate">{{ c.failures[0] ?? c.report.split('\n')[0] }}</span>
          <span class="shrink-0 text-muted-foreground">{{ relativeTime(c.at) }}</span>
        </li>
      </ul>
    </details>
  </div>
</template>
