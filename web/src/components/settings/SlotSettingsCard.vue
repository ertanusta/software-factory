<script setup lang="ts">
// Slots: each slot is a git worktree. Count, names, working mode, ports,
// database and environment variables are set here; preview of the selected slot on the right.
import { computed, onMounted, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Container, Cpu, Database, GitBranch, LoaderCircle, Minus, Plus, RotateCcw, Trash2, TriangleAlert, WandSparkles } from 'lucide-vue-next'
import { api, type DbMode, type Project, type SlotRuntime, type SlotSettings, type WorkspaceSuggestion } from '@/api'
import { t } from '@/i18n'
import { upsertProject } from '@/stores/app'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'

const props = defineProps<{ project: Project }>()

const clone = (s: SlotSettings): SlotSettings => JSON.parse(JSON.stringify(s))
const form = ref<SlotSettings>(clone(props.project.slots))
watch(() => props.project.slots, v => (form.value = clone(v)), { deep: true })
const dirty = computed(() => JSON.stringify(form.value) !== JSON.stringify(props.project.slots))

const defaultRoot = ref('')
onMounted(async () => {
  try {
    defaultRoot.value = (await api.resources(props.project.id)).worktreeRoot
  } catch { /* the preview doesn't show the default path */ }
})

const MAX = 16
const LETTERS = 'abcdefghijklmnopqrstuvwxyz'
function addSlot() {
  if (form.value.slots.length >= MAX) return
  const used = new Set(form.value.slots.map(s => s.id))
  const id = [...LETTERS].find(c => !used.has(c)) ?? `s${form.value.slots.length + 1}`
  form.value.slots.push({ id, name: `Slot ${id.toUpperCase()}`, maxMinutes: null })
  selected.value = form.value.slots.length - 1
}
function removeSlot(i: number) {
  if (form.value.slots.length <= 1) return
  form.value.slots.splice(i, 1)
  selected.value = Math.min(selected.value, form.value.slots.length - 1)
}

const runtimes: { id: SlotRuntime; icon: typeof Cpu }[] = [
  { id: 'native', icon: Cpu },
  { id: 'docker', icon: Container },
  { id: 'mixed', icon: GitBranch },
]
const dbModes: DbMode[] = ['per-slot', 'shared', 'none']
const engines = ['postgres', 'mysql', 'mariadb', 'mongodb', 'mssql', 'sqlite', 'redis']

// ---------- preview ----------
const selected = ref(0)
const projectSlug = computed(() => props.project.name.toLowerCase().replace(/[^a-z0-9]+/g, '_').replace(/^_+|_+$/g, ''))
const root = computed(() => form.value.worktreeRoot?.trim() || defaultRoot.value || '…')
const port = (i: number) => form.value.basePort + i * form.value.portStep
const portsOk = computed(() => form.value.basePort >= 1024 && port(form.value.slots.length) <= 65535 && form.value.portStep > 0)
const maxOk = (m: number | null | undefined) => m == null || (Number.isInteger(m) && m >= 1 && m <= 1440)
const idleOk = computed(() => Number.isInteger(form.value.idleMinutes) && form.value.idleMinutes >= 1 && form.value.idleMinutes <= 240)
const valid = computed(() => portsOk.value && idleOk.value && form.value.slots.every(s => maxOk(s.maxMinutes)))
const composeAllowed = computed(() => form.value.runtime === 'docker' || form.value.runtime === 'mixed')
const teardownChecks = ['stopApp', 'composeDown', 'removeWorktree', 'deleteBranch'] as const

/** Defined services (name, offset); invalid lines are skipped, the server rejects them on save */
const services = computed(() => (form.value.services ?? '').split('\n').map(l => l.trim()).filter(l => l && !l.startsWith('#'))
  .map(l => l.split('='))
  .filter(p => p.length === 2 && p[0]!.trim() && /^\d+$/.test(p[1]!.trim()))
  .map(p => ({ name: p[0]!.trim(), offset: Number(p[1]!.trim()) })))
