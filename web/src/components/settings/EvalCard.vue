<script setup lang="ts">
import { t } from '@/i18n'
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { api, type BudgetEntry, type EvalJob, type EvalReport, type Project } from '@/api'
import { relativeTime } from '@/lib/format'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'

const props = defineProps<{ project: Project }>()

const report = ref<EvalReport | null>(null)
const loading = ref(true)

async function load() {
  loading.value = true
  try {
    report.value = await api.evalReport(props.project.id)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    loading.value = false
  }
}
watch(() => props.project.id, load, { immediate: true })

// ---- inline SVG chart ----
const W = 400
const H = 80
const PAD = 6
const history = computed<BudgetEntry[]>(() => report.value?.history ?? [])
const points = computed(() => {
  const h = history.value
  if (!h.length) return []
  const xs = h.map(e => new Date(e.at).getTime())
  const ys = h.map(e => e.always)
  const x0 = Math.min(...xs), x1 = Math.max(...xs)
  const y0 = Math.min(...ys), y1 = Math.max(...ys)
  return h.map((e, i) => ({
    e,
    x: x1 === x0 ? W / 2 : PAD + ((xs[i] - x0) / (x1 - x0)) * (W - 2 * PAD),
    y: y1 === y0 ? H / 2 : H - PAD - ((ys[i] - y0) / (y1 - y0)) * (H - 2 * PAD),
  }))
})
const line = computed(() => points.value.map(p => `${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' '))
const marked = computed(() => points.value.filter(p => p.e.reason.kind !== 'job-start'))
const tip = (e: BudgetEntry) => `${new Date(e.at).toLocaleString()} · ≈${e.always.toLocaleString()} · ${t(`eval.reasons.${e.reason.kind}`)}`

// ---- table ----
const jobs = computed<EvalJob[]>(() => report.value?.jobs ?? [])
const totalTokens = (j: EvalJob) => j.input + j.cacheRead + j.cacheWrite + j.output

// ---- before / after cleanup summary ----
const lastCleanup = computed(() => {
  const applied = history.value.filter(e => e.reason.kind === 'proposal-applied')
  return applied.length ? new Date(applied[applied.length - 1].at).getTime() : null
})
function avg(list: EvalJob[]) {
  if (!list.length) return null
  return {
    n: list.length,
    cost: (list.reduce((a, j) => a + j.costUsd, 0) / list.length).toFixed(2),
    tokens: Math.round(list.reduce((a, j) => a + totalTokens(j), 0) / list.length).toLocaleString(),
  }
}
const before = computed(() => lastCleanup.value == null ? null : avg(jobs.value.filter(j => new Date(j.finishedAt).getTime() < lastCleanup.value!)))
const after = computed(() => lastCleanup.value == null ? null : avg(jobs.value.filter(j => new Date(j.finishedAt).getTime() >= lastCleanup.value!)))
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <CardHeader class="border-b px-4 py-3 sm:px-5">
      <CardTitle class="text-base">{{ t('eval.title') }}</CardTitle>
      <CardDescription class="text-xs">{{ t('eval.desc') }}</CardDescription>
    </CardHeader>
    <CardContent class="space-y-3 p-3 sm:p-4">
      <div v-if="loading && !report" class="space-y-2"><Skeleton class="h-20 w-full" /><Skeleton class="h-16 w-full" /></div>
      <template v-else>
        <p v-if="!history.length" class="text-xs text-muted-foreground">{{ t('eval.noHistory') }}</p>
        <svg v-else :viewBox="`0 0 ${W} ${H}`" preserveAspectRatio="none" class="h-20 w-full text-primary" role="img" :aria-label="t('eval.chartLabel')">
          <polyline :points="line" fill="none" stroke="currentColor" stroke-width="1.5" vector-effect="non-scaling-stroke" />
          <circle v-for="(p, i) in points" :key="`d${i}`" :cx="p.x" :cy="p.y" r="2" fill="currentColor" class="opacity-60">
            <title>{{ tip(p.e) }}</title>
          </circle>
          <rect
            v-for="(p, i) in marked" :key="`m${i}`" :x="p.x - 3" :y="p.y - 3" width="6" height="6"
            :class="p.e.reason.kind === 'proposal-applied' ? 'fill-green-500' : 'fill-muted-foreground'"
            transform-box="fill-box" transform-origin="center" style="transform: rotate(45deg)"
          >
            <title>{{ tip(p.e) }}</title>
          </rect>
        </svg>

        <div v-if="before || after" class="grid grid-cols-2 gap-2 text-xs">
          <div class="rounded-lg border p-2">
            <p class="text-[11px] text-muted-foreground">{{ t('eval.before') }}</p>
            <p v-if="before">{{ t('eval.summary', before) }}</p>
            <p v-else class="text-muted-foreground">—</p>
          </div>
          <div class="rounded-lg border p-2">
            <p class="text-[11px] text-muted-foreground">{{ t('eval.after') }}</p>
            <p v-if="after">{{ t('eval.summary', after) }}</p>
            <p v-else class="text-muted-foreground">—</p>
          </div>
        </div>

        <p v-if="!jobs.length" class="text-xs text-muted-foreground">{{ t('eval.noJobs') }}</p>
        <div v-else class="overflow-x-auto">
          <table class="w-full text-left text-xs">
            <thead class="text-[11px] text-muted-foreground">
              <tr>
                <th class="py-1 pr-2 font-medium">{{ t('eval.cols.job') }}</th>
                <th class="hidden py-1 pr-2 font-medium sm:table-cell">{{ t('eval.cols.title') }}</th>
                <th class="py-1 pr-2 font-medium">{{ t('eval.cols.finished') }}</th>
                <th class="py-1 pr-2 text-right font-medium">{{ t('eval.cols.budget') }}</th>
                <th class="py-1 pr-2 text-right font-medium">{{ t('eval.cols.tokens') }}</th>
                <th class="py-1 text-right font-medium">{{ t('eval.cols.cost') }}</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="j in jobs" :key="j.key" class="border-t">
                <td class="whitespace-nowrap py-1 pr-2 font-mono">{{ j.key }}</td>
                <td class="hidden max-w-48 py-1 pr-2 sm:table-cell"><span class="block truncate">{{ j.title }}</span></td>
                <td class="whitespace-nowrap py-1 pr-2 text-muted-foreground">{{ relativeTime(j.finishedAt) }}</td>
                <td class="whitespace-nowrap py-1 pr-2 text-right tabular-nums">{{ j.budgetAtStart != null ? `≈${j.budgetAtStart.toLocaleString()}` : '—' }}</td>
                <td class="whitespace-nowrap py-1 pr-2 text-right tabular-nums">{{ totalTokens(j).toLocaleString() }}</td>
                <td class="whitespace-nowrap py-1 text-right tabular-nums">${{ j.costUsd.toFixed(2) }}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </template>
    </CardContent>
  </Card>
</template>
