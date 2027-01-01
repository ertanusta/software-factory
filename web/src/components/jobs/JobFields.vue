<script setup lang="ts">
// Fields of a job, shared by the new job dialog and the card panel.
import { Bug, Lightbulb, Plus, Wrench, X } from 'lucide-vue-next'
import type { JobKind, Priority } from '@/api'
import { t } from '@/i18n'
import type { JobDraft } from '@/lib/board'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import LabelInput from './LabelInput.vue'

const draft = defineModel<JobDraft>({ required: true })
withDefaults(defineProps<{
  /** Prefix of the field ids */
  prefix: string
  repoNames: string[]
  /** `hidden`: shown in another tab; `locked`: shown, but not editable */
  request?: 'edit' | 'locked' | 'hidden'
  choices?: boolean
  analysisLocked?: boolean
  planningLocked?: boolean
}>(), { request: 'edit', choices: true })

const kinds: { id: JobKind; icon: typeof Bug }[] = [
  { id: 'feature', icon: Lightbulb }, { id: 'bug', icon: Bug }, { id: 'improvement', icon: Wrench },
]
const priorities: Priority[] = ['low', 'normal', 'high']

const toggleRepo = (n: string) => {
  draft.value.repos = draft.value.repos.includes(n) ? draft.value.repos.filter(r => r !== n) : [...draft.value.repos, n]
}
const addCriterion = () => { draft.value.criteria.push('') }
function removeCriterion(i: number) {
  draft.value.criteria.splice(i, 1)
  if (!draft.value.criteria.length) draft.value.criteria.push('')
}
const seg = (on: boolean) => on
  ? 'border-primary/50 bg-brand-soft text-primary font-medium'
  : 'border-transparent text-muted-foreground hover:bg-accent hover:text-foreground'
const area = 'block w-full resize-y rounded-md border bg-background px-3 py-2 text-base leading-relaxed outline-none placeholder:text-muted-foreground/70 focus-visible:border-primary/50 focus-visible:ring-2 focus-visible:ring-primary/10 disabled:opacity-70 sm:text-[13px]'
</script>