function fill(tpl: string, i: number): string {
  const s = form.value.slots[i]
  if (!s) return tpl
  const db = form.value.dbMode === 'none' ? '' : fillDb(i)
  for (const sv of [{ name: 'app', offset: 0 }, ...services.value]) tpl = tpl.replaceAll(`{port:${sv.name}}`, String(port(i) + sv.offset))
  return tpl
    .replaceAll('{project}', projectSlug.value)
    .replaceAll('{slot}', s.id)
    .replaceAll('{port}', String(port(i)))
    .replace(/\{port\+(\d+)\}/g, (_, n) => String(port(i) + Number(n)))
    .replaceAll('{db}', db)
    .replaceAll('{path}', `${root.value}/${s.id}`)
}
function fillDb(i: number): string {
  const tpl = form.value.dbMode === 'shared' ? form.value.dbName.replaceAll('_{slot}', '').replaceAll('{slot}', '') : form.value.dbName
  return tpl.replaceAll('{project}', projectSlug.value).replaceAll('{slot}', form.value.slots[i]?.id ?? '')
}
const preview = computed(() => {
  const i = Math.min(selected.value, form.value.slots.length - 1)
  return {
    slot: form.value.slots[i]!,
    path: `${root.value}/${form.value.slots[i]?.id}`,
    port: port(i),
    services: services.value.map(s => ({ name: s.name, port: port(i) + s.offset })),
    db: form.value.dbMode === 'none' ? null : fillDb(i),
    env: fill(form.value.env, i).split('\n').filter(l => l.trim()),
  }
})

/** Old saved agent commands that can no longer be allowed (computed by the server) */
const blockedCmds = computed(() => props.project.slots.blockedAgentCommands ?? [])
/** Entries always asked because of package manager rules (computed by the server) */
const neverAutoCmds = computed(() => props.project.slots.neverAutoAgentCommands ?? [])

// ---------- analysis suggestion ----------
const suggestion = computed(() => props.project.analysis.workspace ?? null)
const SUG_KEYS = ['runtime', 'dbMode', 'dbEngine', 'services', 'env', 'setupCommand', 'startCommand', 'testCommand'] as const
/** Does the suggestion differ from the form (if equal, "apply" is not shown) */
const lines = (v?: string) => (v ?? '').split('\n').map(x => x.trim()).filter(Boolean)
/** Suggested agent commands not in the form (existing permissions kept, suggestions added) */
const missingCmds = computed(() => lines(suggestion.value?.agentCommands).filter(c => !lines(form.value.agentCommands).includes(c)))
/** An empty engine and a service field absent from an old analysis don't change the form */
const skipSug = (k: typeof SUG_KEYS[number], w: WorkspaceSuggestion) => (k === 'dbEngine' && !w.dbEngine) || (k === 'services' && w.services === undefined)
const suggestionDiffers = computed(() => {
  const w = suggestion.value
  return !!w && (missingCmds.value.length > 0 || SUG_KEYS.some(k => skipSug(k, w) ? false : form.value[k] !== w[k]))
})
function applySuggestion() {
  const w = suggestion.value
  if (!w) return
  for (const k of SUG_KEYS) {
    if (skipSug(k, w)) continue
    ;(form.value as Record<string, unknown>)[k] = w[k]
  }
  form.value.agentCommands = [...lines(form.value.agentCommands), ...missingCmds.value].join('\n')
}

