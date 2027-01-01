<script setup lang="ts">
// Project settings: tabs (?tab=) for general, slots, models, integrations, Claude.
import { computed, nextTick, onMounted, useTemplateRef, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { Blocks, Bot, Boxes, FileCode2, Settings2, Workflow } from 'lucide-vue-next'
import { api } from '@/api'
import { t } from '@/i18n'
import { appState, upsertProject } from '@/stores/app'
import { useTabBar } from '@/lib/tabs'
import { Skeleton } from '@/components/ui/skeleton'
import AppShell from '@/components/layout/AppShell.vue'
import ClaudeFilesCard from '@/components/settings/ClaudeFilesCard.vue'
import ContextBudgetCard from '@/components/settings/ContextBudgetCard.vue'
import MemoryLintCard from '@/components/settings/MemoryLintCard.vue'
import MemoryAuditCard from '@/components/settings/MemoryAuditCard.vue'
import EvalCard from '@/components/settings/EvalCard.vue'
import GeneralSettingsCard from '@/components/settings/GeneralSettingsCard.vue'
import GitSettingsCard from '@/components/settings/GitSettingsCard.vue'
import IntegrationsCard from '@/components/settings/IntegrationsCard.vue'
import PipelineSettingsCard from '@/components/settings/PipelineSettingsCard.vue'
import ModelSettingsCard from '@/components/settings/ModelSettingsCard.vue'
import SlotSettingsCard from '@/components/settings/SlotSettingsCard.vue'

const route = useRoute()
const router = useRouter()
const id = computed(() => route.params.id as string)
const project = computed(() => appState.projects.find(p => p.id === id.value))

const TABS = [
  { id: 'general', icon: Settings2 },
  { id: 'slots', icon: Boxes },
  { id: 'pipeline', icon: Workflow },
  { id: 'models', icon: Bot },
  { id: 'integrations', icon: Blocks },
  { id: 'claude', icon: FileCode2 },
] as const
type TabId = (typeof TABS)[number]['id']

const tab = computed<TabId>({
  get: () => (TABS.some(x => x.id === route.query.tab) ? route.query.tab : 'general') as TabId,
  set: v => router.replace({ query: { ...route.query, tab: v === 'general' ? undefined : v } }),
})
useTabBar(useTemplateRef<HTMLElement>('tabBar'), () => tab.value)
const highlight = computed(() => route.query.highlight === 'git')

async function load() {
  try {
    upsertProject(await api.getProject(id.value))
  } catch {
    router.replace('/')
  }
}

// If arriving from onboarding with git connected, briefly highlight the Git card
async function maybeHighlight() {
  if (!highlight.value) return
  await nextTick()
  document.getElementById('git')?.scrollIntoView({ behavior: 'smooth', block: 'center' })
  setTimeout(() => router.replace({ query: { ...route.query, highlight: undefined } }), 2200)
}

onMounted(() => { load(); maybeHighlight() })
watch(id, load)
</script>

<template>
  <AppShell>
    <div class="w-full px-3 py-4 sm:px-5">
      <header class="mb-3">
        <p class="text-xs text-muted-foreground">{{ t('nav.projectSettings') }}</p>
        <h1 class="truncate text-lg font-semibold tracking-tight sm:text-xl">
          <template v-if="project">{{ project.name }}</template>
          <Skeleton v-else class="h-8 w-48" />
        </h1>
      </header>

      <nav ref="tabBar" class="-mx-3 mb-4 overflow-x-auto border-b px-3 sm:-mx-5 sm:px-5" role="tablist">
        <div class="flex gap-1">
          <button
            v-for="x in TABS" :key="x.id" type="button" role="tab" :aria-selected="tab === x.id"
            class="-mb-px flex h-9 shrink-0 items-center gap-1.5 border-b-2 px-2.5 text-[13px] transition-colors"
            :class="tab === x.id ? 'border-primary font-medium text-foreground' : 'border-transparent text-muted-foreground hover:text-foreground'"
            @click="tab = x.id"
          >
            <component :is="x.icon" class="size-3.5" /> {{ t(`settings.tabs.${x.id}`) }}
          </button>
        </div>
      </nav>

      <template v-if="project">
        <div v-if="tab === 'general'" class="grid items-start gap-3 xl:grid-cols-2 [&>*]:min-w-0">
          <GitSettingsCard :project="project" :highlight="highlight" />
          <GeneralSettingsCard :project="project" />
        </div>
        <SlotSettingsCard v-else-if="tab === 'slots'" :project="project" />
        <PipelineSettingsCard v-else-if="tab === 'pipeline'" :project="project" />
        <ModelSettingsCard v-else-if="tab === 'models'" :project="project" />
        <IntegrationsCard v-else-if="tab === 'integrations'" :project="project" />
        <div v-else-if="tab === 'claude'" class="space-y-3">
          <ContextBudgetCard :project="project" />
          <MemoryLintCard :project="project" />
          <MemoryAuditCard :project="project" />
          <EvalCard :project="project" />
          <ClaudeFilesCard :project="project" />
        </div>
      </template>
      <div v-else class="space-y-3">
        <Skeleton class="h-64 rounded-xl" />
        <Skeleton class="h-48 rounded-xl" />
      </div>
    </div>
  </AppShell>
</template>
