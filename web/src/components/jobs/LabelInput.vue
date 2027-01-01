<script setup lang="ts">
// Labels as chips; Enter or a comma adds the typed one. Limits are the server's (10 labels, 30 characters).
import { computed, ref } from 'vue'
import { X } from 'lucide-vue-next'
import { t } from '@/i18n'
import { allLabels, fold } from '@/lib/board'
import { jobsState } from '@/stores/jobs'

const MAX = 10
const model = defineModel<string[]>({ required: true })
defineProps<{ id?: string }>()
const text = ref('')
const has = (l: string) => model.value.some(x => fold(x) === fold(l))
const suggestions = computed(() => allLabels(jobsState.jobs).filter(l => !has(l)))

function add() {
  const next = [...model.value]
  for (const part of text.value.split(',')) {
    const l = part.trim().replace(/\s+/g, ' ').slice(0, 30)
    if (l && next.length < MAX && !next.some(x => fold(x) === fold(l))) next.push(l)
  }
  text.value = ''
  if (next.length !== model.value.length) model.value = next
}
const remove = (l: string) => { model.value = model.value.filter(x => x !== l) }
function onKey(e: KeyboardEvent) {
  if (e.key === ',' || (e.key === 'Enter' && !e.metaKey && !e.ctrlKey)) {
    e.preventDefault()
    add()
  } else if (e.key === 'Backspace' && !text.value && model.value.length) {
    remove(model.value[model.value.length - 1]!)
  }
}
</script>

<template>
  <div class="flex min-h-8 flex-wrap items-center gap-1 rounded-md border bg-background px-1.5 py-1 focus-within:border-primary/50 focus-within:ring-2 focus-within:ring-primary/10">
    <span v-for="l in model" :key="l" class="flex h-5 max-w-full items-center gap-0.5 rounded bg-muted pr-0.5 pl-1.5 text-[11px] pointer-coarse:h-7">
      <span class="truncate">{{ l }}</span>
      <button type="button" class="grid size-4 shrink-0 place-items-center rounded text-muted-foreground hover:bg-accent hover:text-foreground pointer-coarse:size-7" :aria-label="`${t('common.remove')}: ${l}`" @click="remove(l)"><X class="size-3" /></button>
    </span>
    <input
      v-if="model.length < MAX" :id="id" v-model="text" :list="id && `${id}-list`" maxlength="120" autocomplete="off"
      class="h-5 min-w-24 flex-1 bg-transparent px-1 text-base outline-none placeholder:text-muted-foreground/70 sm:text-xs pointer-coarse:h-7"
      :placeholder="model.length ? '' : t('jobs.card.labelsPh')" @keydown="onKey" @blur="add"
    >
    <datalist v-if="id" :id="`${id}-list`"><option v-for="l in suggestions" :key="l" :value="l" /></datalist>
  </div>
</template>
