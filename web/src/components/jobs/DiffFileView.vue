<script setup lang="ts">
// One file of the diff: lines, and notes under the line they belong to
import { computed, nextTick, ref } from 'vue'
import { ChevronDown, ChevronRight, MessageSquarePlus, Pencil, Trash2 } from 'lucide-vue-next'
import type { DiffFile, DiffLine, ReviewNote } from '@/api'
import { t } from '@/i18n'
import { anchor, locate, type DraftNote } from '@/lib/diff'
import { Button } from '@/components/ui/button'
import RevealText from '@/components/common/RevealText.vue'

const props = defineProps<{ repo: string; file: DiffFile; notes: DraftNote[] }>()
const emit = defineEmits<{ add: [note: ReviewNote]; change: [id: string, text: string]; remove: [id: string] }>()

/** Large files start closed */
const OPEN_LINES = 400
const lineCount = computed(() => props.file.hunks.reduce((n, h) => n + h.lines.length, 0))
const toggled = ref<boolean | null>(null)
const open = computed(() => toggled.value ?? (lineCount.value <= OPEN_LINES || props.notes.length > 0))

const selection = ref<{ hunk: number; from: number; to: number } | null>(null)
const text = ref('')
const editing = ref<string | null>(null)
const root = ref<HTMLElement | null>(null)

const placed = computed(() => {
  const at: Record<string, DraftNote[]> = {}
  const lost: DraftNote[] = []
  for (const n of props.notes) {
    const p = locate(n, props.file)
    if (p) (at[p.join(':')] ??= []).push(n)
    else lost.push(n)
  }
  return { at, lost }
})

const focusEditor = () => nextTick(() => root.value?.querySelector<HTMLTextAreaElement>('textarea')?.focus())

function pick(hunk: number, line: number, extend: boolean) {
  const s = selection.value
  if (extend && s?.hunk === hunk) {
    selection.value = { hunk, from: Math.min(s.from, line), to: Math.max(s.to, line) }
  } else {
    if (s?.hunk === hunk && s.from === line && s.to === line && !text.value.trim()) return cancel()
    selection.value = { hunk, from: line, to: line }
  }
  editing.value = null
  focusEditor()
}
function edit(n: DraftNote) {
  selection.value = null
  editing.value = n.id
  text.value = n.text
  focusEditor()
}
function cancel() {
  selection.value = null
  editing.value = null
  text.value = ''
}
function save() {
  const body = text.value.trim()
  if (!body) return
  const s = selection.value
  if (editing.value) emit('change', editing.value, body)
  else if (s) emit('add', { repo: props.repo, path: props.file.path, ...anchor(props.file.hunks[s.hunk]!.lines.slice(s.from, s.to + 1)), text: body })
  cancel()
}

const selected = (h: number, i: number) => !!selection.value && selection.value.hunk === h && i >= selection.value.from && i <= selection.value.to
const rowClass = (l: DiffLine) => (l.kind === 'add' ? 'bg-success/10' : l.kind === 'del' ? 'bg-destructive/10' : '')
const sign = { add: '+', del: '-', context: ' ' } as const
/** Only text with other than plain characters needs the check for invisible ones */
const plain = (s: string) => /^[\t\x20-\x7e]*$/.test(s)
const range = (n: ReviewNote) => (n.start === n.end ? `${n.start}` : `${n.start}–${n.end}`)
</script>

