<script setup lang="ts">
import { t } from '@/i18n'
import { computed, onMounted, ref, watch } from 'vue'
import { ArrowLeft, FolderGit2, LoaderCircle } from 'lucide-vue-next'
import { api, type DirEntry, type Project } from '@/api'
import { appState } from '@/stores/app'
import { usePathInspection } from '@/composables/usePathInspection'
import { useAutoFocus } from '@/composables/useAutoFocus'
import { prettyPath } from '@/lib/format'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { Input } from '@/components/ui/input'
import PathField from '@/components/common/PathField.vue'
import InspectionCard from './InspectionCard.vue'
import StepActions from './StepActions.vue'

const props = defineProps<{ initialPath?: string }>()
const emit = defineEmits<{ back: []; done: [project: Project] }>()

useAutoFocus('open-path')

const path = ref(props.initialPath ?? '')
const name = ref('')
const nameTouched = ref(false)
const submitting = ref(false)
const error = ref<string | null>(null)
const { result, loading } = usePathInspection(path)

// Auto-fill the name field from the folder name (if the user hasn't changed it)
watch(result, (r) => {
  if (r?.exists && !nameTouched.value) name.value = r.path.split('/').filter(Boolean).pop() ?? ''
})

const canSubmit = computed(() =>
  !!result.value?.exists && !result.value.existingProjectId && !loading.value && !submitting.value,
)

// Quick pick: git repos in the suggested root directory
const suggestions = ref<DirEntry[]>([])
onMounted(async () => {
  const root = appState.home?.suggestedRoot
  if (!root) return
  try {
    const l = await api.list(root)
    suggestions.value = l.entries.filter(e => e.isGit).slice(0, 6)
  } catch { /* no suggestions is fine */ }
})

async function submit() {
  if (!canSubmit.value) return
  submitting.value = true
  error.value = null
  try {
    emit('done', await api.createProject({ mode: 'open', path: path.value, name: name.value }))
  } catch (e) {
    error.value = (e as Error).message
  } finally {
    submitting.value = false
  }
}
</script>

<template>
  <form @submit.prevent="submit">
    <h1 class="text-2xl font-semibold tracking-tight sm:text-3xl">{{ t('onboarding.openTitle') }}</h1>
    <p class="mt-2 text-[15px] text-muted-foreground">
      {{ t('onboarding.open.body') }}
    </p>

    <div class="mt-8 space-y-2">
      <Label for="open-path">{{ t('onboarding.open.folder') }}</Label>
      <PathField id="open-path" v-model="path" :placeholder="t('onboarding.open.placeholder')" :browse-title="t('onboarding.open.browseTitle')" />
    </div>

    <div v-if="suggestions.length" class="mt-3">
      <p class="mb-2 text-xs text-muted-foreground">
        {{ t('onboarding.open.suggestions', { path: prettyPath(appState.home!.suggestedRoot!, appState.home!.home) }) }}
      </p>
      <div class="-mx-4 flex gap-2 overflow-x-auto px-4 pb-1 [scrollbar-width:none] sm:mx-0 sm:flex-wrap sm:overflow-visible sm:px-0">
        <button
          v-for="s in suggestions" :key="s.path" type="button"
          class="flex h-9 shrink-0 items-center gap-1.5 rounded-full border bg-card px-3 text-[13px] transition-all hover:border-primary/40 hover:bg-accent active:scale-[0.97]"
          :class="path === s.path && 'border-primary/50 bg-accent text-accent-foreground'"
          @click="path = s.path"
        >
          <FolderGit2 class="size-3.5 text-success" />
          {{ s.name }}
        </button>
      </div>
    </div>

    <div class="mt-5">
      <InspectionCard :result="result" :loading="loading" :empty="!path.trim()" />
    </div>

    <Transition name="step">
      <div v-if="result?.exists && !result.existingProjectId" class="mt-6 space-y-2">
        <Label for="open-name">{{ t('onboarding.open.name') }} <span class="font-normal text-muted-foreground">({{ t('common.optional') }})</span></Label>
        <Input id="open-name" v-model="name" class="h-11" @input="nameTouched = true" />
      </div>
    </Transition>

    <p v-if="error" class="mt-4 text-sm text-destructive" role="alert">{{ error }}</p>

    <StepActions>
      <Button type="button" variant="ghost" size="lg" @click="emit('back')">
        <ArrowLeft /> {{ t('common.back') }}
      </Button>
      <Button type="submit" size="lg" :disabled="!canSubmit" class="sm:min-w-40">
        <LoaderCircle v-if="submitting" class="animate-spin" />
        {{ submitting ? t('onboarding.open.submitting') : t('onboarding.open.submit') }}
      </Button>
    </StepActions>
  </form>
</template>
