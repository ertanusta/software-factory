<script setup lang="ts">
// Add/edit a chain node: fields by type + "passed / failed" targets.
import { computed, ref, watch } from 'vue'
import { Plus, Trash2, TriangleAlert } from 'lucide-vue-next'
import { PR_STATES, type ChainNode, type Effort, type Target, type WaitSource } from '@/api'
import { t } from '@/i18n'
import { MAX_WAIT_RULES, chainErrors, isKnownTarget, kindOf, normalizeAllowed, targetLabel } from '@/lib/chain'
import { EFFORTS, clampEffort, effortsFor } from '@/lib/models'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import ModelOptions from './ModelOptions.vue'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'

const props = defineProps<{ node: ChainNode | null; chain: ChainNode[]; askCommands?: string[] }>()
const open = defineModel<boolean>('open', { default: false })
const emit = defineEmits<{ save: [node: ChainNode] }>()

const draft = ref<ChainNode | null>(null)
/** The error shows only after the user has touched a field or tried to save */
const touched = ref(false)
watch([open, () => props.node], ([o]) => {
  if (o && props.node) {
    draft.value = JSON.parse(JSON.stringify(props.node)) as ChainNode
    touched.value = false
  }
}, { immediate: true })

const isNew = computed(() => !!draft.value && !props.chain.some(n => n.id === draft.value!.id))
/** Chain with the draft put in place (for validation and the target list) */
const preview = computed<ChainNode[]>(() => {
  const d = draft.value
  if (!d) return props.chain
  return isNew.value ? [...props.chain, d] : props.chain.map(n => (n.id === d.id ? d : n))
})
const error = computed(() => (draft.value ? chainErrors(preview.value)[draft.value.id] : undefined))

// Target <select> value: 'next' | 'development' | 'done' | 'stop' | 'node:<id>'
const encode = (tg: Target) => (tg.kind === 'node' ? `node:${tg.id}` : tg.kind)
const decode = (v: string): Target => {
  if (v.startsWith('node:')) return { kind: 'node', id: v.slice(5) }
  const tg = { kind: v } as Target
  // If an unrecognized target is selected again its raw value is kept
  const cur = [draft.value?.onPass, draft.value?.onFail].find(x => x && x.kind === v)
  return isKnownTarget(tg) ? tg : (cur ?? tg)
}
const others = computed(() => props.chain.filter(n => n.id !== draft.value?.id && kindOf(n) !== 'unsupported'))
// A current value not in the list (unrecognized target or deleted node) must not look empty: added with its own label
const targetOptions = (fail: boolean) => withCurrent(fail ? draft.value?.onFail : draft.value?.onPass, [
  { value: 'next', label: t('pipeline.chainTargets.next') },
  ...others.value.map(n => ({ value: `node:${n.id}`, label: n.name.trim() || n.id })),
  ...(fail ? [{ value: 'development', label: t('pipeline.chainTargets.development') }] : []),
  { value: 'done', label: t('pipeline.chainTargets.done') },
  { value: 'stop', label: t('pipeline.chainTargets.stop') },
])
function withCurrent(tg: Target | undefined, opts: { value: string; label: string }[]) {
  if (!tg) return opts
  const v = encode(tg)
  return opts.some(o => o.value === v) ? opts : [...opts, { value: v, label: targetLabel(tg, props.chain) }]
}
const onPass = computed({ get: () => (draft.value ? encode(draft.value.onPass) : 'next'), set: v => { if (draft.value) draft.value.onPass = decode(v) } })
const onFail = computed({ get: () => (draft.value ? encode(draft.value.onFail) : 'development'), set: v => { if (draft.value) draft.value.onFail = decode(v) } })

/** Allowed commands in the draft that the server considers restricted (per the last save) */
const askCmds = computed(() => {
  const d = draft.value
  if (d?.kind.type !== 'prompt') return []
  const cmds = normalizeAllowed(d.kind.allowedCommands)
  return (props.askCommands ?? []).filter(c => cmds.includes(c))
})
const allowedText = computed({
  get: () => (draft.value?.kind.type === 'prompt' ? draft.value.kind.allowedCommands.join('\n') : ''),
  set: v => { if (draft.value?.kind.type === 'prompt') draft.value.kind.allowedCommands = v.split('\n') },
})
const modelValue = computed({
  get: () => (draft.value?.kind.type === 'prompt' ? draft.value.kind.model ?? '' : ''),
  set: v => {
    if (draft.value?.kind.type !== 'prompt') return
    draft.value.kind.model = v || null
    const e = draft.value.kind.effort
    if (v && e) draft.value.kind.effort = clampEffort(v, e as Effort)
  },
})
const effortValue = computed({
  get: () => (draft.value?.kind.type === 'prompt' ? draft.value.kind.effort ?? '' : ''),
  set: v => { if (draft.value?.kind.type === 'prompt') draft.value.kind.effort = v || null },
})

