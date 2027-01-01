<script setup lang="ts">
import { Factory } from 'lucide-vue-next'
import { t } from '@/i18n'
defineProps<{ compact?: boolean; small?: boolean }>()
</script>

<template>
  <div class="flex items-center" :class="small ? 'gap-2' : 'gap-2.5'">
    <div
      class="grid place-items-center rounded-lg bg-primary text-primary-foreground shadow-sm shadow-primary/30"
      :class="small ? 'size-6 rounded-md' : 'size-8'"
    >
      <Factory :class="small ? 'size-3.5' : 'size-4.5'" />
    </div>
    <span v-if="!compact" class="font-semibold tracking-tight" :class="small ? 'hidden text-sm sm:inline' : 'text-[15px]'">{{ t('app.name') }}</span>
  </div>
</template>
