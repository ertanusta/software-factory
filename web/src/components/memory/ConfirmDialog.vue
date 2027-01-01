<script setup lang="ts">
// Small confirm dialog for memory actions
import { t } from '@/i18n'
import { Button } from '@/components/ui/button'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'

defineProps<{ title: string; description?: string; action?: string; destructive?: boolean; busy?: boolean }>()
const emit = defineEmits<{ confirm: [] }>()
const open = defineModel<boolean>('open', { default: false })
</script>

<template>
  <ResponsiveDialog v-model:open="open" :title="title" :description="description">
    <div class="flex flex-col-reverse gap-2 px-5 pb-5 sm:flex-row sm:justify-end sm:px-6">
      <Button variant="ghost" size="sm" class="h-8" @click="open = false">{{ t('common.cancel') }}</Button>
      <Button :variant="destructive ? 'destructive' : 'default'" size="sm" class="h-8" :disabled="busy" @click="emit('confirm')">
        {{ action || t('memory.confirm') }}
      </Button>
    </div>
  </ResponsiveDialog>
</template>
