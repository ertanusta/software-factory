<script setup lang="ts">
import { computed } from 'vue'
import { useRouter } from 'vue-router'
import { Plus, RotateCcw, Unplug } from 'lucide-vue-next'
import { t } from '@/i18n'
import { appState, loadApp } from '@/stores/app'
import { Button } from '@/components/ui/button'
import AppShell from '@/components/layout/AppShell.vue'
import ModeChoice from '@/components/onboarding/ModeChoice.vue'
import ProjectCard from '@/components/projects/ProjectCard.vue'

const router = useRouter()
const projects = computed(() =>
  [...appState.projects].sort((a, b) => b.createdAt.localeCompare(a.createdAt)),
)
const analyzing = computed(() => appState.projects.filter(p => p.analysis.status === 'running').length)
</script>

<template>
  <!-- Server down -->
  <div v-if="appState.offline" class="grid min-h-dvh place-items-center px-4">
    <div class="max-w-sm text-center">
      <span class="mx-auto grid size-10 place-items-center rounded-xl bg-muted text-muted-foreground"><Unplug class="size-4.5" /></span>
      <h1 class="mt-3 font-semibold">{{ t('app.offlineTitle') }}</h1>
      <p class="mt-1 text-[13px] text-muted-foreground">
        <i18n-t keypath="app.offlineBody" scope="global"><template #cmd><code class="font-mono text-xs">cargo run</code></template></i18n-t>
      </p>
      <Button class="mt-4" size="sm" variant="outline" @click="loadApp(true)"><RotateCcw /> {{ t('common.retry') }}</Button>
    </div>
  </div>

  <AppShell v-else>
    <!-- No projects: add / start in the middle -->
    <div v-if="!projects.length" class="flex min-h-[calc(100dvh-3rem)] items-start justify-center px-4 pt-8 pb-10 sm:items-center sm:pt-0">
      <div class="w-full max-w-2xl">
        <ModeChoice @choose="(m) => router.push({ path: '/new', query: { mode: m } })" />
      </div>
    </div>

    <!-- Has projects: responsive grid -->
    <div v-else class="w-full px-3 py-4 sm:px-5">
      <header class="mb-4 flex flex-wrap items-center gap-3">
        <div class="min-w-0 flex-1">
          <h1 class="text-lg font-semibold tracking-tight sm:text-xl">{{ t('projects.title') }}</h1>
          <p class="text-xs text-muted-foreground">
            {{ t('projects.count', { n: projects.length }, projects.length) }}<template v-if="analyzing"> · {{ t('projects.analyzing', { n: analyzing }) }}</template>
          </p>
        </div>
        <Button size="sm" class="h-8" @click="router.push('/new')"><Plus /> {{ t('nav.newProject') }}</Button>
      </header>

      <TransitionGroup tag="div" name="step" class="grid grid-cols-1 gap-2.5 sm:grid-cols-2 xl:grid-cols-3 2xl:grid-cols-4">
        <ProjectCard v-for="p in projects" :key="p.id" :project="p" />
        <RouterLink
          key="__new" to="/new"
          class="flex min-h-32 flex-col items-center justify-center gap-1.5 rounded-xl border border-dashed text-[13px] text-muted-foreground transition-colors hover:border-primary/40 hover:bg-accent/40 hover:text-foreground"
        >
          <Plus class="size-4" /> {{ t('projects.addOrStart') }}
        </RouterLink>
      </TransitionGroup>
    </div>
  </AppShell>
</template>
