<script setup lang="ts">
// New job: first the request text is written, then the analysis round starts
// (the agent scans the code, asks clarifying questions).
import { computed, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { toast } from 'vue-sonner'
import { Bug, CornerDownLeft, LoaderCircle, Lightbulb, Plus, Sparkles, Wrench, X } from 'lucide-vue-next'
import { api, type Job, type JobKind, type Priority } from '@/api'
import { t } from '@/i18n'
import { usageHolds } from '@/lib/usage'
import { useNow } from '@/composables/useNow'
import { appState } from '@/stores/app'
import { jobsState, upsertJob } from '@/stores/jobs'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'

const open = defineModel<boolean>('open', { default: false })
const emit = defineEmits<{ created: [job: Job] }>()

const route = useRoute()
const project = computed(() => appState.projects.find(p => p.id === route.params.id))
const repoNames = computed(() => project.value?.git.repos.map(r => r.name) ?? [])

// ---------- form ----------
const kinds: { id: JobKind; icon: typeof Bug }[] = [
  { id: 'feature', icon: Lightbulb }, { id: 'bug', icon: Bug }, { id: 'improvement', icon: Wrench },
]
const priorities: Priority[] = ['low', 'normal', 'high']

const kind = ref<JobKind>('feature')
const priority = ref<Priority>('normal')
const title = ref('')
const text = ref('')
const criteria = ref<string[]>([''])
const repos = ref<string[]>([])
const busy = ref(false)

const now = useNow(30000)
const usageHeld = computed(() => usageHolds(appState.usage, appState.settings?.usageHoldPercent ?? 0, now.value))

function reset() {
  kind.value = 'feature'; priority.value = 'normal'; title.value = ''; text.value = ''
  criteria.value = ['']; repos.value = [...repoNames.value]
}
watch(open, (v) => { if (v) reset() })

const toggleRepo = (n: string) => {
  repos.value = repos.value.includes(n) ? repos.value.filter(r => r !== n) : [...repos.value, n]
}
function addCriterion() { criteria.value.push('') }
function removeCriterion(i: number) {
  criteria.value.splice(i, 1)
  if (!criteria.value.length) criteria.value.push('')
}

const valid = computed(() => title.value.trim().length > 2 && text.value.trim().length > 10 && (repos.value.length > 0 || !repoNames.value.length))
const freeSlot = computed(() => jobsState.slots.find(s => !s.lease) ?? null)

async function submit() {
  const pid = jobsState.projectId ?? (route.params.id as string)
  if (!valid.value || busy.value || !pid) return
  busy.value = true
  try {
    const job = await api.createJob(pid, {
      title: title.value.trim(), kind: kind.value, priority: priority.value,
      requirement: { text: text.value.trim(), criteria: criteria.value.map(c => c.trim()).filter(Boolean), repos: [...repos.value] },
    })
    upsertJob(job)
    open.value = false
    emit('created', job)
  } catch (e) {
    // The form stays filled; the user fixes it and retries
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}
function onKey(e: KeyboardEvent) {
  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); submit() }
}

const seg = (on: boolean) => on
  ? 'border-primary/50 bg-brand-soft text-primary font-medium'
  : 'border-transparent text-muted-foreground hover:bg-accent hover:text-foreground'
</script>

