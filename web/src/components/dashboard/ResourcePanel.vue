<script setup lang="ts">
// Live resource usage: the project's share of the system (CPU / RAM / disk), a chart of the
// last few minutes and the workspace (main folder + slots) table.
import { computed, ref, watch } from 'vue'
import { useDocumentVisibility, useIntervalFn } from '@vueuse/core'
import { ArrowRight, Box, Container, Cpu, Factory, HardDrive, MemoryStick } from 'lucide-vue-next'
import { api, type Project, type ResourceReport } from '@/api'
import { t } from '@/i18n'
import { formatBytes, formatPercent } from '@/lib/format'
import { Skeleton } from '@/components/ui/skeleton'
import ResourceChart from './ResourceChart.vue'

const props = defineProps<{ project: Project }>()

const report = ref<ResourceReport | null>(null)
const error = ref(false)
const visible = useDocumentVisibility()

async function load() {
  try {
    report.value = await api.resources(props.project.id)
    error.value = false
  } catch {
    error.value = true
  }
}
const { pause, resume } = useIntervalFn(load, 3000, { immediateCallback: true })
watch(visible, v => (v === 'visible' ? resume() : pause()))
watch(() => props.project.id, () => { report.value = null; load() })

const pct = formatPercent
const share = (part: number, total: number) => (total > 0 ? Math.min(100, (part / total) * 100) : 0)

const tiles = computed(() => {
  const r = report.value
  if (!r) return []
  const s = r.system
  return [
    {
      key: 'cpu', icon: Cpu, label: t('resources.cpu'),
      value: pct(r.project.cpu), total: t('resources.ofSystem', { v: pct(s.cpu) }),
      sub: t('resources.cores', { n: s.cpuCount }),
      project: share(r.project.cpu, 100), system: share(s.cpu, 100),
    },
    {
      key: 'mem', icon: MemoryStick, label: t('resources.mem'),
      value: formatBytes(r.project.mem), total: `${formatBytes(s.memUsed)} / ${formatBytes(s.memTotal)}`,
      sub: t('resources.memShare', { p: pct(share(r.project.mem, s.memTotal)) }),
      project: share(r.project.mem, s.memTotal), system: share(s.memUsed, s.memTotal),
    },
    {
      key: 'disk', icon: HardDrive, label: t('resources.disk'),
      value: r.projectDisk == null ? '…' : formatBytes(r.projectDisk),
      total: s.diskTotal ? `${formatBytes(s.diskUsed)} / ${formatBytes(s.diskTotal)}` : '—',
      sub: s.diskTotal ? t('resources.diskFree', { v: formatBytes(s.diskTotal - (s.diskUsed ?? 0)) }) : '',
      project: share(r.projectDisk ?? 0, s.diskTotal ?? 0), system: share(s.diskUsed ?? 0, s.diskTotal ?? 0),
    },
  ]
})

const times = computed(() => report.value?.history.map(p => p.t) ?? [])
const cpuSeries = computed(() => [
  { label: t('resources.system'), color: 'neutral' as const, values: report.value?.history.map(p => p.sysCpu) ?? [] },
  { label: t('resources.project'), color: 'primary' as const, values: report.value?.history.map(p => p.cpu) ?? [] },
])
const memSeries = computed(() => [
  { label: t('resources.system'), color: 'neutral' as const, values: report.value?.history.map(p => p.sysMem) ?? [] },
  { label: t('resources.project'), color: 'primary' as const, values: report.value?.history.map(p => p.mem) ?? [] },
])
const historySpan = computed(() => {
  const h = report.value?.history ?? []
  return h.length > 1 ? Math.round((h[h.length - 1]!.t - h[0]!.t) / 60000) : 0
})
</script>

