<script setup lang="ts">
// Analysis round: request text → agent scans the code → clarifying questions → approval of the
// clarified request (spec) → planning.
import { computed, reactive, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Bug, Check, ChevronDown, ChevronRight, Lightbulb, LoaderCircle, Pencil, Send, Sparkles, ThumbsUp, Wrench } from 'lucide-vue-next'
import { api, type Job, type Question } from '@/api'
import { t } from '@/i18n'
import { jobsState, upsertJob } from '@/stores/jobs'
import { saveFirst } from '@/stores/drafts'
import { analysisQuestions } from '@/lib/questions'
import { usageHolds } from '@/lib/usage'
import { appState } from '@/stores/app'
import { useNow } from '@/composables/useNow'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import MarkdownDoc from '@/components/analysis/MarkdownDoc.vue'

const props = defineProps<{ job: Job }>()
defineEmits<{ openChat: [] }>()

const req = computed(() => props.job.requirement)
const asking = computed(() => props.job.state === 'question' && props.job.stage === 'analysis')
// Only questions asked in analysis; planning/development questions are in the chat
const questions = computed(() => analysisQuestions(props.job))
const now = useNow(30000)
// A job that has already started is not held back by the set percentage
const usageHeld = computed(() => usageHolds(appState.usage, props.job.sessions?.length ? 0 : appState.settings?.usageHoldPercent ?? 0, now.value))
const hasSpec = computed(() => !!props.job.spec)

const kindIcon = { feature: Lightbulb, bug: Bug, improvement: Wrench } as const
const reqOpen = ref(!analysisQuestions(props.job).length)

// ---------- answer drafts (local until sent to the server) ----------
const draft = reactive<Record<string, string[]>>({})
const other = reactive<Record<string, string>>({})
const editing = ref<string | null>(null)
// For newly arrived questions the server's answer is copied into the draft; what the user typed is kept
watch(questions, (qs) => {
  for (const q of qs) if (!(q.id in draft)) draft[q.id] = [...(q.answer ?? [])]
}, { immediate: true, deep: true })

const answerOf = (q: Question) => draft[q.id] ?? q.answer ?? []
const isAnswered = (q: Question) => answerOf(q).length > 0
const pending = computed(() => questions.value.filter(q => !isAnswered(q)))
const answered = computed(() => questions.value.length - pending.value.length)
// Unanswered first, original order kept
const ordered = computed(() => questions.value
  .map((q, i) => ({ q, n: i + 1 }))
  .sort((a, b) => Number(isAnswered(a.q)) - Number(isAnswered(b.q)) || a.n - b.n))
const isOpen = (q: Question) => asking.value && (editing.value === q.id || !isAnswered(q))
/** Is there "other" text not yet in the draft (so the click isn't swallowed when blur enables the button) */
const hasOtherText = computed(() => Object.values(other).some(v => v?.trim()))
/** Answers that differ from the server's (new or changed) */
const changed = computed(() => questions.value.filter((q) => {
  const a = answerOf(q)
  return a.length > 0 && JSON.stringify(a) !== JSON.stringify(q.answer ?? [])
}))

function pick(q: Question, label: string) {
  const cur = answerOf(q)
  draft[q.id] = q.multi ? (cur.includes(label) ? cur.filter(a => a !== label) : [...cur, label]) : [label]
}
function setOther(q: Question) {
  const v = other[q.id]?.trim()
  if (!v) return
  const keep = q.multi ? answerOf(q).filter(a => q.options.some(o => o.label === a)) : []
  draft[q.id] = [...keep, v]
  other[q.id] = ''
}
function acceptRecommended() {
  for (const q of pending.value) {
    const rec = q.options.filter(o => o.recommended).map(o => o.label)
    if (rec.length) draft[q.id] = q.multi ? rec : rec.slice(0, 1)
  }
}