const saving = ref(false)
async function save() {
  saving.value = true
  try {
    upsertProject(await api.updateProject(props.project.id, { slots: form.value }))
    toast.success(t('slots.saved'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <div class="grid gap-3 xl:grid-cols-[minmax(0,1fr)_380px]">
    <div class="min-w-0 space-y-3">
      <!-- Workspace setup suggested by the analysis -->
      <div v-if="suggestion" class="flex items-start gap-2 rounded-xl border border-primary/25 bg-brand-soft/40 px-3 py-2">
        <WandSparkles class="mt-0.5 size-3.5 shrink-0 text-primary" />
        <div class="min-w-0 flex-1">
          <p class="text-xs font-medium">
            {{ project.analysis.workspaceApplied ? t('slots.suggestion.applied') : suggestionDiffers ? t('slots.suggestion.available') : t('slots.suggestion.same') }}
          </p>
          <p v-if="suggestion.notes" class="text-[11px] text-muted-foreground">{{ suggestion.notes }}</p>
        </div>
        <Button v-if="suggestionDiffers" size="sm" variant="outline" class="h-7 shrink-0 px-2 text-xs" @click="applySuggestion">{{ t('slots.suggestion.apply') }}</Button>
      </div>

      <!-- Slot list -->
      <Card class="gap-0 rounded-xl py-0 shadow-xs">
        <div class="flex items-center gap-3 border-b px-4 py-3">
          <div class="min-w-0 flex-1">
            <h2 class="text-sm font-semibold">{{ t('slots.title') }}</h2>
            <p class="text-xs text-muted-foreground">{{ t('slots.subtitle') }}</p>
          </div>
          <div class="flex items-center rounded-md border">
            <Button variant="ghost" size="icon-sm" class="size-7 rounded-r-none" :disabled="form.slots.length <= 1" :aria-label="t('slots.remove')" @click="removeSlot(form.slots.length - 1)"><Minus /></Button>
            <span class="w-7 text-center text-sm font-semibold tabular-nums">{{ form.slots.length }}</span>
            <Button variant="ghost" size="icon-sm" class="size-7 rounded-l-none" :disabled="form.slots.length >= MAX" :aria-label="t('slots.add')" @click="addSlot"><Plus /></Button>
          </div>
        </div>
        <ul class="divide-y">
          <li
            v-for="(s, i) in form.slots" :key="i"
            class="flex items-center gap-2 px-4 py-1.5 transition-colors"
            :class="selected === i ? 'bg-brand-soft/50' : 'hover:bg-accent/30'"
            @focusin="selected = i" @click="selected = i"
          >
            <span class="grid size-6 shrink-0 place-items-center rounded-md bg-primary font-mono text-[11px] font-semibold text-primary-foreground max-sm:hidden">{{ s.id.slice(0, 2) || '?' }}</span>
            <Input v-model="s.id" class="h-7 w-20 font-mono text-xs" :aria-label="t('slots.id')" maxlength="16" />
            <Input v-model="s.name" class="h-7 min-w-0 flex-1 text-[13px] max-sm:px-2" :aria-label="t('slots.name')" maxlength="40" />
            <label class="flex shrink-0 items-center gap-1 text-[11px] text-muted-foreground" :title="t('slots.maxMinutesHint')" @click.stop>
              <span class="hidden md:inline">{{ t('slots.maxMinutes') }}</span>
              <Input
                :model-value="s.maxMinutes ?? ''" type="number" min="1" max="1440" class="h-7 w-20 px-2 text-xs"
                :placeholder="t('slots.unlimited')" :aria-label="t('slots.maxMinutes')" :aria-invalid="!maxOk(s.maxMinutes)"
                @update:model-value="v => (s.maxMinutes = v === '' || v == null ? null : Number(v))"
              />
              <span>{{ t('slots.minShort') }}</span>
            </label>
            <span class="hidden w-14 shrink-0 text-right font-mono text-[11px] text-muted-foreground sm:block">:{{ port(i) }}</span>
            <Button variant="ghost" size="icon-sm" class="size-7 shrink-0 text-muted-foreground" :disabled="form.slots.length <= 1" :aria-label="t('slots.remove')" @click.stop="removeSlot(i)"><Trash2 /></Button>
          </li>
        </ul>
      </Card>

      <!-- Working mode and ports -->
      <Card class="gap-0 rounded-xl py-0 shadow-xs">
        <div class="space-y-3 px-4 py-3">
          <div>
            <p class="field-label">{{ t('slots.runtime') }}</p>
            <div class="mt-1.5 grid gap-1.5 sm:grid-cols-3">
              <button
                v-for="r in runtimes" :key="r.id" type="button"
                class="choice" :aria-pressed="form.runtime === r.id" @click="form.runtime = r.id"
              >
                <component :is="r.icon" class="size-3.5 shrink-0" />
                <span class="min-w-0">
                  <span class="block text-[13px] font-medium">{{ t(`slots.runtimes.${r.id}`) }}</span>
                  <span class="block text-[11px] text-muted-foreground">{{ t(`slots.runtimeHints.${r.id}`) }}</span>
                </span>
              </button>
            </div>
          </div>

          <div class="grid gap-3 sm:grid-cols-[minmax(0,1fr)_110px_110px]">
            <label class="block">
              <span class="field-label">{{ t('slots.root') }}</span>
              <Input :model-value="form.worktreeRoot ?? ''" class="mt-1 h-8 font-mono text-xs" :placeholder="defaultRoot" @update:model-value="v => (form.worktreeRoot = String(v) || null)" />
            </label>
            <label class="block">
              <span class="field-label">{{ t('slots.basePort') }}</span>
              <Input v-model.number="form.basePort" type="number" min="1024" max="65535" class="mt-1 h-8 font-mono text-xs" :aria-invalid="!portsOk" />
            </label>
            <label class="block">
              <span class="field-label">{{ t('slots.portStep') }}</span>
              <Input v-model.number="form.portStep" type="number" min="1" max="1000" class="mt-1 h-8 font-mono text-xs" :aria-invalid="!portsOk" />
            </label>
          </div>
          <p class="text-[11px] text-muted-foreground">{{ t('slots.portHint', { step: form.portStep }) }}</p>
          <label class="block">
            <span class="field-label">{{ t('slots.services') }}</span>
            <textarea
              v-model="form.services" rows="3" spellcheck="false" :placeholder="'web=1\napi=2'"
              class="mt-1 w-full resize-y rounded-md border bg-transparent px-2.5 py-1.5 font-mono text-xs outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50"
            />
            <span class="text-[11px] text-muted-foreground">{{ t('slots.servicesHint') }}</span>
          </label>
        </div>
      </Card>

      <!-- Database -->
      <Card class="gap-0 rounded-xl py-0 shadow-xs">
        <div class="space-y-3 px-4 py-3">
          <div class="flex flex-wrap items-center gap-2">
            <Database class="size-3.5 text-muted-foreground" />
            <span class="text-[13px] font-medium">{{ t('slots.db') }}</span>
            <div class="ml-auto flex rounded-md border p-0.5">
              <button
                v-for="m in dbModes" :key="m" type="button"
                class="h-6 rounded px-2 text-xs transition-colors"
                :class="form.dbMode === m ? 'bg-primary text-primary-foreground' : 'text-muted-foreground hover:text-foreground'"
                @click="form.dbMode = m"
              >{{ t(`slots.dbModes.${m}`) }}</button>
            </div>
          </div>
          <p class="text-[11px] text-muted-foreground">{{ t(`slots.dbHints.${form.dbMode}`) }}</p>
          <div v-if="form.dbMode !== 'none'" class="grid gap-3 sm:grid-cols-2">
            <div>
              <span class="field-label">{{ t('slots.engine') }}</span>
              <div class="mt-1 flex flex-wrap gap-1">
                <button
                  v-for="e in engines" :key="e" type="button"
                  class="h-6 rounded-md border px-2 font-mono text-[11px] transition-colors"
                  :class="form.dbEngine === e ? 'border-primary/50 bg-brand-soft text-primary' : 'text-muted-foreground hover:bg-accent/50'"
                  @click="form.dbEngine = e"
                >{{ e }}</button>
              </div>
            </div>
            <label class="block">
              <span class="field-label">{{ t('slots.dbName') }}</span>
              <Input v-model="form.dbName" class="mt-1 h-8 font-mono text-xs" placeholder="{project}_{slot}" />
            </label>
          </div>
        </div>
      </Card>

      <!-- Environment and commands -->
      <Card class="gap-0 rounded-xl py-0 shadow-xs">
        <div class="grid gap-3 px-4 py-3 lg:grid-cols-2">
          <label class="block">
            <span class="field-label">{{ t('slots.env') }}</span>
            <textarea
              v-model="form.env" rows="6" spellcheck="false"
              class="mt-1 w-full resize-y rounded-md border bg-transparent px-2.5 py-1.5 font-mono text-xs outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50"
            />
            <span class="text-[11px] text-muted-foreground">{{ t('slots.envHint') }}</span>
          </label>
          <div class="space-y-2">
            <label v-for="k in (['setupCommand', 'startCommand', 'testCommand'] as const)" :key="k" class="block">
              <span class="field-label">{{ t(`slots.${k}`) }}</span>
              <Input v-model="form[k]" class="mt-1 h-8 font-mono text-xs" :placeholder="t(`slots.${k}Ph.${form.runtime === 'docker' ? 'docker' : 'native'}`)" />
            </label>
            <p class="text-[11px] text-muted-foreground">{{ t('slots.commandsEnvHint') }}</p>
            <label class="block">
              <span class="field-label">{{ t('slots.agentCommands') }}</span>
              <textarea
                v-model="form.agentCommands" rows="3" spellcheck="false" :placeholder="t(`slots.agentCommandsPh.${form.runtime === 'docker' ? 'docker' : 'native'}`)"
                class="mt-1 w-full resize-y rounded-md border bg-transparent px-2.5 py-1.5 font-mono text-xs outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50"
              />
              <span class="text-[11px] text-muted-foreground">{{ t('slots.agentCommandsHint') }}</span>
              <span v-if="blockedCmds.length" class="mt-1 flex flex-wrap items-center gap-1">
                <span
                  v-for="c in blockedCmds" :key="c" :title="t('slots.agentCommandsBlocked')"
                  class="inline-flex items-center gap-1 rounded border border-amber-500/40 bg-amber-500/10 px-1.5 py-0.5 font-mono text-[11px] text-amber-600 dark:text-amber-400"
                >
                  <TriangleAlert class="size-3" />{{ c }}
                </span>
                <span class="text-[11px] text-amber-600 dark:text-amber-400">{{ t('slots.agentCommandsBlocked') }}</span>
              </span>
              <span v-if="neverAutoCmds.length" class="mt-1 flex flex-wrap items-center gap-1">
                <span
                  v-for="c in neverAutoCmds" :key="c" :title="t('slots.agentCommandsNeverAuto')"
                  class="inline-flex items-center gap-1 rounded border border-amber-500/40 bg-amber-500/10 px-1.5 py-0.5 font-mono text-[11px] text-amber-600 dark:text-amber-400"
                >
                  <TriangleAlert class="size-3" />{{ c }}
                </span>
                <span class="text-[11px] text-amber-600 dark:text-amber-400">{{ t('slots.agentCommandsNeverAuto') }}</span>
              </span>
            </label>
          </div>
        </div>
      </Card>

      <!-- Inactivity and cleanup -->
      <Card class="gap-0 rounded-xl py-0 shadow-xs">
        <div class="space-y-3 px-4 py-3">
          <label class="flex flex-wrap items-center gap-2">
            <span class="text-[13px] font-medium">{{ t('slots.idle') }}</span>
            <Input v-model.number="form.idleMinutes" type="number" min="1" max="240" class="h-7 w-16 text-xs" :aria-invalid="!idleOk" />
            <span class="text-xs text-muted-foreground">{{ t('slots.minShort') }}</span>
            <span class="basis-full text-[11px] text-muted-foreground">{{ t('slots.idleHint') }}</span>
          </label>

          <div class="border-t pt-3">
            <p class="text-[13px] font-medium">{{ t('slots.teardown.title') }}</p>
            <p class="text-[11px] text-muted-foreground">{{ t('slots.teardown.hint') }}</p>
            <div class="mt-2 grid gap-1.5 sm:grid-cols-2">
              <label
                v-for="k in teardownChecks" :key="k"
                class="flex items-start gap-2 rounded-md border px-2.5 py-1.5 text-xs"
                :class="k === 'composeDown' && !composeAllowed ? 'opacity-50' : 'cursor-pointer hover:bg-accent/40'"
              >
                <input v-model="form.teardown[k]" type="checkbox" class="mt-0.5 size-3.5 accent-primary" :disabled="k === 'composeDown' && !composeAllowed">
                <span class="min-w-0">
                  <span class="block font-medium">{{ t(`slots.teardown.${k}`) }}</span>
                  <span class="block text-[11px] text-muted-foreground">{{ k === 'composeDown' && !composeAllowed ? t('slots.teardown.composeOnly') : t(`slots.teardown.${k}Hint`) }}</span>
                </span>
              </label>
            </div>
            <label class="mt-2 block">
              <span class="field-label">{{ t('slots.teardown.command') }}</span>
              <Input v-model="form.teardown.command" class="mt-1 h-8 font-mono text-xs" :placeholder="t('slots.teardown.commandPh')" />
            </label>
          </div>
        </div>
      </Card>
    </div>

    <!-- Preview -->
    <aside class="min-w-0">
      <div class="space-y-3 xl:sticky xl:top-3">
        <Card class="gap-0 rounded-xl py-0 shadow-xs">
          <div class="border-b px-4 py-2.5">
            <p class="text-[11px] text-muted-foreground">{{ t('slots.preview') }}</p>
            <p class="text-sm font-semibold">{{ preview.slot.name }} <span class="font-mono text-xs font-normal text-muted-foreground">{{ preview.slot.id }}</span></p>
          </div>
          <dl class="space-y-2 px-4 py-3 text-xs">
            <div>
              <dt class="text-muted-foreground">{{ t('slots.worktree') }}</dt>
              <dd class="break-all font-mono">{{ preview.path }}</dd>
            </div>
            <div class="flex gap-6">
              <div>
                <dt class="text-muted-foreground">{{ t('slots.port') }}</dt>
                <dd class="font-mono">{{ preview.port }}–{{ preview.port + form.portStep - 1 }}</dd>
              </div>
              <div v-if="preview.db !== null">
                <dt class="text-muted-foreground">{{ t('slots.database') }}</dt>
                <dd class="font-mono">{{ form.dbEngine }} · {{ preview.db }}</dd>
              </div>
            </div>
            <div v-if="preview.services.length">
              <dt class="text-muted-foreground">{{ t('slots.services') }}</dt>
              <dd class="mt-0.5 space-y-0.5 font-mono text-[11px]">
                <p>app: {{ preview.port }}</p>
                <p v-for="s in preview.services" :key="s.name">{{ s.name }}: {{ s.port }}</p>
              </dd>
            </div>
            <div v-if="preview.env.length">
              <dt class="text-muted-foreground">.env</dt>
              <dd class="mt-1 space-y-0.5 rounded-md bg-muted/60 px-2 py-1.5 font-mono text-[11px] break-all">
                <p v-for="(l, i) in preview.env" :key="i">{{ l }}</p>
              </dd>
            </div>
          </dl>
        </Card>

        <div class="flex items-center gap-2 rounded-xl border bg-card px-3 py-2 shadow-xs">
          <p class="flex-1 text-xs text-muted-foreground">{{ dirty ? t('slots.unsaved') : t('slots.allSaved') }}</p>
          <Button v-if="dirty" variant="ghost" size="sm" class="h-7" @click="form = clone(project.slots)"><RotateCcw /> {{ t('common.reset') }}</Button>
          <Button size="sm" class="h-7" :disabled="!dirty || saving || !valid" @click="save">
            <LoaderCircle v-if="saving" class="animate-spin" /> {{ t('common.save') }}
          </Button>
        </div>
      </div>
    </aside>
  </div>
</template>

<style scoped>
@reference "@/style.css";

.field-label { @apply text-[11px] font-medium text-muted-foreground; }
.choice { @apply flex items-start gap-2 rounded-lg border px-2.5 py-2 text-left transition-all hover:bg-accent/40 aria-pressed:border-primary/50 aria-pressed:bg-brand-soft aria-pressed:ring-2 aria-pressed:ring-primary/15; }
</style>
