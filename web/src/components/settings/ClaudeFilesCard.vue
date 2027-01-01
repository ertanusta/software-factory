<script setup lang="ts">
import { t } from '@/i18n'
import { computed, nextTick, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { useEventListener, useMediaQuery } from '@vueuse/core'
import {
  ArrowLeft, BookOpen, Bot, Download, Eye, File, FilePlus, FileText, FolderCog, LoaderCircle, PencilLine, Plus, Sparkles, SquareSlash, Trash2,
} from 'lucide-vue-next'
import { api, ApiError, type ClaudeFile, type ClaudeFileKind, type Project } from '@/api'
import { appState } from '@/stores/app'
import { prettyPath, relativeTime, slugify } from '@/lib/format'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'
import MarkdownDoc from '@/components/analysis/MarkdownDoc.vue'
import SkillImportDialog from './SkillImportDialog.vue'

const props = defineProps<{ project: Project }>()
const pid = computed(() => props.project.id)

type NewKind = 'command' | 'skill' | 'agent' | 'skill-file'
const MEMORY_PATH = '.claude/CLAUDE.md'
const DOC_PATH = '.claude/PROJECT.md'

const kindIcon: Record<ClaudeFileKind, typeof FileText> = {
  memory: BookOpen, doc: FileText, 'sub-doc': FileText, command: SquareSlash, skill: Sparkles, 'skill-file': File, agent: Bot,
}
const kindLabel = (k: ClaudeFileKind) => t(`claude.kinds.${k}`)
const groups = computed(() => (['command', 'skill', 'agent'] as const).map(kind => ({
  kind, title: t(`claude.groups.${kind}`), hint: t(`claude.groups.${kind}Hint`),
})))

// ---------- list ----------
const dir = ref('')
const files = ref<ClaudeFile[]>([])
const loading = ref(true)

async function loadList() {
  try {
    const res = await api.claudeFiles(pid.value)
    dir.value = res.dir
    files.value = res.files
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    loading.value = false
  }
}

const memory = computed(() => files.value.find(f => f.kind === 'memory'))
const doc = computed(() => files.value.find(f => f.kind === 'doc'))
const byKind = (k: ClaudeFileKind) => files.value.filter(f => f.kind === k)
const subDocs = computed(() => byKind('sub-doc'))
/** Helper files in the skill folder (name: `<skill>/<path>`) */
const skillFiles = (skill: string) => files.value.filter(f => f.kind === 'skill-file' && f.name.startsWith(`${skill}/`))
/** Skill the selected file belongs to (SKILL.md or helper file) */
const currentSkill = computed(() => {
  const f = selectedFile.value
  if (f?.kind === 'skill') return f.name
  if (f?.kind === 'skill-file') return f.name.split('/')[0]!
  return null
})
const importOpen = ref(false)
function onImported(newFiles: ClaudeFile[]) {
  const paths = new Set(newFiles.map(f => f.path))
  files.value = [...files.value.filter(f => !paths.has(f.path)), ...newFiles]
  const main = newFiles.find(f => f.kind === 'skill')
  if (main) go(main.path)
}

// ---------- editor ----------
const selected = ref<string | null>(null)
const selectedFile = computed(() => files.value.find(f => f.path === selected.value))
const content = ref('')
const original = ref('')
const fileLoading = ref(false)
const saving = ref(false)
const mode = ref<'edit' | 'preview'>('edit')
const dirty = computed(() => content.value !== original.value)
const isDesktop = useMediaQuery('(min-width: 768px)')
const textarea = ref<HTMLTextAreaElement>()

async function open(path: string) {
  selected.value = path
  confirmDelete.value = false
  if (files.value.find(f => f.path === path)?.binary) {
    content.value = original.value = ''
    return
  }
  fileLoading.value = true
  try {
    const res = await api.readClaudeFile(pid.value, path)
    content.value = original.value = res.content
  } catch (e) {
    toast.error((e as Error).message)
    selected.value = null
  } finally {
    fileLoading.value = false
  }
}

// Ask before switching to another file while there are unsaved changes
const pendingPath = ref<string | null | undefined>(undefined)
const leaveOpen = computed({
  get: () => pendingPath.value !== undefined,
  set: (v) => { if (!v) pendingPath.value = undefined },
})
function select(path: string | null) {
  if (path === selected.value) return
  if (dirty.value) { pendingPath.value = path; return }
  go(path)
}
function go(path: string | null) {
  if (path) open(path)
  else { selected.value = null; content.value = original.value = '' }
}
async function leave(save_: boolean) {
  const target = pendingPath.value
  if (save_ && !(await save())) return
  pendingPath.value = undefined
  go(target ?? null)
}

async function save(): Promise<boolean> {
  if (!selected.value || !dirty.value || saving.value) return true
  saving.value = true
  try {
    const f = await api.writeClaudeFile(pid.value, selected.value, content.value)
    original.value = content.value
    files.value = files.value.map(x => (x.path === f.path ? f : x))
    toast.success(t('claude.saved', { name: f.name }))
    return true
  } catch (e) {
    toast.error((e as Error).message)
    return false
  } finally {
    saving.value = false
  }
}

const confirmDelete = ref(false)
let confirmTimer: ReturnType<typeof setTimeout> | undefined
async function remove() {
  const f = selectedFile.value
  if (!f) return
  // Two-step delete: first click asks to confirm, reverts by itself after a few seconds
  if (!confirmDelete.value) {
    confirmDelete.value = true
    clearTimeout(confirmTimer)
    confirmTimer = setTimeout(() => (confirmDelete.value = false), 3500)
    return
  }
  try {
    if (f.kind === 'skill') {
      // Skill = folder: helper files are deleted along with SKILL.md
      await api.deleteSkill(pid.value, f.name)
      files.value = files.value.filter(x => x.path !== f.path && !(x.kind === 'skill-file' && x.name.startsWith(`${f.name}/`)))
    } else {
      await api.deleteClaudeFile(pid.value, f.path)
      files.value = files.value.filter(x => x.path !== f.path)
    }
    content.value = original.value = ''
    selected.value = null
    toast.success(t('claude.deleted', { name: f.name }))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    confirmDelete.value = false
  }
}

// Save with ⌘S / Ctrl+S
useEventListener('keydown', (e: KeyboardEvent) => {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's' && selected.value) {
    e.preventDefault()
    save()
  }
})
// Warn about loss when the tab is closing
useEventListener('beforeunload', (e: BeforeUnloadEvent) => { if (dirty.value) e.preventDefault() })

