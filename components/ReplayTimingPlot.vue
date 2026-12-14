<script setup lang="ts">
import { computed, ref, useId } from 'vue'
import { formatMapTime, formatSigned, type TimingEvent, type TimeRange } from '../utils/replay-display'

const props = defineProps<{
  events: TimingEvent[]
  duration: number
  selection?: TimeRange | null
  comboBreaks?: number[]
  partialComboTrace?: boolean
}>()
const emit = defineEmits<{ inspectBreaks: [] }>()
const zoomed = defineModel<boolean>('zoomed', { default: false })
const titleId = useId()
const showBreaks = ref(true)
const maxPlotEvents = 3000
const idealPlotWidth = 1000
const plotHeight = 208
const domain = computed(() => {
  const region = props.selection
  if (!zoomed.value || !region) return { start: 0, end: props.duration }
  const padding = Math.max(100, (region.end_ms - region.start_ms) * .1)
  return { start: Math.max(0, region.start_ms - padding), end: Math.min(props.duration, region.end_ms + padding) }
})
const visible = computed(() => props.events.filter(event => event.time_ms >= domain.value.start && event.time_ms <= domain.value.end))
const offsetLimit = computed(() => {
  const max = props.events.reduce((value, event) => Math.max(value, Math.abs(event.offset_ms)), 25)
  return 20 * Math.ceil(max / 20)
})
const ticks = computed(() => Array.from({ length: 5 }, (_, i) => offsetLimit.value * (1 - i / 2)))
const domainLabel = computed(() => Array.from({ length: 5 }, (_, i) =>
  formatMapTime(domain.value.start + (domain.value.end - domain.value.start) * i / 4)))
const x = (ms: number) => idealPlotWidth * (ms - domain.value.start) / Math.max(1, domain.value.end - domain.value.start)
const y = (offset: number) => plotHeight * (1 - offset / offsetLimit.value) / 2
const series = computed(() => {
  const positive: string[] = []
  const negative: string[] = []
  const stride = Math.ceil(visible.value.length / maxPlotEvents) || 1
  for (let i = 0; i < visible.value.length; i += stride) {
    const event = visible.value[i]!
    const list = event.offset_ms < 0 ? negative : positive
    list.push(`M${x(event.time_ms).toFixed(2)},${y(event.offset_ms).toFixed(2)}h.01`)
  }
  return { early: negative.join(''), late: positive.join(''), sampled: stride > 1 }
})

const visibleBreaks = computed(() => (props.comboBreaks ?? []).filter(ms => ms >= domain.value.start && ms <= domain.value.end))
const hasInspectableBreak = computed(() => {
  const region = props.selection
  if (!zoomed.value || !region) return !!props.comboBreaks?.length
  return props.comboBreaks?.some(ms => ms >= region.start_ms && ms <= region.end_ms) ?? false
})
const breakTicks = computed(() => {
  const stride = Math.max(1, Math.ceil(visibleBreaks.value.length / 300))
  return visibleBreaks.value.filter((_, index) => index % stride === 0).map(ms => `M${x(ms).toFixed(2)},${plotHeight - 13}V${plotHeight - 1}`).join('')
})
</script>

