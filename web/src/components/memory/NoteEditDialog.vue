<script setup lang="ts">
// Add/edit a note: type, text (character counter), tags, files
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { api, type MemoryNote, type NoteFile, type NoteKind, type NotePatch } from '@/api'
import { t } from '@/i18n'
import { KIND_LIMIT, NOTE_KINDS, fileLabel, kindLabelKey } from '@/lib/memory'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'

const props = defineProps<{
  projectId: string
  note?: Pick<MemoryNote, 'id' | 'label' | 'kind' | 'text' | 'tags' | 'files'> | null
  jobId?: string
  kinds?: NoteKind[]
  /** Note proposal: the parent does the save and the "Edit and approve" button is shown */
  submit?: (body: NotePatch, approve: boolean) => Promise<void>
}>()
const emit = defineEmits<{ saved: [MemoryNote] }>()
const open = defineModel<boolean>('open', { default: false })

const kind = ref<NoteKind>('pitfall')
const text = ref('')
const tags = ref('')
const files = ref('')
const busy = ref(false)

watch(open, (o) => {
  if (!o) return
  const n = props.note
  kind.value = n?.kind ?? 'pitfall'
  text.value = n?.text ?? ''
  tags.value = n?.tags.join(', ') ?? ''
  files.value = n?.files.map(fileLabel).join('\n') ?? ''
})

const limit = computed(() => KIND_LIMIT[kind.value])
const count = computed(() => text.value.trim().length)
const tooLong = computed(() => count.value > limit.value)

function parseFiles(): NoteFile[] {
  return files.value.split('\n').map(l => l.trim()).filter(Boolean).map((l) => {
    const i = l.indexOf(':')
    return i > 0 ? { repo: l.slice(0, i), path: l.slice(i + 1) } : { repo: '.', path: l }
  })
}

async function save(approve = false) {
  const body = { kind: kind.value, text: text.value.trim(), tags: tags.value.split(',').map(s => s.trim()).filter(Boolean), files: parseFiles() }
  busy.value = true
  try {
    if (props.submit) {
      await props.submit(body, approve)
      open.value = false
      return
    }
    const saved = props.note
      ? await api.updateNote(props.projectId, props.note.id, body)
      : await api.createNote(props.projectId, { ...body, jobId: props.jobId })
    toast.success(t(props.note ? 'memory.note.saved' : 'memory.note.created'))
    emit('saved', saved)
    open.value = false
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <ResponsiveDialog v-model:open="open" :title="note ? t('memory.note.editTitle', { label: note.label }) : t('memory.note.newTitle')">
    <form class="space-y-3 overflow-y-auto px-5 pb-5 sm:px-6" @submit.prevent="save()">
      <label class="block">
        <span class="field-label">{{ t('memory.note.kind') }}</span>
        <select v-model="kind" class="mt-1 h-8 w-full rounded-md border bg-transparent px-2 text-xs">
          <option v-for="k in kinds ?? NOTE_KINDS" :key="k" :value="k">{{ t(kindLabelKey(k)) }}</option>
        </select>
      </label>
      <label class="block">
        <span class="flex items-center justify-between">
          <span class="field-label">{{ t('memory.note.text') }}</span>
          <span class="text-[11px] tabular-nums" :class="tooLong ? 'text-destructive' : 'text-muted-foreground'">{{ count }}/{{ limit }}</span>
        </span>
        <textarea
          v-model="text" rows="5" lang="en" spellcheck="true" required
          class="mt-1 w-full resize-y rounded-md border bg-transparent px-2.5 py-1.5 text-xs outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50"
          :aria-invalid="tooLong"
        />
        <span class="text-[11px]" :class="tooLong ? 'text-destructive' : 'text-muted-foreground'">{{ tooLong ? t('memory.note.tooLong') : t('memory.note.textHint') }}</span>
      </label>
      <label class="block">
        <span class="field-label">{{ t('memory.note.tags') }}</span>
        <Input v-model="tags" class="mt-1 h-8 font-mono text-xs" placeholder="refund, csv" />
        <span class="text-[11px] text-muted-foreground">{{ t('memory.note.tagsHint') }}</span>
      </label>
      <label class="block">
        <span class="field-label">{{ t('memory.note.files') }}</span>
        <textarea
          v-model="files" rows="2" spellcheck="false"
          class="mt-1 w-full resize-y rounded-md border bg-transparent px-2.5 py-1.5 font-mono text-xs outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50"
        />
        <span class="text-[11px] text-muted-foreground">{{ t('memory.note.filesHint') }}</span>
      </label>
      <div class="flex justify-end gap-2">
        <Button type="button" variant="ghost" size="sm" class="h-8" @click="open = false">{{ t('common.cancel') }}</Button>
        <Button type="submit" size="sm" class="h-8" :variant="submit ? 'outline' : 'default'" :disabled="busy || !count || tooLong">{{ t('common.save') }}</Button>
        <Button v-if="submit" type="button" size="sm" class="h-8" :disabled="busy || !count || tooLong" @click="save(true)">{{ t('memory.seed.saveApprove') }}</Button>
      </div>
    </form>
  </ResponsiveDialog>
</template>