// ---------- submit ----------
const busy = ref(false)
async function submit() {
  // Text in a focused "other" box goes into the draft without waiting for blur
  for (const q of questions.value) setOther(q)
  const pid = jobsState.projectId
  if (!pid || !changed.value.length || busy.value) return
  busy.value = true
  const sent = changed.value.map(q => ({ id: q.id, answer: answerOf(q) }))
  try {
    upsertJob(await api.answerJob(pid, props.job.id, sent))
    editing.value = null
    toast.success(t('jobs.toast.answered'))
  } catch (e) {
    // Selected answers stay in the draft; the user can try again
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}
async function approve() {
  const pid = jobsState.projectId
  if (!pid || busy.value) return
  busy.value = true
  try {
    upsertJob(await saveFirst(props.job, () => api.approveJob(pid, props.job.id)))
    toast.success(t('jobs.toast.approved'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}

// ---------- stage indicator ----------
const scanning = computed(() => !questions.value.length && !hasSpec.value)
const steps = computed(() => {
  const s = scanning.value ? 0 : hasSpec.value && !asking.value ? 2 : 1
  return (['read', 'questions', 'confirm'] as const).map((id, i) => ({ id, state: i < s ? 'done' : i === s ? 'active' : 'todo' }))
})
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <div class="min-h-0 flex-1 space-y-3 overflow-y-auto px-3 py-3 sm:px-4">
      <!-- Stage indicator -->
      <ol class="flex items-center gap-1.5 text-[11px]">
        <li v-for="(s, i) in steps" :key="s.id" class="flex min-w-0 items-center gap-1.5">
          <span
            class="grid size-4 shrink-0 place-items-center rounded-full text-[9px] font-semibold"
            :class="s.state === 'done' ? 'bg-success text-white' : s.state === 'active' ? 'bg-primary text-primary-foreground ring-4 ring-primary/15' : 'border text-muted-foreground'"
          >
            <Check v-if="s.state === 'done'" class="size-2.5" /><template v-else>{{ i + 1 }}</template>
          </span>
          <span class="truncate" :class="s.state === 'active' ? 'font-medium' : 'text-muted-foreground'">{{ t(`jobs.analysis.steps.${s.id}`) }}</span>
          <span v-if="i < steps.length - 1" class="h-px w-4 shrink-0 bg-border sm:w-8" />
        </li>
      </ol>

      <!-- Request -->
      <section class="rounded-lg border bg-background">
        <button type="button" class="flex w-full items-center gap-2 px-3 py-2 text-left" @click="reqOpen = !reqOpen">
          <component :is="reqOpen ? ChevronDown : ChevronRight" class="size-3.5 shrink-0 text-muted-foreground" />
          <component :is="kindIcon[job.kind]" class="size-3.5 shrink-0 text-primary" />
          <span class="text-xs font-medium">{{ t('jobs.analysis.requirement') }}</span>
          <span class="rounded bg-muted px-1 text-[10px] text-muted-foreground">{{ t(`jobs.kinds.${job.kind}`) }}</span>
          <span v-if="job.priority === 'high'" class="rounded bg-destructive/10 px-1 text-[10px] text-destructive">{{ t('jobs.priorities.high') }}</span>
          <span v-if="!reqOpen" class="min-w-0 flex-1 truncate text-xs text-muted-foreground">{{ req.text }}</span>
          <span v-else class="flex-1" />
          <Pencil class="size-3 shrink-0 text-muted-foreground" :aria-label="t('jobs.analysis.edit')" />
        </button>
        <div v-if="reqOpen" class="space-y-2 border-t px-3 py-2.5 text-[13px]">
          <p class="whitespace-pre-wrap text-pretty">{{ req.text }}</p>
          <ol v-if="req.criteria.length" class="space-y-0.5 text-xs">
            <li v-for="(c, i) in req.criteria" :key="i" class="flex gap-1.5">
              <span class="font-mono text-muted-foreground">{{ i + 1 }}.</span>{{ c }}
            </li>
          </ol>
          <div v-if="req.repos.length" class="flex flex-wrap items-center gap-1.5 text-[11px]">
            <span v-for="r in req.repos" :key="r" class="rounded bg-muted px-1.5 py-0.5 font-mono">{{ r }}</span>
          </div>
        </div>
      </section>

      <!-- 1) Scanning / queued -->
      <section v-if="scanning" class="rounded-lg border bg-card px-3 py-2.5">
        <template v-if="job.state === 'running'">
          <p class="flex items-center gap-1.5 text-xs font-medium"><Sparkles class="size-3.5 text-primary" /> {{ t('jobs.analysis.scanTitle') }}</p>
          <p class="mt-2 flex items-center gap-1.5 font-mono text-xs text-muted-foreground">
            <LoaderCircle class="size-3 shrink-0 animate-spin text-primary" /><span class="min-w-0 truncate">{{ job.note || t('jobs.analysis.scan.files') }}</span>
          </p>
          <p class="mt-2 text-[11px] text-muted-foreground">{{ t('jobs.analysis.scanHint') }}</p>
        </template>
        <template v-else>
          <p class="text-xs font-medium">{{ job.state === 'waiting' ? t(usageHeld ? 'jobs.analysis.heldTitle' : 'jobs.analysis.queuedTitle') : t(`jobs.states.${job.state}`) }}</p>
          <p class="mt-0.5 text-xs text-muted-foreground">{{ job.note || t(usageHeld ? 'jobs.analysis.heldHint' : 'jobs.analysis.queuedHint') }}</p>
        </template>
      </section>

      <!-- 2) Questions -->
      <section v-if="questions.length" class="space-y-2">
        <div class="flex items-center gap-2">
          <h3 class="text-[11px] font-medium text-muted-foreground">{{ t('jobs.analysis.questions') }}</h3>
          <span class="rounded-full bg-muted px-1.5 text-[10px] tabular-nums text-muted-foreground">{{ answered }}/{{ questions.length }}</span>
          <button v-if="asking && pending.length" type="button" class="ml-auto flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-primary hover:bg-primary/10" @click="acceptRecommended">
            <ThumbsUp class="size-3" /> {{ t('jobs.analysis.acceptRecommended') }}
          </button>
        </div>

        <article
          v-for="{ q, n } in ordered" :key="q.id"
          class="rounded-lg border bg-card transition-colors"
          :class="isOpen(q) && pending[0]?.id === q.id ? 'border-warning/50 ring-2 ring-warning/10' : ''"
        >
          <!-- Closed: single line -->
          <button
            v-if="!isOpen(q)" type="button" class="flex w-full items-center gap-2 px-3 py-2 text-left text-xs"
            :disabled="!asking" @click="editing = q.id"
          >
            <Check v-if="isAnswered(q)" class="size-3.5 shrink-0 text-success" />
            <span class="shrink-0 text-muted-foreground">{{ q.topic }}</span>
            <span class="min-w-0 flex-1 truncate font-medium">{{ answerOf(q).join(' · ') || t('jobs.analysis.noAnswer') }}</span>
            <span v-if="asking" class="shrink-0 text-[11px] text-muted-foreground">{{ t('jobs.analysis.change') }}</span>
          </button>

          <!-- Open question -->
          <div v-else class="px-3 py-2.5">
            <p class="flex items-center gap-1.5 text-[11px] text-muted-foreground">
              <span class="font-mono">{{ n }}</span>
              <span v-if="q.topic" class="rounded bg-muted px-1">{{ q.topic }}</span>
              <span v-if="q.multi">{{ t('jobs.analysis.multi') }}</span>
            </p>
            <p class="mt-1 text-[13px] font-medium text-pretty">{{ q.question }}</p>
            <p v-if="q.why" class="mt-1 flex gap-1.5 text-xs text-muted-foreground">
              <Sparkles class="mt-0.5 size-3 shrink-0 text-primary/70" /><span class="text-pretty">{{ q.why }}</span>
            </p>

            <div class="mt-2 space-y-1" :role="q.multi ? 'group' : 'radiogroup'">
              <button
                v-for="o in q.options" :key="o.label" type="button"
                :role="q.multi ? 'checkbox' : 'radio'" :aria-checked="answerOf(q).includes(o.label)"
                class="flex w-full items-start gap-2 rounded-md border px-2.5 py-1.5 text-left text-xs transition-colors"
                :class="answerOf(q).includes(o.label) ? 'border-primary/50 bg-brand-soft' : 'hover:bg-accent/60'"
                @click="pick(q, o.label)"
              >
                <span
                  class="mt-0.5 grid size-3.5 shrink-0 place-items-center border"
                  :class="[q.multi ? 'rounded-[3px]' : 'rounded-full', answerOf(q).includes(o.label) ? 'border-primary bg-primary text-primary-foreground' : '']"
                >
                  <Check v-if="answerOf(q).includes(o.label)" class="size-2.5" />
                </span>
                <span class="min-w-0 flex-1">
                  <span class="font-medium">{{ o.label }}</span>
                  <span v-if="o.recommended" class="ml-1.5 rounded bg-success/15 px-1 text-[10px] text-success">{{ t('jobs.analysis.recommended') }}</span>
                  <span v-if="o.detail" class="block text-[11px] text-muted-foreground">{{ o.detail }}</span>
                </span>
              </button>
              <p v-if="answerOf(q).some(a => !q.options.some(o => o.label === a))" class="px-1 text-[11px] text-muted-foreground">
                {{ t('jobs.analysis.otherValue', { v: answerOf(q).filter(a => !q.options.some(o => o.label === a)).join(', ') }) }}
              </p>
              <Input
                v-model="other[q.id]" class="h-8 text-base sm:text-xs" :placeholder="t('jobs.analysis.otherPh')"
                @keydown.enter.prevent="setOther(q)" @blur="setOther(q)"
              />
            </div>
            <div v-if="editing === q.id" class="mt-2 flex justify-end">
              <Button size="sm" variant="ghost" class="h-7 text-xs" @click="editing = null">{{ t('common.close') }}</Button>
            </div>
          </div>
        </article>
      </section>

      <!-- 3) Clarified request -->
      <section v-if="hasSpec" class="space-y-2">
        <div class="rounded-lg border border-success/30 bg-success/5 px-3 py-2.5">
          <p class="flex items-center gap-1.5 text-xs font-medium"><Sparkles class="size-3.5 text-success" /> {{ t('jobs.analysis.refinedTitle') }}</p>
          <p v-if="job.state === 'approval'" class="mt-0.5 text-[11px] text-muted-foreground">{{ t('jobs.analysis.refinedHint') }}</p>
        </div>
        <div class="rounded-lg border bg-card px-3 py-2.5">
          <MarkdownDoc compact :source="job.spec!" />
        </div>
      </section>
    </div>

    <!-- Bottom bar -->
    <div v-if="asking || job.state === 'approval'" class="flex flex-wrap items-center gap-2 border-t bg-card px-3 py-2 sm:px-4">
      <template v-if="asking">
        <p class="min-w-0 flex-1 truncate text-[11px] text-muted-foreground">
          {{ pending.length ? t('jobs.analysis.pending', { n: pending.length }) : t('jobs.analysis.allAnswered') }}
        </p>
        <Button size="sm" class="h-7 px-2 text-xs" :disabled="(!changed.length && !hasOtherText) || busy" @mousedown.prevent @click="submit">
          <LoaderCircle v-if="busy" class="size-3.5 animate-spin" /><Send v-else class="size-3.5" /> {{ t('jobs.analysis.submit') }}
        </Button>
      </template>
      <template v-else>
        <span class="flex-1" />
        <Button size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="approve">
          <Check class="size-3.5" /> {{ job.stage !== 'analysis' ? t('jobs.approve') : job.runPlanning === false ? t('jobs.analysis.approveDevelopment') : t('jobs.analysis.approve') }}
        </Button>
      </template>
    </div>
  </div>
</template>
