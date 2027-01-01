<script setup lang="ts">
// Compact project menu: the selected project's title and pages.
import { computed } from 'vue'
import { useRoute } from 'vue-router'
import { Brain, FileText, KanbanSquare, LayoutDashboard, Settings } from 'lucide-vue-next'
import { t } from '@/i18n'
import { appState } from '@/stores/app'
import { prettyPath } from '@/lib/format'
import { projectIcon, projectIconClass } from '@/lib/projectStatus'

const route = useRoute()
const project = computed(() => appState.projects.find(p => p.id === route.params.id))
const base = computed(() => `/projects/${route.params.id}`)

const links = computed<{ label: string; icon: typeof Brain; to?: string; soon?: boolean }[]>(() => [
  { label: t('nav.overview'), icon: LayoutDashboard, to: base.value },
  { label: t('nav.jobs'), icon: KanbanSquare, to: `${base.value}/jobs` },
  { label: t('nav.doc'), icon: FileText, to: `${base.value}/doc` },
  { label: t('nav.memory'), icon: Brain, to: `${base.value}/memory` },
  { label: t('nav.settings'), icon: Settings, to: `${base.value}/settings` },
])
</script>

<template>
  <div v-if="project" class="space-y-3 p-2">
    <RouterLink :to="base" class="flex items-center gap-2 rounded-md px-2 py-1.5 hover:bg-sidebar-accent/60">
      <span class="grid size-7 shrink-0 place-items-center rounded-md bg-background ring-1 ring-border">
        <component :is="projectIcon(project)" class="size-3.5" :class="projectIconClass(project)" />
      </span>
      <span class="min-w-0">
        <span class="block truncate text-sm font-semibold">{{ project.name }}</span>
        <span class="block truncate font-mono text-[10px] text-muted-foreground">{{ prettyPath(project.path, appState.home?.home) }}</span>
      </span>
    </RouterLink>

    <ul class="space-y-px">
      <li v-for="l in links" :key="l.label">
        <span v-if="l.soon" class="flex h-8 items-center gap-2 rounded-md px-2 text-[13px] text-muted-foreground/60" aria-disabled="true">
          <component :is="l.icon" class="size-3.5" /> {{ l.label }}
          <span class="ml-auto text-[10px]">{{ t('common.soon') }}</span>
        </span>
        <RouterLink
          v-else :to="l.to!"
          class="flex h-8 items-center gap-2 rounded-md px-2 text-[13px] transition-colors"
          :class="route.path === l.to ? 'bg-sidebar-accent font-medium text-sidebar-accent-foreground' : 'text-sidebar-foreground hover:bg-sidebar-accent/60'"
        >
          <component :is="l.icon" class="size-3.5" /> {{ l.label }}
        </RouterLink>
      </li>
    </ul>
  </div>
</template>
