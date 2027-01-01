<script setup lang="ts">
// Editor for a single file in the context budget card.
// Project files are written with the existing `.claude` file API, auto-memory files with the memory
// API that takes a backup; global `~/.claude` files are read-only (SF doesn't write to global ~/.claude).
import { t } from '@/i18n'
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Info, LoaderCircle, TriangleAlert } from 'lucide-vue-next'
import { api, type BudgetItem } from '@/api'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'

const props = defineProps<{ projectId: string; item: BudgetItem | null }>()
const open = defineModel<boolean>('open', { default: false })
const emit = defineEmits<{ saved: [] }>()

/** Start of the marker line in `agent/managed.rs`: if present, SF overwrites the file on the next sync */
const MANAGED_MARKER = '<!-- managed by Software Factory'

const content = ref('')
const original = ref('')
const loading = ref(false)
const loadError = ref('')
const saving = ref(false)
const confirmDiscard = ref(false)

const readOnly = computed(() => props.item?.source === 'global')
const memoryName = computed(() => props.item?.source === 'auto-memory' ? props.item.path.replace(/^memory\//, '') : null)
const dirty = computed(() => !readOnly.value && content.value !== original.value)
const managed = computed(() => props.item?.source === 'project' && original.value.includes(MANAGED_MARKER))
const markerKept = computed(() => content.value.includes(MANAGED_MARKER))

async function load() {
  const it = props.item
  if (!it) return
  loading.value = true
  loadError.value = ''
  confirmDiscard.value = false
  content.value = original.value = ''
  try {
    const res = it.source === 'global'
      ? await api.readGlobalFile(it.path)
      : memoryName.value !== null
        ? await api.readMemoryFile(props.projectId, memoryName.value)
        : await api.readClaudeFile(props.projectId, it.path)
    content.value = original.value = res.content
  } catch (e) {
    loadError.value = (e as Error).message
  } finally {
    loading.value = false
  }
}
watch(() => [open.value, props.item?.path] as const, ([o]) => { if (o) load() }, { immediate: true })

// Ask before closing while there are unsaved changes
const dialogOpen = computed({
  get: () => open.value,
  set: (v) => {
    if (!v && dirty.value && !saving.value) { confirmDiscard.value = true; return }
    open.value = v
  },
})
function discard() {
  confirmDiscard.value = false
  content.value = original.value
  open.value = false
}

async function save() {
  const it = props.item
  if (!it || readOnly.value || !dirty.value || saving.value) return
  saving.value = true
  try {
    if (memoryName.value !== null) {
      const res = await api.writeMemoryFile(props.projectId, memoryName.value, content.value, original.value)
      toast.success(t('budget.editor.saved', { path: it.path }), { description: t('budget.editor.backupAt', { path: res.backup }) })
    } else {
      await api.writeClaudeFile(props.projectId, it.path, content.value)
      toast.success(t('budget.editor.saved', { path: it.path }))
    }
    original.value = content.value
    emit('saved')
    open.value = false
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    saving.value = false
  }
}

function onKeydown(e: KeyboardEvent) {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
    e.preventDefault()
    save()
  }
}
</script>

<template>
  <ResponsiveDialog
    v-model:open="dialogOpen" wide
    :title="item?.path ?? ''"
    :description="item ? t(`budget.editor.desc.${item.source}`) : ''"
  >
    <div class="flex min-h-0 flex-1 flex-col gap-2 px-4 pb-3 sm:px-5" @keydown="onKeydown">
      <p v-if="readOnly" class="flex items-start gap-1.5 rounded-md bg-muted/60 px-2 py-1.5 text-xs text-muted-foreground">
        <Info class="mt-0.5 size-3.5 shrink-0" /> <span>{{ t('budget.editor.globalReadOnly') }}</span>
      </p>
      <p v-else-if="memoryName !== null" class="flex items-start gap-1.5 rounded-md bg-muted/60 px-2 py-1.5 text-xs text-muted-foreground">
        <Info class="mt-0.5 size-3.5 shrink-0" /> <span>{{ t('budget.editor.memoryNote') }}</span>
      </p>
      <p
        v-if="managed && !loading"
        class="flex items-start gap-1.5 rounded-md border border-amber-500/30 bg-amber-500/10 px-2 py-1.5 text-xs text-amber-700 dark:text-amber-300"
      >
        <TriangleAlert class="mt-0.5 size-3.5 shrink-0" />
        <span>{{ markerKept ? t('budget.editor.managedKept') : t('budget.editor.managedRemoved') }}</span>
      </p>

      <div v-if="loading" class="space-y-2 py-2">
        <Skeleton class="h-3.5 w-2/3" /><Skeleton class="h-3.5 w-full" /><Skeleton class="h-3.5 w-4/5" />
      </div>
      <p v-else-if="loadError" class="py-3 text-xs text-destructive">{{ loadError }}</p>
      <textarea
        v-else
        v-model="content"
        spellcheck="false"
        :readonly="readOnly"
        :aria-label="t('budget.editor.content')"
        class="block min-h-[45dvh] w-full flex-1 resize-none rounded-md border bg-transparent px-2.5 py-2 font-mono text-base leading-relaxed outline-none focus-visible:ring-1 focus-visible:ring-ring sm:text-xs md:min-h-[420px]"
        :class="readOnly && 'bg-muted/30 text-muted-foreground'"
      />
    </div>

    <div class="flex items-center gap-2 border-t px-4 py-2 sm:px-5">
      <template v-if="confirmDiscard">
        <span class="min-w-0 flex-1 text-xs text-amber-700 dark:text-amber-300">{{ t('budget.editor.unsaved') }}</span>
        <Button variant="ghost" size="sm" class="h-7" @click="confirmDiscard = false">{{ t('budget.editor.keepEditing') }}</Button>
        <Button variant="outline" size="sm" class="h-7" @click="discard">{{ t('budget.editor.discard') }}</Button>
      </template>
      <template v-else>
        <span v-if="dirty" class="flex items-center gap-1 text-[11px] text-muted-foreground">
          <span class="size-1.5 rounded-full bg-warning" /> {{ t('budget.editor.dirty') }}
        </span>
        <div class="flex-1" />
        <Button variant="ghost" size="sm" class="h-7" @click="dialogOpen = false">
          {{ readOnly ? t('common.close') : t('common.cancel') }}
        </Button>
        <Button v-if="!readOnly" size="sm" class="h-7" :disabled="!dirty || saving || loading || !!loadError" @click="save">
          <LoaderCircle v-if="saving" class="animate-spin" /> {{ t('common.save') }}
        </Button>
      </template>
    </div>
  </ResponsiveDialog>
</template>
