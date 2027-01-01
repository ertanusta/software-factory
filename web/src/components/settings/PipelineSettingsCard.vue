<script setup lang="ts">
// Process card (transitions, stages) and Agent sessions card (setting rows); side by side on wide screens.
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { CircleCheck, LoaderCircle, RotateCcw } from 'lucide-vue-next'
import { api, type BrowserStatus, type GuardrailSettings, type PipelineSettings, type Project, type Transition } from '@/api'
import { t } from '@/i18n'
import { upsertProject } from '@/stores/app'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { chainErrors } from '@/lib/chain'
import AutonomousSetting from './AutonomousSetting.vue'
import ChainCard from './ChainCard.vue'

const props = defineProps<{ project: Project }>()

// If an old project response has no `memory`, the server default (on, always)
const defaultGuardrails = (): GuardrailSettings => ({ screenInput: true, containTainted: true, maxFeedbackRounds: 5, maxNotesPerAuthor: 3, extraProtected: [] })
const clone = (p: PipelineSettings): PipelineSettings =>
  JSON.parse(JSON.stringify({ ...p, runAnalysis: p.runAnalysis !== false, runPlanning: p.runPlanning !== false, chain: p.chain ?? [], memory: p.memory ?? { enabled: true, window: 'always', wiki: true }, docRefresh: p.docRefresh ?? { enabled: false, jobs: 5 }, guardrails: { ...defaultGuardrails(), ...p.guardrails } }))
const memory = computed(() => form.value.memory ?? { enabled: true, window: 'always' as const, wiki: true })
function setMemory(patch: Partial<NonNullable<PipelineSettings['memory']>>) {
  form.value.memory = { ...memory.value, ...patch }
}
const form = ref<PipelineSettings>(clone(props.project.pipeline))
const docRefresh = computed(() => form.value.docRefresh!)
const guardrails = computed(() => form.value.guardrails!)
// Textarea text is kept separately (so empty lines don't vanish while typing); empty lines are dropped on save
const parseLines = (s: string) => s.split('\n').map(l => l.trim()).filter(Boolean)
const extraText = ref(form.value.guardrails!.extraProtected.join('\n'))
watch(extraText, v => { form.value.guardrails!.extraProtected = parseLines(v) })
watch(() => form.value.guardrails?.extraProtected, v => {
  if (JSON.stringify(v ?? []) !== JSON.stringify(parseLines(extraText.value))) extraText.value = (v ?? []).join('\n')
})
const guardrailToggles = [
  { key: 'screenInput', id: 'screenInput' },
  { key: 'containTainted', id: 'containTainted' },
] as const
const guardrailNumbers = [
  { key: 'maxFeedbackRounds', id: 'maxFeedbackRounds' },
  { key: 'maxNotesPerAuthor', id: 'maxNotesPerAuthor' },
] as const
const own = (p: PipelineSettings) => JSON.stringify({ ...clone(p), autonomous: undefined })
watch(() => props.project.pipeline, (v, old) => {
  // Autonomous mode is switched on its own: what is being edited here stays
  if (own(v) === own(old)) form.value.autonomous = v.autonomous
  else form.value = clone(v)
})
const dirty = computed(() => JSON.stringify(form.value) !== JSON.stringify(clone(props.project.pipeline)))