<template>
  <section ref="root" class="overflow-hidden rounded-lg border bg-card">
    <button type="button" class="flex w-full items-center gap-1.5 px-2 py-1.5 text-left text-xs hover:bg-accent/40" :aria-expanded="open" @click="toggled = !open">
      <component :is="open ? ChevronDown : ChevronRight" class="size-3.5 shrink-0 text-muted-foreground" />
      <span class="min-w-0 flex-1 truncate font-mono" :title="file.path"><RevealText :text="file.oldPath ? `${file.oldPath} → ${file.path}` : file.path" /></span>
      <span v-if="file.status !== 'modified'" class="shrink-0 rounded bg-muted px-1 text-[10px] text-muted-foreground">{{ t(`jobs.diff.status.${file.status}`) }}</span>
      <span v-if="notes.length" class="shrink-0 rounded-full bg-primary/15 px-1.5 text-[10px] text-primary tabular-nums">{{ t('jobs.diff.noteCount', { n: notes.length }, notes.length) }}</span>
      <span class="shrink-0 text-[11px] tabular-nums"><span class="text-success">+{{ file.added }}</span> <span class="text-destructive">−{{ file.removed }}</span></span>
    </button>

    <div v-if="open" class="border-t">
      <div v-for="n in placed.lost" :key="n.id" class="border-b px-2 py-1.5">
        <p class="text-[11px] text-warning">{{ t('jobs.diff.moved', { lines: range(n) }) }}</p>
        <div class="mt-0.5 flex items-start gap-1.5 text-xs">
          <p class="min-w-0 flex-1 break-words whitespace-pre-wrap">{{ n.text }}</p>
          <button type="button" class="text-muted-foreground hover:text-destructive" :aria-label="t('common.delete')" @click="emit('remove', n.id)"><Trash2 class="size-3.5" /></button>
        </div>
      </div>
      <p v-if="file.binary" class="px-3 py-2 text-[11px] text-muted-foreground">{{ t('jobs.diff.binary') }}</p>
      <p v-else-if="!file.hunks.length && !file.truncated" class="px-3 py-2 text-[11px] text-muted-foreground">{{ t('jobs.diff.noLines') }}</p>

      <div v-if="file.hunks.length" class="overflow-x-auto">
        <div class="min-w-max font-mono text-[11px] leading-[18px]">
          <template v-for="(h, hi) in file.hunks" :key="hi">
            <p class="bg-muted/60 px-2 text-[10px] text-muted-foreground" :class="hi > 0 && 'border-t'">@@ {{ h.header }}</p>
            <template v-for="(l, li) in h.lines" :key="li">
              <div class="group flex" :class="[rowClass(l), selected(hi, li) && 'ring-1 ring-primary/50 ring-inset']">
                <button
                  type="button" class="relative flex w-[76px] shrink-0 select-none text-[10px] text-muted-foreground/70 tabular-nums hover:bg-primary/15 hover:text-foreground"
                  :aria-label="t('jobs.diff.addNote', { line: l.new ?? l.old })" :title="t('jobs.diff.addNoteHint')" @click="pick(hi, li, $event.shiftKey)"
                >
                  <span class="w-8 text-right">{{ l.old }}</span><span class="w-8 text-right">{{ l.new }}</span>
                  <MessageSquarePlus class="absolute top-[3px] right-0 hidden size-3 text-primary group-hover:block" />
                </button>
                <span class="w-3 shrink-0 text-center text-muted-foreground select-none">{{ sign[l.kind] }}</span>
                <span class="pr-3 whitespace-pre"><template v-if="plain(l.text)">{{ l.text }}</template><RevealText v-else :text="l.text" /></span>
              </div>

              <!-- Notes and the editor stay in view while the code scrolls sideways -->
              <div v-for="n in placed.at[`${hi}:${li}`]" v-show="editing !== n.id" :key="n.id" class="sticky left-0 w-fit max-w-[min(100%,34rem)] py-1 pr-2 pl-2 font-sans">
                <div class="flex items-start gap-2 rounded-md border border-primary/30 bg-brand-soft px-2 py-1.5 text-xs">
                  <span class="shrink-0 font-mono text-[10px] text-muted-foreground">{{ range(n) }}</span>
                  <p class="min-w-0 flex-1 break-words whitespace-pre-wrap">{{ n.text }}</p>
                  <button type="button" class="text-muted-foreground hover:text-foreground" :aria-label="t('jobs.diff.edit')" @click="edit(n)"><Pencil class="size-3" /></button>
                  <button type="button" class="text-muted-foreground hover:text-destructive" :aria-label="t('common.delete')" @click="emit('remove', n.id)"><Trash2 class="size-3" /></button>
                </div>
              </div>
              <form
                v-if="(selection?.hunk === hi && selection.to === li) || placed.at[`${hi}:${li}`]?.some(n => n.id === editing)"
                class="sticky left-0 w-[min(100%,34rem)] max-w-[calc(100vw-3rem)] p-2 font-sans" @submit.prevent="save"
              >
                <textarea
                  v-model="text" rows="3" maxlength="4000" :placeholder="t('jobs.diff.placeholder')" :aria-label="t('jobs.diff.placeholder')"
                  class="w-full rounded-md border bg-background px-2 py-1.5 text-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/40"
                  @keydown.esc.stop.prevent="cancel" @keydown.meta.enter.prevent="save" @keydown.ctrl.enter.prevent="save"
                />
                <div class="mt-1 flex items-center justify-end gap-1.5">
                  <span class="mr-auto text-[10px] text-muted-foreground">{{ t('jobs.diff.rangeHint') }}</span>
                  <Button type="button" variant="ghost" size="sm" class="h-6 px-2 text-[11px]" @click="cancel">{{ t('common.cancel') }}</Button>
                  <Button type="submit" size="sm" class="h-6 px-2 text-[11px]" :disabled="!text.trim()">{{ t(editing ? 'common.save' : 'jobs.diff.saveNote') }}</Button>
                </div>
              </form>
            </template>
          </template>
        </div>
      </div>
      <p v-if="file.truncated" class="border-t px-3 py-1.5 text-[11px] text-warning">{{ t('jobs.diff.truncated') }}</p>
    </div>
  </section>
</template>
