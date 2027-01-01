<script setup lang="ts">
// Time series: project (accent color) and system (neutral gray). Single axis, the vertical-line
// tooltip shows all series. The values are also written in the card header, so the
// tooltip is only for reading history.
import { computed, ref } from 'vue'
import { t } from '@/i18n'

interface Series { label: string; values: number[]; color: 'primary' | 'neutral' }
const props = defineProps<{ times: number[]; series: Series[]; max: number; format: (v: number) => string; label: string }>()

const W = 300
const H = 64
const PAD = 2
const hover = ref<number | null>(null)

const n = computed(() => props.times.length)
const x = (i: number) => (n.value <= 1 ? W : PAD + (i / (n.value - 1)) * (W - PAD * 2))
const y = (v: number) => H - PAD - (Math.min(v, props.max) / (props.max || 1)) * (H - PAD * 2)

const paths = computed(() =>
  props.series.map(s => ({
    ...s,
    line: s.values.map((v, i) => `${i ? 'L' : 'M'}${x(i).toFixed(1)},${y(v).toFixed(1)}`).join(''),
    area: s.values.length
      ? `M${x(0)},${H - PAD}` + s.values.map((v, i) => `L${x(i).toFixed(1)},${y(v).toFixed(1)}`).join('') + `L${x(s.values.length - 1)},${H - PAD}Z`
      : '',
  })),
)

function onMove(e: PointerEvent) {
  const el = e.currentTarget as SVGElement
  const r = el.getBoundingClientRect()
  const rel = ((e.clientX - r.left) / r.width) * W
  if (n.value < 2) return
  hover.value = Math.max(0, Math.min(n.value - 1, Math.round(((rel - PAD) / (W - PAD * 2)) * (n.value - 1))))
}
function onKey(e: KeyboardEvent) {
  if (!n.value) return
  const cur = hover.value ?? n.value - 1
  if (e.key === 'ArrowLeft') hover.value = Math.max(0, cur - 1)
  else if (e.key === 'ArrowRight') hover.value = Math.min(n.value - 1, cur + 1)
}

const tip = computed(() => {
  const i = hover.value
  if (i == null || i >= n.value) return null
  const secs = Math.round((Date.now() - props.times[i]!) / 1000)
  return {
    left: `${(x(i) / W) * 100}%`,
    flip: x(i) > W * 0.6,
    when: secs < 5 ? t('resources.now') : t('resources.secsAgo', { s: secs }),
    rows: props.series.map(s => ({ label: s.label, color: s.color, value: props.format(s.values[i] ?? 0) })),
  }
})
</script>

<template>
  <div class="relative">
    <svg
      :viewBox="`0 0 ${W} ${H}`" preserveAspectRatio="none" class="block h-16 w-full touch-none overflow-visible outline-none"
      role="img" :aria-label="label" tabindex="0"
      @pointermove="onMove" @pointerleave="hover = null" @focus="hover = n - 1" @blur="hover = null" @keydown="onKey"
    >
      <line :x1="0" :x2="W" :y1="H - PAD" :y2="H - PAD" class="stroke-border" stroke-width="1" vector-effect="non-scaling-stroke" />
      <line :x1="0" :x2="W" :y1="y(max / 2)" :y2="y(max / 2)" class="stroke-border/60" stroke-width="1" stroke-dasharray="2 3" vector-effect="non-scaling-stroke" />
      <template v-for="p in paths" :key="p.label">
        <path v-if="p.color === 'primary'" :d="p.area" class="fill-primary/10" />
        <path
          :d="p.line" fill="none" stroke-width="2" stroke-linejoin="round" stroke-linecap="round" vector-effect="non-scaling-stroke"
          :class="p.color === 'primary' ? 'stroke-primary' : 'stroke-muted-foreground/50'"
        />
      </template>
      <line
        v-if="hover != null" :x1="x(hover)" :x2="x(hover)" :y1="0" :y2="H"
        class="stroke-foreground/40" stroke-width="1" vector-effect="non-scaling-stroke"
      />
    </svg>
    <div
      v-if="tip" class="pointer-events-none absolute -top-1 z-10 min-w-28 -translate-y-full rounded-md border bg-popover px-2 py-1 text-[11px] shadow-md"
      :style="{ left: tip.left, transform: `translate(${tip.flip ? '-100%' : '0'}, -100%)` }"
    >
      <p class="text-muted-foreground">{{ tip.when }}</p>
      <p v-for="r in tip.rows" :key="r.label" class="flex items-center gap-1.5">
        <span class="h-0.5 w-2.5 rounded-full" :class="r.color === 'primary' ? 'bg-primary' : 'bg-muted-foreground/60'" />
        <span class="font-semibold tabular-nums">{{ r.value }}</span>
        <span class="text-muted-foreground">{{ r.label }}</span>
      </p>
    </div>
  </div>
</template>