// ---------- Wait ----------
const SOURCES: WaitSource[] = ['prState', 'externalIssueStatus']
const isWait = computed(() => draft.value?.kind.type === 'wait')
const ruleOptions = computed(() => [
  { value: 'next', label: t('pipeline.chainTargets.next') },
  ...others.value.map(n => ({ value: `node:${n.id}`, label: n.name.trim() || n.id })),
  { value: 'development', label: t('pipeline.chainTargets.development') },
  { value: 'done', label: t('pipeline.chainTargets.done') },
  { value: 'stop', label: t('pipeline.chainTargets.stop') },
])
const ruleTarget = (tg: Target) => {
  const v = encode(tg)
  return ruleOptions.value.some(o => o.value === v) ? ruleOptions.value : [...ruleOptions.value, { value: v, label: targetLabel(tg, props.chain) }]
}
function setRuleTarget(i: number, v: string) {
  if (draft.value?.kind.type !== 'wait') return
  draft.value.kind.rules[i]!.target = v.startsWith('node:') ? { kind: 'node', id: v.slice(5) } : ({ kind: v } as Target)
}
function addRule() {
  if (draft.value?.kind.type !== 'wait' || draft.value.kind.rules.length >= MAX_WAIT_RULES) return
  draft.value.kind.rules.push({ value: '', target: { kind: 'next' } })
}
function removeRule(i: number) {
  if (draft.value?.kind.type === 'wait') draft.value.kind.rules.splice(i, 1)
}
/** Empty box = no time limit (null) */
const timeoutHours = computed({
  get: () => (draft.value?.kind.type === 'wait' ? draft.value.kind.timeoutHours ?? '' : ''),
  set: (v: string | number) => {
    if (draft.value?.kind.type !== 'wait') return
    draft.value.kind.timeoutHours = v === '' || v == null ? null : Number(v)
  },
})

const shownError = computed(() => (touched.value ? error.value : undefined))

function save() {
  touched.value = true
  const d = draft.value
  if (!d || error.value) return
  d.name = d.name.trim()
  if (d.kind.type === 'prompt') d.kind.allowedCommands = normalizeAllowed(d.kind.allowedCommands)
  if (d.kind.type === 'wait') {
    d.kind.rules = d.kind.rules.map(r => ({ ...r, value: r.value.trim() }))
    // "passed" is not used on Wait (the server normalizes it to Next)
    d.onPass = { kind: 'next' }
  }
  emit('save', d)
  open.value = false
}
</script>

