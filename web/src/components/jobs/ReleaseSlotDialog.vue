<script setup lang="ts">
// Slot release confirmation: worktree cleanup follows the "When a slot closes" policy in project settings.
import { ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { api } from '@/api'
import { t } from '@/i18n'
import { jobsState, refreshSlots } from '@/stores/jobs'
import { Button } from '@/components/ui/button'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'

const props = defineProps<{ slotId: string | null }>()
const open = defineModel<boolean>('open', { default: false })

const SHOWN = 8
const busy = ref(false)
/** Uncommitted files that the release deletes; an error text if they could not be read */
const changes = ref<string[]>([])
const checkError = ref('')
const checking = ref(false)
watch(open, async (v) => {
  const pid = jobsState.projectId
  const slot = props.slotId
  if (!v || !pid || !slot) return
  changes.value = []
  checkError.value = ''
  checking.value = true
  try {
    const list = await api.slotChanges(pid, slot)
    if (props.slotId === slot) changes.value = list
  } catch (e) {
    checkError.value = (e as Error).message
  } finally {
    checking.value = false
  }
})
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
    <div v-if="changes.length || checkError" class="mx-5 mb-3 rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs sm:mx-6" role="alert">
      <p class="font-medium text-destructive">{{ checkError || t('jobs.releaseChanges', { n: changes.length }, changes.length) }}</p>
      <ul v-if="changes.length" class="mt-1 space-y-0.5 font-mono text-[11px] text-muted-foreground">
        <li v-for="c in changes.slice(0, SHOWN)" :key="c" class="truncate" :title="c">{{ c }}</li>
        <li v-if="changes.length > SHOWN">+{{ changes.length - SHOWN }}</li>
      </ul>
    </div>
    <div class="flex flex-col-reverse gap-2 px-5 pb-6 sm:flex-row sm:justify-end sm:px-6">
      <Button variant="ghost" size="sm" class="h-8" @click="open = false">{{ t('common.cancel') }}</Button>
      <Button variant="destructive" size="sm" class="h-8" :disabled="busy || checking" @click="confirm">{{ t(changes.length ? 'jobs.releaseDelete' : 'jobs.releaseSlot') }}</Button>
    </div>
  </ResponsiveDialog>
</template>
