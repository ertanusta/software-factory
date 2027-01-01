<script setup lang="ts">
// Which model runs each stage, and with which effort.
import { computed, onMounted, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { LoaderCircle, RefreshCw, RotateCcw } from 'lucide-vue-next'
import { api, type Effort, type Project, type Step, type StepModel } from '@/api'
import { t } from '@/i18n'
import { EFFORTS, clampEffort, effortsFor, loadModels, modelCatalog, modelTier, setCatalog } from '@/lib/models'
import { relativeTime } from '@/lib/format'
import { upsertProject } from '@/stores/app'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import ModelOptions from './ModelOptions.vue'

const props = defineProps<{ project: Project }>()

const STEPS: Step[] = ['project-analysis', 'analysis', 'planning', 'development', 'review', 'task-test', 'test', 'deploy']

// Missing stage: task test (old record) inherits the Test setting (as on the server), others use the default
const fallback = (step: Step, list: StepModel[]): StepModel => {
  const test = step === 'task-test' ? list.find(m => m.step === 'test') : undefined
  return test ? { ...test, step } : { step, model: 'claude-sonnet-5-6', effort: 'medium' as Effort }
}
const normalize = (list: StepModel[]): StepModel[] =>
  STEPS.map(step => ({ ...(list.find(m => m.step === step) ?? fallback(step, list)) }))

const form = ref<StepModel[]>(normalize(props.project.agents ?? []))
watch(() => props.project.agents, v => (form.value = normalize(v ?? [])), { deep: true })
const dirty = computed(() => JSON.stringify(form.value) !== JSON.stringify(normalize(props.project.agents ?? [])))

// The list is requested when the page opens; if stale the server asks Claude Code again
onMounted(() => { loadModels().catch(() => {}) })
const refreshing = ref(false)
async function refreshModels() {
  refreshing.value = true
  const before = new Set(modelCatalog.models.map(m => m.id))
  try {
    const c = await api.refreshModels()
    setCatalog(c)
    // A new model raises its own notification; this one must not cover it
    if (!c.models.some(m => m.isNew && !before.has(m.id))) toast.success(t('models.refreshed', { n: modelCatalog.models.length }))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    refreshing.value = false
  }
}

/** Rough relative cost: model tier × effort (only to show direction) */
function weight(m: StepModel): number {
  return modelTier(m.model) * (EFFORTS.indexOf(m.effort) + 1)
}
const maxWeight = 3 * EFFORTS.length

const saving = ref(false)
async function save() {
  saving.value = true
  try {
    upsertProject(await api.updateProject(props.project.id, { agents: form.value }))
    toast.success(t('models.saved'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-xl py-0 shadow-xs">
    <div class="flex flex-wrap items-center gap-3 border-b px-4 py-3">
      <div class="min-w-0 flex-1 basis-full sm:basis-0">
        <h2 class="text-sm font-semibold">{{ t('models.title') }}</h2>
        <p class="text-xs text-muted-foreground">{{ t('models.subtitle') }}</p>
      </div>
      <Button variant="ghost" size="sm" class="h-8" :disabled="refreshing" :title="t('models.refreshHint')" @click="refreshModels"><RefreshCw :class="refreshing && 'animate-spin'" /> {{ t('models.refresh') }}</Button>
      <Button v-if="dirty" variant="ghost" size="sm" class="h-8" @click="form = normalize(project.agents ?? [])"><RotateCcw /> {{ t('common.reset') }}</Button>
      <Button size="sm" class="h-8" :disabled="!dirty || saving" @click="save">
        <LoaderCircle v-if="saving" class="animate-spin" /> {{ t('common.save') }}
      </Button>
    </div>

    <div class="overflow-x-auto">
      <table class="w-full text-[13px] max-md:block md:min-w-[720px]">
        <thead class="max-md:hidden">
          <tr class="border-b bg-muted/40 text-left text-[11px] text-muted-foreground">
            <th class="px-4 py-1.5 font-medium">{{ t('models.step') }}</th>
            <th class="px-2 py-1.5 font-medium">{{ t('models.model') }}</th>
            <th class="px-2 py-1.5 font-medium">{{ t('models.effort') }}</th>
            <th class="w-32 px-4 py-1.5 font-medium">{{ t('models.weight') }}</th>
          </tr>
        </thead>
        <tbody class="divide-y max-md:block">
          <tr v-for="m in form" :key="m.step" class="max-md:flex max-md:flex-col max-md:gap-1.5 max-md:px-4 max-md:py-2.5">
            <td class="md:px-4 md:py-2">
              <p class="font-medium">{{ t(`models.steps.${m.step}`) }}</p>
              <p class="text-[11px] text-muted-foreground">{{ t(`models.stepHints.${m.step}`) }}</p>
            </td>
            <td class="md:px-2 md:py-2">
              <select
                v-model="m.model"
                class="h-7 w-full rounded-md md:w-40 border bg-transparent px-2 text-[13px] outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50"
                :aria-label="t('models.model')"
                @change="m.effort = clampEffort(m.model, m.effort)"
              >
                <ModelOptions :current="m.model" />
              </select>
            </td>
            <td class="md:px-2 md:py-2">
              <div class="inline-flex rounded-md border p-0.5" role="radiogroup" :aria-label="t('models.effort')">
                <button
                  v-for="e in EFFORTS" :key="e" type="button" role="radio" :aria-checked="m.effort === e"
                  class="h-6 rounded px-2 text-xs whitespace-nowrap transition-colors disabled:cursor-not-allowed disabled:opacity-40"
                  :disabled="!effortsFor(m.model).includes(e)" :title="effortsFor(m.model).includes(e) ? undefined : t('models.effortUnsupported')"
                  :class="m.effort === e ? 'bg-primary text-primary-foreground' : 'text-muted-foreground hover:text-foreground'"
                  @click="m.effort = e"
                >{{ t(`models.efforts.${e}`) }}</button>
              </div>
            </td>
            <td class="px-4 py-2 max-md:hidden">
              <span class="block h-1.5 overflow-hidden rounded-full bg-muted">
                <span
                  class="block h-full rounded-full transition-all"
                  :class="weight(m) / maxWeight > 0.6 ? 'bg-warning' : 'bg-primary'"
                  :style="{ width: `${(weight(m) / maxWeight) * 100}%` }"
                />
              </span>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
    <p class="border-t px-4 py-2 text-[11px] text-muted-foreground">{{ t('models.note') }} {{ modelCatalog.fetchedAt ? t('models.fetched', { when: relativeTime(modelCatalog.fetchedAt) }) : t('models.fallback') }}</p>
  </Card>
</template>