<template>
  <figure class="overflow-hidden rounded-2xl border border-white/10 bg-black/30" :aria-labelledby="titleId" aria-label="Hit timing">
    <figcaption class="flex flex-wrap items-start justify-between gap-3 border-b border-white/10 px-4 py-3 sm:px-5">
      <div>
        <h3 :id="titleId" class="text-sm font-semibold text-white">Hit timing</h3>
        <p class="mt-1 text-xs text-zinc-400">Estimated offsets from replay inputs · playback milliseconds</p>
      </div>
      <div class="flex flex-wrap items-center gap-3 text-xs">
        <span class="flex items-center gap-1.5 text-cyan-100"><span aria-hidden="true" class="h-2 w-2 rounded-full bg-cyan-300" />Early (−)</span>
        <span class="flex items-center gap-1.5 text-amber-100"><span aria-hidden="true" class="h-2 w-2 rounded-full bg-amber-300" />Late (+)</span>
      </div>
    </figcaption>
    <div class="px-3 pb-3 pt-5 sm:px-5">
      <div class="grid grid-cols-[2.4rem_minmax(0,1fr)] sm:grid-cols-[3rem_minmax(0,1fr)]">
        <div aria-hidden="true" class="relative pr-2 text-right text-xs tabular-nums text-zinc-400">
          <span v-for="(tick, i) in ticks" :key="tick" class="absolute right-2 -translate-y-1/2" :class="{ 'font-semibold text-white': tick === 0 }" :style="{ top: `${25 * i}%` }">{{ formatSigned(tick, 0) }}</span>
        </div>
        <div class="overflow-hidden rounded bg-zinc-950/80 outline outline-white/10">
          <svg :viewBox="`0 0 ${idealPlotWidth} ${plotHeight}`" preserveAspectRatio="none" class="block h-48 w-full sm:h-60" role="img" aria-label="Estimated timing scatter plot. Early hits are below zero and late hits above.">
            <rect v-if="selection" :x="x(selection.start_ms)" :width="x(selection.end_ms) - x(selection.start_ms)" :height="plotHeight" fill="#fcd34d" fill-opacity="0.13" />
            <line v-for="tick in ticks.slice(1, 4)" :key="tick" x1="0" :x2="idealPlotWidth" :y1="y(tick)" :y2="y(tick)" :stroke="tick === 0 ? '#d4d4d8' : '#38383e'" :stroke-width="tick === 0 ? 1.1 : 0.8" vector-effect="non-scaling-stroke" />
            <line v-for="index in [1, 2, 3]" :key="index" :x1="index * idealPlotWidth / 4" :x2="index * idealPlotWidth / 4" y1="0" :y2="plotHeight" stroke="#38383e" stroke-width="0.8" vector-effect="non-scaling-stroke" />
            <path :d="series.early" fill="none" stroke="#67e8f9" stroke-opacity=".8" stroke-width="2.3" stroke-linecap="round" vector-effect="non-scaling-stroke" />
            <path :d="series.late" fill="none" stroke="#fcd34d" stroke-opacity=".8" stroke-width="2.3" stroke-linecap="round" vector-effect="non-scaling-stroke" />
            <path v-if="showBreaks && visibleBreaks.length" :d="breakTicks" fill="none" stroke="#fb7185" stroke-width="1.5" vector-effect="non-scaling-stroke" />
          </svg>
        </div>
        <div />
        <div class="mt-2 flex justify-between text-xs tabular-nums text-zinc-400" aria-hidden="true">
          <span v-for="(label, i) in domainLabel" :key="i" :class="{ 'hidden min-[380px]:inline': i % 2 !== 0 }">{{ label }}</span>
        </div>
      </div>
      <div class="mt-3 flex flex-wrap items-center justify-between gap-2 text-xs text-zinc-400">
        <span>Map time<template v-if="series.sampled"> · sampled chart</template></span>
        <button v-if="selection" type="button" class="min-h-9 rounded-md px-2 text-amber-100 underline underline-offset-2 focus-visible:outline-2 focus-visible:outline-amber-200" :aria-pressed="zoomed" @click="zoomed = !zoomed">{{ zoomed ? 'Show whole map' : 'Zoom to highlighted section' }}</button>
      </div>
      <div v-if="comboBreaks" class="mt-1 flex flex-wrap items-center gap-2 text-xs">
        <button type="button" class="flex min-h-9 items-center gap-1.5 rounded-md px-2 text-rose-100 hover:bg-white/10 focus-visible:outline-2 focus-visible:outline-rose-200" :aria-pressed="showBreaks" @click="showBreaks = !showBreaks"><span aria-hidden="true" class="h-2 w-2 rounded-full bg-rose-400" />{{ visibleBreaks.length }} modelled combo {{ visibleBreaks.length === 1 ? 'break' : 'breaks' }}<template v-if="zoomed"> in view</template><template v-if="partialComboTrace"> · available prefix</template></button>
        <button v-if="hasInspectableBreak" type="button" class="min-h-9 px-2 text-zinc-300 underline underline-offset-2" @click="emit('inspectBreaks')">Inspect breaks in Judgements</button>
      </div>
    </div>
  </figure>
</template>
