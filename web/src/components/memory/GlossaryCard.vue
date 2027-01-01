<script setup lang="ts">
// Glossary: term / English / note / source; inline edit, add, delete
import { ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Check, Pencil, Plus, Trash2, X } from 'lucide-vue-next'
import { api, type MemoryTerm, type TermInput } from '@/api'
import { t } from '@/i18n'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import ConfirmDialog from './ConfirmDialog.vue'

const props = defineProps<{ projectId: string }>()
const terms = ref<MemoryTerm[] | null>(null)
const editing = ref<number | 'new' | null>(null)
const form = ref<TermInput>({ term: '', english: '', note: '' })
const busy = ref(false)

async function load() {
  try {
    terms.value = await api.memoryGlossary(props.projectId)
  } catch (e) {
    toast.error((e as Error).message)
  }
}
watch(() => props.projectId, load, { immediate: true })

function startNew() { form.value = { term: '', english: '', note: '' }; editing.value = 'new' }
function startEdit(x: MemoryTerm) { form.value = { term: x.term, english: x.english, note: x.note }; editing.value = x.id }

async function save() {
  busy.value = true
  try {
    if (editing.value === 'new') await api.createTerm(props.projectId, form.value)
    else if (editing.value != null) await api.updateTerm(props.projectId, editing.value, form.value)
    toast.success(t('memory.glossary.saved'))
    editing.value = null
    await load()
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}

const deleting = ref<MemoryTerm | null>(null)
const deleteOpen = ref(false)
function askDelete(x: MemoryTerm) { deleting.value = x; deleteOpen.value = true }
async function doDelete() {
  if (!deleting.value) return
  busy.value = true
  try {
    await api.deleteTerm(props.projectId, deleting.value.id)
    toast.success(t('memory.glossary.deleted'))
    deleteOpen.value = false
    await load()
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <div class="flex items-start gap-2 border-b px-3 py-2.5 sm:px-4">
      <div class="min-w-0 flex-1">
        <h2 class="text-sm font-semibold">{{ t('memory.glossary.title') }}</h2>
        <p class="text-[11px] text-muted-foreground">{{ t('memory.glossary.desc') }}</p>
      </div>
      <Button size="sm" class="h-7 shrink-0 px-2 text-xs" :disabled="editing === 'new'" @click="startNew"><Plus class="size-3.5" /> {{ t('memory.glossary.add') }}</Button>
    </div>
    <div v-if="!terms" class="p-3"><Skeleton class="h-16 w-full" /></div>
    <div v-else class="overflow-x-auto">
      <table class="w-full text-xs">
        <thead class="border-b text-left text-[11px] text-muted-foreground">
          <tr>
            <th class="px-3 py-1.5 font-medium">{{ t('memory.glossary.term') }}</th>
            <th class="px-2 py-1.5 font-medium">{{ t('memory.glossary.english') }}</th>
            <th class="px-2 py-1.5 font-medium">{{ t('memory.glossary.note') }}</th>
            <th class="px-2 py-1.5 font-medium">{{ t('memory.glossary.origin') }}</th>
            <th class="w-16" />
          </tr>
        </thead>
        <tbody class="divide-y">
          <tr v-if="editing === 'new'">
            <td class="px-3 py-1"><Input v-model="form.term" class="h-7 text-xs" maxlength="60" :aria-label="t('memory.glossary.term')" /></td>
            <td class="px-2 py-1"><Input v-model="form.english" class="h-7 text-xs" maxlength="80" :aria-label="t('memory.glossary.english')" /></td>
            <td class="px-2 py-1"><Input v-model="form.note" class="h-7 text-xs" maxlength="200" :aria-label="t('memory.glossary.note')" /></td>
            <td />
            <td class="px-2 py-1 text-right whitespace-nowrap">
              <Button variant="ghost" size="icon" class="size-6" :disabled="busy || !form.term.trim() || !form.english.trim()" :aria-label="t('common.save')" @click="save"><Check class="size-3.5" /></Button>
              <Button variant="ghost" size="icon" class="size-6" :aria-label="t('common.cancel')" @click="editing = null"><X class="size-3.5" /></Button>
            </td>
          </tr>
          <tr v-if="!terms.length && editing !== 'new'"><td colspan="5" class="px-3 py-3 text-muted-foreground">{{ t('memory.glossary.empty') }}</td></tr>
          <tr v-for="x in terms" :key="x.id">
            <template v-if="editing === x.id">
              <td class="px-3 py-1"><Input v-model="form.term" class="h-7 text-xs" maxlength="60" :aria-label="t('memory.glossary.term')" /></td>
              <td class="px-2 py-1"><Input v-model="form.english" class="h-7 text-xs" maxlength="80" :aria-label="t('memory.glossary.english')" /></td>
              <td class="px-2 py-1"><Input v-model="form.note" class="h-7 text-xs" maxlength="200" :aria-label="t('memory.glossary.note')" /></td>
              <td class="px-2 py-1 text-muted-foreground">{{ t(`memory.origins.${x.origin}`) }}</td>
              <td class="px-2 py-1 text-right whitespace-nowrap">
                <Button variant="ghost" size="icon" class="size-6" :disabled="busy || !form.term.trim() || !form.english.trim()" :aria-label="t('common.save')" @click="save"><Check class="size-3.5" /></Button>
                <Button variant="ghost" size="icon" class="size-6" :aria-label="t('common.cancel')" @click="editing = null"><X class="size-3.5" /></Button>
              </td>
            </template>
            <template v-else>
              <td class="px-3 py-1.5 font-medium">{{ x.term }}</td>
              <td class="px-2 py-1.5" lang="en">{{ x.english }}</td>
              <td class="px-2 py-1.5 text-muted-foreground">{{ x.note }}</td>
              <td class="px-2 py-1.5"><span class="rounded border px-1.5 py-px text-[10px] text-muted-foreground">{{ t(`memory.origins.${x.origin}`) }}</span></td>
              <td class="px-2 py-1 text-right whitespace-nowrap">
                <Button variant="ghost" size="icon" class="size-6" :aria-label="t('memory.note.edit')" @click="startEdit(x)"><Pencil class="size-3" /></Button>
                <Button variant="ghost" size="icon" class="size-6 text-destructive" :aria-label="t('common.delete')" @click="askDelete(x)"><Trash2 class="size-3" /></Button>
              </td>
            </template>
          </tr>
        </tbody>
      </table>
    </div>
  </Card>
  <ConfirmDialog
    v-model:open="deleteOpen" destructive :busy="busy" :action="t('common.delete')"
    :title="t('memory.glossary.deleteTitle', { term: deleting?.term ?? '' })" @confirm="doDelete"
  />
</template>
