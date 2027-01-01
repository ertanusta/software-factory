<script setup lang="ts">
// Slot release confirmation: worktree cleanup follows the "When a slot closes" policy in project settings.
import { ref } from 'vue'
import { toast } from 'vue-sonner'
import { api } from '@/api'
import { t } from '@/i18n'
import { jobsState, refreshSlots } from '@/stores/jobs'
import { Button } from '@/components/ui/button'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'

const props = defineProps<{ slotId: string | null }>()
const open = defineModel<boolean>('open', { default: false })

const busy = ref(false)
async function confirm() {
  const pid = jobsState.projectId
  if (!pid || !props.slotId) return
  busy.value = true
  try {
    await api.releaseSlot(pid, props.slotId)
    toast.success(t('jobs.slotReleased', { id: props.slotId }))
    open.value = false
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
    refreshSlots()
  }
}
</script>

<template>
  <ResponsiveDialog v-model:open="open" :title="t('jobs.releaseTitle', { id: slotId ?? '' })" :description="t('jobs.releaseDesc')">
    <div class="flex flex-col-reverse gap-2 px-5 pb-6 sm:flex-row sm:justify-end sm:px-6">
      <Button variant="ghost" size="sm" class="h-8" @click="open = false">{{ t('common.cancel') }}</Button>
      <Button variant="destructive" size="sm" class="h-8" :disabled="busy" @click="confirm">{{ t('jobs.releaseSlot') }}</Button>
    </div>
  </ResponsiveDialog>
</template>
