<script setup lang="ts">
import { t } from '@/i18n'
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { CircleCheck, CircleX, Info, LoaderCircle, RefreshCw, ShieldCheck, ShieldOff, TriangleAlert } from 'lucide-vue-next'
import { api, type LintFinding, type LintSeverity, type MemoryGuardStatus, type MemoryLintReport, type Project } from '@/api'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'

const props = defineProps<{ project: Project }>()

const report = ref<MemoryLintReport | null>(null)
const loading = ref(true)
const filter = ref<LintSeverity | null>(null)

const guard = ref<MemoryGuardStatus | null>(null)
const guardBusy = ref(false)

async function toggleGuard() {
  if (!guard.value) return
  const enable = !guard.value.installed
  guardBusy.value = true
  try {
    guard.value = await api.setMemoryGuard(props.project.id, enable)
    toast.success(t('lint.guard.restartHint'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    guardBusy.value = false
  }
}

async function load() {
  loading.value = true
  try {
    const [r, g] = await Promise.all([api.memoryLint(props.project.id), api.memoryGuard(props.project.id)])
    report.value = r
    guard.value = g
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    loading.value = false
  }
}
watch(() => props.project.id, load, { immediate: true })

const severities: LintSeverity[] = ['error', 'warning', 'info']
const icons = { error: CircleX, warning: TriangleAlert, info: Info }
const tones: Record<LintSeverity, string> = {
  error: 'text-red-600 dark:text-red-400',
  warning: 'text-amber-600 dark:text-amber-400',
  info: 'text-muted-foreground',
}
const badgeTones: Record<LintSeverity, string> = {
  error: 'border-red-500/40 bg-red-500/10 text-red-600 dark:text-red-400',
  warning: 'border-amber-500/40 bg-amber-500/10 text-amber-600 dark:text-amber-400',
  info: 'bg-muted/40 text-muted-foreground',
}

const count = (s: LintSeverity) => (report.value?.findings ?? []).filter(f => f.severity === s).length
const groups = computed(() => {
  const map = new Map<string, LintFinding[]>()
  for (const f of report.value?.findings ?? []) {
    if (filter.value && f.severity !== filter.value) continue
    const list = map.get(f.file) ?? []
    list.push(f)
    map.set(f.file, list)
  }
  return [...map.entries()].map(([file, items]) => ({ file, items }))
})
const toggle = (s: LintSeverity) => { filter.value = filter.value === s ? null : s }
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <CardHeader class="flex flex-row items-start justify-between gap-2 border-b px-4 py-3 sm:px-5">
      <div class="min-w-0">
        <CardTitle class="text-base">{{ t('lint.title') }}</CardTitle>
        <CardDescription class="text-xs">{{ t('lint.desc') }}</CardDescription>
      </div>
      <Button variant="ghost" size="icon-sm" class="size-7 shrink-0" :aria-label="t('lint.refresh')" :title="t('lint.refresh')" :disabled="loading" @click="load">
        <RefreshCw class="size-3.5" :class="loading && 'animate-spin'" />
      </Button>
    </CardHeader>
    <CardContent class="space-y-3 p-3 sm:p-4">
      <div v-if="guard" class="space-y-1">
        <div class="flex items-center gap-2 text-xs">
          <component :is="guard.installed ? ShieldCheck : ShieldOff" class="size-4 shrink-0" :class="guard.installed ? 'text-green-600 dark:text-green-400' : 'text-muted-foreground/60'" />
          <span class="font-medium">{{ t('lint.guard.title') }}</span>
          <span
            class="rounded-full border px-1.5 py-0.5 text-[10px]"
            :class="guard.installed ? 'border-green-500/40 bg-green-500/10 text-green-600 dark:text-green-400' : 'bg-muted/40 text-muted-foreground'"
          >{{ guard.installed ? t('lint.guard.on') : t('lint.guard.off') }}</span>
          <Button variant="outline" size="sm" class="ml-auto h-7 px-2 text-xs" :disabled="guardBusy" @click="toggleGuard">
            <LoaderCircle v-if="guardBusy" class="size-3 animate-spin" />
            {{ guard.installed ? t('lint.guard.uninstall') : t('lint.guard.install') }}
          </Button>
        </div>
        <p class="text-[11px] text-muted-foreground">{{ t('lint.guard.desc') }}</p>
      </div>
      <div v-if="loading && !report" class="space-y-2">
        <Skeleton class="h-6 w-full" /><Skeleton class="h-20 w-full" />
      </div>
      <template v-else-if="report">
        <p v-if="!report.exists" class="text-xs text-muted-foreground">{{ t('lint.noMemory') }}</p>
        <template v-else>
          <div class="flex flex-wrap items-center gap-1.5 text-xs">
            <span class="mr-1 text-muted-foreground">{{ t('lint.checked', { count: report.filesChecked }) }}</span>
            <button
              v-for="s in severities" :key="s" type="button"
              class="flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] transition-opacity"
              :class="[badgeTones[s], filter && filter !== s && 'opacity-40']"
              :aria-pressed="filter === s" :title="t(`lint.severity.${s}`)"
              @click="toggle(s)"
            >
              <component :is="icons[s]" class="size-3" />
              <span class="font-mono">{{ count(s) }}</span>
              <span class="hidden sm:inline">{{ t(`lint.severity.${s}`) }}</span>
            </button>
          </div>

          <p v-if="!report.findings.length" class="flex items-center gap-1.5 text-xs text-green-600 dark:text-green-400">
            <CircleCheck class="size-3.5 shrink-0" />{{ t('lint.clean') }}
          </p>
          <section v-for="g in groups" :key="g.file" class="min-w-0">
            <p class="truncate pb-1 font-mono text-xs font-medium" :title="g.file">{{ g.file }}</p>
            <ul class="divide-y rounded-lg border text-xs">
              <li v-for="(f, i) in g.items" :key="i" class="flex items-start gap-1.5 px-2.5 py-1.5">
                <component :is="icons[f.severity]" class="mt-0.5 size-3.5 shrink-0" :class="tones[f.severity]" />
                <span v-if="f.line" class="shrink-0 font-mono text-muted-foreground">L{{ f.line }}</span>
                <span class="min-w-0 flex-1 break-words">{{ t(`lint.rules.${f.rule}`, { subject: f.subject ?? '' }) }}</span>
              </li>
            </ul>
          </section>
        </template>
      </template>
    </CardContent>
  </Card>
</template>
