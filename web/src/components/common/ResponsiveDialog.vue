<script setup lang="ts">
// Centered Dialog on tablet/desktop, bottom Sheet on phones.
// A bottom panel is much easier to reach with the thumb on a phone.
import { useMediaQuery } from '@vueuse/core'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'

const props = defineProps<{ title: string; description?: string; wide?: boolean; /** Id of the field that gets the focus at opening */ focus?: string }>()
const open = defineModel<boolean>('open', { default: false })
function onOpen(e: Event) {
  const el = props.focus && document.getElementById(props.focus)
  if (!el) return
  e.preventDefault()
  el.focus({ preventScroll: true })
}
const isDesktop = useMediaQuery('(min-width: 768px)')
</script>

<template>
  <Dialog v-if="isDesktop" v-model:open="open">
    <DialogContent class="gap-0 overflow-hidden rounded-2xl p-0" :class="wide ? 'flex max-h-[min(860px,92dvh)] flex-col sm:max-w-2xl' : 'sm:max-w-xl'" @open-auto-focus="onOpen">
      <DialogHeader :class="wide ? 'px-5 pt-5 pb-3' : 'px-6 pt-6 pb-4'">
        <DialogTitle>{{ title }}</DialogTitle>
        <!-- Title for screen readers when there is no description (also silences the aria-describedby warning) -->
        <DialogDescription :class="description ? '' : 'sr-only'">{{ description || title }}</DialogDescription>
      </DialogHeader>
      <slot />
    </DialogContent>
  </Dialog>

  <Sheet v-else v-model:open="open">
    <SheetContent side="bottom" class="flex max-h-[92dvh] flex-col gap-0 rounded-t-2xl p-0" @open-auto-focus="onOpen">
      <div class="mx-auto mt-2.5 h-1.5 w-10 rounded-full bg-muted-foreground/25" aria-hidden="true" />
      <SheetHeader class="px-5 pt-3 pb-3 text-left">
        <SheetTitle>{{ title }}</SheetTitle>
        <SheetDescription :class="description ? '' : 'sr-only'">{{ description || title }}</SheetDescription>
      </SheetHeader>
      <slot />
    </SheetContent>
  </Sheet>
</template>
