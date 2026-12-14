<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { showNumber, type ReplayTrendPoint, type TrendMetric } from '../utils/replay-display'

const props = defineProps<{ points: ReplayTrendPoint[]; period: 'daily' | 'weekly' | 'monthly' }>()
const metrics: { key: TrendMetric; label: string; unit: string }[] = [
  { key: 'accuracy_pct', label: 'Accuracy', unit: '%' },
  { key: 'estimated_ur', label: 'Estimated UR', unit: '' },
  { key: 'staged_estimated_ur', label: 'Staged estimated UR', unit: '' },
  { key: 'native_pp', label: 'Calculated PP', unit: 'pp' },
  { key: 'official_pp', label: 'Official PP', unit: 'pp' }
]
const metric = ref<TrendMetric>('accuracy_pct')
const cohort = ref('')
const cohortOf = (point: ReplayTrendPoint) => JSON.stringify([point.player, point.ruleset, point.client])
const cohorts = computed(() => [...new Map(props.points.map(point => [cohortOf(point), point])).entries()])
watch(cohorts, groups => {
  if (!groups.some(([key]) => key === cohort.value)) cohort.value = groups[0]?.[0] ?? ''
}, { immediate: true })
const label = computed(() => metrics.find(item => item.key === metric.value)!)
const series = computed(() => props.points.filter(point => cohortOf(point) === cohort.value).slice().sort((a, b) => a.period_start.localeCompare(b.period_start)))
const plot = computed(() => {
  const available = series.value.flatMap(point => point.metrics[metric.value]?.mean ?? [])
  const min = available.length ? Math.min(...available) : 0
  const max = available.length ? Math.max(...available) : 1
  const padding = Math.max(.25, (max - min) * .1)
  const first = Date.parse(series.value[0]?.period_start ?? '')
  const last = Date.parse(series.value.at(-1)?.period_start ?? '')
  const points = series.value.map((point, index) => {
    const value = point.metrics[metric.value]?.mean
    const date = Date.parse(point.period_start)
    const x = series.value.length === 1 ? 250 : 4 + 492 * (Number.isFinite(date) && last > first ? (date - first) / (last - first) : index / (series.value.length - 1))
    const y = value == null ? null : 150 * (max + padding - value) / (max - min + 2 * padding)
    return { point, x, y }
  })
  let path = ''
  let connected = false
  let previous: number | null = null
  for (const { point, x, y } of points) {
    const day = Date.parse(point.period_start)
    if (y === null) { connected = false; continue }
    const maxGap = (props.period === 'daily' ? 1 : props.period === 'weekly' ? 7 : 31) * 86400000
    path += `${connected && previous !== null && day - previous <= maxGap ? 'L' : 'M'}${x.toFixed(2)},${y.toFixed(2)}`
    connected = true
    previous = day
  }
  return { path, points, available: available.length, max: max + padding, min: min - padding }
})

const periodLabel = (date: string) => {
  const time = new Date(date)
  if (Number.isNaN(time.getTime())) return date
  return new Intl.DateTimeFormat(undefined, {
    month: 'short', ...(props.period === 'monthly' ? { year: 'numeric' } : { day: 'numeric' }), timeZone: 'UTC'
  }).format(time)
}
const sampleText = (point: ReplayTrendPoint) => `${point.metrics[metric.value]?.samples ?? 0}/${point.attempts}`
</script>

<template>
  <div class="min-w-0 space-y-3" v-if="series.length">
    <div class="flex flex-wrap gap-3">
      <label class="flex flex-wrap items-center gap-2 text-sm text-zinc-300">
        Metric
        <select v-model="metric" class="min-h-9 rounded-lg border border-white/15 bg-zinc-900 px-2 py-1 text-sm">
          <option v-for="entry in metrics" :key="entry.key" :value="entry.key">{{ entry.label }}</option>
        </select>
      </label>
      <label v-if="cohorts.length > 1" class="flex min-w-0 flex-wrap items-center gap-2 overflow-hidden text-sm text-zinc-300">
        Player and client
        <select v-model="cohort" class="min-h-9 max-w-full truncate rounded-lg border border-white/15 bg-zinc-900 px-2 py-1 text-sm">
          <option v-for="[key, point] in cohorts" :key="key" :value="key">{{ point.player }} · {{ point.client }}<template v-if="point.ruleset !== 0"> · mode {{ point.ruleset }}</template></option>
        </select>
      </label>
    </div>
    <figure v-if="plot.available" class="grid grid-cols-[2.4rem_minmax(0,1fr)] items-stretch gap-2 rounded-xl border border-white/10 bg-black/30 px-3 py-4 text-xs tabular-nums text-zinc-400">
      <div class="flex flex-col items-end justify-between" aria-hidden="true"><span>{{ showNumber(plot.max) }}</span><span>{{ showNumber(plot.min) }}</span></div>
      <svg viewBox="0 0 500 150" preserveAspectRatio="none" class="block h-36 w-full overflow-visible rounded bg-zinc-950/90 ring-1 ring-white/10" role="img" :aria-label="`${label.label} trend`">
        <line x1="0" x2="500" y1="75" y2="75" stroke="#3f3f46" vector-effect="non-scaling-stroke" />
        <path :d="plot.path" fill="none" stroke="#67e8f9" stroke-width="2" vector-effect="non-scaling-stroke" />
        <template v-for="({ point, x, y }) in plot.points" :key="point.period_start">
          <line v-if="y != null" :x1="x" :x2="x + .01" :y1="y" :y2="y" stroke="#a5f3fc" stroke-linecap="round" stroke-width="5" vector-effect="non-scaling-stroke">
            <title>{{ periodLabel(point.period_start) }} · {{ showNumber(point.metrics[metric]?.mean, 2) }} {{ label.unit }} · {{ sampleText(point) }} sampled</title>
          </line>
        </template>
      </svg>
      <span />
      <div class="flex justify-between gap-2"><span>{{ periodLabel(series[0]!.period_start) }}</span><span v-if="series.length > 1">{{ periodLabel(series.at(-1)!.period_start) }}</span></div>
    </figure>
    <p v-else class="text-sm text-zinc-400">{{ label.label }} is unavailable for this selection.</p>
    <details class="text-sm">
      <summary class="cursor-pointer text-zinc-300">Period values and coverage</summary>
      <div class="mt-2 max-h-80 overflow-auto">
        <table class="w-full text-left text-xs tabular-nums text-zinc-300">
          <thead><tr><th class="p-2" scope="col">Period (UTC)</th><th class="p-2" scope="col">{{ label.label }}<template v-if="label.unit"> ({{ label.unit }})</template></th><th class="p-2" scope="col">Attempts with data</th></tr></thead>
          <tbody><tr v-for="point in series" :key="point.period_start" class="border-t border-white/10"><th class="p-2 font-normal" scope="row">{{ point.period_start }}</th><td class="p-2">{{ showNumber(point.metrics[metric]?.mean, 2) }}</td><td class="p-2">{{ sampleText(point) }}</td></tr></tbody>
        </table>
      </div>
    </details>
  </div>
  <p v-else class="text-sm text-zinc-400">No trend observations are available for this selection.</p>
</template>
