<script setup lang="ts">
import { t } from '@/i18n'
// Live analysis of the path typed in the "Open existing folder" step.
import { computed } from 'vue'
import { CircleCheck, FolderGit2, Info, Layers, LoaderCircle, TriangleAlert } from 'lucide-vue-next'
import type { PathInspection } from '@/api'
import { Badge } from '@/components/ui/badge'
import RepoList from '@/components/common/RepoList.vue'

const props = defineProps<{ result: PathInspection | null; loading: boolean; empty: boolean }>()

type Kind = 'idle' | 'loading' | 'missing' | 'linked' | 'git' | 'plain'
const kind = computed<Kind>(() => {
  if (props.empty) return 'idle'
  if (props.loading || !props.result) return 'loading'
  if (!props.result.exists) return 'missing'
  if (props.result.existingProjectId) return 'linked'
  return props.result.repos.length ? 'git' : 'plain'
})
const multi = computed(() => (props.result?.repos.length ?? 0) > 1)

const tone: Record<Kind, string> = {
  idle: 'border-dashed bg-transparent',
  loading: 'bg-card',
  missing: 'border-warning/30 bg-warning-soft',
  linked: 'border-primary/25 bg-brand-soft',
  git: 'border-success/30 bg-success-soft/60',
  plain: 'bg-card',
}
</script>

<template>
  <div class="overflow-hidden rounded-xl border transition-colors duration-300" :class="tone[kind]" aria-live="polite">
    <Transition name="fade" mode="out-in">
      <div v-if="kind === 'idle'" key="idle" class="flex items-center gap-3 p-4 text-sm text-muted-foreground">
        <FolderGit2 class="size-4 shrink-0" />
        {{ t('onboarding.inspect.idle') }}
      </div>

      <div v-else-if="kind === 'loading'" key="loading" class="flex items-center gap-3 p-4 text-sm text-muted-foreground">
        <LoaderCircle class="size-4 shrink-0 animate-spin" />
        {{ t('onboarding.inspect.loading') }}
      </div>

      <div v-else-if="kind === 'missing'" key="missing" class="flex gap-3 p-4">
        <TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" />
        <div class="text-sm">
          <p class="font-medium">{{ t('onboarding.inspect.missing') }}</p>
          <p class="mt-0.5 text-muted-foreground">{{ t('onboarding.inspect.missingHint') }}</p>
        </div>
      </div>

      <div v-else-if="kind === 'linked'" key="linked" class="flex gap-3 p-4">
        <Info class="mt-0.5 size-4 shrink-0 text-primary" />
        <div class="text-sm">
          <p class="font-medium">{{ t('onboarding.inspect.linked') }}</p>
          <RouterLink :to="`/projects/${result!.existingProjectId}`" class="mt-0.5 inline-block font-medium text-primary underline-offset-4 hover:underline">
            {{ t('onboarding.inspect.goToProject') }}
          </RouterLink>
        </div>
      </div>

      <div v-else-if="kind === 'git'" key="git">
        <div class="flex flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-success/20 px-4 py-3">
          <component :is="multi ? Layers : CircleCheck" class="size-4 shrink-0 text-success" />
          <p class="text-sm font-medium">
            {{ multi ? t('onboarding.inspect.multi', { n: result!.repos.length }) : t('onboarding.inspect.single') }}
          </p>
          <Badge variant="outline" class="ml-auto border-success/30 bg-background/60 text-success">
            {{ multi ? t('onboarding.inspect.allLinked') : t('onboarding.inspect.autoLinked') }}
          </Badge>
        </div>
        <div class="max-h-72 overflow-y-auto p-4">
          <p v-if="multi" class="mb-3 text-xs text-muted-foreground">
            {{ t('onboarding.inspect.multiHint') }}
          </p>
          <RepoList :repos="result!.repos" :project-path="result!.path" dense />
        </div>
      </div>

      <div v-else key="plain" class="flex gap-3 p-4">
        <Info class="mt-0.5 size-4 shrink-0 text-muted-foreground" />
        <div class="text-sm">
          <p class="font-medium">{{ t('onboarding.inspect.plain') }}</p>
          <p class="mt-0.5 text-muted-foreground">
            {{ t('onboarding.inspect.plainHint') }}
          </p>
        </div>
      </div>
    </Transition>
  </div>
</template>
