<script setup lang="ts">
// Settings > Process > Chain: nodes that run in order after Development (and Test). Part of the
// process form (same Save bar); only the list is edited here.
import { computed, ref } from 'vue'
import { ArrowDown, ArrowUp, Pencil, Plus, Trash2 } from 'lucide-vue-next'
import type { ChainNode } from '@/api'
import { t } from '@/i18n'
import { chainErrors, kindOf, newNode, ruleSummary, targetLabel, type NewNodeType } from '@/lib/chain'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import ChainNodeDialog from './ChainNodeDialog.vue'

const chain = defineModel<ChainNode[]>('chain', { required: true })
/** Restricted node commands computed by the server */
defineProps<{ askCommands?: string[] }>()

const errors = computed(() => chainErrors(chain.value))
const kinds: NewNodeType[] = ['prompt', 'script', 'merge', 'openPr', 'wait']

const dialogOpen = ref(false)
const editing = ref<ChainNode | null>(null)

function add(type: NewNodeType) {
  editing.value = newNode(type, chain.value)
  dialogOpen.value = true
}
function edit(n: ChainNode) {
  editing.value = n
  dialogOpen.value = true
}
function onSave(node: ChainNode) {
  const i = chain.value.findIndex(n => n.id === node.id)
  chain.value = i >= 0 ? chain.value.map(n => (n.id === node.id ? node : n)) : [...chain.value, node]
}
function move(i: number, d: -1 | 1) {
  const list = [...chain.value]
  const j = i + d
  if (j < 0 || j >= list.length) return
  ;[list[i], list[j]] = [list[j], list[i]]
  chain.value = list
}
function remove(i: number) {
  chain.value = chain.value.filter((_, k) => k !== i)
}
</script>

<template>
  <Card class="min-w-0 gap-0 rounded-xl py-0 shadow-xs xl:col-span-2">
    <div class="flex items-start gap-3 border-b px-4 py-3">
      <div class="min-w-0 flex-1">
        <h2 class="text-sm font-semibold">{{ t('pipeline.chain') }}</h2>
        <p class="text-xs text-muted-foreground">{{ t('pipeline.chainHint') }}</p>
      </div>
      <DropdownMenu>
        <DropdownMenuTrigger as-child>
          <Button variant="outline" size="sm" class="h-7 shrink-0 px-2 text-xs"><Plus class="size-3.5" /> {{ t('pipeline.chainAdd') }}</Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" class="w-40">
          <DropdownMenuItem v-for="k in kinds" :key="k" class="text-xs" @select="add(k)">{{ t(`pipeline.chainKinds.${k}`) }}</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
    <p v-if="!chain.length" class="px-4 py-3 text-xs text-muted-foreground">{{ t('pipeline.chainEmpty') }}</p>
    <ol v-else class="divide-y">
      <li v-for="(n, i) in chain" :key="n.id" class="flex items-start gap-2 px-3 py-1.5">
        <span class="mt-0.5 w-4 shrink-0 text-right text-[11px] text-muted-foreground tabular-nums">{{ i + 1 }}</span>
        <div class="min-w-0 flex-1">
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="min-w-0 max-w-full truncate text-[13px] font-medium">{{ n.name || '—' }}</span>
            <span class="rounded px-1.5 py-px text-[11px]" :class="kindOf(n) === 'unsupported' ? 'bg-destructive/10 text-destructive' : 'bg-muted text-muted-foreground'">{{ t(`pipeline.chainKinds.${kindOf(n)}`) }}</span>
          </div>
          <p v-if="n.kind.type === 'wait'" class="text-[11px] break-words text-muted-foreground">
            {{ ruleSummary(n, chain) }} · {{ t('pipeline.chainWaitFailShort', { t: targetLabel(n.onFail, chain) }) }}<template v-if="n.kind.timeoutHours"> · {{ t('pipeline.chainWaitTimeoutShort', { h: n.kind.timeoutHours }) }}</template>
          </p>
          <p v-else class="text-[11px] break-words text-muted-foreground">
            <template v-if="n.kind.type === 'openPr'">{{ n.kind.targetBranch || t('pipeline.chainDefaultBranch') }}<template v-if="n.kind.draft"> · {{ t('pipeline.chainDraftShort') }}</template> · </template>
            {{ t('pipeline.chainOnPass', { t: targetLabel(n.onPass, chain) }) }} · {{ t('pipeline.chainOnFail', { t: targetLabel(n.onFail, chain) }) }}
          </p>
          <p v-if="errors[n.id]" class="text-[11px] break-words text-destructive">{{ errors[n.id] }}</p>
        </div>
        <div class="flex shrink-0 items-center">
          <template v-if="kindOf(n) !== 'unsupported'">
            <Button variant="ghost" size="icon" class="size-6" :disabled="i === 0" :aria-label="t('pipeline.chainMoveUp')" @click="move(i, -1)"><ArrowUp class="size-3.5" /></Button>
            <Button variant="ghost" size="icon" class="size-6" :disabled="i === chain.length - 1" :aria-label="t('pipeline.chainMoveDown')" @click="move(i, 1)"><ArrowDown class="size-3.5" /></Button>
            <Button variant="ghost" size="icon" class="size-6" :aria-label="t('pipeline.chainEdit')" @click="edit(n)"><Pencil class="size-3.5" /></Button>
          </template>
          <Button variant="ghost" size="icon" class="size-6 text-destructive hover:text-destructive" :aria-label="t('common.delete')" @click="remove(i)"><Trash2 class="size-3.5" /></Button>
        </div>
      </li>
    </ol>
    <slot />
    <ChainNodeDialog v-model:open="dialogOpen" :node="editing" :chain="chain" :ask-commands="askCommands ?? []" @save="onSave" />
  </Card>
</template>
