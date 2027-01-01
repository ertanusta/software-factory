<script setup lang="ts">
// Note proposals from the project: approve / edit / discard; agents don't see them until approved
import { ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Check, Pencil, Trash2 } from 'lucide-vue-next'
import { api, type NotePatch, type SeedProposal } from '@/api'
import { t } from '@/i18n'
import { KIND_TONE, SEED_KINDS, fileLabel, kindLabelKey, sourceLabel } from '@/lib/memory'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import ConfirmDialog from './ConfirmDialog.vue'
import NoteEditDialog from './NoteEditDialog.vue'

const props = defineProps<{ projectId: string }>()
const emit = defineEmits<{ changed: [] }>()
const items = ref<SeedProposal[]>([])
const busy = ref(false)

async function load() {
  try {
    items.value = await api.seedProposals(props.projectId)
  } catch (e) {
    toast.error((e as Error).message)
  }
}
watch(() => props.projectId, load, { immediate: true })

type Action = 'approve' | 'discard'
async function decide(p: SeedProposal, action: Action) {
  busy.value = true
  try {
    await api.decideSeed(props.projectId, p.id, action)
    toast.success(t(action === 'approve' ? 'memory.seed.approved' : 'memory.seed.discarded', { n: 1 }))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    await load()
    emit('changed')
    busy.value = false
  }
}

const bulkAction = ref<Action>('approve')
const bulkOpen = ref(false)
function askBulk(a: Action) { bulkAction.value = a; bulkOpen.value = true }
async function bulk() {
  busy.value = true
  try {
    // Only the ones on screen; new proposals that arrived meanwhile wait
    const r = await api.bulkSeed(props.projectId, bulkAction.value, items.value.map(i => i.id))
    toast.success(t(bulkAction.value === 'approve' ? 'memory.seed.approved' : 'memory.seed.discarded', { n: r.applied }))
    bulkOpen.value = false
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    await load()
    emit('changed')
    busy.value = false
  }
}

const target = ref<SeedProposal | null>(null)
const editOpen = ref(false)
function askEdit(p: SeedProposal) { target.value = p; editOpen.value = true }
async function saveEdit(body: NotePatch, approve: boolean) {
  const p = target.value!
  await api.updateSeed(props.projectId, p.id, body)
  if (approve) await decide(p, 'approve')
  else {
    toast.success(t('memory.note.saved'))
    await load()
  }
}
</script>

<template>
  <Card v-if="items.length" class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <div class="flex flex-wrap items-center gap-1.5 border-b px-3 py-2.5 sm:px-4">
      <div class="min-w-0 flex-1 basis-60">
        <h2 class="text-sm font-semibold">{{ t('memory.seed.proposals') }} <span class="font-normal text-muted-foreground tabular-nums">{{ items.length }}</span></h2>
        <p class="text-[11px] text-muted-foreground">{{ t('memory.seed.proposalsDesc') }}</p>
      </div>
      <Button variant="ghost" size="sm" class="h-7 px-2 text-xs text-destructive" :disabled="busy" @click="askBulk('discard')"><Trash2 class="size-3" /> {{ t('memory.seed.discardAll') }}</Button>
      <Button size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="askBulk('approve')"><Check class="size-3" /> {{ t('memory.seed.approveAll') }}</Button>
    </div>
    <ul class="divide-y">
      <li v-for="p in items" :key="p.id" class="space-y-1 px-3 py-2 text-xs sm:px-4">
        <div class="flex flex-wrap items-center gap-1.5">
          <span class="rounded bg-muted px-1.5 py-px font-mono text-[10px]">{{ p.label }}</span>
          <span class="rounded border px-1.5 py-px text-[10px]" :class="KIND_TONE[p.kind]">{{ t(kindLabelKey(p.kind)) }}</span>
          <span v-if="p.sourceTainted" class="rounded border border-warning/40 bg-warning/10 px-1.5 py-px text-[10px] text-warning">{{ t('memory.fromExternalFeedback') }}</span>
          <span class="font-mono text-[10px] break-all text-muted-foreground">{{ sourceLabel(p.sourceRef) }}</span>
          <span v-if="p.replaces" class="text-[10px] text-muted-foreground">{{ t('memory.seed.replaces', { label: `M-${p.replaces}` }) }}</span>
          <span class="ml-auto flex gap-1">
            <Button variant="ghost" size="sm" class="h-6 px-1.5 text-[11px] text-destructive" :disabled="busy" @click="decide(p, 'discard')"><Trash2 class="size-3" /> {{ t('memory.seed.discard') }}</Button>
            <Button variant="outline" size="sm" class="h-6 px-1.5 text-[11px]" :disabled="busy" @click="askEdit(p)"><Pencil class="size-3" /> {{ t('memory.note.edit') }}</Button>
            <Button size="sm" class="h-6 px-1.5 text-[11px]" :disabled="busy" @click="decide(p, 'approve')"><Check class="size-3" /> {{ t('memory.seed.approve') }}</Button>
          </span>
        </div>
        <p class="break-words whitespace-pre-wrap" lang="en">{{ p.text }}</p>
        <p v-if="p.files.length || p.tags.length" class="flex flex-wrap gap-1 text-[10px] text-muted-foreground">
          <span v-for="f in p.files" :key="f.repo + f.path" class="rounded bg-muted/60 px-1 font-mono break-all">{{ fileLabel(f) }}</span>
          <span v-for="tag in p.tags" :key="tag" class="font-mono">#{{ tag }}</span>
        </p>
      </li>
    </ul>
  </Card>
  <ConfirmDialog
    v-model:open="bulkOpen" :destructive="bulkAction === 'discard'" :busy="busy" :action="t(bulkAction === 'approve' ? 'memory.seed.approveAll' : 'memory.seed.discardAll')"
    :title="t(bulkAction === 'approve' ? 'memory.seed.approveAllTitle' : 'memory.seed.discardAllTitle', { n: items.length })"
    :description="t(bulkAction === 'approve' ? 'memory.seed.approveAllDesc' : 'memory.seed.discardAllDesc')" @confirm="bulk"
  />
  <NoteEditDialog v-model:open="editOpen" :project-id="projectId" :note="target" :kinds="SEED_KINDS" :submit="saveEdit" />
</template>