type TransitionKey = 'analysisToPlanning' | 'planningToDevelopment' | 'developmentToTest' | 'testToDone' | 'testFailureToDevelopment'
// With Test off, entry to Done (testToDone) shows as "Development → Done"; Test rows are hidden.
// With a non-empty chain, entry becomes "Test → Chain" / "Development → Chain", failure policy "Failure → Development".
const hasChain = computed(() => form.value.chain.length > 0)
const transitions = computed<{ key: TransitionKey; id: string }[]>(() => {
  const list: { key: TransitionKey; id: string }[] = [
    { key: 'analysisToPlanning', id: 'analysisToPlanning' },
    { key: 'planningToDevelopment', id: 'planningToDevelopment' },
  ]
  if (form.value.testStageEnabled) {
    list.push({ key: 'developmentToTest', id: 'developmentToTest' })
    list.push({ key: 'testToDone', id: hasChain.value ? 'testToChain' : 'testToDone' })
  } else {
    list.push({ key: 'testToDone', id: hasChain.value ? 'developmentToChain' : 'developmentToDone' })
  }
  if (form.value.testStageEnabled || hasChain.value) {
    list.push({ key: 'testFailureToDevelopment', id: hasChain.value ? 'failureToDevelopment' : 'testFailureToDevelopment' })
  }
  return list
})
const chainOk = computed(() => Object.keys(chainErrors(form.value.chain)).length === 0)
const modes: Transition[] = ['auto', 'manual']
const stageDefaults = [
  { key: 'runAnalysis', label: 'jobs.stages.analysis', on: 'jobs.card.analysisOn', off: 'jobs.card.analysisOff' },
  { key: 'runPlanning', label: 'jobs.stages.planning', on: 'jobs.card.planningOn', off: 'jobs.card.planningOff' },
] as const
const phaseToggles = [
  { key: 'reviewEnabled', label: 'pipeline.reviewPhase', hint: 'pipeline.reviewPhaseHint' },
  { key: 'testEnabled', label: 'pipeline.testPhase', hint: 'pipeline.testPhaseHint' },
] as const

/** Guardrail number fields are integers 1–20 */
const guardNumberOk = (v: unknown) => Number.isInteger(v) && (v as number) >= 1 && (v as number) <= 20
const docRefreshOk = computed(() => Number.isInteger(docRefresh.value.jobs) && docRefresh.value.jobs >= 1 && docRefresh.value.jobs <= 50)
const waitOk = computed(() => Number.isInteger(form.value.questionWaitMinutes) && form.value.questionWaitMinutes >= 0 && form.value.questionWaitMinutes <= 240)
const handoffOk = computed(() => Number.isInteger(form.value.handoffContextTokens) && (form.value.handoffContextTokens === 0 || (form.value.handoffContextTokens >= 20000 && form.value.handoffContextTokens <= 1000000)))
const roundsOk = computed(() => Number.isInteger(form.value.testFixRounds) && form.value.testFixRounds >= 1 && form.value.testFixRounds <= 10)
const guardrailsOk = computed(() => guardrailNumbers.every(n => { const v = guardrails.value[n.key]; return Number.isInteger(v) && v >= 1 && v <= 20 }))
const prefixOk = computed(() => /^[A-Za-z0-9]{1,8}$/.test(form.value.keyPrefix.trim()))

// ---------- browser (headless Chromium for UI testing) ----------
const browser = ref<BrowserStatus | null>(null)
const browserBusy = ref(false)
let poll: ReturnType<typeof setTimeout> | undefined
async function loadBrowser() {
  clearTimeout(poll)
  try {
    browser.value = await api.browserStatus()
  } catch { /* the status line isn't shown */ }
  // Poll every 3 s while installing
  if (browser.value?.installing) poll = setTimeout(loadBrowser, 3000)
}
async function installBrowser() {
  browserBusy.value = true
  try {
    browser.value = await api.installBrowser()
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    browserBusy.value = false
    loadBrowser()
  }
}
onMounted(loadBrowser)
onBeforeUnmount(() => clearTimeout(poll))

