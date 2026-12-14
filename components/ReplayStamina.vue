<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import ReplaySectionTiming from './ReplaySectionTiming.vue'
import { formatMapTime, formatSigned, showNumber, type ReplayAnalytics } from '../utils/replay-display'

const props = defineProps<{ analytics?: ReplayAnalytics | null; durationMs?: number | null }>()
const runs = computed(() => props.analytics?.stream_runs ?? [])
const displayCount = ref(8)
const streamList = ref<HTMLElement | null>(null)
async function showMore() {
  const firstNew = displayCount.value
  displayCount.value += 8
  await nextTick()
  streamList.value?.querySelector<HTMLElement>(`[data-stream-index="${firstNew}"] > summary`)?.focus()
}
watch(() => props.analytics, () => { displayCount.value = 8 })
const chartStride = computed(() => Math.max(1, Math.ceil(runs.value.length / 240)))
const plotRuns = computed(() => chartStride.value === 1 ? runs.value : runs.value.filter((_, index) => index % chartStride.value === 0))
const observations = computed(() => runs.value.flatMap(run => run.taps?.median_interval_ms == null ? [] : [run.taps.median_interval_ms]))
const observedRange = computed(() => {
  if (!observations.value.length) return 'Unavailable'
  const lower = Math.min(...observations.value)
  const upper = Math.max(...observations.value)
  return lower === upper ? `${showNumber(lower)} ms` : `${showNumber(lower)}–${showNumber(upper)} ms`
})
const width = 620
const height = 150
const duration = computed(() => Math.max(1, props.durationMs ?? 0, ...runs.value.map(run => run.end_ms)))
const axis = computed(() => {
  const values = [...observations.value, ...runs.value.map(run => run.expected_interval_ms)]
  if (!values.length) return { min: 0, max: 1 }
  const min = Math.max(0, Math.floor((Math.min(...values) - 5) / 10) * 10)
  const max = Math.max(min + 20, Math.ceil((Math.max(...values) + 5) / 10) * 10)
  return { min, max }
})
const verticalTicks = computed(() => [axis.value.max, (axis.value.max + axis.value.min) / 2, axis.value.min])
const horizontalTicks = computed(() => Array.from({ length: 5 }, (_, i) => formatMapTime(duration.value * i / 4)))
const x = (ms: number) => 3 + (width - 6) * Math.max(0, ms) / duration.value
const y = (spacing: number) => height * (axis.value.max - spacing) / (axis.value.max - axis.value.min)
const timeRange = (start: number, end: number) => `${formatMapTime(start, true)}–${formatMapTime(end, true)}`
const inMs = (value?: number | null) => value == null ? '—' : `${showNumber(value)} ms`
const segments = computed(() => props.analytics?.short_stream_thirds ?? [])
</script>

