<script setup lang="ts">
import { t } from '@/i18n'
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Eye, PencilLine, RefreshCw, TriangleAlert } from 'lucide-vue-next'
import { api, type BudgetItem, type BudgetLoad, type ContextBudget, type Project } from '@/api'
import { relativeTime } from '@/lib/format'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import ContextFileDialog from './ContextFileDialog.vue'

const props = defineProps<{ project: Project }>()

const budget = ref<ContextBudget | null>(null)
const loading = ref(true)

async function load() {
  loading.value = true
  try {
    budget.value = await api.contextBudget(props.project.id)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    loading.value = false
  }
}
watch(() => props.project.id, load, { immediate: true })

const loads: BudgetLoad[] = ['always', 'listing', 'on-demand']
const tokensOf = (l: BudgetLoad) => {
  const tot = budget.value?.totals
  if (!tot) return 0
  return l === 'always' ? tot.always : l === 'listing' ? tot.listing : tot.onDemand
}
const fmt = (n: number) => `≈${n.toLocaleString()}`
const groups = computed(() => loads
  .map(l => ({ load: l, items: (budget.value?.items ?? []).filter(i => i.load === l) }))
  .filter(g => g.items.length))
// ---------- editor ----------
const editing = ref<BudgetItem | null>(null)
const editorOpen = ref(false)
function openEditor(i: BudgetItem) {
  editing.value = i
  editorOpen.value = true
}

const warningText = (w: ContextBudget['warnings'][number]) =>
  w.code === 'memory-index-long'
    ? t('budget.warnings.memory-index-long', { lines: w.lines })
    : t('budget.warnings.large-always-file', { path: w.path, tokens: w.tokens.toLocaleString() })
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <CardHeader class="flex flex-row items-start justify-between gap-2 border-b px-4 py-3 sm:px-5">
      <div class="min-w-0">
        <CardTitle class="text-base">{{ t('budget.title') }}</CardTitle>
        <CardDescription class="text-xs">{{ t('budget.desc') }}</CardDescription>
      </div>
      <Button variant="ghost" size="icon-sm" class="size-7 shrink-0" :aria-label="t('budget.refresh')" :title="t('budget.refresh')" :disabled="loading" @click="load">
        <RefreshCw class="size-3.5" :class="loading && 'animate-spin'" />
      </Button>
    </CardHeader>
    <CardContent class="space-y-3 p-3 sm:p-4">
      <div v-if="loading && !budget" class="space-y-2">
        <Skeleton class="h-14 w-full" /><Skeleton class="h-24 w-full" />
      </div>
      <template v-else-if="budget">
        <div class="grid grid-cols-3 gap-2">
          <div
            v-for="l in loads" :key="l" class="min-w-0 rounded-lg border px-2.5 py-2"
            :class="l === 'always' ? 'border-primary/40 bg-primary/5' : 'bg-muted/30'"
          >
            <p class="truncate text-[11px] text-muted-foreground" :title="t(`budget.loads.${l}`)">{{ t(`budget.loads.${l}`) }}</p>
            <p class="font-mono text-sm font-semibold" :class="l === 'always' && 'text-primary'">{{ fmt(tokensOf(l)) }}</p>
          </div>
        </div>

        <ul v-if="budget.warnings.length" class="space-y-1">
          <li
            v-for="(w, i) in budget.warnings" :key="i"
            class="flex items-start gap-1.5 text-xs text-amber-600 dark:text-amber-400"
          >
            <TriangleAlert class="mt-0.5 size-3.5 shrink-0" />
            <span class="min-w-0 break-words">{{ warningText(w) }}</span>
          </li>
        </ul>

        <p v-if="!groups.length" class="text-xs text-muted-foreground">{{ t('budget.empty') }}</p>
        <section v-for="g in groups" :key="g.load">
          <p class="pb-1 text-[11px] font-medium tracking-wide text-muted-foreground uppercase">{{ t(`budget.loads.${g.load}`) }}</p>
          <ul class="divide-y rounded-lg border text-xs">
            <li v-for="i in g.items" :key="i.path">
              <button
                type="button"
                class="group flex w-full items-center gap-2 px-2.5 py-1.5 text-left transition-colors hover:bg-accent/60 focus-visible:bg-accent/60 focus-visible:outline-none"
                :title="i.source === 'global' ? t('budget.editor.view') : t('budget.editor.edit')"
                @click="openEditor(i)"
              >
                <component :is="i.source === 'global' ? Eye : PencilLine" class="size-3 shrink-0 text-muted-foreground opacity-50 group-hover:opacity-100" />
                <span class="min-w-0 flex-1 truncate font-mono" :title="i.path">{{ i.path }}</span>
                <span class="shrink-0 rounded bg-muted px-1.5 py-0.5 text-[10px] text-muted-foreground">{{ t(`budget.sources.${i.source}`) }}</span>
                <span class="w-14 shrink-0 text-right font-mono">{{ fmt(i.tokens) }}</span>
                <span v-if="g.load !== 'listing'" class="hidden w-12 shrink-0 text-right text-muted-foreground sm:block">{{ i.lines }} {{ t('budget.cols.lines').toLowerCase() }}</span>
                <span class="hidden w-20 shrink-0 text-right text-muted-foreground sm:block">{{ relativeTime(i.modifiedAt) }}</span>
              </button>
            </li>
          </ul>
        </section>

        <div class="text-[11px] text-muted-foreground">
          <span>{{ t('budget.memoryDir') }}: </span>
          <span class="font-mono break-all">{{ budget.memoryDir }}</span>
          <p v-if="!budget.memoryDirExists">{{ t('budget.noMemoryDir') }}</p>
        </div>
      </template>
    </CardContent>
  </Card>

  <ContextFileDialog v-model:open="editorOpen" :project-id="project.id" :item="editing" @saved="load" />
</template>
