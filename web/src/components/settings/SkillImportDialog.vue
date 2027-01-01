<script setup lang="ts">
// Skill import: puts a skill folder (SKILL.md + helper files), as in Claude Code, into the
// project's .claude/skills/<name>/ directory. The source can be a URL (GitHub
// folder / SKILL.md) or a folder on the computer. Nothing is written to global scope.
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { FolderUp, Link2, LoaderCircle, Sparkles } from 'lucide-vue-next'
import { api, ApiError, type ClaudeFile, type SkillCandidate } from '@/api'
import { t } from '@/i18n'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'

const props = defineProps<{ projectId: string }>()
const open = defineModel<boolean>('open', { default: false })
const emit = defineEmits<{ imported: [files: ClaudeFile[]] }>()

const source = ref<'url' | 'folder'>('url')
const url = ref('')
const name = ref('')
const busy = ref(false)
const candidates = ref<SkillCandidate[]>([])
const conflict = ref<string | null>(null)
const filter = ref('')

watch(open, v => {
  if (!v) return
  url.value = name.value = filter.value = ''
  candidates.value = []
  conflict.value = null
  folder.value = null
})

const shown = computed(() => {
  const f = filter.value.trim().toLowerCase()
  return f ? candidates.value.filter(c => c.path.toLowerCase().includes(f)) : candidates.value
})

