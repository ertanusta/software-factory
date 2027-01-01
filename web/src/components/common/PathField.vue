<script setup lang="ts">
import { t } from '@/i18n'
import { ref } from 'vue'
import { FolderOpen } from 'lucide-vue-next'
import { Button } from '@/components/ui/button'
import DirectoryBrowser from './DirectoryBrowser.vue'

defineProps<{ id: string; placeholder?: string; browseTitle?: string; invalid?: boolean }>()
const model = defineModel<string>({ required: true })
const browsing = ref(false)
</script>

<template>
  <div class="flex gap-2">
    <div class="relative min-w-0 flex-1">
      <FolderOpen class="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground" />
      <input
        :id="id"
        v-model="model"
        :placeholder="placeholder"
        :aria-invalid="invalid || undefined"
        autocomplete="off" autocapitalize="off" spellcheck="false"
        class="h-11 w-full min-w-0 rounded-lg border border-input bg-card pr-3 pl-9 font-mono text-base shadow-xs transition-[color,box-shadow,border-color] outline-none placeholder:text-muted-foreground/70 focus-visible:border-primary/50 focus-visible:ring-3 focus-visible:ring-ring/40 aria-invalid:border-destructive/60 dark:bg-input/30 sm:text-sm"
      >
    </div>
    <Button type="button" variant="outline" class="h-11 shrink-0 px-4" @click="browsing = true">
      {{ t('common.browse') }}
    </Button>
    <DirectoryBrowser v-model:open="browsing" :start-path="model" :title="browseTitle" @select="model = $event" />
  </div>
</template>
