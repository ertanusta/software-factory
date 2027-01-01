<script setup lang="ts">
import { t } from '@/i18n'
import { computed } from 'vue'
import { ArrowRight, Check, FolderGit2, FolderOpen, GitBranch } from 'lucide-vue-next'
import type { Project } from '@/api'
import { appState } from '@/stores/app'
import { prettyPath, prettyRemote } from '@/lib/format'
import { Button } from '@/components/ui/button'
import AnalysisLive from '@/components/analysis/AnalysisLive.vue'
import StepActions from './StepActions.vue'

const props = defineProps<{ project: Project }>()
const emit = defineEmits<{ continue: [] }>()

// Current state arriving over SSE (changes as analysis progresses)
const live = computed(() => appState.projects.find(p => p.id === props.project.id) ?? props.project)

const gitLine = computed(() => {
  const g = live.value.git
  if (!g.linked || !g.repos.length) return null
  if (g.repos.length > 1) return { how: t('onboarding.done.reposLinked', { n: g.repos.length }), detail: g.repos.map(r => r.name).join(', ') }
  const r = g.repos[0]!
  const how = g.source === 'initialized' ? t('onboarding.done.initialized') : t('onboarding.done.detected')
  return { how, detail: `${r.branch ?? 'HEAD'}${r.remoteUrl ? ` · ${prettyRemote(r.remoteUrl)}` : ''}` }
})
</script>

<template>
  <div>
    <div class="grid size-14 place-items-center rounded-2xl bg-success-soft text-success animate-in zoom-in-50 fade-in duration-500">
      <Check class="size-7" stroke-width="2.5" />
    </div>
    <h1 class="mt-6 text-2xl font-semibold tracking-tight sm:text-3xl">{{ t('onboarding.done.title') }}</h1>
    <p class="mt-2 text-[15px] text-muted-foreground">
      <i18n-t keypath="onboarding.done.body" scope="global"><template #name><span class="font-medium text-foreground">{{ live.name }}</span></template></i18n-t>
    </p>

    <ul class="mt-8 divide-y overflow-hidden rounded-xl border bg-card">
      <li class="flex items-center gap-3 p-4">
        <FolderOpen class="size-4 shrink-0 text-muted-foreground" />
        <div class="min-w-0">
          <p class="text-xs text-muted-foreground">{{ t('onboarding.done.location') }}</p>
          <p class="truncate font-mono text-[13px]">{{ prettyPath(live.path, appState.home?.home) }}</p>
        </div>
      </li>
      <li class="flex items-center gap-3 p-4">
        <component :is="gitLine ? FolderGit2 : GitBranch" class="size-4 shrink-0" :class="gitLine ? 'text-success' : 'text-muted-foreground'" />
        <div class="min-w-0">
          <p class="text-xs text-muted-foreground">Git</p>
          <template v-if="gitLine">
            <p class="text-sm font-medium text-success">{{ gitLine.how }}</p>
            <p class="truncate font-mono text-xs text-muted-foreground">{{ gitLine.detail }}</p>
          </template>
          <p v-else class="text-sm text-muted-foreground">{{ t('onboarding.done.notLinked') }}</p>
        </div>
      </li>
      <li class="p-4">
        <AnalysisLive :project="live" compact />
      </li>
    </ul>

    <StepActions>
      <Button size="lg" class="sm:ml-auto sm:min-w-48" @click="emit('continue')">
        {{ t('onboarding.done.goToProject') }} <ArrowRight />
      </Button>
    </StepActions>
  </div>
</template>
