<script setup lang="ts">
// Project > Memory: note search + distillation queue; health, rule proposals and glossary tabs (?tab=)
import { computed, onMounted, ref, useTemplateRef, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { BookA, BookOpenText, HeartPulse, Lightbulb, NotebookText } from 'lucide-vue-next'
import { api } from '@/api'
import { t } from '@/i18n'
import { appState, upsertProject } from '@/stores/app'
import { useTabBar } from '@/lib/tabs'
import { memoryEnabled } from '@/lib/memory'
import { Skeleton } from '@/components/ui/skeleton'
import AppShell from '@/components/layout/AppShell.vue'
import MemorySearchCard from '@/components/memory/MemorySearchCard.vue'
import DistillQueueCard from '@/components/memory/DistillQueueCard.vue'
import SeedCard from '@/components/memory/SeedCard.vue'
import SeedProposalsCard from '@/components/memory/SeedProposalsCard.vue'
import MemoryHealthCard from '@/components/memory/MemoryHealthCard.vue'
import RuleProposalsCard from '@/components/memory/RuleProposalsCard.vue'
import GlossaryCard from '@/components/memory/GlossaryCard.vue'
import WikiCard from '@/components/memory/WikiCard.vue'

const route = useRoute()
const router = useRouter()
const id = computed(() => route.params.id as string)
const project = computed(() => appState.projects.find(p => p.id === id.value))
const enabled = computed(() => (project.value ? memoryEnabled(project.value) : true))

const TABS = [
  { id: 'notes', icon: NotebookText },
  { id: 'wiki', icon: BookOpenText },
  { id: 'health', icon: HeartPulse },
  { id: 'proposals', icon: Lightbulb },
  { id: 'glossary', icon: BookA },
] as const
type TabId = (typeof TABS)[number]['id']

const tab = computed<TabId>({
  get: () => (TABS.some(x => x.id === route.query.tab) ? route.query.tab : 'notes') as TabId,
  set: v => router.replace({ query: { ...route.query, tab: v === 'notes' ? undefined : v } }),
})

useTabBar(useTemplateRef<HTMLElement>('tabBar'), () => tab.value)
const ruleProposals = ref(0)
const seedPending = ref(0)
const openProposals = computed(() => ruleProposals.value + seedPending.value)
async function loadCounts() {
  try {
    const [rules, seed] = await Promise.all([api.memoryProposals(id.value), api.memorySeed(id.value)])
    ruleProposals.value = rules.open.length
    seedPending.value = seed.pending
  } catch { /* the badge isn't shown */ }
}

async function load() {
  try {
    upsertProject(await api.getProject(id.value))
  } catch {
    router.replace('/')
    return
  }
  loadCounts()
}

onMounted(load)
watch(id, load)
</script>

<template>
  <AppShell>
    <div class="w-full px-3 py-4 sm:px-5">
      <header class="mb-3">
        <p class="text-xs text-muted-foreground">{{ t('memory.title') }}</p>
        <h1 class="truncate text-lg font-semibold tracking-tight sm:text-xl">
          <template v-if="project">{{ project.name }}</template>
          <Skeleton v-else class="h-8 w-48" />
        </h1>
        <p class="mt-0.5 text-xs text-muted-foreground">{{ t('memory.subtitle') }}</p>
      </header>

      <p v-if="project && !enabled" class="mb-3 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs text-amber-800 dark:text-amber-300">
        {{ t('memory.off') }}
        <RouterLink :to="{ path: `/projects/${id}/settings`, query: { tab: 'pipeline' } }" class="ml-1 font-medium underline">{{ t('memory.openSettings') }}</RouterLink>
      </p>

      <nav ref="tabBar" class="-mx-3 mb-4 overflow-x-auto border-b px-3 sm:-mx-5 sm:px-5" role="tablist">
        <div class="flex gap-1">
          <button
            v-for="x in TABS" :key="x.id" type="button" role="tab" :aria-selected="tab === x.id"
            class="-mb-px flex h-9 shrink-0 items-center gap-1.5 border-b-2 px-2.5 text-[13px] transition-colors"
            :class="tab === x.id ? 'border-primary font-medium text-foreground' : 'border-transparent text-muted-foreground hover:text-foreground'"
            @click="tab = x.id"
          >
            <component :is="x.icon" class="size-3.5" /> {{ t(`memory.tabs.${x.id}`) }}
            <span v-if="x.id === 'proposals' && openProposals" class="rounded-full bg-primary px-1.5 text-[10px] leading-4 text-primary-foreground tabular-nums">{{ openProposals }}</span>
          </button>
        </div>
      </nav>

      <template v-if="project">
        <div v-if="tab === 'notes'" class="grid items-start gap-3 xl:grid-cols-[minmax(0,2fr)_minmax(0,1fr)] [&>*]:min-w-0">
          <MemorySearchCard :project-id="id" />
          <div class="space-y-3">
            <DistillQueueCard :project-id="id" :enabled="enabled" />
            <SeedCard :project-id="id" :enabled="enabled" @pending="seedPending = $event" />
          </div>
        </div>
        <WikiCard v-else-if="tab === 'wiki'" :project-id="id" :enabled="enabled && (project.pipeline.memory?.wiki ?? true)" />
        <MemoryHealthCard v-else-if="tab === 'health'" :project-id="id" />
        <div v-else-if="tab === 'proposals'" class="space-y-3">
          <SeedProposalsCard :project-id="id" @changed="loadCounts" />
          <RuleProposalsCard :project-id="id" @changed="loadCounts" />
        </div>
        <GlossaryCard v-else-if="tab === 'glossary'" :project-id="id" />
      </template>
      <div v-else class="space-y-3">
        <Skeleton class="h-64 rounded-xl" />
      </div>
    </div>
  </AppShell>
</template>