const saving = ref(false)
async function save() {
  saving.value = true
  try {
    upsertProject(await api.updateProject(props.project.id, { pipeline: { ...form.value, keyPrefix: form.value.keyPrefix.trim().toUpperCase() } }))
    toast.success(t('pipeline.saved'))
  } catch (e) {
    // The server's validation message (422) is shown as is
    toast.error((e as Error).message)
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <div class="grid grid-cols-1 items-start gap-3 xl:grid-cols-2">
    <Card class="gap-0 rounded-xl py-0 shadow-xs">
      <div class="border-b px-4 py-3">
        <h2 class="text-sm font-semibold">{{ t('pipeline.title') }}</h2>
        <p class="text-xs text-muted-foreground">{{ t('pipeline.subtitle') }}</p>
      </div>
      <div class="space-y-3 px-4 py-3">
        <!-- Transitions -->
        <div>
          <p class="field-label">{{ t('pipeline.newJobs') }}</p>
          <div class="mt-1 grid gap-1.5 sm:grid-cols-2">
            <button v-for="p in stageDefaults" :key="p.key" type="button" role="switch" class="choice" :aria-checked="form[p.key]" :aria-pressed="form[p.key]" @click="form[p.key] = !form[p.key]">
              <span class="min-w-0 flex-1">
                <span class="block text-[13px] font-medium">{{ t(p.label) }}</span>
                <span class="field-hint block">{{ t(form[p.key] ? p.on : p.off) }}</span>
              </span>
              <span class="mt-0.5 flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors" :class="form[p.key] ? 'bg-primary' : 'bg-muted'">
                <span class="size-3 rounded-full bg-background shadow transition-transform" :class="form[p.key] && 'translate-x-3'" />
              </span>
            </button>
          </div>
          <p class="field-hint mt-1">{{ t('pipeline.newJobsHint') }}</p>
        </div>

        <div>
          <p class="field-label">{{ t('pipeline.transitions') }}</p>
          <ul class="mt-1 divide-y rounded-lg border">
            <li v-for="tr in transitions" :key="tr.key" class="flex flex-wrap items-center gap-2 px-3 py-1.5">
              <span class="min-w-0 flex-1 text-[13px]">{{ t(`pipeline.${tr.id}`) }}</span>
              <div class="flex rounded-md border p-0.5" role="radiogroup" :aria-label="t(`pipeline.${tr.id}`)">
                <button
                  v-for="m in modes" :key="m" type="button" role="radio" :aria-checked="form[tr.key] === m"
                  class="h-6 rounded px-2 text-xs transition-colors"
                  :class="form[tr.key] === m ? 'bg-primary text-primary-foreground' : 'text-muted-foreground hover:text-foreground'"
                  @click="form[tr.key] = m"
                >{{ t(`pipeline.modes.${m}`) }}</button>
              </div>
            </li>
          </ul>
          <p class="field-hint mt-1">{{ t('pipeline.transitionsHint') }}</p>
        </div>

        <AutonomousSetting :project="project" />

        <!-- Development stages -->
        <div>
          <p class="field-label">{{ t('pipeline.phases') }}</p>
          <div class="mt-1 grid gap-1.5 sm:grid-cols-2">
            <button v-for="p in phaseToggles" :key="p.key" type="button" role="switch" class="choice" :aria-checked="form[p.key]" :aria-pressed="form[p.key]" @click="form[p.key] = !form[p.key]">
              <span class="min-w-0 flex-1">
                <span class="block text-[13px] font-medium">{{ t(p.label) }}</span>
                <span class="field-hint block">{{ t(p.hint) }}</span>
              </span>
              <span class="mt-0.5 flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors" :class="form[p.key] ? 'bg-primary' : 'bg-muted'">
                <span class="size-3 rounded-full bg-background shadow transition-transform" :class="form[p.key] && 'translate-x-3'" />
              </span>
            </button>
          </div>
          <p class="field-hint mt-1">{{ t('pipeline.phasesHint') }}</p>
        </div>

        <!-- API and UI test stage -->
        <div>
          <p class="field-label">{{ t('pipeline.testStage') }}</p>
          <div class="mt-1 rounded-lg border">
            <button type="button" role="switch" class="choice w-full rounded-b-none border-0" :class="!form.testStageEnabled && 'rounded-b-lg'" :aria-checked="form.testStageEnabled" :aria-pressed="form.testStageEnabled" @click="form.testStageEnabled = !form.testStageEnabled">
              <span class="min-w-0 flex-1">
                <span class="block text-[13px] font-medium">{{ t('pipeline.testStage') }}</span>
                <span class="field-hint block">{{ t('pipeline.testStageHint') }}</span>
              </span>
              <span class="mt-0.5 flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors" :class="form.testStageEnabled ? 'bg-primary' : 'bg-muted'">
                <span class="size-3 rounded-full bg-background shadow transition-transform" :class="form.testStageEnabled && 'translate-x-3'" />
              </span>
            </button>
            <ul v-if="form.testStageEnabled" class="divide-y border-t">
              <li class="flex items-center gap-3 px-3 py-1.5">
                <label for="pl-rounds" class="row-text">
                  <span class="text-[13px]">{{ t('pipeline.testFixRounds') }}</span>
                  <span class="field-hint">{{ t('pipeline.testFixRoundsHint') }}</span>
                </label>
                <Input id="pl-rounds" v-model.number="form.testFixRounds" type="number" min="1" max="10" class="h-7 w-24 text-right text-xs" :aria-invalid="!roundsOk" />
              </li>
              <li v-if="browser" class="flex items-center gap-3 px-3 py-1.5">
                <span class="row-text">
                  <span class="text-[13px]">{{ t('pipeline.browser') }}</span>
                  <span v-if="browser.error && !browser.installing" class="field-hint line-clamp-2 break-all text-destructive" :title="browser.error">{{ t('pipeline.browserFailed') }}: {{ browser.error }}</span>
                  <span v-else-if="!browser.npx && !browser.installed" class="field-hint">{{ t('pipeline.browserNeedsNode') }}</span>
                  <span v-else class="field-hint">{{ t('pipeline.browserHint') }}</span>
                </span>
                <span v-if="browser.installed" class="flex shrink-0 items-center gap-1 rounded bg-success/15 px-1.5 py-0.5 text-[11px] font-medium text-success"><CircleCheck class="size-3" /> {{ t('pipeline.browserInstalled') }}</span>
                <span v-else-if="browser.installing" class="flex shrink-0 items-center gap-1 text-[11px] text-muted-foreground"><LoaderCircle class="size-3 animate-spin" /> {{ t('pipeline.browserInstalling') }}</span>
                <Button v-else-if="browser.npx" variant="outline" size="sm" class="h-7 shrink-0 px-2 text-xs" :disabled="browserBusy" @click="installBrowser">
                  <LoaderCircle v-if="browserBusy" class="size-3.5 animate-spin" /> {{ browser.error ? t('pipeline.browserRetry') : t('pipeline.browserInstall') }}
                </Button>
              </li>
            </ul>
          </div>
        </div>
      </div>
    </Card>

    <Card class="gap-0 rounded-xl py-0 shadow-xs">
      <div class="border-b px-4 py-3">
        <h2 class="text-sm font-semibold">{{ t('pipeline.agentTitle') }}</h2>
        <p class="text-xs text-muted-foreground">{{ t('pipeline.agentSubtitle') }}</p>
      </div>
      <!-- One row per setting: name + description on the left, control on the right -->
      <ul class="divide-y px-4">
        <li class="row">
          <label for="pl-wait" class="row-text">
            <span class="row-title">{{ t('pipeline.questionWait') }}</span>
            <span class="field-hint">{{ t('pipeline.questionWaitHint') }}</span>
          </label>
          <span class="row-control">
            <Input id="pl-wait" v-model.number="form.questionWaitMinutes" type="number" min="0" max="240" class="h-7 w-24 text-right text-xs" :aria-invalid="!waitOk" />
            <span class="unit">{{ t('slots.minShort') }}</span>
          </span>
        </li>
        <li class="row">
          <label for="pl-handoff" class="row-text">
            <span class="row-title">{{ t('pipeline.handoffThreshold') }}</span>
            <span class="field-hint">{{ t('pipeline.handoffThresholdHint') }}</span>
          </label>
          <span class="row-control">
            <Input id="pl-handoff" v-model.number="form.handoffContextTokens" type="number" min="0" max="1000000" step="10000" class="h-7 w-24 text-right text-xs" :aria-invalid="!handoffOk" />
            <span class="unit">{{ t('pipeline.tokenUnit') }}</span>
          </span>
        </li>
        <li class="row">
          <span class="row-text">
            <span class="row-title">{{ t('pipeline.resumeAfterRestart') }}</span>
            <span class="field-hint">{{ t('pipeline.resumeAfterRestartHint') }}</span>
          </span>
          <span class="row-control">
            <button
              type="button"
              role="switch"
              :aria-checked="!!form.resumeAfterRestart"
              :aria-label="t('pipeline.resumeAfterRestart')"
              class="touch-area relative flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors"
              :class="form.resumeAfterRestart ? 'bg-primary' : 'bg-muted'"
              @click="form.resumeAfterRestart = !form.resumeAfterRestart"
            >
              <span class="size-3 rounded-full bg-background shadow transition-transform" :class="form.resumeAfterRestart && 'translate-x-3'" />
            </button>
          </span>
        </li>
        <li class="row">
          <span class="row-text">
            <span class="row-title">{{ t('pipeline.forwardUnverified') }}</span>
            <span class="field-hint">{{ t('pipeline.forwardUnverifiedHint') }}</span>
          </span>
          <span class="row-control">
            <button
              type="button"
              role="switch"
              :aria-checked="form.forwardUnverifiedFeedback"
              :aria-label="t('pipeline.forwardUnverified')"
              class="touch-area relative flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors"
              :class="form.forwardUnverifiedFeedback ? 'bg-primary' : 'bg-muted'"
              @click="form.forwardUnverifiedFeedback = !form.forwardUnverifiedFeedback"
            >
              <span class="size-3 rounded-full bg-background shadow transition-transform" :class="form.forwardUnverifiedFeedback && 'translate-x-3'" />
            </button>
          </span>
        </li>
        <li class="pt-2.5">
          <p class="field-label">{{ t('pipeline.guardrails.title') }}</p>
        </li>
        <li v-for="g in guardrailToggles" :key="g.key" class="row">
          <span class="row-text">
            <span class="row-title">{{ t(`pipeline.guardrails.${g.id}`) }}</span>
            <span class="field-hint">{{ t(`pipeline.guardrails.${g.id}Hint`) }}</span>
          </span>
          <span class="row-control">
            <button
              type="button"
              role="switch"
              :aria-checked="guardrails[g.key]"
              :aria-label="t(`pipeline.guardrails.${g.id}`)"
              class="touch-area relative flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors"
              :class="guardrails[g.key] ? 'bg-primary' : 'bg-muted'"
              @click="guardrails[g.key] = !guardrails[g.key]"
            >
              <span class="size-3 rounded-full bg-background shadow transition-transform" :class="guardrails[g.key] && 'translate-x-3'" />
            </button>
          </span>
        </li>
        <li v-for="n in guardrailNumbers" :key="n.key" class="row">
          <label :for="`pl-gr-${n.key}`" class="row-text">
            <span class="row-title">{{ t(`pipeline.guardrails.${n.id}`) }}</span>
            <span class="field-hint">{{ t(`pipeline.guardrails.${n.id}Hint`) }}</span>
          </label>
          <span class="row-control flex-col items-end gap-0.5">
            <Input :id="`pl-gr-${n.key}`" v-model.number="guardrails[n.key]" type="number" min="1" max="20" class="h-7 w-16 text-right text-xs" :aria-invalid="!guardNumberOk(guardrails[n.key])" :aria-describedby="`pl-gr-${n.key}-err`" />
            <span v-if="!guardNumberOk(guardrails[n.key])" :id="`pl-gr-${n.key}-err`" class="text-[11px] text-destructive" role="alert">{{ t('pipeline.guardrails.rangeError') }}</span>
          </span>
        </li>
        <li class="py-2.5">
          <label for="pl-gr-extra" class="row-title block">{{ t('pipeline.guardrails.extraProtected') }}</label>
          <textarea
            id="pl-gr-extra" v-model="extraText" rows="2" spellcheck="false" placeholder="deploy/**"
            class="mt-1 w-full rounded-md border bg-transparent px-2 py-1 font-mono text-[11px]"
          />
          <span class="field-hint block">{{ t('pipeline.guardrails.extraProtectedHint') }}</span>
        </li>
        <li class="row">
          <span class="row-text">
            <span class="row-title">{{ t('pipeline.memory') }}</span>
            <span class="field-hint">{{ t('pipeline.memoryHint') }}</span>
          </span>
          <span class="row-control">
            <button
              type="button"
              role="switch"
              :aria-checked="memory.enabled"
              :aria-label="t('pipeline.memory')"
              class="touch-area relative flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors"
              :class="memory.enabled ? 'bg-primary' : 'bg-muted'"
              @click="setMemory({ enabled: !memory.enabled })"
            >
              <span class="size-3 rounded-full bg-background shadow transition-transform" :class="memory.enabled && 'translate-x-3'" />
            </button>
          </span>
        </li>
        <li class="row" :class="!memory.enabled && 'opacity-60'">
          <label for="pl-memory-window" class="row-text">
            <span class="row-title">{{ t('pipeline.memoryWindow') }}</span>
            <span class="field-hint">{{ t('pipeline.memoryWindowHint') }}</span>
          </label>
          <span class="row-control">
            <select
              id="pl-memory-window" :value="memory.window" :disabled="!memory.enabled"
              class="h-7 rounded-md border bg-transparent px-1.5 text-xs disabled:cursor-not-allowed"
              @change="setMemory({ window: ($event.target as HTMLSelectElement).value as 'always' | 'offHours' })"
            >
              <option value="always">{{ t('pipeline.memoryWindows.always') }}</option>
              <option value="offHours">{{ t('pipeline.memoryWindows.offHours') }}</option>
            </select>
          </span>
        </li>
        <li class="row" :class="!memory.enabled && 'opacity-60'">
          <span class="row-text">
            <span class="row-title">{{ t('pipeline.wiki') }}</span>
            <span class="field-hint">{{ t('pipeline.wikiHint') }}</span>
          </span>
          <span class="row-control">
            <button
              type="button"
              role="switch"
              :aria-checked="!!memory.wiki && memory.enabled"
              :aria-label="t('pipeline.wiki')"
              :disabled="!memory.enabled"
              class="touch-area relative flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors disabled:cursor-not-allowed"
              :class="memory.wiki && memory.enabled ? 'bg-primary' : 'bg-muted'"
              @click="setMemory({ wiki: !memory.wiki })"
            >
              <span class="size-3 rounded-full bg-background shadow transition-transform" :class="memory.wiki && memory.enabled && 'translate-x-3'" />
            </button>
          </span>
        </li>
        <li class="row">
          <span class="row-text">
            <span class="row-title">{{ t('pipeline.docRefresh') }}</span>
            <span class="field-hint">{{ t('pipeline.docRefreshHint') }}</span>
            <span v-if="!docRefreshOk" id="pl-doc-refresh-err" class="block text-[11px] text-destructive" role="alert">{{ t('pipeline.docRefreshRange') }}</span>
          </span>
          <span class="row-control">
            <Input
              v-if="docRefresh.enabled || !docRefreshOk" id="pl-doc-refresh" v-model.number="docRefresh.jobs" type="number" min="1" max="50" class="h-7 w-16 text-right text-xs"
              :aria-label="`${t('pipeline.docRefresh')}: ${t('pipeline.docRefreshJobs')}`" :aria-invalid="!docRefreshOk" aria-describedby="pl-doc-refresh-err"
            />
            <span v-if="docRefresh.enabled || !docRefreshOk" class="unit">{{ t('pipeline.docRefreshJobs') }}</span>
            <button
              type="button"
              role="switch"
              :aria-checked="docRefresh.enabled"
              :aria-label="t('pipeline.docRefresh')"
              class="touch-area relative flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors"
              :class="docRefresh.enabled ? 'bg-primary' : 'bg-muted'"
              @click="docRefresh.enabled = !docRefresh.enabled"
            >
              <span class="size-3 rounded-full bg-background shadow transition-transform" :class="docRefresh.enabled && 'translate-x-3'" />
            </button>
          </span>
        </li>
        <li class="row">
          <label for="pl-prefix" class="row-text">
            <span class="row-title">{{ t('pipeline.keyPrefix') }}</span>
            <span class="field-hint">{{ t('pipeline.keyPrefixHint', { key: `${form.keyPrefix.trim().toUpperCase() || 'SF'}-1` }) }}</span>
          </label>
          <span class="row-control">
            <Input id="pl-prefix" v-model="form.keyPrefix" maxlength="8" class="h-7 w-24 font-mono text-xs uppercase" placeholder="SF" :aria-invalid="!prefixOk" />
            <span class="unit" />
          </span>
        </li>
      </ul>
    </Card>

    <ChainCard v-model:chain="form.chain" :ask-commands="props.project.pipeline.askNodeCommands ?? []">
      <div v-if="hasChain && !form.testStageEnabled" class="flex items-center gap-3 border-t px-3 py-1.5">
        <label for="pl-rounds-chain" class="row-text">
          <span class="text-[13px]">{{ t('pipeline.testFixRounds') }}</span>
          <span class="field-hint">{{ t('pipeline.fixRoundsShared') }}</span>
        </label>
        <Input id="pl-rounds-chain" v-model.number="form.testFixRounds" type="number" min="1" max="10" class="h-7 w-24 text-right text-xs" :aria-invalid="!roundsOk" />
      </div>
    </ChainCard>

    <div class="flex items-center gap-2 rounded-xl border bg-card px-3 py-2 shadow-xs xl:col-span-2">
      <p class="flex-1 text-xs text-muted-foreground">{{ dirty ? t('slots.unsaved') : t('slots.allSaved') }}</p>
      <Button v-if="dirty" variant="ghost" size="sm" class="h-7" @click="form = clone(project.pipeline)"><RotateCcw /> {{ t('common.reset') }}</Button>
      <Button size="sm" class="h-7" :disabled="!dirty || saving || !waitOk || !prefixOk || !handoffOk || !roundsOk || !guardrailsOk || !docRefreshOk || !chainOk" @click="save">
        <LoaderCircle v-if="saving" class="animate-spin" /> {{ t('common.save') }}
      </Button>
    </div>
  </div>
</template>

<style scoped>
@reference "@/style.css";

.field { @apply flex flex-col items-start gap-1; }
.field-label { @apply text-[11px] font-medium text-muted-foreground; }
.field-hint { @apply text-[11px] leading-snug text-muted-foreground; }
.row { @apply flex items-center gap-4 py-2.5; }
/* On a phone a select goes under its label, as wide as the row */
.row:has(select) { @apply max-sm:flex-col max-sm:items-stretch max-sm:gap-1.5; }
.row:has(select) :deep(select) { @apply max-sm:w-full; }
.row-text { @apply flex min-w-0 flex-1 flex-col gap-0.5; }
.row-title { @apply text-[13px] font-medium; }
.row-control { @apply flex shrink-0 items-center gap-1.5; }
.row-control :deep(input[type=number]) { appearance: textfield; }
.row-control :deep(input[type=number])::-webkit-inner-spin-button { @apply appearance-none; }
.unit { @apply w-9 text-[11px] text-muted-foreground; }
.choice { @apply flex items-start gap-2 rounded-lg border px-2.5 py-2 text-left transition-all hover:bg-accent/40 aria-pressed:border-primary/50 aria-pressed:bg-brand-soft aria-pressed:ring-2 aria-pressed:ring-primary/15; }
</style>