<template>
  <ResponsiveDialog v-model:open="open" wide :title="t('jobs.new.title')" :description="t('jobs.new.desc')">
    <form class="flex min-h-0 flex-1 flex-col" @submit.prevent="submit" @keydown="onKey">
      <div class="min-h-0 flex-1 space-y-3.5 overflow-y-auto px-5 pb-4">
        <!-- Type + priority -->
        <div class="flex flex-wrap items-center gap-x-4 gap-y-2">
          <div class="flex rounded-lg border p-0.5" role="radiogroup" :aria-label="t('jobs.new.kind')">
            <button
              v-for="k in kinds" :key="k.id" type="button" role="radio" :aria-checked="kind === k.id"
              class="flex h-7 items-center gap-1 rounded-md border px-2 text-xs transition-colors" :class="seg(kind === k.id)"
              @click="kind = k.id"
            >
              <component :is="k.icon" class="size-3.5" /> {{ t(`jobs.kinds.${k.id}`) }}
            </button>
          </div>
          <div class="flex items-center gap-1.5 text-xs">
            <span class="text-muted-foreground">{{ t('jobs.new.priority') }}</span>
            <div class="flex rounded-lg border p-0.5" role="radiogroup" :aria-label="t('jobs.new.priority')">
              <button
                v-for="p in priorities" :key="p" type="button" role="radio" :aria-checked="priority === p"
                class="h-7 rounded-md border px-2 text-xs transition-colors"
                :class="priority === p && p === 'high' ? 'border-destructive/40 bg-destructive/10 font-medium text-destructive' : seg(priority === p)"
                @click="priority = p"
              >
                {{ t(`jobs.priorities.${p}`) }}
              </button>
            </div>
          </div>
        </div>

        <!-- Title -->
        <div class="space-y-1">
          <Label for="nj-title" class="text-xs">{{ t('jobs.new.titleLabel') }}</Label>
          <Input id="nj-title" v-model="title" class="h-9 text-base sm:text-sm" :placeholder="t(`jobs.new.titlePh.${kind}`)" autocomplete="off" />
        </div>

        <!-- Request -->
        <div class="space-y-1">
          <div class="flex items-baseline justify-between gap-2">
            <Label for="nj-text" class="text-xs">{{ t('jobs.new.requirement') }}</Label>
            <span class="text-[11px] text-muted-foreground">{{ t('jobs.new.markdown') }}</span>
          </div>
          <textarea
            id="nj-text" v-model="text" rows="6"
            class="block w-full resize-y rounded-md border bg-background px-3 py-2 text-base leading-relaxed outline-none placeholder:text-muted-foreground/70 focus-visible:border-primary/50 focus-visible:ring-2 focus-visible:ring-primary/10 sm:text-[13px]"
            :placeholder="t(`jobs.new.textPh.${kind}`)"
          />
        </div>

        <!-- Acceptance criteria -->
        <div class="space-y-1">
          <Label class="text-xs">{{ t('jobs.new.criteria') }} <span class="font-normal text-muted-foreground">({{ t('common.optional') }})</span></Label>
          <ul class="space-y-1">
            <li v-for="(_, i) in criteria" :key="i" class="flex items-center gap-1.5">
              <span class="w-4 shrink-0 text-right font-mono text-[11px] text-muted-foreground">{{ i + 1 }}</span>
              <Input
                v-model="criteria[i]" class="h-8 text-base sm:text-[13px]" :placeholder="i === 0 ? t('jobs.new.criteriaPh') : ''"
                @keydown.enter.prevent="!$event.metaKey && !$event.ctrlKey && addCriterion()"
              />
              <Button type="button" variant="ghost" size="icon-sm" class="size-7 shrink-0 text-muted-foreground" :aria-label="t('common.remove')" @click="removeCriterion(i)"><X /></Button>
            </li>
          </ul>
          <button type="button" class="ml-5 flex h-6 items-center gap-1 rounded px-1.5 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground" @click="addCriterion">
            <Plus class="size-3" /> {{ t('jobs.new.addCriterion') }}
          </button>
        </div>

        <!-- Repos -->
        <div v-if="repoNames.length" class="space-y-1">
          <Label class="text-xs">{{ t('jobs.new.repos') }}</Label>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="r in repoNames" :key="r" type="button" :aria-pressed="repos.includes(r)"
              class="h-7 rounded-md border px-2 font-mono text-xs transition-colors"
              :class="repos.includes(r) ? 'border-primary/50 bg-brand-soft text-primary' : 'text-muted-foreground hover:bg-accent'"
              @click="toggleRepo(r)"
            >
              {{ r }}
            </button>
          </div>
        </div>
      </div>

      <!-- Bottom bar -->
      <div class="flex items-center gap-2 border-t bg-card px-5 py-2.5 pb-[max(0.625rem,env(safe-area-inset-bottom))]">
        <p class="hidden min-w-0 flex-1 truncate text-[11px] text-muted-foreground sm:block">
          <template v-if="usageHeld">{{ t('jobs.new.usageHeld') }}</template>
          <template v-else-if="freeSlot">{{ t('jobs.new.slotFree', { id: freeSlot.id }) }}</template>
          <template v-else>{{ t('jobs.new.slotNone') }}</template>
        </p>
        <Button type="submit" size="sm" class="h-8 max-sm:flex-1" :disabled="!valid || busy">
          <LoaderCircle v-if="busy" class="size-3.5 animate-spin" /><Sparkles v-else class="size-3.5" /> {{ t('jobs.new.start') }}
          <kbd class="ml-0.5 hidden items-center gap-0.5 rounded bg-primary-foreground/15 px-1 font-sans text-[10px] lg:inline-flex">⌘<CornerDownLeft class="size-2.5" /></kbd>
        </Button>
      </div>
    </form>
  </ResponsiveDialog>
</template>
