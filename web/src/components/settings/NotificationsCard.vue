<script setup lang="ts">
// Browser notifications; the choice and the permission belong to this browser
import { ref } from 'vue'
import { Bell } from 'lucide-vue-next'
import { t } from '@/i18n'
import { notificationsOn, notificationsSupported, permission, setNotifications } from '@/stores/notify'

const busy = ref(false)
async function toggle() {
  busy.value = true
  try {
    await setNotifications(!notificationsOn.value)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <section class="rounded-xl border bg-card p-3 shadow-xs sm:p-4">
    <div class="flex items-start gap-3">
      <div class="min-w-0 flex-1">
        <h2 class="flex items-center gap-1.5 text-[13px] font-medium"><Bell class="size-3.5" /> {{ t('notify.title') }}</h2>
        <p class="mt-0.5 text-xs text-muted-foreground">{{ t('notify.hint') }}</p>
      </div>
      <button
        type="button" role="switch" :aria-checked="notificationsOn" :aria-label="t('notify.title')"
        :disabled="busy || !notificationsSupported || permission === 'denied'"
        class="touch-area relative mt-0.5 flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors disabled:opacity-50"
        :class="notificationsOn ? 'bg-primary' : 'bg-muted'" @click="toggle"
      >
        <span class="size-3 rounded-full bg-background shadow transition-transform" :class="notificationsOn && 'translate-x-3'" />
      </button>
    </div>
    <p v-if="!notificationsSupported" class="mt-2 text-[11px] text-muted-foreground">{{ t('notify.unsupported') }}</p>
    <p v-else-if="permission === 'denied'" class="mt-2 text-[11px] text-destructive">{{ t('notify.denied') }}</p>
  </section>
</template>
