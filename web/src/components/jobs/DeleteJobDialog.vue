<script setup lang="ts">
// Deleting a job: names it and says what goes with it. The server releases the slot first and refuses if there are
// uncommitted changes in it, so those are looked up here.
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { LoaderCircle } from 'lucide-vue-next'
import { api, type Job } from '@/api'
import { t } from '@/i18n'
import { appState } from '@/stores/app'
import { jobsState, refreshSlots, removeJob } from '@/stores/jobs'
import { Button } from '@/components/ui/button'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'

const props = defineProps<{ job: Job; slotId: string | null }>()
const open = defineModel<boolean>('open', { default: false })
const emit = defineEmits<{ deleted: [] }>()

const teardown = computed(() => appState.projects.find(p => p.id === props.job.projectId)?.slots.teardown)
const lost = computed(() => {
  const j = props.job
  const branchGoes = !!j.branch && !!props.slotId && !!teardown.value?.deleteBranch
  const unmerged = j.branch && (j.stage !== 'done' || jobsState.unmerged[j.id])
  return [
    t(j.sessions.length || j.tasks?.length || j.checks?.length || j.spec ? 'jobs.delete.record' : 'jobs.delete.card'),
    ...(props.slotId ? [t('jobs.delete.slot', { id: props.slotId })] : []),
    ...(j.branch ? [t(branchGoes ? (unmerged ? 'jobs.delete.branchLost' : 'jobs.delete.branchGoes') : unmerged ? 'jobs.delete.branchStaysOpen' : 'jobs.delete.branchStays', { branch: j.branch })] : []),
    ...(j.prs?.length || j.external ? [t('jobs.delete.outside')] : []),
  ]
})

/** Why the server would refuse */
const blocked = ref('')
const files = ref<string[]>([])
const checking = ref(false)
const busy = ref(false)
watch(open, async (v) => {
  blocked.value = ''
  files.value = []
  // An earlier message would lie over the buttons on a phone
  if (v) toast.dismiss()
  if (!v || !props.slotId) return
  checking.value = true
  try {
    files.value = await api.slotChanges(props.job.projectId, props.slotId)
    if (files.value.length) blocked.value = t('jobs.delete.uncommitted', { n: files.value.length, id: props.slotId }, files.value.length)
  } catch (e) {
    blocked.value = (e as Error).message
  } finally {
    checking.value = false
  }
})
async function confirm() {
  busy.value = true
  const { id, key, projectId } = props.job
  try {
    await api.deleteJob(projectId, id)
    open.value = false
    emit('deleted')
    removeJob(id)
    toast.success(t('jobs.delete.done', { key }))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
    refreshSlots()
  }
}
const SHOWN = 5
</script>

<template>
  <ResponsiveDialog v-model:open="open" :title="t('jobs.delete.title', { key: job.key })" :description="job.title">
    <div class="space-y-3 px-5 pb-4 text-[13px] sm:px-6">
      <ul class="list-disc space-y-1 pl-4 [overflow-wrap:anywhere]" data-testid="delete-lost"><li v-for="l in lost" :key="l">{{ l }}</li></ul>
      <div v-if="blocked" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs">
        <p class="text-destructive">{{ blocked }}</p>
        <ul class="mt-1 space-y-0.5 font-mono text-[11px] text-muted-foreground">
          <li v-for="f in files.slice(0, SHOWN)" :key="f" class="truncate" :title="f">{{ f }}</li>
          <li v-if="files.length > SHOWN">+{{ files.length - SHOWN }}</li>
        </ul>
      </div>
      <p v-else class="text-xs text-muted-foreground">{{ t('jobs.delete.noUndo') }}</p>
    </div>
    <div class="flex flex-col-reverse gap-2 px-5 pb-6 sm:flex-row sm:justify-end sm:px-6">
      <Button variant="ghost" size="sm" class="h-8 pointer-coarse:h-9" @click="open = false">{{ t('common.cancel') }}</Button>
      <Button variant="destructive" size="sm" class="h-8 pointer-coarse:h-9" :disabled="busy || checking || !!blocked" @click="confirm"><LoaderCircle v-if="busy || checking" class="size-3.5 animate-spin" /> {{ t('jobs.delete.confirm', { key: job.key }) }}</Button>
    </div>
  </ResponsiveDialog>
</template>
