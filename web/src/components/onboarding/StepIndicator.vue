<script setup lang="ts">
import { t } from '@/i18n'
import { computed } from 'vue'
import { Check } from 'lucide-vue-next'

const props = defineProps<{ current: number; orientation?: 'vertical' | 'horizontal' }>()
const steps = computed(() => [
  { title: t('onboarding.steps.start'), hint: t('onboarding.steps.startHint') },
  { title: t('onboarding.steps.folder'), hint: t('onboarding.steps.folderHint') },
  { title: t('onboarding.steps.ready'), hint: t('onboarding.steps.readyHint') },
])
const state = (i: number) => (i < props.current ? 'done' : i === props.current ? 'active' : 'todo')
</script>

<template>
  <!-- Vertical: side panel on wide screens -->
  <ol v-if="orientation === 'vertical'" class="space-y-1">
    <li v-for="(s, i) in steps" :key="s.title" class="relative flex gap-4 pb-6 last:pb-0">
      <span
        v-if="i < steps.length - 1" aria-hidden="true"
        class="absolute top-8 left-[15px] h-[calc(100%-2rem)] w-px transition-colors duration-500"
        :class="i < current ? 'bg-primary/60' : 'bg-border'"
      />
      <span
        class="relative z-10 grid size-8 shrink-0 place-items-center rounded-full border text-xs font-medium transition-all duration-300"
        :class="{
          'border-primary bg-primary text-primary-foreground': state(i) === 'done',
          'border-primary bg-background text-primary ring-4 ring-primary/15': state(i) === 'active',
          'border-border bg-background text-muted-foreground': state(i) === 'todo',
        }"
      >
        <Check v-if="state(i) === 'done'" class="size-4" />
        <template v-else>{{ i + 1 }}</template>
      </span>
      <div class="pt-1">
        <p class="text-sm font-medium" :class="state(i) === 'todo' && 'text-muted-foreground'">{{ s.title }}</p>
        <p class="text-xs text-muted-foreground">{{ s.hint }}</p>
      </div>
    </li>
  </ol>

  <!-- Horizontal: phone/tablet top bar -->
  <div v-else class="flex items-center gap-3" role="progressbar" :aria-valuenow="current + 1" aria-valuemin="1" :aria-valuemax="steps.length">
    <div class="flex flex-1 gap-1.5">
      <span
        v-for="(_, i) in steps" :key="i"
        class="h-1.5 flex-1 rounded-full transition-colors duration-500"
        :class="i <= current ? 'bg-primary' : 'bg-border'"
      />
    </div>
    <span class="shrink-0 text-xs text-muted-foreground tabular-nums">
      {{ current + 1 }}/{{ steps.length }} · {{ steps[current]?.title }}
    </span>
  </div>
</template>
