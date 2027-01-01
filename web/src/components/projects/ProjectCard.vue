<script setup lang="ts">
import { t } from '@/i18n'
import { computed } from 'vue'
import { CircleAlert, Folder, FolderGit2, Layers, LoaderCircle } from 'lucide-vue-next'
import type { Project } from '@/api'
import { appState } from '@/stores/app'
import { prettyPath } from '@/lib/format'

const props = defineProps<{ project: Project }>()
const a = computed(() => props.project.analysis)
const repos = computed(() => props.project.git.repos.length)
const latest = computed(() => a.value.activity.at(-1)?.text)
</script>

<template>
  <RouterLink
    :to="`/projects/${project.id}`"
    class="group flex h-full flex-col rounded-xl border bg-card p-3.5 shadow-xs outline-none
           transition-all duration-300 ease-(--ease-soft)
           hover:-translate-y-0.5 hover:border-primary/30 hover:shadow-md hover:shadow-primary/5
           focus-visible:ring-4 focus-visible:ring-ring/30 active:scale-[0.99]"
  >
    <div class="flex items-start gap-2.5">
      <span
        class="grid size-8 shrink-0 place-items-center rounded-lg"
        :class="repos ? 'bg-success-soft text-success' : 'bg-muted text-muted-foreground'"
      >
        <component :is="repos > 1 ? Layers : repos ? FolderGit2 : Folder" class="size-4" />
      </span>
      <div class="min-w-0 flex-1">
        <h3 class="truncate text-sm font-semibold">{{ project.name }}</h3>
        <p class="truncate font-mono text-[11px] text-muted-foreground">{{ prettyPath(project.path, appState.home?.home) }}</p>
      </div>
    </div>

    <!-- Content: depends on analysis status -->
    <div class="mt-2.5 min-h-12 flex-1">
      <div v-if="a.status === 'running'" class="rounded-md bg-brand-soft/60 px-2.5 py-2">
        <p class="flex items-center gap-2 text-sm font-medium text-primary">
          <LoaderCircle class="size-3.5 animate-spin" /> {{ t('projects.analyzing1') }}
        </p>
        <p v-if="latest" class="mt-0.5 truncate text-xs text-muted-foreground">{{ latest }}</p>
      </div>
      <p v-else-if="a.status === 'done' && a.summary" class="line-clamp-2 text-[13px] text-muted-foreground">{{ a.summary }}</p>
      <p v-else-if="a.status === 'failed'" class="flex items-center gap-2 text-sm text-destructive">
        <CircleAlert class="size-4 shrink-0" /> {{ t('projects.failed') }}
      </p>
      <p v-else class="text-sm text-muted-foreground">{{ t('projects.notAnalyzed') }}</p>
    </div>

    <div class="mt-2.5 flex flex-wrap items-center gap-1">
      <span v-if="repos > 1" class="rounded-full bg-success-soft px-2 py-0.5 text-[11px] font-medium text-success">{{ t('projects.repos', { n: repos }) }}</span>
      <span v-else-if="repos" class="rounded-full bg-success-soft px-2 py-0.5 text-[11px] font-medium text-success">git</span>
      <span
        v-for="t in a.stack.slice(0, 4)" :key="t"
        class="rounded-full bg-muted px-2 py-0.5 text-[11px] text-muted-foreground"
      >{{ t }}</span>
      <span v-if="a.stack.length > 4" class="text-[11px] text-muted-foreground">+{{ a.stack.length - 4 }}</span>
    </div>
  </RouterLink>
</template>