async function importUrl(target = url.value, overwrite = false) {
  if (!target.trim() || busy.value) return
  busy.value = true
  conflict.value = null
  try {
    const res = await api.importSkill(props.projectId, target.trim(), { name: name.value.trim() || undefined, overwrite })
    if (res.status === 'choose') {
      candidates.value = res.candidates
      return
    }
    toast.success(t('claude.import.done', { name: res.name, n: res.files.length }))
    if (res.skipped.length) toast.warning(t('claude.import.skipped', { n: res.skipped.length }), { description: res.skipped.slice(0, 6).join(', ') })
    emit('imported', res.files)
    open.value = false
  } catch (e) {
    if (e instanceof ApiError && e.status === 409) conflict.value = target
    else toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}

// ---------- from folder ----------
type Picked = { root: string; files: File[] }
const folder = ref<Picked | null>(null)
const SEG = /^[A-Za-z0-9_][A-Za-z0-9_.-]{0,99}$/
const MAX_BYTES = 512 * 1024

function onPick(e: Event) {
  const list = [...((e.target as HTMLInputElement).files ?? [])]
  ;(e.target as HTMLInputElement).value = ''
  if (!list.length) return
  const root = list[0]!.webkitRelativePath.split('/')[0]!
  folder.value = { root, files: list }
  if (!list.some(f => f.webkitRelativePath === `${root}/SKILL.md`)) {
    toast.error(t('claude.import.noSkillMd'))
    folder.value = null
  }
}
/** Files to send: hidden files, folders deeper than 3 and large files are skipped */
const plan = computed(() => {
  if (!folder.value) return { ok: [] as { rel: string; file: File }[], skipped: [] as string[] }
  const ok: { rel: string; file: File }[] = []
  const skipped: string[] = []
  for (const file of folder.value.files) {
    const rel = file.webkitRelativePath.split('/').slice(1).join('/')
    const segs = rel.split('/')
    if (segs.length <= 3 && segs.every(x => SEG.test(x) && !x.includes('..')) && file.size <= MAX_BYTES) ok.push({ rel, file })
    else if (!segs.some(x => x.startsWith('.'))) skipped.push(rel)
  }
  return { ok: ok.slice(0, 100), skipped }
})

const frontmatterName = (md: string) => md.match(/^---\r?\n[\s\S]*?^name:\s*["']?([^"'\r\n]+)/m)?.[1]?.trim()
const slug = (s: string) => s.toLowerCase().replace(/[^a-z0-9_]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 64)

function isText(buf: ArrayBuffer): boolean {
  const b = new Uint8Array(buf.slice(0, 8192))
  if (b.includes(0)) return false
  try { new TextDecoder('utf-8', { fatal: true }).decode(b); return true } catch { return false }
}
function toBase64(buf: ArrayBuffer): string {
  let s = ''
  const b = new Uint8Array(buf)
  for (let i = 0; i < b.length; i += 0x8000) s += String.fromCharCode(...b.subarray(i, i + 0x8000))
  return btoa(s)
}

async function importFolder(overwrite = false) {
  if (!folder.value || busy.value) return
  busy.value = true
  conflict.value = null
  try {
    const md = await plan.value.ok.find(x => x.rel === 'SKILL.md')!.file.text()
    const skill = slug(name.value || frontmatterName(md) || folder.value.root)
    if (!skill) throw new Error(t('claude.import.noName'))
    const existing = (await api.claudeFiles(props.projectId)).files.some(f => f.kind === 'skill' && f.name === skill)
    if (existing && !overwrite) { conflict.value = 'folder'; return }
    if (existing) await api.deleteSkill(props.projectId, skill)
    const written: ClaudeFile[] = []
    for (const { rel, file } of plan.value.ok) {
      const buf = await file.arrayBuffer()
      const path = `.claude/skills/${skill}/${rel}`
      written.push(isText(buf)
        ? await api.writeClaudeFile(props.projectId, path, new TextDecoder().decode(buf), true)
        : await api.writeClaudeFile(props.projectId, path, toBase64(buf), true, 'base64'))
    }
    toast.success(t('claude.import.done', { name: skill, n: written.length }))
    emit('imported', written)
    open.value = false
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <ResponsiveDialog v-model:open="open" :title="t('claude.import.title')" :description="t('claude.import.desc')">
    <div class="space-y-3 px-5 pb-5 sm:px-6">
      <div class="flex rounded-md bg-muted p-0.5" role="tablist">
        <button
          v-for="m in (['url', 'folder'] as const)" :key="m" type="button" role="tab" :aria-selected="source === m"
          class="flex h-7 flex-1 items-center justify-center gap-1.5 rounded text-xs font-medium text-muted-foreground transition-all aria-selected:bg-background aria-selected:text-foreground aria-selected:shadow-xs"
          @click="source = m; conflict = null"
        >
          <Link2 v-if="m === 'url'" class="size-3.5" /><FolderUp v-else class="size-3.5" />
          {{ t(`claude.import.${m}`) }}
        </button>
      </div>

      <form v-if="source === 'url'" class="space-y-2" @submit.prevent="importUrl()">
        <Label for="si-url" class="text-xs">{{ t('claude.import.urlLabel') }}</Label>
        <Input id="si-url" v-model="url" class="h-9 font-mono text-base sm:text-xs" placeholder="https://github.com/anthropics/skills/tree/main/skills/pdf" autocomplete="off" @update:model-value="candidates = []" />
        <p class="text-[11px] text-muted-foreground">{{ t('claude.import.urlHint') }}</p>

        <!-- If the address contains more than one skill -->
        <div v-if="candidates.length" class="space-y-1.5">
          <div class="flex items-center gap-2">
            <p class="flex-1 text-xs font-medium">{{ t('claude.import.choose', { n: candidates.length }) }}</p>
            <Input v-if="candidates.length > 8" v-model="filter" class="h-7 w-36 text-xs" :placeholder="t('claude.import.filter')" />
          </div>
          <ul class="max-h-60 divide-y overflow-y-auto rounded-md border">
            <li v-for="c in shown" :key="c.path" class="flex items-center gap-2 px-2.5 py-1">
              <Sparkles class="size-3.5 shrink-0 text-muted-foreground" />
              <span class="min-w-0 flex-1">
                <span class="block truncate text-[13px]">{{ c.name }}</span>
                <span class="block truncate font-mono text-[10px] text-muted-foreground">{{ c.path }}</span>
              </span>
              <Button type="button" size="sm" variant="outline" class="h-6 px-2 text-xs" :disabled="busy" @click="importUrl(c.url)">{{ t('claude.import.add') }}</Button>
            </li>
          </ul>
        </div>
      </form>

      <div v-else class="space-y-2">
        <label class="flex cursor-pointer flex-col items-center gap-1 rounded-lg border border-dashed px-3 py-5 text-center transition-colors hover:bg-accent/40">
          <FolderUp class="size-5 text-muted-foreground" />
          <span class="text-[13px] font-medium">{{ folder ? folder.root : t('claude.import.pickFolder') }}</span>
          <span class="text-[11px] text-muted-foreground">
            {{ folder ? t('claude.import.folderSummary', { n: plan.ok.length, skipped: plan.skipped.length }) : t('claude.import.folderHint') }}
          </span>
          <input type="file" class="sr-only" webkitdirectory multiple @change="onPick">
        </label>
      </div>

      <div class="space-y-1">
        <Label for="si-name" class="text-xs">{{ t('claude.import.name') }} <span class="font-normal text-muted-foreground">({{ t('common.optional') }})</span></Label>
        <Input id="si-name" v-model="name" class="h-8 text-base sm:text-xs" :placeholder="t('claude.import.namePh')" autocomplete="off" />
      </div>
      <p class="rounded-md bg-muted/60 px-2.5 py-1.5 text-[11px] text-muted-foreground">{{ t('claude.skillScope') }}</p>

      <div v-if="conflict" class="flex items-center gap-2 rounded-md border border-warning/40 bg-warning/5 px-2.5 py-1.5 text-xs">
        <p class="flex-1">{{ t('claude.import.exists') }}</p>
        <Button size="sm" variant="outline" class="h-6 px-2 text-xs" :disabled="busy" @click="conflict === 'folder' ? importFolder(true) : importUrl(conflict!, true)">{{ t('claude.import.overwrite') }}</Button>
      </div>

      <div class="flex justify-end gap-2 pt-1">
        <Button type="button" variant="ghost" size="sm" @click="open = false">{{ t('common.cancel') }}</Button>
        <Button
          size="sm" :disabled="busy || (source === 'url' ? !url.trim() : !folder)"
          @click="source === 'url' ? importUrl() : importFolder()"
        >
          <LoaderCircle v-if="busy" class="animate-spin" /> {{ t('claude.import.submit') }}
        </Button>
      </div>
    </div>
  </ResponsiveDialog>
</template>
