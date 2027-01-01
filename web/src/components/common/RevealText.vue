<script setup lang="ts">
// Renders untrusted text, showing invisible/bidi characters as escape sequences
import { computed } from 'vue'
import { revealInvisible } from '@/lib/unicode'

const props = defineProps<{ text: string }>()
const parts = computed(() => revealInvisible(props.text))
</script>

<template>
  <template v-for="(p, i) in parts" :key="i"><span v-if="p.hidden" class="rounded bg-destructive/10 px-0.5 font-mono text-[10px] text-destructive/80">{{ p.text }}</span><template v-else>{{ p.text }}</template></template>
</template>
