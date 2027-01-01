<script setup lang="ts">
// Shows and edits a markdown document in the project (PROJECT.md, subproject document).
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { useClipboard, useEventListener } from '@vueuse/core'
import { Check, Copy, Eye, FileText, LoaderCircle, PencilLine } from 'lucide-vue-next'
import { api } from '@/api'
import { t } from '@/i18n'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import MarkdownDoc from './MarkdownDoc.vue'

const props = defineProps<{ projectId: string; path: string; title: string; subtitle?: string; reloadKey?: unknown }>()
const dirty = defineModel<boolean>('dirty', { default: false })
const emit = defineEmits<{ open: [path: string] }>()

// Relative .md links between documents (subprojects/api.md, ../PROJECT.md) open inside the app
function onLinkClick(e: MouseEvent) {
  const a = (e.target as HTMLElement).closest('a')
  const href = a?.getAttribute('href')
  if (!href || /^[a-z]+:|^\/|^#/i.test(href) || !/\.md(#.*)?$/i.test(href)) return
  e.preventDefault()
  const parts = props.path.split('/').slice(0, -1)
  for (const seg of href.replace(/#.*$/, '').split('/')) {
    if (seg === '..') parts.pop()
    else if (seg && seg !== '.') parts.push(seg)
  }
  emit('open', parts.join('/'))
}

const content = ref('')
const original = ref('')
const loading = ref(true)
const missing = ref(false)
const saving = ref(false)
const mode = ref<'view' | 'edit'>('view')
watch(() => content.value !== original.value, v => (dirty.value = v), { immediate: true })

async function load() {
  loading.value = true
  missing.value = false
  try {
    const res = await api.readClaudeFile(props.projectId, props.path)
    content.value = original.value = res.content
  } catch {
    content.value = original.value = ''
    missing.value = true
  } finally {
    loading.value = false
  }
}
watch(() => [props.projectId, props.path] as const, () => { mode.value = 'view'; load() }, { immediate: true })
// The document may have been rewritten when analysis finished; refresh if there are no edits
watch(() => props.reloadKey, () => { if (!dirty.value) load() })

async function save() {
  if (!dirty.value || saving.value) return
  saving.value = true
  try {
    await api.writeClaudeFile(props.projectId, props.path, content.value)
    original.value = content.value
    toast.success(t('claude.saved', { name: props.title }))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    saving.value = false
  }
}
useEventListener('keydown', (e: KeyboardEvent) => {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's' && mode.value === 'edit') {
    e.preventDefault()
    save()
  }
})
useEventListener('beforeunload', (e: BeforeUnloadEvent) => { if (dirty.value) e.preventDefault() })

function onTab(e: KeyboardEvent) {
  const el = e.target as HTMLTextAreaElement
  e.preventDefault()
  el.setRangeText('  ', el.selectionStart, el.selectionEnd, 'end')
  content.value = el.value
}

const { copy, copied } = useClipboard({ copiedDuring: 1500 })
const canEdit = computed(() => !loading.value)
defineExpose({ save, revert: () => (content.value = original.value) })
</script>

<template>
  <section class="flex min-w-0 flex-col overflow-hidden rounded-xl border bg-card shadow-xs">
    <div class="flex items-center gap-2 border-b px-3 py-1.5">
      <FileText class="size-3.5 shrink-0 text-muted-foreground" />
      <div class="min-w-0 flex-1">
        <p class="flex items-center gap-1.5 truncate text-[13px] font-medium">
          {{ title }}
          <span v-if="dirty" class="size-1.5 shrink-0 rounded-full bg-warning" :title="t('claude.unsaved')" />
        </p>
        <p class="truncate font-mono text-[11px] text-muted-foreground">{{ subtitle ?? path }}</p>
      </div>
      <Button v-if="!missing && !loading" variant="ghost" size="icon-sm" class="size-7" :aria-label="copied ? t('common.copied') : t('doc.copy')" @click="copy(content)">
        <Check v-if="copied" class="text-success" /><Copy v-else />
      </Button>
      <div class="flex rounded-md bg-muted p-0.5" role="tablist">
        <button
          v-for="m in (['view', 'edit'] as const)" :key="m" type="button" role="tab" :aria-selected="mode === m" :disabled="!canEdit"
          class="flex h-6 items-center gap-1 rounded px-2 text-xs font-medium text-muted-foreground transition-all aria-selected:bg-background aria-selected:text-foreground aria-selected:shadow-xs"
          @click="mode = m"
        >
          <PencilLine v-if="m === 'edit'" class="size-3.5" /><Eye v-else class="size-3.5" />
          <span class="hidden sm:inline">{{ m === 'edit' ? t('claude.edit') : t('claude.preview') }}</span>
        </button>
      </div>
    </div>

    <div v-if="loading" class="space-y-2 p-4">
      <Skeleton class="h-6 w-1/2" /><Skeleton class="h-4 w-full" /><Skeleton class="h-4 w-5/6" />
    </div>
    <textarea
      v-else-if="mode === 'edit'"
      v-model="content"
      spellcheck="false"
      :aria-label="t('claude.content')"
      class="block min-h-[60dvh] w-full flex-1 resize-y bg-transparent px-4 py-3 font-mono text-base leading-relaxed outline-none sm:text-[13px]"
      @keydown.tab.exact="onTab"
    />
    <div v-else class="px-4 py-3 sm:px-5 sm:py-4" @click="onLinkClick">
      <MarkdownDoc v-if="content.trim()" :source="content" />
      <p v-else class="text-[13px] text-muted-foreground">{{ missing ? t('doc.missing') : t('claude.emptyFile') }}</p>
    </div>

    <div v-if="mode === 'edit' || dirty" class="flex items-center gap-2 border-t px-3 py-1.5">
      <p class="min-w-0 flex-1 truncate text-[11px] text-muted-foreground">{{ t('doc.editHint') }}</p>
      <Button v-if="dirty" variant="ghost" size="sm" class="h-7" @click="content = original">{{ t('claude.revert') }}</Button>
      <Button size="sm" class="h-7" :disabled="!dirty || saving" @click="save">
        <LoaderCircle v-if="saving" class="animate-spin" />
        {{ t('common.save') }}
        <kbd class="ml-1 hidden rounded bg-primary-foreground/15 px-1 font-sans text-[10px] lg:inline">⌘S</kbd>
      </Button>
    </div>
  </section>
</template>