<template>
  <section class="min-w-0 space-y-5" aria-label="Stamina analysis">
    <div>
      <h2 class="text-lg font-semibold tracking-tight text-white">Stamina</h2>
      <p class="mt-1 max-w-prose text-sm leading-relaxed text-zinc-400">Compare tap spacing in streams and estimated hit timing from early to late in the play.</p>
    </div>
    <section class="min-w-0 rounded-2xl border border-white/10 bg-zinc-900/60 p-4 sm:p-5" aria-label="Stream cadence">
      <div class="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h3 class="font-semibold text-white">Stream cadence</h3>
          <p v-if="runs.length" class="mt-1 text-sm text-zinc-400">{{ runs.length }} {{ runs.length === 1 ? 'stream' : 'streams' }} · Observed medians <span class="whitespace-nowrap">{{ observedRange }}</span></p>
        </div>
        <div v-if="runs.length" class="flex flex-wrap gap-3 text-xs text-zinc-300" aria-hidden="true">
          <span class="flex items-center gap-1.5"><span class="size-2 rounded-full bg-white" />Recorded median</span>
          <span class="flex items-center gap-1.5"><span class="w-4 border-t border-dashed border-zinc-300" />Map spacing</span>
        </div>
      </div>
      <figure v-if="runs.length" class="mt-4">
        <figcaption class="mb-3 text-xs font-medium text-zinc-300">Interval between presses (map ms)</figcaption>
        <div class="grid grid-cols-[2rem_minmax(0,1fr)] items-stretch gap-x-2 gap-y-2">
          <div class="relative text-xs tabular-nums text-zinc-400" aria-hidden="true">
            <span v-for="(tick, i) in verticalTicks" :key="tick" class="absolute right-0 -translate-y-1/2" :style="{ top: `${i * 50}%` }">{{ tick }}</span>
          </div>
          <svg :viewBox="`0 0 ${width} ${height}`" preserveAspectRatio="none" class="block h-32 w-full overflow-visible rounded bg-black/40 ring-1 ring-white/10 sm:h-40" role="img" aria-label="Recorded median tap spacing shown as solid points and required map spacing shown as dashed segments, by map time">
            <line :x1="0" :x2="width" :y1="height / 2" :y2="height / 2" stroke="#52525b" vector-effect="non-scaling-stroke" />
            <g v-for="run in plotRuns" :key="run.start_ms">
              <line :x1="x(run.start_ms)" :x2="Math.min(width + 2, Math.max(x(run.end_ms), x(run.start_ms) + 5))" :y1="y(run.expected_interval_ms)" :y2="y(run.expected_interval_ms)" stroke="#d4d4d8" stroke-dasharray="3 3" stroke-width="1.5" vector-effect="non-scaling-stroke" />
              <template v-if="run.taps?.median_interval_ms != null">
                <line :x1="x((run.start_ms + run.end_ms) / 2)" :x2="x((run.start_ms + run.end_ms) / 2)" :y1="y(run.expected_interval_ms)" :y2="y(run.taps.median_interval_ms)" stroke="#71717a" vector-effect="non-scaling-stroke" />
                <path :d="`M${x((run.start_ms + run.end_ms) / 2)},${y(run.taps.median_interval_ms)}h.01`" stroke="#ffffff" stroke-width="6" stroke-linecap="round" vector-effect="non-scaling-stroke"><title>{{ timeRange(run.start_ms, run.end_ms) }} · {{ inMs(run.taps.median_interval_ms) }} recorded · {{ inMs(run.expected_interval_ms) }} required</title></path>
              </template>
            </g>
          </svg>
          <span />
          <div aria-hidden="true" class="flex justify-between gap-1 text-xs tabular-nums text-zinc-400">
            <span v-for="(tick, index) in horizontalTicks" :key="index" :class="index % 2 === 1 ? 'hidden sm:inline' : ''">{{ tick }}</span>
          </div>
        </div>
        <p class="mt-2 flex flex-wrap justify-end gap-x-3 text-xs text-zinc-400"><span v-if="chartStride > 1">Chart samples every {{ chartStride }} streams</span><span>Elapsed map time</span></p>
      </figure>
      <p v-else class="mt-2 text-sm text-zinc-400">{{ analytics ? 'No streams were detected in this replay.' : 'Stream cadence is unavailable for this replay.' }}</p>
    </section>

    <ReplaySectionTiming v-if="analytics?.thirds.length" :sections="analytics.thirds" />

    <section v-if="runs.length" ref="streamList" class="min-w-0 space-y-2" aria-label="Individual streams">
      <div class="mb-3">
        <h3 class="font-semibold text-white">Individual streams</h3>
        <p class="mt-1 text-sm text-zinc-400">Open a stream for recorded press counts, alternation, and estimated timing.</p>
      </div>
      <details v-for="(run, index) in runs.slice(0, displayCount)" :key="run.start_ms" :data-stream-index="index" class="min-w-0 rounded-xl border border-white/10 bg-zinc-900/50 px-3 py-2 sm:px-4">
        <summary class="min-h-9 cursor-pointer py-2 text-sm text-zinc-200 focus-visible:outline-2 focus-visible:outline-white">
          <span class="font-semibold text-white">{{ timeRange(run.start_ms, run.end_ms) }}</span>
          <span class="ml-2 text-xs text-zinc-400">Stream {{ index + 1 }} · {{ run.targets }} targets</span>
          <span class="ml-2 inline-block text-xs tabular-nums text-zinc-300">{{ inMs(run.taps?.median_interval_ms) }} observed · {{ inMs(run.expected_interval_ms) }} required</span>
        </summary>
        <div class="space-y-4 border-t border-white/10 pb-2 pt-3">
          <dl class="grid grid-cols-2 gap-3 text-sm sm:grid-cols-4">
            <div v-if="run.taps?.press_timestamps != null"><dt class="text-xs text-zinc-400">Distinct presses</dt><dd class="mt-1 font-semibold">{{ run.taps.press_timestamps }}</dd></div>
            <div v-if="run.taps?.interval_iqr_ms != null"><dt class="text-xs text-zinc-400">Middle half of spacings spans</dt><dd class="mt-1 font-semibold">{{ inMs(run.taps.interval_iqr_ms) }}</dd></div>
            <div v-if="run.taps?.eligible_pairs"><dt class="text-xs text-zinc-400">Alternating press pairs</dt><dd class="mt-1 font-semibold">{{ run.taps.alternate_pairs }}/{{ run.taps.eligible_pairs }}</dd></div>
            <div v-if="run.taps?.intervals && run.taps.within_20ms_of_expected != null"><dt class="text-xs text-zinc-400">Within 20 ms of map spacing (playback)</dt><dd class="mt-1 font-semibold">{{ run.taps.within_20ms_of_expected }}/{{ run.taps.intervals }}</dd></div>
            <div v-if="run.taps?.left != null && run.taps?.right != null"><dt class="text-xs text-zinc-400">Left / right presses</dt><dd class="mt-1 font-semibold">{{ run.taps.left }} / {{ run.taps.right }}</dd></div>
            <div v-if="run.taps?.median_interval_ms"><dt class="text-xs text-zinc-400">Equivalent BPM (map time)</dt><dd class="mt-1 font-semibold">{{ showNumber(15_000 / run.taps.median_interval_ms, 0) }}</dd></div>
            <div v-if="run.mean_offset_ms != null"><dt class="text-xs text-zinc-400">Estimated average offset</dt><dd class="mt-1 font-semibold">{{ formatSigned(run.mean_offset_ms) }} ms</dd></div>
            <div v-if="run.estimated_ur != null"><dt class="text-xs text-zinc-400">Estimated unstable rate</dt><dd class="mt-1 font-semibold">{{ showNumber(run.estimated_ur) }}</dd></div>
          </dl>
          <p v-if="run.taps?.percentile_sample_stride" class="text-xs text-zinc-400">Press spacing statistics sample every {{ run.taps.percentile_sample_stride }} intervals.</p>
          <details v-if="run.quarters?.length" class="border-t border-white/10 pt-2">
            <summary class="min-h-8 cursor-pointer text-sm leading-8 text-zinc-200 focus-visible:outline-2 focus-visible:outline-white">Timing by stream quarter</summary>
            <div class="mt-2 overflow-x-auto" tabindex="0" role="region" aria-label="Timing by stream quarter">
              <table class="w-full text-left text-xs tabular-nums text-zinc-300">
                <thead><tr><th class="p-2" scope="col">Map time</th><th class="p-2" scope="col">Median spacing (map ms)</th><th class="p-2" scope="col">Est. offset (playback ms)</th><th class="p-2" scope="col">Est. UR</th></tr></thead>
                <tbody><tr v-for="part in run.quarters" :key="part.start_ms" class="border-t border-white/10"><th scope="row" class="p-2 font-normal">{{ timeRange(part.start_ms, part.end_ms) }}</th><td class="p-2">{{ showNumber(part.taps?.median_interval_ms) }}</td><td class="p-2">{{ formatSigned(part.mean_offset_ms) }}</td><td class="p-2">{{ showNumber(part.estimated_ur) }}</td></tr></tbody>
              </table>
            </div>
          </details>
        </div>
      </details>
      <button v-if="displayCount < runs.length" type="button" class="min-h-10 rounded-lg border border-white/15 px-3 text-sm text-zinc-200 hover:bg-white/10 focus-visible:outline-2 focus-visible:outline-white" @click="showMore">Show more streams ({{ runs.length - displayCount }} remaining)</button>
    </section>

    <details v-if="segments.length" class="rounded-xl border border-white/10 bg-zinc-900/50 px-3 py-2.5">
      <summary class="min-h-7 cursor-pointer text-sm leading-7 focus-visible:outline-2 focus-visible:outline-white">Short streams by section</summary>
      <p class="mt-2 text-sm text-zinc-400">Runs of up to 16 targets are grouped by their start time.</p>
      <div class="mt-2 overflow-x-auto" tabindex="0" role="region" aria-label="Short streams by section">
        <table class="w-full text-left text-xs tabular-nums text-zinc-300">
          <thead><tr><th class="p-2" scope="col">Map time</th><th class="p-2" scope="col">Streams</th><th class="p-2" scope="col">Median spacing (map ms)</th><th class="p-2" scope="col">Alternating pairs</th></tr></thead>
          <tbody><tr v-for="part in segments" :key="part.start_ms" class="border-t border-white/10"><th class="p-2 font-normal" scope="row">{{ timeRange(part.start_ms, part.end_ms) }}</th><td class="p-2">{{ part.runs }}</td><td class="p-2">{{ showNumber(part.median_interval_ms) }}</td><td class="p-2">{{ part.eligible_pairs ? `${part.alternate_pairs}/${part.eligible_pairs}` : '—' }}</td></tr></tbody>
        </table>
      </div>
    </details>
  </section>
</template>
