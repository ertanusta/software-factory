<script setup lang="ts">
import { t } from '@/i18n'
import { computed } from 'vue'
import { ArrowRight, FolderOpen, FolderPlus, GitBranch, Sparkles } from 'lucide-vue-next'

const emit = defineEmits<{ choose: [mode: 'open' | 'create'] }>()

const options = computed(() => [
  {
    mode: 'open' as const,
    icon: FolderOpen,
    title: t('onboarding.openTitle'),
    desc: t('onboarding.openDesc'),
    hint: t('onboarding.openHint'),
    hintIcon: GitBranch,
  },
  {
    mode: 'create' as const,
    icon: FolderPlus,
    title: t('onboarding.createTitle'),
    desc: t('onboarding.createDesc'),
    hint: t('onboarding.createHint'),
    hintIcon: Sparkles,
  },
])
</script>

<template>
  <div>
    <p class="mb-2 text-sm font-medium text-primary">{{ t('onboarding.welcome') }}</p>
    <h1 class="text-2xl font-semibold tracking-tight text-balance sm:text-3xl">{{ t('onboarding.firstTitle') }}</h1>
    <p class="mt-2 text-[15px] text-muted-foreground text-pretty">
      {{ t('onboarding.firstBody') }}
    </p>

    <div class="mt-8 grid gap-3 sm:gap-4 md:grid-cols-2 lg:grid-cols-1 xl:grid-cols-2">
      <button
        v-for="o in options" :key="o.mode"
        class="group relative flex flex-col rounded-2xl border bg-card p-5 text-left shadow-xs outline-none
               transition-all duration-300 ease-(--ease-soft)
               hover:-translate-y-0.5 hover:border-primary/40 hover:shadow-md hover:shadow-primary/5
               focus-visible:border-primary/50 focus-visible:ring-4 focus-visible:ring-ring/30
               active:translate-y-0 active:scale-[0.99] sm:p-6"
        @click="emit('choose', o.mode)"
      >
        <div class="flex items-start justify-between">
          <span class="grid size-11 place-items-center rounded-xl bg-brand-soft text-primary transition-transform duration-300 group-hover:scale-105">
            <component :is="o.icon" class="size-5" />
          </span>
          <ArrowRight class="size-4 -translate-x-1 text-muted-foreground opacity-0 transition-all duration-300 group-hover:translate-x-0 group-hover:text-primary group-hover:opacity-100 group-focus-visible:translate-x-0 group-focus-visible:opacity-100" />
        </div>
        <h2 class="mt-4 font-semibold">{{ o.title }}</h2>
        <p class="mt-1 text-sm text-muted-foreground">{{ o.desc }}</p>
        <p class="mt-4 flex items-center gap-1.5 text-xs text-muted-foreground">
          <component :is="o.hintIcon" class="size-3.5" />
          {{ o.hint }}
        </p>
      </button>
    </div>
  </div>
</template>
