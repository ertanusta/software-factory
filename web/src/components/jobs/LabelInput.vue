<script setup lang="ts">
// Labels as chips; Enter or a comma adds the typed one. Limits are the server's (10 labels, 30 characters).
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { X } from 'lucide-vue-next'
import { t } from '@/i18n'
import { allLabels, fold } from '@/lib/board'
import { jobsState } from '@/stores/jobs'

const MAX = 10
const MAX_CHARS = 30
const model = defineModel<string[]>({ required: true })
defineProps<{ id?: string }>()
const text = ref('')
const tooLong = ref(false)
/** Next to the labels the empty field takes no room until it has the focus */
const focused = ref(false)
const field = ref<HTMLInputElement | null>(null)
watch(text, () => { tooLong.value = false }, { flush: 'sync' })
const has = (l: string) => model.value.some(x => fold(x) === fold(l))
const suggestions = computed(() => allLabels(jobsState.jobs).filter(l => !has(l)))

function add() {
  const next = [...model.value]
  const long: string[] = []
  for (const part of text.value.split(',')) {
    const l = part.trim().replace(/\s+/g, ' ')
    if (l.length > MAX_CHARS) long.push(l)
    else if (l && next.length < MAX && !next.some(x => fold(x) === fold(l))) next.push(l)
  }
  // Stays in the field to be shortened
  text.value = long.join(', ')
  tooLong.value = long.length > 0
  if (next.length !== model.value.length) model.value = next
}
onBeforeUnmount(add)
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
  <div>
  <div class="flex min-h-8 cursor-text flex-wrap items-center gap-1 rounded-md border bg-background px-1.5 py-1 focus-within:border-ring focus-within:ring-2 focus-within:ring-ring/50" @click.self="field?.focus()">
    <span v-for="l in model" :key="l" class="flex h-5 max-w-full items-center gap-0.5 rounded bg-muted pr-0.5 pl-1.5 text-[11px] pointer-coarse:h-7">
      <span class="truncate">{{ l }}</span>
      <button type="button" class="grid size-4 shrink-0 place-items-center rounded outline-none focus-visible:ring-2 focus-visible:ring-ring text-muted-foreground hover:bg-accent hover:text-foreground pointer-coarse:size-7" :aria-label="`${t('common.remove')}: ${l}`" @click="remove(l)"><X class="size-3" /></button>
    </span>
    <input
      v-if="model.length < MAX" :id="id" ref="field" v-model="text" :list="id && `${id}-list`" maxlength="120" autocomplete="off"
      class="h-5 bg-transparent text-base outline-none placeholder:text-muted-foreground/70 sm:text-xs pointer-coarse:h-7"
      :class="model.length && !text && !focused ? '-ml-1 w-px' : 'min-w-24 flex-1 px-1'" :aria-invalid="tooLong" :aria-describedby="tooLong && id ? `${id}-long` : undefined"
      :placeholder="model.length ? '' : t('jobs.card.labelsPh')" @keydown="onKey" @focus="focused = true" @blur="focused = false; add()"
    >
    <datalist v-if="id" :id="`${id}-list`"><option v-for="l in suggestions" :key="l" :value="l" /></datalist>
  </div>
  <p v-if="tooLong" :id="id && `${id}-long`" role="alert" class="mt-1 text-[11px] text-destructive">{{ t('jobs.card.labelTooLong', { n: MAX_CHARS }) }}</p>
  </div>
</template>
