<script setup lang="ts">
import { t } from '@/i18n'
// The browser can't give the real file path, so folders are browsed through the backend.
import { computed, ref, watch } from 'vue'
import { ArrowUp, ChevronRight, Folder, FolderGit2, House, LoaderCircle } from 'lucide-vue-next'
import { api, type DirListing } from '@/api'
import { appState } from '@/stores/app'
import { prettyPath } from '@/lib/format'
import { Button } from '@/components/ui/button'
import { Badge } from '@/components/ui/badge'
import ResponsiveDialog from './ResponsiveDialog.vue'

const props = defineProps<{ startPath?: string; title?: string; description?: string }>()
const open = defineModel<boolean>('open', { default: false })
const emit = defineEmits<{ select: [path: string] }>()

const listing = ref<DirListing | null>(null)
const loading = ref(false)
const error = ref<string | null>(null)

async function go(path: string) {
  loading.value = true
  error.value = null
  try {
    listing.value = await api.list(path)
  } catch (e) {
    error.value = (e as Error).message
    // Don't leave the user stranded on an invalid start path: go back home
    if (!listing.value && appState.home) listing.value = await api.list(appState.home.home).catch(() => null)
  } finally {
    loading.value = false
  }
}

watch(open, (o) => {
  if (o) go(props.startPath?.trim() || appState.home?.suggestedRoot || appState.home?.home || '/')
})

const crumbs = computed(() => {
  const p = listing.value?.path
  if (!p) return []
  const parts = p.split('/').filter(Boolean)
  return [{ name: '/', path: '/' }, ...parts.map((name, i) => ({ name, path: '/' + parts.slice(0, i + 1).join('/') }))]
})

function choose(path: string) {
  emit('select', path)
  open.value = false
}
</script>

<template>
  <ResponsiveDialog
    v-model:open="open"
    :title="title ?? t('browser.title')"
    :description="description ?? t('browser.desc')"
  >
    <!-- Location bar -->
    <div class="flex items-center gap-1.5 border-y bg-muted/40 px-3 py-2 sm:px-5">
      <Button
        variant="ghost" size="icon-sm" :disabled="!listing?.parent || loading"
        :aria-label="t('browser.up')" @click="listing?.parent && go(listing.parent)"
      >
        <ArrowUp />
      </Button>
      <Button
        variant="ghost" size="icon-sm" :disabled="loading" :aria-label="t('browser.home')"
        @click="appState.home && go(appState.home.home)"
      >
        <House />
      </Button>
      <nav :aria-label="t('browser.location')" class="min-w-0 flex-1 overflow-x-auto [scrollbar-width:none]">
        <ol class="flex items-center gap-0.5 whitespace-nowrap font-mono text-xs">
          <li v-for="(c, i) in crumbs" :key="c.path" class="flex items-center">
            <ChevronRight v-if="i > 1" class="size-3 text-muted-foreground/60" />
            <button
              class="rounded px-1.5 py-1 text-muted-foreground transition-colors hover:bg-accent hover:text-accent-foreground"
              :class="i === crumbs.length - 1 && 'font-medium text-foreground'"
              @click="go(c.path)"
            >
              {{ c.name }}
            </button>
          </li>
        </ol>
      </nav>
    </div>

    <!-- Folder list -->
    <div class="relative h-[min(52dvh,360px)] overflow-y-auto overscroll-contain px-2 py-2 sm:px-3">
      <Transition name="fade">
        <div v-if="loading" class="absolute inset-0 z-10 grid place-items-center bg-background/60 backdrop-blur-[1px]">
          <LoaderCircle class="size-5 animate-spin text-muted-foreground" />
        </div>
      </Transition>

      <p v-if="error" class="px-3 py-2 text-sm text-destructive">{{ error }}</p>

      <div v-if="listing && !listing.entries.length && !loading" class="grid h-full place-items-center px-6 text-center">
        <div>
          <Folder class="mx-auto mb-2 size-8 text-muted-foreground/40" />
          <p class="text-sm text-muted-foreground">{{ t('browser.empty') }}</p>
        </div>
      </div>

      <ul v-else class="space-y-0.5">
        <li v-for="e in listing?.entries" :key="e.path" class="group flex items-center gap-1 rounded-lg pr-1.5 transition-colors hover:bg-accent/70">
          <button
            class="flex min-h-11 min-w-0 flex-1 items-center gap-3 rounded-lg px-3 text-left outline-none focus-visible:ring-3 focus-visible:ring-ring/50"
            @click="go(e.path)"
          >
            <component :is="e.isGit ? FolderGit2 : Folder" class="size-4.5 shrink-0" :class="e.isGit ? 'text-success' : 'text-muted-foreground'" />
            <span class="truncate text-sm">{{ e.name }}</span>
            <Badge v-if="e.isGit" variant="outline" class="shrink-0 border-success/30 bg-success-soft text-[11px] text-success">git</Badge>
          </button>
          <Button
            v-if="e.isGit" size="xs" variant="ghost"
            class="text-success opacity-100 md:opacity-0 md:group-hover:opacity-100 md:focus-visible:opacity-100"
            @click="choose(e.path)"
          >
            {{ t('common.select') }}
          </Button>
        </li>
      </ul>
    </div>

    <!-- Bottom action bar -->
    <div class="flex flex-col gap-3 border-t bg-background px-4 py-3 pb-[max(0.75rem,env(safe-area-inset-bottom))] sm:flex-row sm:items-center sm:px-6 sm:py-4">
      <p class="min-w-0 flex-1 truncate text-xs text-muted-foreground">
        {{ t('browser.selected') }}
        <span class="font-mono text-foreground">{{ listing ? prettyPath(listing.path, appState.home?.home) : '…' }}</span>
      </p>
      <div class="flex gap-2">
        <Button variant="ghost" class="flex-1 sm:flex-none" @click="open = false">{{ t('common.cancel') }}</Button>
        <Button class="flex-1 sm:flex-none" :disabled="!listing || loading" @click="listing && choose(listing.path)">
          {{ t('browser.choose') }}
        </Button>
      </div>
    </div>
  </ResponsiveDialog>
</template>