<template>
  <ResponsiveDialog v-model:open="open" :title="isNew ? t('pipeline.chainAddTitle') : t('pipeline.chainEditTitle')" :description="draft ? t(`pipeline.chainKinds.${kindOf(draft)}`) : undefined">
    <form v-if="draft" class="space-y-3 overflow-y-auto px-5 pb-5" @submit.prevent="save" @focusout="touched = true" @change="touched = true">
      <label class="field">
        <span class="field-label">{{ t('pipeline.chainName') }}</span>
        <Input v-model="draft.name" maxlength="60" class="h-7 text-[13px]" :placeholder="t('pipeline.chainNamePlaceholder')" />
      </label>

      <template v-if="draft.kind.type === 'prompt'">
        <label class="field">
          <span class="field-label">{{ t('pipeline.chainPrompt') }}</span>
          <textarea v-model="draft.kind.prompt" rows="8" class="textarea text-[13px]" />
          <span class="field-hint">{{ t('pipeline.chainPromptHint') }}</span>
        </label>
        <label class="field">
          <span class="field-label">{{ t('pipeline.chainAllowed') }}</span>
          <textarea v-model="allowedText" rows="3" class="textarea font-mono text-xs" placeholder="make deploy" />
          <span class="field-hint">{{ t('pipeline.chainAllowedHint') }}</span>
          <span v-if="askCmds.length" class="mt-1 flex flex-wrap items-center gap-1">
            <span
              v-for="c in askCmds" :key="c" :title="t('pipeline.chainAllowedAsk')"
              class="inline-flex items-center gap-1 rounded border border-amber-500/40 bg-amber-500/10 px-1.5 py-0.5 font-mono text-[11px] text-amber-600 dark:text-amber-400"
            >
              <TriangleAlert class="size-3" />{{ c }}
            </span>
            <span class="text-[11px] text-amber-600 dark:text-amber-400">{{ t('pipeline.chainAllowedAsk') }}</span>
          </span>
        </label>
        <div class="grid gap-2 sm:grid-cols-2">
          <label class="field">
            <span class="field-label">{{ t('pipeline.chainModel') }}</span>
            <select v-model="modelValue" class="select">
              <option value="">{{ t('pipeline.chainModelDefault') }}</option>
              <ModelOptions :current="modelValue" />
            </select>
          </label>
          <label class="field">
            <span class="field-label">{{ t('pipeline.chainEffort') }}</span>
            <select v-model="effortValue" class="select">
              <option value="">{{ t('pipeline.chainModelDefault') }}</option>
              <option v-for="e in EFFORTS" :key="e" :value="e" :disabled="!!modelValue && !effortsFor(modelValue).includes(e)">{{ t(`models.efforts.${e}`) }}</option>
              <option v-if="effortValue && !EFFORTS.includes(effortValue as Effort)" :value="effortValue">{{ effortValue }}</option>
            </select>
          </label>
        </div>
      </template>

      <template v-else-if="draft.kind.type === 'script'">
        <label class="field">
          <span class="field-label">{{ t('pipeline.chainCommand') }}</span>
          <textarea v-model="draft.kind.command" rows="4" class="textarea font-mono text-xs" placeholder="./deploy.sh" />
          <span class="field-hint">{{ t('pipeline.chainCommandHint') }}</span>
        </label>
        <label class="field">
          <span class="field-label">{{ t('pipeline.chainTimeout') }}</span>
          <span class="flex items-center gap-1.5">
            <Input v-model.number="draft.kind.timeoutMinutes" type="number" min="1" max="120" class="h-7 w-24 text-right text-xs" />
            <span class="text-[11px] text-muted-foreground">{{ t('slots.minShort') }}</span>
          </span>
        </label>
      </template>

      <template v-else-if="draft.kind.type === 'merge'">
        <label class="field">
          <span class="field-label">{{ t('pipeline.chainTargetBranch') }}</span>
          <Input v-model="draft.kind.targetBranch" class="h-7 font-mono text-xs" :placeholder="t('pipeline.chainTargetBranchHint')" />
        </label>
        <button type="button" role="switch" class="choice w-full" :aria-checked="draft.kind.push" :aria-pressed="draft.kind.push" @click="draft.kind.type === 'merge' && (draft.kind.push = !draft.kind.push)">
          <span class="min-w-0 flex-1">
            <span class="block text-[13px] font-medium">{{ t('pipeline.chainPush') }}</span>
            <span class="field-hint block">{{ t('pipeline.chainPushHint') }}</span>
          </span>
          <span class="mt-0.5 flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors" :class="draft.kind.push ? 'bg-primary' : 'bg-muted'">
            <span class="size-3 rounded-full bg-background shadow transition-transform" :class="draft.kind.push && 'translate-x-3'" />
          </span>
        </button>
      </template>

      <template v-else-if="draft.kind.type === 'openPr'">
        <label class="field">
          <span class="field-label">{{ t('pipeline.chainTargetBranch') }}</span>
          <Input v-model="draft.kind.targetBranch" class="h-7 font-mono text-xs" :placeholder="t('pipeline.chainTargetBranchHint')" />
        </label>
        <button type="button" role="switch" class="choice w-full" :aria-checked="draft.kind.draft" :aria-pressed="draft.kind.draft" @click="draft.kind.type === 'openPr' && (draft.kind.draft = !draft.kind.draft)">
          <span class="min-w-0 flex-1">
            <span class="block text-[13px] font-medium">{{ t('pipeline.chainDraft') }}</span>
            <span class="field-hint block">{{ t('pipeline.chainDraftHint') }}</span>
          </span>
          <span class="mt-0.5 flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors" :class="draft.kind.draft ? 'bg-primary' : 'bg-muted'">
            <span class="size-3 rounded-full bg-background shadow transition-transform" :class="draft.kind.draft && 'translate-x-3'" />
          </span>
        </button>
        <p class="field-hint">{{ t('pipeline.chainOpenPrHint') }}</p>
      </template>

      <template v-else-if="draft.kind.type === 'wait'">
        <label class="field">
          <span class="field-label">{{ t('pipeline.chainWaitSource') }}</span>
          <select v-model="draft.kind.source" class="select">
            <option v-for="s in SOURCES" :key="s" :value="s">{{ t(`pipeline.chainWaitSources.${s}`) }}</option>
          </select>
        </label>
        <div class="field">
          <span class="field-label">{{ t('pipeline.chainWaitRules') }}</span>
          <div v-for="(r, i) in draft.kind.rules" :key="i" class="flex items-center gap-1.5 max-sm:flex-wrap">
            <select v-if="draft.kind.source === 'prState'" v-model="r.value" class="select min-w-0 flex-1 max-sm:basis-full" :aria-label="t('pipeline.chainWaitValue')">
              <option v-for="s in PR_STATES" :key="s" :value="s">{{ t(`pipeline.prStates.${s}`) }}</option>
              <option v-if="r.value && !(PR_STATES as readonly string[]).includes(r.value)" :value="r.value">{{ r.value }}</option>
            </select>
            <Input v-else v-model="r.value" maxlength="100" class="h-7 min-w-0 flex-1 text-xs max-sm:basis-full" :placeholder="t('pipeline.chainWaitValue')" />
            <span class="text-xs text-muted-foreground">→</span>
            <select :value="encode(r.target)" class="select min-w-0 flex-1" @change="setRuleTarget(i, ($event.target as HTMLSelectElement).value)">
              <option v-for="o in ruleTarget(r.target)" :key="o.value" :value="o.value">{{ o.label }}</option>
            </select>
            <Button type="button" variant="ghost" size="icon" class="size-6 shrink-0 text-muted-foreground" :aria-label="t('common.delete')" @click="removeRule(i)"><Trash2 class="size-3.5" /></Button>
          </div>
          <Button v-if="draft.kind.rules.length < MAX_WAIT_RULES" type="button" variant="ghost" size="sm" class="h-6 self-start px-1.5 text-xs" @click="addRule"><Plus class="size-3.5" /> {{ t('pipeline.chainWaitAddRule') }}</Button>
        </div>
        <label class="field">
          <span class="field-label">{{ t('pipeline.chainWaitTimeout') }}</span>
          <span class="flex items-center gap-1.5">
            <Input v-model="timeoutHours" type="number" min="1" max="720" class="h-7 w-24 text-right text-xs" />
            <span class="text-[11px] text-muted-foreground">{{ t('pipeline.chainWaitTimeoutHint') }}</span>
          </span>
        </label>
      </template>

      <div class="grid gap-2 sm:grid-cols-2">
        <label v-if="!isWait" class="field">
          <span class="field-label">{{ t('pipeline.chainOnPassLabel') }}</span>
          <select v-model="onPass" class="select">
            <option v-for="o in targetOptions(false)" :key="o.value" :value="o.value">{{ o.label }}</option>
          </select>
        </label>
        <label class="field">
          <span class="field-label">{{ isWait ? t('pipeline.chainWaitFail') : t('pipeline.chainOnFailLabel') }}</span>
          <select v-model="onFail" class="select">
            <option v-for="o in targetOptions(true)" :key="o.value" :value="o.value">{{ o.label }}</option>
          </select>
        </label>
      </div>

      <!-- Always takes its line: if it appeared during a press, the buttons would move away from the pointer -->
      <p class="min-h-4 text-[11px] leading-4 text-destructive" role="alert">{{ shownError }}</p>
      <div class="flex justify-end gap-2 pt-1">
        <Button type="button" variant="ghost" size="sm" class="h-7" @click="open = false">{{ t('common.cancel') }}</Button>
        <Button type="submit" size="sm" class="h-7" :disabled="!!shownError">{{ t('common.save') }}</Button>
      </div>
    </form>
  </ResponsiveDialog>
</template>

<style scoped>
@reference "@/style.css";

.field { @apply flex flex-col gap-1; }
.field-label { @apply text-[11px] font-medium text-muted-foreground; }
.field-hint { @apply text-[11px] leading-snug text-muted-foreground; }
.textarea { @apply w-full resize-y rounded-md border bg-transparent px-2.5 py-1.5 shadow-xs outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50; }
.select { @apply h-7 w-full rounded-md border bg-transparent px-2 text-xs shadow-xs outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50; }
.choice { @apply flex items-start gap-2 rounded-lg border px-2.5 py-2 text-left transition-all hover:bg-accent/40 aria-pressed:border-primary/50 aria-pressed:bg-brand-soft aria-pressed:ring-2 aria-pressed:ring-primary/15; }
</style>
