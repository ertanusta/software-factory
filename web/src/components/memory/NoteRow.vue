<script setup lang="ts">
// One memory note: label, type, text (English, as is), files, source job, score details and menu
import { ref } from 'vue'
import { ChevronDown, ChevronRight, EllipsisVertical, Pencil, RotateCcw, Trash2, TriangleAlert } from 'lucide-vue-next'
import type { MemoryNote, ScorePart } from '@/api'
import { t } from '@/i18n'
import { KIND_TONE, STATUS_TONE, fileLabel, kindLabelKey, sourceLabel, statusLabelKey } from '@/lib/memory'
import { relativeTime } from '@/lib/format'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'

const props = defineProps<{
  note: MemoryNote
  projectId: string
  score?: number
  parts?: ScorePart[]
  warning?: string | null
  fromArchive?: boolean
  /** Edit/delete menu */
  editable?: boolean
  /** "Restore" button (retired notes) */
  restorable?: boolean
  /** Hide the source job link (inside job detail) */
  hideJob?: boolean
}>()
const emit = defineEmits<{ edit: [MemoryNote]; delete: [MemoryNote]; restore: [MemoryNote] }>()

const showParts = ref(false)
const fmt = (v: number) => (Math.round(v * 100) / 100).toString()
</script>

<template>
  <article class="space-y-1 px-3 py-2 text-xs">
    <div class="flex flex-wrap items-center gap-1.5">
      <span class="rounded bg-muted px-1.5 py-px font-mono text-[10px]">{{ note.label }}</span>
      <span class="rounded border px-1.5 py-px text-[10px]" :class="KIND_TONE[note.kind]">{{ t(kindLabelKey(note.kind)) }}</span>
      <span v-if="note.status !== 'active'" class="rounded border px-1.5 py-px text-[10px]" :class="STATUS_TONE[note.status]">{{ t(statusLabelKey(note.status)) }}</span>
      <span class="rounded border px-1.5 py-px text-[10px] text-muted-foreground">{{ t(`memory.origins.${note.origin}`) }}</span>
      <span v-if="note.sourceTainted" class="rounded border border-warning/40 bg-warning/10 px-1.5 py-px text-[10px] text-warning">{{ t('memory.fromExternalFeedback') }}</span>
      <span v-if="fromArchive" class="text-[10px] text-muted-foreground">{{ t('memory.search.fromArchive') }}</span>
      <span v-if="note.sourceRef" class="font-mono text-[10px] break-all text-muted-foreground">{{ sourceLabel(note.sourceRef) }}</span>
      <RouterLink
        v-if="note.jobId && note.jobKey && !hideJob" :to="{ path: `/projects/${projectId}/jobs`, query: { job: note.jobId } }"
        class="touch-area relative font-mono text-[10px] text-primary hover:underline" :title="t('memory.search.sourceJob')"
      >{{ note.jobKey }}</RouterLink>
      <span class="ml-auto flex items-center gap-1">
        <button
          v-if="score != null && parts?.length" type="button" class="flex items-center gap-0.5 text-[10px] text-muted-foreground tabular-nums hover:text-foreground"
          :aria-expanded="showParts" :title="t('memory.search.scoreDetail')" @click="showParts = !showParts"
        >
          <component :is="showParts ? ChevronDown : ChevronRight" class="size-3" />{{ t('memory.search.score', { s: fmt(score) }) }}
        </button>
        <Button v-if="restorable" variant="outline" size="sm" class="h-6 px-1.5 text-[11px]" @click="emit('restore', note)">
          <RotateCcw class="size-3" /> {{ t('memory.health.restore') }}
        </Button>
        <DropdownMenu v-if="editable">
          <DropdownMenuTrigger as-child>
            <Button variant="ghost" size="icon" class="size-6" :aria-label="t('memory.note.menu')"><EllipsisVertical class="size-3.5" /></Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" class="w-36">
            <DropdownMenuItem class="text-xs" @select="emit('edit', note)"><Pencil class="size-3" /> {{ t('memory.note.edit') }}</DropdownMenuItem>
            <DropdownMenuItem class="text-xs text-destructive" @select="emit('delete', note)"><Trash2 class="size-3" /> {{ t('memory.note.delete') }}</DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </span>
    </div>
    <p class="break-words whitespace-pre-wrap" lang="en">{{ note.text }}</p>
    <p v-if="warning" class="flex items-center gap-1 text-[11px] text-amber-700 dark:text-amber-400"><TriangleAlert class="size-3" /> {{ warning }}</p>
    <p v-if="note.files.length" class="flex flex-wrap gap-1">
      <span v-for="f in note.files" :key="f.repo + f.path" class="rounded bg-muted/60 px-1 font-mono text-[10px] break-all">{{ fileLabel(f) }}</span>
    </p>
    <p class="flex flex-wrap gap-x-2 text-[10px] text-muted-foreground">
      <span>{{ relativeTime(note.updatedAt) }}</span>
      <span v-if="note.shownCount">{{ t('memory.note.shown', { n: note.shownCount }) }}</span>
      <span v-if="note.usefulCount">{{ t('memory.note.useful', { n: note.usefulCount }) }}</span>
      <span v-if="note.irrelevantCount">{{ t('memory.note.irrelevant', { n: note.irrelevantCount }) }}</span>
      <span v-for="tag in note.tags" :key="tag" class="font-mono">#{{ tag }}</span>
    </p>
    <ul v-if="showParts && parts" class="ml-1 space-y-px border-l pl-2 text-[11px] text-muted-foreground">
      <li v-for="(p, i) in parts" :key="i" class="flex gap-2">
        <span class="min-w-28">{{ t(`memory.parts.${p.source}`) }}</span>
        <span class="font-mono tabular-nums">{{ p.source === 'kind' || p.source === 'age' || p.source === 'irrelevant' ? '×' : '+' }}{{ fmt(p.value) }}</span>
      </li>
    </ul>
  </article>
</template>
