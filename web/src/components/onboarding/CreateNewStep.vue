<script setup lang="ts">
import { t } from '@/i18n'
import { computed, ref } from 'vue'
import { ArrowLeft, ArrowRight, FolderGit2, FolderPlus, LoaderCircle, TriangleAlert } from 'lucide-vue-next'
import { api, type Project } from '@/api'
import { appState } from '@/stores/app'
import { usePathInspection } from '@/composables/usePathInspection'
import { useAutoFocus } from '@/composables/useAutoFocus'
import { prettyPath, slugify } from '@/lib/format'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import PathField from '@/components/common/PathField.vue'
import StepActions from './StepActions.vue'

const emit = defineEmits<{ back: []; done: [project: Project]; openInstead: [path: string] }>()

useAutoFocus('new-name')

const name = ref('')
const parent = ref(appState.home?.suggestedRoot ?? appState.home?.home ?? '')
const initGit = ref(true)
const submitting = ref(false)
const error = ref<string | null>(null)

const folder = computed(() => slugify(name.value))
const target = computed(() => (folder.value && parent.value.trim()
  ? `${parent.value.trim().replace(/\/+$/, '')}/${folder.value}`
  : ''))

const { result: parentInfo, loading: parentLoading } = usePathInspection(parent)
const { result: targetInfo, loading: targetLoading } = usePathInspection(target)

const parentProblem = computed(() => {
  if (!parent.value.trim() || parentLoading.value || !parentInfo.value) return null
  if (!parentInfo.value.exists) return t('onboarding.create.notFound')
  if (!parentInfo.value.writable) return t('onboarding.create.notWritable')
  return null
})
const conflict = computed(() => (!targetLoading.value && targetInfo.value?.exists ? targetInfo.value : null))

const canSubmit = computed(() =>
  !!folder.value && !!parentInfo.value?.exists && !parentProblem.value && !conflict.value
  && !parentLoading.value && !targetLoading.value && !submitting.value,
)

async function submit() {
  if (!canSubmit.value) return
  submitting.value = true
  error.value = null
  try {
    emit('done', await api.createProject({ mode: 'create', parentPath: parent.value, name: name.value, initGit: initGit.value }))
  } catch (e) {
    error.value = (e as Error).message
  } finally {
    submitting.value = false
  }
}
</script>

<template>
  <form @submit.prevent="submit">
    <h1 class="text-2xl font-semibold tracking-tight sm:text-3xl">{{ t('onboarding.createTitle') }}</h1>
    <p class="mt-2 text-[15px] text-muted-foreground">
      {{ t('onboarding.create.body') }}
    </p>

    <div class="mt-8 space-y-6">
      <div class="space-y-2">
        <Label for="new-name">{{ t('onboarding.create.name') }}</Label>
        <Input id="new-name" v-model="name" :placeholder="t('onboarding.create.namePlaceholder')" class="h-11" autocomplete="off" />
      </div>

      <div class="space-y-2">
        <Label for="new-parent">{{ t('onboarding.create.location') }}</Label>
        <PathField id="new-parent" v-model="parent" :invalid="!!parentProblem" :browse-title="t('onboarding.create.browseTitle')" />
        <p v-if="parentProblem" class="flex items-center gap-1.5 text-xs text-destructive">
          <TriangleAlert class="size-3.5" /> {{ parentProblem }}
        </p>
      </div>

      <!-- Live preview of the folder to be created -->
      <div class="rounded-xl border bg-muted/40 p-4">
        <p class="text-xs text-muted-foreground">{{ t('onboarding.create.preview') }}</p>
        <p class="mt-1 flex min-w-0 items-center gap-2 font-mono text-[13px]">
          <FolderPlus class="size-4 shrink-0 text-primary" />
          <span v-if="target" class="truncate">
            <span class="text-muted-foreground">{{ prettyPath(parent.trim().replace(/\/+$/, ''), appState.home?.home) }}/</span><span class="font-medium text-foreground">{{ folder }}</span>
          </span>
          <span v-else class="text-muted-foreground">{{ t('onboarding.create.previewEmpty') }}</span>
        </p>

        <Transition name="fade">
          <div v-if="conflict" class="mt-3 flex flex-col gap-3 rounded-lg border border-warning/30 bg-warning-soft p-3 sm:flex-row sm:items-center">
            <p class="flex-1 text-sm">
              <span class="font-medium">{{ t('onboarding.create.exists') }}</span>
              <span v-if="conflict.repos.length" class="text-muted-foreground"> {{ t('onboarding.create.existsGit') }}</span>
            </p>
            <Button v-if="!conflict.existingProjectId" type="button" size="sm" variant="outline" class="shrink-0" @click="emit('openInstead', conflict.path)">
              {{ t('onboarding.create.openInstead') }} <ArrowRight />
            </Button>
          </div>
        </Transition>
      </div>

      <label for="new-git" class="flex cursor-pointer items-start gap-4 rounded-xl border bg-card p-4 transition-colors hover:bg-accent/40">
        <span class="grid size-9 shrink-0 place-items-center rounded-lg bg-success-soft text-success">
          <FolderGit2 class="size-4.5" />
        </span>
        <span class="min-w-0 flex-1">
          <span class="block text-sm font-medium">{{ t('onboarding.create.initGit') }}</span>
          <span class="mt-0.5 block text-xs text-muted-foreground">
            <i18n-t keypath="onboarding.create.initGitHint" scope="global"><template #cmd><code class="font-mono">git init</code></template></i18n-t>
          </span>
        </span>
        <Switch id="new-git" v-model="initGit" class="mt-1" />
      </label>
    </div>

    <p v-if="error" class="mt-4 text-sm text-destructive" role="alert">{{ error }}</p>

    <StepActions>
      <Button type="button" variant="ghost" size="lg" @click="emit('back')">
        <ArrowLeft /> {{ t('common.back') }}
      </Button>
      <Button type="submit" size="lg" :disabled="!canSubmit" class="sm:min-w-40">
        <LoaderCircle v-if="submitting" class="animate-spin" />
        {{ submitting ? t('onboarding.create.submitting') : t('onboarding.create.submit') }}
      </Button>
    </StepActions>
  </form>
</template>
