<script setup lang="ts">
import { computed } from 'vue'
import { formatMapTime, formatSigned, showNumber, type ReplayAnalytics } from '../utils/replay-display'

const props = defineProps<{ analytics: ReplayAnalytics; selected: number; duration: number; canInspect?: boolean }>()
const emit = defineEmits<{ select: [index: number]; timing: []; judgements: [] }>()
const active = computed(() => props.analytics.choke_regions[props.selected])
const seconds = (value: number) => formatMapTime(value, true)
const position = (value: number) => Math.max(0, Math.min(100, 100 * value / Math.max(1, props.duration)))
const metrics = [
  ['Target accuracy estimate (%)', 'estimated_accuracy_pct'],
  ['Estimated unstable rate', 'estimated_ur'],
  ['Timing bias (playback ms)', 'mean_offset_ms'],
  ['Aim error (playfield units)', 'mean_aim_error']
] as const
</script>

<template>
  <section class="min-w-0 space-y-4" aria-label="Estimated choke regions">
    <div>
      <h3 class="text-lg font-semibold tracking-tight text-white">Choke Point</h3>
      <p class="mt-1 text-sm leading-relaxed text-zinc-400">Compare flagged sections with the whole play and with similar windows on the map.</p>
    </div>
    <template v-if="active">
      <div class="rounded-xl border border-white/10 bg-black/20 p-3 sm:p-4">
        <p class="mb-2 text-xs text-zinc-400">Flagged sections by map time</p>
        <div class="relative h-4 overflow-hidden rounded border border-white/10 bg-zinc-900/80" role="img" aria-label="Locations of flagged sections on the map timeline">
          <span v-for="(region, index) in analytics.choke_regions" :key="index" class="absolute inset-y-0 min-w-[2px] border-l border-amber-300/50" :class="index === selected ? 'bg-amber-300' : 'bg-amber-300/35'" :style="{ left: `${position(region.start_ms)}%`, width: `${position(region.end_ms) - position(region.start_ms)}%` }" />
        </div>
        <div class="mt-1 flex justify-between text-xs tabular-nums text-zinc-400"><span>0:00</span><span>{{ formatMapTime(duration) }}</span></div>
        <div class="mt-3 flex flex-wrap gap-2" role="group" aria-label="Select a choke region">
          <button v-for="(region, index) in analytics.choke_regions" :key="index" type="button" class="min-h-9 rounded-lg border border-white/15 px-2.5 text-xs tabular-nums hover:bg-white/10 focus-visible:outline-2 focus-visible:outline-amber-200" :class="{ 'border-amber-300/50 bg-amber-300/10 text-amber-100': index === selected }" :aria-pressed="index === selected" @click="emit('select', index)">
            {{ seconds(region.start_ms) }}–{{ seconds(region.end_ms) }}
          </button>
        </div>
      </div>
      <div class="flex flex-wrap items-start justify-between gap-3">
        <div>
          <p class="text-lg font-semibold tabular-nums text-white">{{ seconds(active.peak_window.start_ms) }}–{{ seconds(active.peak_window.end_ms) }}</p>
          <p class="mt-1 text-sm text-zinc-300">Peak window · severity {{ showNumber(active.severity) }}/100 · {{ active.confidence }} confidence</p>
          <p class="mt-1 text-xs text-zinc-400">{{ active.peak_window.timing_targets }} modelled targets · {{ active.context_windows }} comparable windows · {{ active.supporting_windows }} supporting windows</p>
        </div>
        <div class="flex flex-wrap gap-2">
          <button type="button" class="min-h-9 rounded-lg border border-white/15 px-3 text-sm hover:bg-white/10 focus-visible:outline-2 focus-visible:outline-white" @click="emit('timing')">Zoom in Timing</button>
          <button v-if="canInspect" type="button" class="min-h-9 rounded-lg border border-white/15 px-3 text-sm hover:bg-white/10 focus-visible:outline-2 focus-visible:outline-white" @click="emit('judgements')">Inspect in Judgements</button>
        </div>
      </div>
      <div class="overflow-x-auto rounded-xl border border-white/10" tabindex="0" role="region" aria-label="Estimated choke comparison">
        <table class="w-full text-left text-xs tabular-nums text-zinc-300">
          <thead class="bg-white/5"><tr><th class="p-2.5" scope="col">Estimate</th><th class="p-2.5" scope="col">Peak window</th><th class="p-2.5" scope="col">Whole play</th><th class="p-2.5" scope="col">Similar windows</th></tr></thead>
          <tbody>
            <tr v-for="[label, key] in metrics" :key="key" class="border-t border-white/10">
              <th class="p-2.5 font-normal" scope="row">{{ label }}</th>
              <td class="p-2.5 text-white">{{ (key === 'mean_offset_ms' ? formatSigned : showNumber)(active.peak_window[key]) }}</td>
              <td class="p-2.5">{{ (key === 'mean_offset_ms' ? formatSigned : showNumber)(analytics.whole[key]) }}</td>
              <td class="p-2.5">{{ (key === 'mean_offset_ms' ? formatSigned : showNumber)(active.context[key]) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </template>
    <p v-else class="rounded-xl border border-white/10 p-4 text-sm text-zinc-400">{{ analytics.whole.estimated_accuracy_pct == null ? 'Choke estimates are unavailable for this replay.' : 'No region met the comparison threshold.' }}</p>
    <details v-if="analytics.provenance?.choke_regions" class="rounded-xl border border-white/10 p-3">
      <summary class="min-h-8 cursor-pointer text-sm font-semibold leading-8 focus-visible:outline-2 focus-visible:outline-white">How regions are flagged</summary>
      <p class="mt-1 text-sm leading-relaxed text-zinc-400">{{ analytics.provenance.choke_regions }}</p>
    </details>
  </section>
</template>