<template>
  <section class="panel">
    <h2 class="panel-title">
      {{ t('resources.title') }}
      <span class="inline-flex items-center gap-1 text-[11px] font-normal text-muted-foreground">
        <span class="size-1.5 rounded-full" :class="error ? 'bg-destructive' : 'animate-pulse bg-success'" />
        {{ error ? t('resources.offline') : t('resources.live') }}
      </span>
      <span v-if="report" class="ml-auto inline-flex items-center gap-1 text-[11px] font-normal text-muted-foreground" :title="t('resources.factoryHint')">
        <Factory class="size-3" /> Software Factory
        <span class="font-mono tabular-nums text-foreground">{{ pct(report.factory.cpu) }}</span> ·
        <span class="font-mono tabular-nums text-foreground">{{ formatBytes(report.factory.mem) }}</span>
      </span>
    </h2>

    <template v-if="report">
      <!-- Gauges: the project's share of the system -->
      <div class="grid gap-2 sm:grid-cols-3">
        <div v-for="x in tiles" :key="x.key" class="rounded-lg border px-3 py-2">
          <p class="flex items-center gap-1.5 text-[11px] text-muted-foreground"><component :is="x.icon" class="size-3.5" /> {{ x.label }}</p>
          <p class="mt-0.5 flex items-baseline gap-1.5">
            <span class="text-lg font-semibold tabular-nums">{{ x.value }}</span>
            <span class="truncate text-[11px] text-muted-foreground">{{ x.total }}</span>
          </p>
          <span class="mt-1.5 flex h-1.5 gap-0.5 overflow-hidden rounded-full bg-muted" role="img" :aria-label="`${x.label}: ${x.value} · ${x.total}`">
            <span class="h-full rounded-l-full bg-primary transition-all duration-500" :style="{ width: `${x.project}%` }" />
            <span class="h-full bg-muted-foreground/35 transition-all duration-500" :style="{ width: `${Math.max(0, x.system - x.project)}%` }" />
          </span>
          <p class="mt-1 truncate text-[11px] text-muted-foreground">{{ x.sub }}</p>
        </div>
      </div>

      <!-- History -->
      <div class="mt-3 grid gap-3 sm:grid-cols-2">
        <div>
          <p class="mb-1 flex items-center gap-3 text-[11px] text-muted-foreground">
            <span class="font-medium text-foreground">{{ t('resources.cpuHistory') }}</span>
            <span class="inline-flex items-center gap-1"><span class="h-0.5 w-2.5 rounded-full bg-primary" /> {{ t('resources.project') }}</span>
            <span class="inline-flex items-center gap-1"><span class="h-0.5 w-2.5 rounded-full bg-muted-foreground/60" /> {{ t('resources.system') }}</span>
            <span class="ml-auto">{{ t('resources.lastMinutes', { n: historySpan }) }}</span>
          </p>
          <ResourceChart :times="times" :series="cpuSeries" :max="100" :format="pct" :label="t('resources.cpuHistory')" />
        </div>
        <div>
          <p class="mb-1 flex items-center gap-3 text-[11px] text-muted-foreground">
            <span class="font-medium text-foreground">{{ t('resources.memHistory') }}</span>
            <span class="inline-flex items-center gap-1"><span class="h-0.5 w-2.5 rounded-full bg-primary" /> {{ t('resources.project') }}</span>
            <span class="inline-flex items-center gap-1"><span class="h-0.5 w-2.5 rounded-full bg-muted-foreground/60" /> {{ t('resources.system') }}</span>
          </p>
          <ResourceChart :times="times" :series="memSeries" :max="report.system.memTotal" :format="formatBytes" :label="t('resources.memHistory')" />
        </div>
      </div>

      <!-- Workspaces -->
      <div class="-mx-3 mt-3 overflow-x-auto border-t sm:-mx-4">
        <table class="w-full text-[13px] sm:min-w-[640px]">
          <thead>
            <tr class="border-b bg-muted/40 text-left text-[11px] text-muted-foreground">
              <th class="px-3 py-1.5 font-medium sm:px-4">{{ t('resources.workspace') }}</th>
              <th class="px-2 py-1.5 text-right font-medium">CPU</th>
              <th class="px-2 py-1.5 text-right font-medium">RAM</th>
              <th class="px-2 py-1.5 text-right font-medium">{{ t('resources.disk') }}</th>
              <th class="px-2 py-1.5 font-medium max-sm:hidden">{{ t('resources.processes') }}</th>
            </tr>
          </thead>
          <tbody class="divide-y">
            <tr v-for="w in report.workspaces" :key="w.id" :class="!w.exists && 'text-muted-foreground'">
              <td class="px-3 py-1.5 max-sm:w-full max-sm:max-w-0 sm:px-4">
                <p class="flex items-center gap-1.5">
                  <span
                    class="grid size-5 shrink-0 place-items-center rounded font-mono text-[10px] font-semibold"
                    :class="!w.slot ? 'bg-muted text-foreground' : w.exists ? 'bg-primary text-primary-foreground' : 'border border-dashed border-primary/50 text-primary'"
                  ><Box v-if="!w.slot" class="size-3" /><template v-else>{{ w.id.slice(0, 2) }}</template></span>
                  <span class="truncate font-medium">{{ w.slot ? w.name : t('resources.main') }}</span>
                  <span v-if="w.port" class="font-mono text-[11px] text-muted-foreground">:{{ w.port }}</span>
                </p>
                <p class="truncate pl-6.5 font-mono text-[10px] text-muted-foreground" :title="w.path">{{ w.exists ? w.path : t('resources.notCreated') }}</p>
                <p v-if="w.top.length" class="truncate pl-6.5 text-[10px] text-muted-foreground sm:hidden">{{ w.top.map(p => p.name).join(', ') }}</p>
              </td>
              <td class="px-2 py-1.5 text-right font-mono whitespace-nowrap tabular-nums">{{ w.usage.processes || w.usage.containers ? pct(w.usage.cpu) : '—' }}</td>
              <td class="px-2 py-1.5 text-right font-mono whitespace-nowrap tabular-nums">{{ w.usage.processes || w.usage.containers ? formatBytes(w.usage.mem) : '—' }}</td>
              <td class="px-2 py-1.5 text-right font-mono whitespace-nowrap tabular-nums">{{ !w.exists ? '—' : w.disk == null ? '…' : formatBytes(w.disk) }}</td>
              <td class="max-w-0 px-2 py-1.5 max-sm:hidden">
                <p v-if="w.top.length" class="flex items-center gap-1 truncate text-[11px] text-muted-foreground">
                  <span v-for="p in w.top" :key="(p.pid ?? p.name) + p.name" class="inline-flex shrink-0 items-center gap-0.5 rounded bg-muted px-1 py-px" :title="`${p.name} · ${pct(p.cpu)} · ${formatBytes(p.mem)}`">
                    <Container v-if="p.container" class="size-3" />{{ p.name }}
                  </span>
                </p>
                <span v-else class="text-[11px] text-muted-foreground">{{ t('resources.idle') }}</span>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <p class="mt-2 flex flex-wrap items-center gap-x-3 text-[11px] text-muted-foreground">
        <span>{{ t('resources.attribution') }}</span>
        <span v-if="!report.docker">{{ t('resources.noDocker') }}</span>
        <RouterLink :to="`/projects/${project.id}/settings?tab=slots`" class="ml-auto inline-flex items-center gap-0.5 text-primary hover:underline">
          {{ t('resources.slotSettings') }} <ArrowRight class="size-3" />
        </RouterLink>
      </p>
    </template>
    <Skeleton v-else class="h-48" />
  </section>
</template>

<style scoped>
@reference "@/style.css";

.panel { @apply rounded-xl border bg-card p-3 shadow-xs sm:p-4; }
.panel-title { @apply mb-2.5 flex flex-wrap items-center gap-2 text-[13px] font-medium; }
</style>
