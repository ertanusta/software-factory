<script setup lang="ts">
// Rule proposals: turn into a rule / keep as note / delete; below, accepted rules and undo
import { ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Check, NotebookPen, Trash2, Undo2 } from 'lucide-vue-next'
import { api, type MemoryNote, type MemoryProposals, type ProposalAction } from '@/api'
import { t } from '@/i18n'
import { formatDate } from '@/lib/format'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import NoteRow from './NoteRow.vue'
import ConfirmDialog from './ConfirmDialog.vue'

const props = defineProps<{ projectId: string }>()
const emit = defineEmits<{ changed: [] }>()
const data = ref<MemoryProposals | null>(null)
const busy = ref<number | null>(null)

async function load() {
  try {
    data.value = await api.memoryProposals(props.projectId)
  } catch (e) {
    toast.error((e as Error).message)
  }
}
watch(() => props.projectId, load, { immediate: true })

const DONE_KEY: Record<ProposalAction, string> = { accept: 'memory.proposals.accepted', keep: 'memory.proposals.kept', dismiss: 'memory.proposals.dismissed' }
async function decide(n: MemoryNote, action: ProposalAction) {
  busy.value = n.id
  try {
    await api.decideProposal(props.projectId, n.id, action)
    toast.success(t(DONE_KEY[action]))
    dismissOpen.value = false
    await load()
    emit('changed')
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = null
  }
}

const target = ref<MemoryNote | null>(null)
const dismissOpen = ref(false)
const undoOpen = ref(false)
function askDismiss(n: MemoryNote) { target.value = n; dismissOpen.value = true }
function askUndo(n: MemoryNote) { target.value = n; undoOpen.value = true }

async function undo() {
  const n = target.value
  if (!n) return
  busy.value = n.id
  try {
    const r = await api.undoRule(props.projectId, n.id)
    if (r.ruleRemoved) toast.success(t('memory.proposals.undone'))
    else toast.warning(t('memory.proposals.notFound'))
    undoOpen.value = false
    await load()
    emit('changed')
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = null
  }
}
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <div class="border-b px-3 py-2.5 sm:px-4">
      <h2 class="text-sm font-semibold">{{ t('memory.proposals.title') }}</h2>
      <p class="text-[11px] text-muted-foreground">{{ t('memory.proposals.desc') }}</p>
    </div>
    <div v-if="!data" class="space-y-2 p-3"><Skeleton class="h-16 w-full" /></div>
    <template v-else>
      <p v-if="!data.open.length" class="px-3 py-3 text-xs text-muted-foreground sm:px-4">{{ t('memory.proposals.empty') }}</p>
      <div v-else class="divide-y">
        <div v-for="p in data.open" :key="p.note.id">
          <NoteRow :note="p.note" :project-id="projectId" />
          <div class="flex flex-wrap justify-end gap-1.5 px-3 pb-2">
            <Button variant="ghost" size="sm" class="h-7 px-2 text-xs text-destructive" :disabled="busy === p.note.id" @click="askDismiss(p.note)">
              <Trash2 class="size-3" /> {{ t('memory.proposals.dismiss') }}
            </Button>
            <Button variant="outline" size="sm" class="h-7 px-2 text-xs" :disabled="busy === p.note.id" @click="decide(p.note, 'keep')">
              <NotebookPen class="size-3" /> {{ t('memory.proposals.keep') }}
            </Button>
            <Button size="sm" class="h-7 px-2 text-xs" :disabled="busy === p.note.id" @click="decide(p.note, 'accept')">
              <Check class="size-3" /> {{ t('memory.proposals.accept') }}
            </Button>
          </div>
        </div>
      </div>
      <h3 class="border-t px-3 pt-2 text-xs font-medium sm:px-4">{{ t('memory.proposals.acceptedTitle') }}</h3>
      <p v-if="!data.accepted.length" class="px-3 py-2 text-xs text-muted-foreground sm:px-4">{{ t('memory.proposals.acceptedEmpty') }}</p>
      <ul v-else class="divide-y pb-1">
        <li v-for="p in data.accepted" :key="p.note.id" class="flex items-start gap-2 px-3 py-1.5 text-xs sm:px-4">
          <span class="mt-px rounded bg-muted px-1.5 py-px font-mono text-[10px]">{{ p.note.label }}</span>
          <span class="min-w-0 flex-1 break-words" lang="en">{{ p.note.text }}</span>
          <span class="shrink-0 text-[10px] text-muted-foreground">{{ formatDate(p.at) }}</span>
          <Button variant="ghost" size="sm" class="h-6 shrink-0 px-1.5 text-[11px]" :disabled="busy === p.note.id" @click="askUndo(p.note)">
            <Undo2 class="size-3" /> {{ t('memory.proposals.undo') }}
          </Button>
        </li>
      </ul>
    </template>
  </Card>
  <ConfirmDialog
    v-model:open="dismissOpen" destructive :busy="busy != null" :action="t('memory.proposals.dismiss')"
    :title="t('memory.proposals.dismissTitle', { label: target?.label ?? '' })" :description="t('memory.proposals.dismissDesc')"
    @confirm="target && decide(target, 'dismiss')"
  />
  <ConfirmDialog
    v-model:open="undoOpen" :busy="busy != null" :action="t('memory.proposals.undo')"
    :title="t('memory.proposals.undoTitle', { label: target?.label ?? '' })" :description="t('memory.proposals.undoDesc')" @confirm="undo"
  />
</template>
