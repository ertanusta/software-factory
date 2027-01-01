<script setup lang="ts">
import { usePreferredDark } from '@vueuse/core'
import { watchEffect } from 'vue'
import { Toaster } from '@/components/ui/sonner'
import { TooltipProvider } from '@/components/ui/tooltip'
import { waitingCount } from '@/stores/notify'

// Follow the system theme
const dark = usePreferredDark()
watchEffect(() => document.documentElement.classList.toggle('dark', dark.value))
// Jobs waiting for the user, visible while another tab is open
watchEffect(() => { document.title = waitingCount.value ? `(${waitingCount.value}) Software Factory` : 'Software Factory' })
</script>

<template>
  <TooltipProvider>
    <RouterView />
  </TooltipProvider>
  <Toaster position="bottom-center" :theme="dark ? 'dark' : 'light'" rich-colors close-button />
</template>
