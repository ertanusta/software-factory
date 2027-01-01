<script setup lang="ts">
// One-time approval of the ssh/credential settings the repo uses for remote operations (fetch/push).
// Values are read from the repo at that moment, secret parts arrive masked; approval sends the
// fingerprints of the shown list (if the list changed meanwhile the server returns 409 and the list
// reloads). Executable values always arrive in full; if there is a masked entry it can't be approved
// until opened with "Show full value" (the full value is fetched from the server in that request, stored nowhere).
import { computed, onMounted, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Eye, KeyRound, LoaderCircle, ShieldCheck } from 'lucide-vue-next'
import { api, ApiError, type RemoteConfigView } from '@/api'
import { t } from '@/i18n'
import { Button } from '@/components/ui/button'

/** `onlyPending`: only repos awaiting approval (in job detail) */
const props = defineProps<{ projectId: string; repo?: string; onlyPending?: boolean }>()
const emit = defineEmits<{ approved: [] }>()

const views = ref<RemoteConfigView[]>([])
const busy = ref<string | null>(null)
const loadError = ref<string | null>(null)

const shown = computed(() => views.value.filter(v => (!props.repo || v.repo === props.repo) && (props.onlyPending ? v.needsApproval || v.error : v.entries.length || v.error)))

async function load() {
  try {
    views.value = await api.remoteConfig(props.projectId)
    loadError.value = null
  } catch (e) {
    loadError.value = (e as Error).message
  }
}

/** Fetches a repo's unmasked values (only that repo's row changes) */
async function reveal(v: RemoteConfigView) {
  busy.value = v.repo
  try {
    const fresh = await api.remoteConfig(props.projectId, v.repo)
    const r = fresh.find(x => x.repo === v.repo)
    if (r) views.value = views.value.map(x => (x.repo === v.repo ? r : x))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = null
  }
}

const rejected = (v: RemoteConfigView) => v.entries.some(e => e.rejected)
const canApprove = (v: RemoteConfigView) => !rejected(v) && (!v.masked || v.revealed)

async function approve(v: RemoteConfigView) {
  busy.value = v.repo
  try {
    views.value = await api.approveRemoteConfig(props.projectId, v.repo, v.entries.map(e => e.fingerprint), v.revealed)
    toast.success(t('git.remoteApproval.approvedToast'))
    emit('approved')
  } catch (e) {
    if (e instanceof ApiError && e.status === 409) {
      toast.error(t('git.remoteApproval.changed'))
      await load()
    } else {
      toast.error((e as Error).message)
    }
  } finally {
    busy.value = null
  }
}

onMounted(load)
watch(() => [props.projectId, props.repo], load)
defineExpose({ reload: load })
</script>

<template>
  <div v-if="shown.length || loadError" class="space-y-1.5">
    <p v-if="loadError" class="text-[11px] text-destructive">{{ t('git.remoteApproval.error', { e: loadError }) }}</p>
    <div v-for="v in shown" :key="v.repo" class="rounded-lg border px-3 py-1.5" :class="v.needsApproval && 'border-warning/40 bg-warning-soft'">
      <div v-if="v.error" class="text-[11px] text-destructive">{{ v.name }}: {{ t('git.remoteApproval.error', { e: v.error }) }}</div>
      <template v-else-if="v.needsApproval">
        <div class="flex items-start gap-2">
          <KeyRound class="mt-0.5 size-3.5 shrink-0 text-warning" />
          <div class="min-w-0 flex-1">
            <p class="text-xs font-medium">{{ v.name }} · {{ t('git.remoteApproval.title') }}</p>
            <p class="text-[11px] text-muted-foreground">{{ t('git.remoteApproval.body') }}</p>
            <ul class="mt-1 space-y-px font-mono text-[11px]">
              <li v-for="e in v.entries" :key="e.fingerprint" class="break-all" :class="!e.approved && 'font-semibold text-warning'">
                {{ e.key }} = {{ e.value }}
                <span v-if="e.rejected" class="block font-sans font-normal text-destructive">{{ t('git.remoteApproval.rejected', { r: e.rejected }) }}</span>
              </li>
            </ul>
            <p v-if="v.masked && !v.revealed" class="mt-1 text-[11px] text-muted-foreground">{{ t('git.remoteApproval.maskedHint') }}</p>
          </div>
          <div class="flex shrink-0 flex-col items-end gap-1">
            <Button v-if="v.masked && !v.revealed" variant="outline" size="sm" class="h-7 px-2 text-xs" :disabled="busy === v.repo" @click="reveal(v)">
              <Eye class="size-3.5" /> {{ t('git.remoteApproval.reveal') }}
            </Button>
            <Button size="sm" class="h-7 px-2 text-xs" :disabled="busy === v.repo || !canApprove(v)" @click="approve(v)">
              <LoaderCircle v-if="busy === v.repo" class="size-3.5 animate-spin" />
              {{ t('git.remoteApproval.approve') }}
            </Button>
          </div>
        </div>
      </template>
      <div v-else class="flex items-center gap-1.5 text-[11px] text-muted-foreground">
        <ShieldCheck class="size-3.5 text-success" /> {{ v.name }} · {{ t('git.remoteApproval.approved', { n: v.entries.length }) }}
      </div>
    </div>
  </div>
</template>
