<script setup lang="ts">
// Project wiki: page list on the left, the selected page on the right; undo and delete
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Trash2, Undo2 } from 'lucide-vue-next'
import { api, type WikiPage } from '@/api'
import { t } from '@/i18n'
import { relativeTime } from '@/lib/format'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import ConfirmDialog from './ConfirmDialog.vue'

const props = defineProps<{ projectId: string; enabled: boolean }>()
const pages = ref<WikiPage[] | null>(null)
const selectedId = ref<number | null>(null)
const selected = computed(() => pages.value?.find(p => p.id === selectedId.value) ?? pages.value?.[0] ?? null)
const busy = ref(false)
const deleteOpen = ref(false)

async function load() {
  const id = props.projectId
  pages.value = null
  selectedId.value = null
  try {
    const list = await api.wikiPages(id)
    if (id === props.projectId) pages.value = list
  } catch (e) {
    toast.error((e as Error).message)
    if (id === props.projectId) pages.value = []
  }
}
watch(() => props.projectId, load, { immediate: true })

async function undo() {
  const page = selected.value
  if (!page) return
  const id = props.projectId
  busy.value = true
  try {
    const list = await api.undoWikiPage(id, page.id)
    // Another project was opened meanwhile: its pages stay
    if (id === props.projectId) {
      pages.value = list
      selectedId.value = page.id
    }
    toast.success(t('memory.wiki.undone'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}

async function remove() {
  const page = selected.value
  if (!page) return
  const id = props.projectId
  busy.value = true
  try {
    await api.deleteWikiPage(id, page.id)
    if (id === props.projectId) {
      pages.value = pages.value?.filter(p => p.id !== page.id) ?? null
      selectedId.value = null
    }
    deleteOpen.value = false
    toast.success(t('memory.wiki.deleted'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <Card class="gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <div class="border-b px-3 py-2.5 sm:px-4">
      <h2 class="text-sm font-semibold">{{ t('memory.wiki.title') }}</h2>
      <p class="text-[11px] text-muted-foreground">{{ t('memory.wiki.desc') }}</p>
      <p v-if="!enabled" class="mt-1 text-[11px] text-amber-700 dark:text-amber-400">
        {{ t('memory.wiki.off') }}
        <RouterLink :to="{ path: `/projects/${projectId}/settings`, query: { tab: 'pipeline' } }" class="font-medium underline">{{ t('memory.openSettings') }}</RouterLink>
      </p>
    </div>
    <div v-if="!pages" class="p-3"><Skeleton class="h-16 w-full" /></div>
    <p v-else-if="!pages.length" class="px-3 py-3 text-xs text-muted-foreground sm:px-4">{{ t('memory.wiki.empty') }}</p>
    <div v-else class="grid md:grid-cols-[minmax(0,1fr)_minmax(0,2fr)]">
      <ul class="max-h-72 overflow-y-auto border-b md:max-h-none md:border-r md:border-b-0">
        <li v-for="p in pages" :key="p.id">
          <button
            type="button" class="w-full px-3 py-1.5 text-left text-xs hover:bg-accent/60 sm:px-4"
            :class="p.id === selected?.id && 'bg-accent'" :aria-current="p.id === selected?.id" @click="selectedId = p.id"
          >
            <span class="flex items-center gap-1.5">
              <span class="min-w-0 truncate font-medium" lang="en">{{ p.title }}</span>
              <span v-if="p.stale" class="shrink-0 rounded border border-amber-500/40 px-1 text-[10px] text-amber-700 dark:text-amber-400">{{ t('memory.wiki.stale') }}</span>
            </span>
            <span class="block text-[11px] text-muted-foreground">{{ p.jobKey }} · {{ relativeTime(p.updatedAt) }}</span>
          </button>
        </li>
      </ul>
      <article v-if="selected" class="min-w-0 space-y-2.5 px-3 py-2.5 text-xs sm:px-4">
        <header class="flex flex-wrap items-start gap-2">
          <h3 class="min-w-0 flex-1 text-sm font-semibold break-words max-sm:basis-full" lang="en">{{ selected.title }}</h3>
          <Button v-if="selected.canUndo" variant="outline" size="sm" class="h-7 px-2 text-xs" :disabled="busy" @click="undo"><Undo2 class="size-3.5" /> {{ t('memory.wiki.undo') }}</Button>
          <Button variant="ghost" size="icon" class="size-7 text-destructive" :disabled="busy" :aria-label="t('common.delete')" @click="deleteOpen = true"><Trash2 class="size-3.5" /></Button>
        </header>
        <p v-if="selected.stale" class="text-[11px] text-amber-700 dark:text-amber-400">{{ t('memory.wiki.staleHint') }}</p>
        <div class="space-y-2.5" lang="en">
          <p class="break-words">{{ selected.summary }}</p>
          <section v-if="selected.flow">
            <h4 class="text-[11px] font-medium text-muted-foreground">{{ t('memory.wiki.flow') }}</h4>
            <p class="break-words">{{ selected.flow }}</p>
          </section>
          <section>
            <h4 class="text-[11px] font-medium text-muted-foreground">{{ t('memory.wiki.files') }}</h4>
            <ul class="space-y-0.5">
              <li v-for="f in selected.files" :key="`${f.repo}:${f.path}`" class="break-words">
                <code class="text-[11px] break-all">{{ f.repo === '.' ? f.path : `${f.repo}/${f.path}` }}</code>
                <span v-if="f.role" class="text-muted-foreground"> · {{ f.role }}</span>
              </li>
            </ul>
          </section>
          <section v-if="selected.rules.length">
            <h4 class="text-[11px] font-medium text-muted-foreground">{{ t('memory.wiki.rules') }}</h4>
            <ul class="space-y-0.5">
              <li v-for="(r, i) in selected.rules" :key="i" class="break-words">{{ r.text }} <span class="text-muted-foreground">[{{ r.source }}]</span></li>
            </ul>
          </section>
          <section v-if="selected.affects">
            <h4 class="text-[11px] font-medium text-muted-foreground">{{ t('memory.wiki.affects') }}</h4>
            <p class="break-words">{{ selected.affects }}</p>
          </section>
        </div>
      </article>
    </div>
  </Card>
  <ConfirmDialog
    v-model:open="deleteOpen" destructive :busy="busy" :action="t('common.delete')"
    :title="t('memory.wiki.deleteTitle', { title: selected?.title ?? '' })" @confirm="remove"
  />
</template>
