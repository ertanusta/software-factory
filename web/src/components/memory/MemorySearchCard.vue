<script setup lang="ts">
// Memory search: text + file + type/status filters; results with score details. Add/edit/delete notes.
import { ref, watch } from 'vue'
import { watchDebounced } from '@vueuse/core'
import { toast } from 'vue-sonner'
import { Plus, Search } from 'lucide-vue-next'
import { api, type MemoryNote, type NoteKind, type NoteStatus, type ScoredNote } from '@/api'
import { t } from '@/i18n'
import { NOTE_KINDS, NOTE_STATUSES, kindLabelKey, statusLabelKey } from '@/lib/memory'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import NoteRow from './NoteRow.vue'
import NoteEditDialog from './NoteEditDialog.vue'
import ConfirmDialog from './ConfirmDialog.vue'

const props = defineProps<{ projectId: string }>()
const emit = defineEmits<{ changed: [] }>()

const q = ref('')
const files = ref('')
const kinds = ref<NoteKind[]>([])
const statuses = ref<NoteStatus[]>(['active', 'suspect'])
const results = ref<ScoredNote[]>([])
const loading = ref(true)

let seq = 0
async function load() {
  const my = ++seq
  loading.value = true
  try {
    const r = await api.memorySearch(props.projectId, {
      q: q.value, files: files.value.split(',').map(s => s.trim()).filter(Boolean), kinds: kinds.value, status: statuses.value,
    })
    if (my === seq) results.value = r
  } catch (e) {
    if (my === seq) toast.error((e as Error).message)
  } finally {
    if (my === seq) loading.value = false
  }
}
watchDebounced([q, files], load, { debounce: 300 })
watch([kinds, statuses], load, { deep: true })
watch(() => props.projectId, load, { immediate: true })

function toggle<T>(list: T[], v: T): T[] {
  return list.includes(v) ? list.filter(x => x !== v) : [...list, v]
}

const editing = ref<MemoryNote | null>(null)
const editOpen = ref(false)
function openNew() { editing.value = null; editOpen.value = true }
function openEdit(n: MemoryNote) { editing.value = n; editOpen.value = true }
function onSaved() { load(); emit('changed') }

const deleting = ref<MemoryNote | null>(null)
const deleteOpen = ref(false)
const busy = ref(false)
function askDelete(n: MemoryNote) { deleting.value = n; deleteOpen.value = true }
async function doDelete() {
  if (!deleting.value) return
  busy.value = true
  try {
    await api.deleteNote(props.projectId, deleting.value.id)
    toast.success(t('memory.note.deleted'))
    deleteOpen.value = false
    load()
    emit('changed')
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}

const chip = (on: boolean) => on ? 'border-primary bg-primary/10 text-foreground' : 'text-muted-foreground hover:text-foreground'
defineExpose({ reload: load })
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <div class="space-y-2 border-b px-3 py-2.5 sm:px-4">
      <div class="flex items-center gap-2">
        <h2 class="text-sm font-semibold">{{ t('memory.search.title') }}</h2>
        <span class="text-[11px] text-muted-foreground tabular-nums">{{ t('memory.search.results', { n: results.length }) }}</span>
        <Button size="sm" class="ml-auto h-7 px-2 text-xs" @click="openNew"><Plus class="size-3.5" /> {{ t('memory.note.add') }}</Button>
      </div>
      <div class="grid gap-2 sm:grid-cols-[2fr_1fr]">
        <div class="relative">
          <Search class="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-muted-foreground" />
          <Input v-model="q" class="h-8 pl-7 text-xs" :placeholder="t('memory.search.placeholder')" :aria-label="t('memory.search.title')" />
        </div>
        <Input v-model="files" class="h-8 font-mono text-xs" :placeholder="t('memory.search.filesPlaceholder')" :aria-label="t('memory.search.files')" />
      </div>
      <div class="flex flex-wrap items-center gap-1">
        <span class="mr-1 text-[11px] text-muted-foreground">{{ t('memory.search.kinds') }}</span>
        <button
          v-for="k in NOTE_KINDS" :key="k" type="button" class="h-6 rounded-full border px-2 text-[11px]" :class="chip(kinds.includes(k))"
          :aria-pressed="kinds.includes(k)" @click="kinds = toggle(kinds, k)"
        >{{ t(kindLabelKey(k)) }}</button>
        <span class="mx-1 h-4 w-px bg-border" />
        <span class="mr-1 text-[11px] text-muted-foreground">{{ t('memory.search.statuses') }}</span>
        <button
          v-for="s in NOTE_STATUSES" :key="s" type="button" class="h-6 rounded-full border px-2 text-[11px]" :class="chip(statuses.includes(s))"
          :aria-pressed="statuses.includes(s)" @click="statuses = toggle(statuses, s)"
        >{{ t(statusLabelKey(s)) }}</button>
      </div>
    </div>
    <div v-if="loading && !results.length" class="space-y-2 p-3"><Skeleton class="h-12 w-full" /><Skeleton class="h-12 w-full" /></div>
    <p v-else-if="!results.length" class="px-4 py-4 text-xs text-muted-foreground">{{ q || files ? t('memory.search.empty') : t('memory.search.emptyAll') }}</p>
    <div v-else class="divide-y" :class="loading && 'opacity-70'">
      <NoteRow
        v-for="r in results" :key="r.note.id" :note="r.note" :project-id="projectId" :score="r.score" :parts="r.parts"
        :warning="r.warning" :from-archive="r.fromArchive" editable @edit="openEdit" @delete="askDelete"
      />
    </div>
  </Card>
  <NoteEditDialog v-model:open="editOpen" :project-id="projectId" :note="editing" @saved="onSaved" />
  <ConfirmDialog
    v-model:open="deleteOpen" destructive :busy="busy" :action="t('memory.note.delete')"
    :title="t('memory.note.deleteTitle', { label: deleting?.label ?? '' })" :description="t('memory.note.deleteDesc')" @confirm="doDelete"
  />
</template>