<template>
  <div class="space-y-3.5">
    <!-- Type + priority -->
    <div class="flex flex-wrap items-center gap-x-4 gap-y-2">
      <div class="flex rounded-lg border p-0.5" role="radiogroup" :aria-label="t('jobs.new.kind')">
        <button
          v-for="k in kinds" :key="k.id" type="button" role="radio" :aria-checked="draft.kind === k.id"
          class="flex h-7 items-center gap-1 rounded-md border px-2 text-xs transition-colors" :class="seg(draft.kind === k.id)"
          @click="draft.kind = k.id"
        >
          <component :is="k.icon" class="size-3.5" /> {{ t(`jobs.kinds.${k.id}`) }}
        </button>
      </div>
      <div class="flex items-center gap-1.5 text-xs">
        <span class="text-muted-foreground">{{ t('jobs.new.priority') }}</span>
        <div class="flex rounded-lg border p-0.5" role="radiogroup" :aria-label="t('jobs.new.priority')">
          <button
            v-for="p in priorities" :key="p" type="button" role="radio" :aria-checked="draft.priority === p"
            class="h-7 rounded-md border px-2 text-xs transition-colors"
            :class="draft.priority === p && p === 'high' ? 'border-destructive/40 bg-destructive/10 font-medium text-destructive' : seg(draft.priority === p)"
            @click="draft.priority = p"
          >
            {{ t(`jobs.priorities.${p}`) }}
          </button>
        </div>
      </div>
    </div>

    <!-- Title -->
    <div class="space-y-1">
      <Label :for="`${prefix}-title`" class="text-xs">{{ t('jobs.new.titleLabel') }}</Label>
      <Input :id="`${prefix}-title`" v-model="draft.title" maxlength="200" class="h-9 text-base sm:text-sm" :placeholder="t(`jobs.new.titlePh.${draft.kind}`)" autocomplete="off" />
    </div>

    <template v-if="request !== 'hidden'">
      <!-- Request -->
      <div class="space-y-1">
        <div class="flex items-baseline justify-between gap-2">
          <Label :for="`${prefix}-text`" class="text-xs">{{ t('jobs.new.requirement') }}</Label>
          <span class="text-[11px] text-muted-foreground">{{ t('jobs.new.markdown') }}</span>
        </div>
        <textarea :id="`${prefix}-text`" v-model="draft.text" rows="6" :class="area" :disabled="request === 'locked'" :placeholder="t(`jobs.new.textPh.${draft.kind}`)" />
      </div>

      <!-- Acceptance criteria -->
      <div v-if="request === 'edit' || draft.criteria.some(Boolean)" class="space-y-1">
        <Label class="text-xs">{{ t('jobs.new.criteria') }} <span class="font-normal text-muted-foreground">({{ t('common.optional') }})</span></Label>
        <ul class="space-y-1">
          <li v-for="(_, i) in draft.criteria" :key="i" class="flex items-center gap-1.5">
            <span class="w-4 shrink-0 text-right font-mono text-[11px] text-muted-foreground">{{ i + 1 }}</span>
            <Input
              v-model="draft.criteria[i]" class="h-8 text-base sm:text-[13px]" :disabled="request === 'locked'" :aria-label="`${t('jobs.new.criteria')} ${i + 1}`" :placeholder="i === 0 ? t('jobs.new.criteriaPh') : ''"
              @keydown.enter.prevent="!$event.metaKey && !$event.ctrlKey && addCriterion()"
            />
            <Button v-if="request === 'edit'" type="button" variant="ghost" size="icon-sm" class="size-7 shrink-0 text-muted-foreground" :aria-label="t('common.remove')" @click="removeCriterion(i)"><X /></Button>
          </li>
        </ul>
        <button v-if="request === 'edit'" type="button" class="touch-area relative ml-5 flex h-6 items-center gap-1 rounded px-1.5 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground" @click="addCriterion">
          <Plus class="size-3" /> {{ t('jobs.new.addCriterion') }}
        </button>
      </div>

      <!-- Repos -->
      <div v-if="repoNames.length" class="space-y-1">
        <Label class="text-xs">{{ t('jobs.new.repos') }}</Label>
        <div :id="`${prefix}-repos`" tabindex="-1" class="flex flex-wrap gap-1.5 rounded-md outline-none focus-visible:ring-2 focus-visible:ring-destructive/40">
          <button
            v-for="r in repoNames" :key="r" type="button" :aria-pressed="draft.repos.includes(r)" :disabled="request === 'locked'"
            class="h-7 rounded-md border px-2 font-mono text-xs transition-colors"
            :class="draft.repos.includes(r) ? 'border-primary/50 bg-brand-soft text-primary' : 'text-muted-foreground hover:bg-accent'"
            @click="toggleRepo(r)"
          >
            {{ r }}
          </button>
        </div>
      </div>
    </template>

    <!-- Labels -->
    <div class="space-y-1">
      <Label :for="`${prefix}-labels`" class="text-xs">{{ t('jobs.card.labels') }} <span class="font-normal text-muted-foreground">({{ t('common.optional') }})</span></Label>
      <LabelInput :id="`${prefix}-labels`" v-model="draft.labels" />
    </div>

    <slot />

    <!-- Stages to run -->
    <fieldset v-if="choices">
      <legend class="mb-1 text-xs font-medium">{{ t('jobs.card.stages') }}</legend>
      <div class="grid gap-1.5 sm:grid-cols-2">
        <label class="flex items-start gap-2 rounded-lg border px-2.5 py-2" :class="analysisLocked ? 'opacity-60' : 'cursor-pointer hover:bg-accent/40'">
          <input v-model="draft.runAnalysis" type="checkbox" class="mt-0.5 size-3.5 shrink-0 accent-primary" :disabled="analysisLocked">
          <span class="min-w-0">
            <span class="block text-[13px] leading-snug font-medium">{{ t('jobs.stages.analysis') }}</span>
            <span class="block text-[11px] leading-snug text-muted-foreground">{{ t(draft.runAnalysis ? 'jobs.card.analysisOn' : 'jobs.card.analysisOff') }}</span>
          </span>
        </label>
        <label class="flex items-start gap-2 rounded-lg border px-2.5 py-2" :class="planningLocked ? 'opacity-60' : 'cursor-pointer hover:bg-accent/40'">
          <input v-model="draft.runPlanning" type="checkbox" class="mt-0.5 size-3.5 shrink-0 accent-primary" :disabled="planningLocked">
          <span class="min-w-0">
            <span class="block text-[13px] leading-snug font-medium">{{ t('jobs.stages.planning') }}</span>
            <span class="block text-[11px] leading-snug text-muted-foreground">{{ t(draft.runPlanning ? 'jobs.card.planningOn' : 'jobs.card.planningOff') }}</span>
          </span>
        </label>
      </div>
    </fieldset>
  </div>
</template>