// Tab key must not leave focus, it inserts two spaces
function onTab(e: KeyboardEvent) {
  const el = e.target as HTMLTextAreaElement
  e.preventDefault()
  el.setRangeText('  ', el.selectionStart, el.selectionEnd, 'end')
  content.value = el.value
}

// In preview show frontmatter separately, render the body as markdown
const parsed = computed(() => {
  const m = content.value.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n?/)
  if (!m) return { meta: [] as [string, string][], body: content.value }
  const meta = m[1]!.split(/\r?\n/)
    .map(l => l.match(/^([\w-]+):\s*(.*)$/))
    .filter((x): x is RegExpMatchArray => !!x)
    .map(x => [x[1]!, x[2]!.replace(/^["']|["']$/g, '')] as [string, string])
  return { meta, body: content.value.slice(m[0].length) }
})

// ---------- new file ----------
const newKind = ref<NewKind | null>(null)
const newName = ref('')
const newDesc = ref('')
const creating = ref(false)
const newSkill = ref('')
// Skill helper file: relative path like `scripts/run.sh`; components are letters/digits/-_.
const SEG = /^[A-Za-z0-9_][A-Za-z0-9_.-]{0,99}$/
const newSlug = computed(() => {
  if (newKind.value !== 'skill-file') return slugify(newName.value)
  const segs = newName.value.trim().split('/').filter(Boolean)
  return segs.length && segs.length <= 3 && segs.every(x => SEG.test(x) && !x.includes('..')) && segs.join('/') !== 'SKILL.md' ? segs.join('/') : ''
})
const newOpen = computed({
  get: () => newKind.value !== null,
  set: (v) => { if (!v) newKind.value = null },
})
const newPath = computed(() => {
  const s = newSlug.value
  switch (newKind.value) {
    case 'command': return `.claude/commands/${s}.md`
    case 'skill': return `.claude/skills/${s}/SKILL.md`
    case 'agent': return `.claude/agents/${s}.md`
    case 'skill-file': return `.claude/skills/${newSkill.value}/${s}`
    default: return ''
  }
})
const newExists = computed(() => files.value.some(f => f.path === newPath.value))

function startNew(kind: NewKind, skill = '') {
  newKind.value = kind
  newSkill.value = skill
  newName.value = ''
  newDesc.value = ''
}

function template(kind: NewKind | 'memory', slug: string, desc: string): string {
  const d = desc.trim()
  switch (kind) {
    case 'skill-file':
      return slug.endsWith('.md') ? `# ${slug.split('/').pop()!.replace(/\.md$/, '')}\n\n` : ''
    case 'command':
      return `---\ndescription: ${d || t('claude.tpl.commandDesc')}\n---\n\n${d || t('claude.tpl.commandBody')}\n\n${t('claude.tpl.commandArgs')}\n`
    case 'skill':
      return `---\nname: ${slug}\ndescription: ${d || t('claude.tpl.skillDesc')}\n---\n\n# ${newName.value.trim() || slug}\n\n## ${t('claude.tpl.steps')}\n\n1. \n`
    case 'agent':
      return `---\nname: ${slug}\ndescription: ${d || t('claude.tpl.agentDesc')}\ntools: Read, Grep, Glob\n---\n\n${t('claude.tpl.agentBody')}\n\n- \n`
    case 'memory':
      return `# ${props.project.name}\n\n${t('claude.tpl.memoryIntro')}\n\n## ${t('claude.tpl.project')}\n\n@PROJECT.md\n\n## ${t('claude.tpl.rules')}\n\n- \n`
  }
}

async function create(path: string, body: string) {
  creating.value = true
  try {
    const f = await api.writeClaudeFile(pid.value, path, body, true)
    files.value = [...files.value, f]
    newKind.value = null
    await open(f.path)
    mode.value = 'edit'
    await nextTick()
    textarea.value?.focus()
  } catch (e) {
    toast.error(e instanceof ApiError && e.status === 409 ? t('claude.exists') : (e as Error).message)
  } finally {
    creating.value = false
  }
}
function submitNew() {
  if (!newKind.value || !newSlug.value || newExists.value) return
  create(newPath.value, template(newKind.value, newSlug.value, newDesc.value))
}
function createMemory() {
  create(MEMORY_PATH, template('memory', '', ''))
}

// ---------- lifecycle ----------
watch(pid, async () => {
  loading.value = true
  selected.value = null
  await loadList()
  // Open the first file instead of showing an empty panel on wide screens
  const first = memory.value ?? doc.value ?? files.value[0]
  if (first && isDesktop.value) open(first.path)
}, { immediate: true })

// PROJECT.md may have changed when analysis finished
watch(() => props.project.analysis.finishedAt, async () => {
  await loadList()
  if (selected.value === DOC_PATH && !dirty.value) open(DOC_PATH)
})
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <CardHeader class="border-b px-5 py-5 sm:px-6">
      <CardTitle class="text-base">{{ t('claude.title') }}</CardTitle>
      <CardDescription>
        {{ t('claude.desc') }}
      </CardDescription>
      <p v-if="dir" class="mt-1 flex min-w-0 items-center gap-1.5 font-mono text-xs text-muted-foreground">
        <FolderCog class="size-3.5 shrink-0" />
        <span class="truncate" :title="dir">{{ prettyPath(dir, appState.home?.home) }}</span>
      </p>
    </CardHeader>

    <CardContent class="p-0">
      <div v-if="loading" class="space-y-3 p-5 sm:p-6">
        <Skeleton class="h-10 w-full" /><Skeleton class="h-10 w-5/6" /><Skeleton class="h-40 w-full" />
      </div>

      <div v-else class="md:grid md:min-h-[560px] md:grid-cols-[240px_minmax(0,1fr)] lg:grid-cols-[260px_minmax(0,1fr)]">
        <!-- File list (hidden on phones while a file is open) -->
        <nav
          v-show="isDesktop || !selected"
          class="space-y-5 border-b p-3 md:border-r md:border-b-0"
          :aria-label="t('claude.title')"
        >
          <div>
            <p class="px-2 pb-1.5 text-[11px] font-medium tracking-wide text-muted-foreground uppercase">{{ t('claude.general') }}</p>
            <button
              v-if="memory" type="button" class="sf-file" :data-active="selected === memory.path" @click="select(memory.path)"
            >
              <BookOpen class="sf-file-icon" />
              <span class="min-w-0 flex-1">
                <span class="block truncate">CLAUDE.md</span>
                <span class="block truncate text-xs text-muted-foreground">{{ t('claude.memoryLabel') }}</span>
              </span>
            </button>
            <button
              v-else type="button" :disabled="creating"
              class="sf-file border border-dashed text-muted-foreground hover:text-foreground"
              @click="createMemory"
            >
              <Plus class="sf-file-icon" />
              <span class="min-w-0 flex-1">
                <span class="block truncate">{{ t('claude.createMemory') }}</span>
                <span class="block truncate text-xs">{{ t('claude.createMemoryHint') }}</span>
              </span>
            </button>
            <button
              v-if="doc" type="button" class="sf-file mt-1" :data-active="selected === doc.path" @click="select(doc.path)"
            >
              <FileText class="sf-file-icon" />
              <span class="min-w-0 flex-1">
                <span class="block truncate">PROJECT.md</span>
                <span class="block truncate text-xs text-muted-foreground">{{ t('claude.docAnalyzed', { when: relativeTime(doc.modifiedAt) }) }}</span>
              </span>
            </button>
            <p v-else class="mt-1 px-2 py-1.5 text-xs text-muted-foreground">
              {{ t('claude.docPending') }}
            </p>
            <button
              v-for="f in subDocs" :key="f.path" type="button" class="sf-file mt-0.5 pl-5" :data-active="selected === f.path" @click="select(f.path)"
            >
              <FileText class="sf-file-icon" />
              <span class="min-w-0 flex-1">
                <span class="block truncate">{{ f.name }}.md</span>
                <span class="block truncate text-xs text-muted-foreground">{{ t('claude.subDocLabel') }}</span>
              </span>
            </button>
          </div>

          <div v-for="g in groups" :key="g.kind">
            <div class="flex items-center justify-between gap-2 pr-0.5 pl-2">
              <p class="text-[11px] font-medium tracking-wide text-muted-foreground uppercase">{{ g.title }}</p>
              <div class="flex">
                <Button v-if="g.kind === 'skill'" variant="ghost" size="icon-sm" class="size-7" :aria-label="t('claude.import.title')" :title="t('claude.import.title')" @click="importOpen = true">
                  <Download />
                </Button>
                <Button variant="ghost" size="icon-sm" class="size-7" :aria-label="t('claude.newOf', { kind: kindLabel(g.kind) })" @click="startNew(g.kind)">
                  <Plus />
                </Button>
              </div>
            </div>
            <TransitionGroup tag="div" name="fade" class="mt-1 space-y-0.5">
              <button
                v-for="f in byKind(g.kind)" :key="f.path" type="button" class="sf-file"
                :data-active="selected === f.path" @click="select(f.path)"
              >
                <component :is="kindIcon[f.kind]" class="sf-file-icon" />
                <span class="min-w-0 flex-1">
                  <span class="block truncate">{{ g.kind === 'command' ? '/' : '' }}{{ f.name }}</span>
                  <span v-if="f.description" class="block truncate text-xs text-muted-foreground">{{ f.description }}</span>
                </span>
                <span v-if="g.kind === 'skill' && skillFiles(f.name).length" class="shrink-0 rounded-full bg-muted px-1.5 text-[10px] text-muted-foreground tabular-nums">+{{ skillFiles(f.name).length }}</span>
              </button>
            </TransitionGroup>
            <!-- Folder of the selected skill: files other than SKILL.md -->
            <div v-if="g.kind === 'skill' && currentSkill" class="mt-1 ml-4 space-y-0.5 border-l pl-1.5">
              <p class="truncate px-1 font-mono text-[10px] text-muted-foreground">{{ currentSkill }}/</p>
              <button
                v-for="f in skillFiles(currentSkill)" :key="f.path" type="button" class="sf-file py-1 text-[13px]"
                :data-active="selected === f.path" @click="select(f.path)"
              >
                <File class="sf-file-icon size-3.5" />
                <span class="min-w-0 flex-1 truncate font-mono text-xs">{{ f.name.slice(currentSkill.length + 1) }}</span>
              </button>
              <button type="button" class="sf-file py-1 text-xs text-muted-foreground hover:text-foreground" @click="startNew('skill-file', currentSkill)">
                <FilePlus class="sf-file-icon size-3.5" /> {{ t('claude.addSkillFile') }}
              </button>
            </div>
            <button
              v-if="!byKind(g.kind).length" type="button"
              class="mt-1 w-full rounded-lg px-2 py-1.5 text-left text-xs text-muted-foreground transition-colors hover:bg-accent/60 hover:text-foreground"
              @click="startNew(g.kind)"
            >
              {{ g.hint }} · <span class="text-primary">{{ t('common.add') }}</span>
            </button>
          </div>
        </nav>

        <!-- Editor -->
        <section v-if="selected" class="flex min-w-0 flex-col">
          <div class="flex items-center gap-2 border-b px-3 py-2.5 sm:px-4">
            <Button v-if="!isDesktop" variant="ghost" size="icon-sm" :aria-label="t('claude.backToList')" @click="select(null)">
              <ArrowLeft />
            </Button>
            <div class="min-w-0 flex-1">
              <p class="flex items-center gap-2 truncate text-sm font-medium">
                {{ selectedFile?.kind === 'command' ? '/' : '' }}{{ selectedFile?.name }}
                <span v-if="dirty" class="size-1.5 shrink-0 rounded-full bg-warning" :title="t('claude.unsaved')" />
              </p>
              <p class="truncate font-mono text-[11px] text-muted-foreground">{{ selected }}</p>
            </div>
            <Button v-if="currentSkill" variant="ghost" size="sm" class="h-7 px-2 text-xs" @click="startNew('skill-file', currentSkill)">
              <FilePlus class="size-3.5" /> <span class="hidden lg:inline">{{ t('claude.addSkillFile') }}</span>
            </Button>
            <div v-if="!selectedFile?.binary" class="flex rounded-lg bg-muted p-0.5" role="tablist">
              <button
                v-for="m in (['edit', 'preview'] as const)" :key="m" type="button" role="tab" :aria-selected="mode === m"
                class="flex h-7 items-center gap-1.5 rounded-md px-2.5 text-xs font-medium text-muted-foreground transition-all aria-selected:bg-background aria-selected:text-foreground aria-selected:shadow-xs"
                @click="mode = m"
              >
                <PencilLine v-if="m === 'edit'" class="size-3.5" /><Eye v-else class="size-3.5" />
                <span class="hidden sm:inline">{{ m === 'edit' ? t('claude.edit') : t('claude.preview') }}</span>
              </button>
            </div>
          </div>

          <div class="relative flex-1">
            <div v-if="fileLoading" class="space-y-3 p-5">
              <Skeleton class="h-4 w-2/3" /><Skeleton class="h-4 w-full" /><Skeleton class="h-4 w-4/5" />
            </div>
            <div v-else-if="selectedFile?.binary" class="grid min-h-[200px] place-items-center p-6 text-center text-sm text-muted-foreground">
              {{ t('claude.binary', { size: Math.ceil((selectedFile.size ?? 0) / 1024) }) }}
            </div>
            <textarea
              v-else-if="mode === 'edit'"
              ref="textarea"
              v-model="content"
              spellcheck="false"
              :aria-label="t('claude.content')"
              class="block h-full min-h-[50dvh] w-full resize-none bg-transparent px-4 py-4 font-mono text-base leading-relaxed outline-none sm:px-5 sm:text-[13px] md:min-h-[440px]"
              @keydown.tab.exact="onTab"
            />
            <div v-else class="max-h-[640px] overflow-y-auto px-5 py-5 sm:px-6">
              <dl v-if="parsed.meta.length" class="mb-5 grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 rounded-lg border bg-muted/40 px-3 py-2.5 text-xs">
                <template v-for="[k, v] in parsed.meta" :key="k">
                  <dt class="font-mono text-muted-foreground">{{ k }}</dt>
                  <dd class="break-words">{{ v }}</dd>
                </template>
              </dl>
              <MarkdownDoc v-if="parsed.body.trim()" :source="parsed.body" />
              <p v-else class="text-sm text-muted-foreground">{{ t('claude.emptyFile') }}</p>
            </div>
          </div>

          <div class="flex items-center gap-2 border-t px-3 py-2.5 sm:px-4">
            <Button
              v-if="selectedFile?.kind !== 'doc' && selectedFile?.kind !== 'sub-doc'"
              variant="ghost" size="sm"
              :class="confirmDelete ? 'bg-destructive/10 text-destructive hover:bg-destructive/15 hover:text-destructive' : 'text-muted-foreground'"
              @click="remove"
            >
              <Trash2 /> {{ confirmDelete ? t('claude.confirmDelete') : selectedFile?.kind === 'skill' ? t('claude.deleteSkill') : t('common.delete') }}
            </Button>
            <p v-else class="text-xs text-muted-foreground">{{ t('claude.docOverwritten') }}</p>
            <div class="flex-1" />
            <Transition name="fade">
              <Button v-if="dirty" variant="ghost" size="sm" @click="content = original">{{ t('claude.revert') }}</Button>
            </Transition>
            <Button v-if="!selectedFile?.binary" size="sm" :disabled="!dirty || saving" @click="save">
              <LoaderCircle v-if="saving" class="animate-spin" />
              {{ t('common.save') }}
              <kbd class="ml-1 hidden rounded bg-primary-foreground/15 px-1 font-sans text-[10px] lg:inline">⌘S</kbd>
            </Button>
          </div>
        </section>

        <div v-else-if="isDesktop" class="grid place-items-center p-8 text-center">
          <div class="max-w-xs">
            <span class="mx-auto grid size-11 place-items-center rounded-2xl bg-brand-soft text-primary"><FolderCog class="size-5" /></span>
            <p class="mt-3 text-sm font-medium">{{ t('claude.pickTitle') }}</p>
            <p class="mt-1 text-xs text-muted-foreground">
              {{ t('claude.pickBody') }}
            </p>
          </div>
        </div>
      </div>
    </CardContent>
  </Card>

  <!-- New command / skill / agent -->
  <ResponsiveDialog
    v-model:open="newOpen"
    :title="newKind ? t('claude.newOf', { kind: kindLabel(newKind) }) : ''"
    :description="newKind ? t(`claude.newDesc.${newKind}`) : ''"
  >
    <form class="space-y-4 px-5 pb-6 sm:px-6" @submit.prevent="submitNew">
      <div class="space-y-2">
        <Label for="cf-name">{{ t('claude.name') }}</Label>
        <Input id="cf-name" v-model="newName" class="h-10 text-base sm:text-sm" :placeholder="newKind === 'command' ? t('claude.namePlaceholderCommand') : newKind === 'skill-file' ? 'scripts/run.sh' : t('claude.namePlaceholder')" autocomplete="off" />
        <p class="truncate font-mono text-xs text-muted-foreground">
          <template v-if="newSlug">{{ newPath }}</template>
          <template v-else>{{ t('claude.slugHint') }}</template>
        </p>
        <p v-if="newExists" class="text-xs text-destructive">{{ t('claude.exists') }}</p>
      </div>
      <div v-if="newKind !== 'skill-file'" class="space-y-2">
        <Label for="cf-desc">{{ t('claude.description') }} <span class="font-normal text-muted-foreground">({{ t('common.optional') }})</span></Label>
        <Input id="cf-desc" v-model="newDesc" class="h-10 text-base sm:text-sm" :placeholder="t('claude.descPlaceholder')" autocomplete="off" />
      </div>
      <p v-if="newKind === 'skill'" class="rounded-md bg-muted/60 px-2.5 py-1.5 text-xs text-muted-foreground">{{ t('claude.skillScope') }}</p>
      <div class="flex justify-end gap-2 pt-2">
        <Button type="button" variant="ghost" @click="newKind = null">{{ t('common.cancel') }}</Button>
        <Button type="submit" :disabled="!newSlug || newExists || creating">
          <LoaderCircle v-if="creating" class="animate-spin" /> {{ t('claude.create') }}
        </Button>
      </div>
    </form>
  </ResponsiveDialog>

  <SkillImportDialog v-model:open="importOpen" :project-id="pid" @imported="onImported" />

  <!-- Unsaved change -->
  <ResponsiveDialog v-model:open="leaveOpen" :title="t('claude.leaveTitle')" :description="t('claude.leaveDesc', { name: selectedFile?.name ?? '' })">
    <div class="flex flex-col-reverse gap-2 px-5 pb-6 sm:flex-row sm:justify-end sm:px-6">
      <Button variant="ghost" @click="pendingPath = undefined">{{ t('claude.leaveStay') }}</Button>
      <Button variant="outline" @click="leave(false)">{{ t('claude.leaveDiscard') }}</Button>
      <Button :disabled="saving" @click="leave(true)">{{ t('claude.leaveSave') }}</Button>
    </div>
  </ResponsiveDialog>
</template>

<style scoped>
@reference "@/style.css";

.sf-file {
  @apply flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left text-sm transition-colors hover:bg-accent/60 disabled:opacity-60;
}
.sf-file[data-active='true'] {
  @apply bg-brand-soft text-foreground;
}
.sf-file-icon {
  @apply size-4 shrink-0 text-muted-foreground;
}
.sf-file[data-active='true'] .sf-file-icon {
  @apply text-primary;
}
</style>
