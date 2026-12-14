<script setup lang="ts">
import { computed } from 'vue'
import { formatSigned, showNumber, type ReplayAnalytics } from '../utils/replay-display'

const props = defineProps<{ analytics: ReplayAnalytics; selected: number }>()
const rows = computed(() => {
  const active = props.analytics.choke_regions[props.selected]
  return [
    ['Whole play', props.analytics.whole],
    ...props.analytics.thirds.map((metric, index) => [['Early', 'Middle', 'Late'][index] ?? `Section ${index + 1}`, metric] as const),
    ...(active ? [['Selected choke peak', active.peak_window] as const] : [])
  ] as const
})
const cursor = computed(() => props.analytics.cursor)
const motionUnits = computed(() => props.analytics.clock_rate == null ? 'map time' : 'playback time')
</script>

<template>
  <section class="min-w-0 space-y-3" aria-label="Estimated aim">
    <div>
      <h3 class="font-semibold text-white">Estimated aim</h3>
      <p class="mt-1 text-sm leading-relaxed text-zinc-400">Positive aim offsets reach beyond the target. Negative offsets fall short along the approach direction.</p>
    </div>
    <div v-if="analytics.whole.signed_aim_samples || analytics.whole.mean_aim_error != null" class="overflow-x-auto rounded-xl border border-white/10" tabindex="0" role="region" aria-label="Aim by map section">
      <table class="w-full text-left text-xs tabular-nums text-zinc-300">
        <thead class="bg-white/5"><tr><th class="p-2.5" scope="col">Section</th><th class="p-2.5" scope="col">Mean error (units)</th><th class="p-2.5" scope="col">Signed offset (units)</th><th class="p-2.5" scope="col">Beyond / short</th><th class="p-2.5" scope="col">Signed samples</th></tr></thead>
        <tbody>
          <tr v-for="[label, metric] in rows" :key="label" class="border-t border-white/10">
            <th class="p-2.5 font-normal" scope="row">{{ label }}</th><td class="p-2.5">{{ showNumber(metric.mean_aim_error) }}</td><td class="p-2.5">{{ formatSigned(metric.mean_signed_aim_offset) }}</td><td class="p-2.5">{{ metric.aim_overshoots ?? '—' }} / {{ metric.aim_undershoots ?? '—' }}</td><td class="p-2.5">{{ metric.signed_aim_samples ?? '—' }}</td>
          </tr>
        </tbody>
      </table>
    </div>
    <p v-else class="text-sm text-zinc-400">Aim estimates are unavailable for these targets.</p>
    <details v-if="cursor?.sampled_velocity_p90 != null || cursor?.sampled_acceleration_p90 != null" class="rounded-xl border border-white/10 p-3">
      <summary class="min-h-8 cursor-pointer text-sm font-semibold leading-8 focus-visible:outline-2 focus-visible:outline-white">Cursor speed and acceleration</summary>
      <p class="mb-2 text-sm text-zinc-400">Movement within the map uses {{ motionUnits }} and playfield units.</p>
      <dl class="grid grid-cols-2 gap-3 text-xs sm:grid-cols-4">
        <div><dt class="text-zinc-400">Median speed</dt><dd class="mt-0.5 font-semibold">{{ showNumber(cursor?.sampled_velocity_p50, 0) }} units/s</dd></div>
        <div><dt class="text-zinc-400">90th percentile speed</dt><dd class="mt-0.5 font-semibold">{{ showNumber(cursor?.sampled_velocity_p90, 0) }} units/s</dd></div>
        <div><dt class="text-zinc-400">Median acceleration</dt><dd class="mt-0.5 font-semibold">{{ showNumber(cursor?.sampled_acceleration_p50, 0) }} units/s²</dd></div>
        <div><dt class="text-zinc-400">90th percentile acceleration</dt><dd class="mt-0.5 font-semibold">{{ showNumber(cursor?.sampled_acceleration_p90, 0) }} units/s²</dd></div>
      </dl>
    </details>
  </section>
</template>
