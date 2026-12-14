<script setup lang="ts">
import { formatMapTime, formatSigned, showNumber, type ReplayMetric } from '../utils/replay-display'

defineProps<{ sections: ReplayMetric[] }>()

const labels = ['Early', 'Middle', 'Late']
const spread = (variance?: number | null) => variance == null || variance < 0 ? null : Math.sqrt(variance)
const inMs = (value?: number | null) => value == null ? '—' : `${showNumber(value)} ms`
const signedMs = (value?: number | null) => value == null ? '—' : `${formatSigned(value)} ms`
</script>

<template>
  <section v-if="sections.length" class="min-w-0 space-y-3" aria-label="Timing across the play">
    <div>
      <h3 class="font-semibold text-white">Timing across the play</h3>
      <p class="mt-1 text-sm leading-relaxed text-zinc-400">Map targets are split into three groups. Hit offsets and spread are estimated in playback milliseconds.</p>
    </div>
    <div class="grid gap-2 sm:grid-cols-3">
      <article v-for="(section, index) in sections" :key="index" class="min-w-0 rounded-xl border border-white/10 bg-black/25 px-3 py-3 sm:p-4">
        <header class="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
          <h4 class="text-sm font-semibold text-white">{{ labels[index] ?? `Section ${index + 1}` }}</h4>
          <span class="text-xs tabular-nums text-zinc-400">{{ formatMapTime(section.start_ms) }}–{{ formatMapTime(section.end_ms) }}</span>
        </header>
        <dl class="mt-3 grid grid-cols-2 gap-3 tabular-nums">
          <div>
            <dt class="text-xs text-zinc-400">Timing spread</dt>
            <dd class="mt-0.5 text-lg font-semibold text-white">{{ inMs(spread(section.offset_variance_ms2)) }}</dd>
          </div>
          <div>
            <dt class="text-xs text-zinc-400">Average offset</dt>
            <dd class="mt-0.5 text-lg font-semibold text-white">{{ signedMs(section.mean_offset_ms) }}</dd>
          </div>
        </dl>
        <p v-if="section.matched != null" class="mt-2 text-xs text-zinc-400">{{ section.matched.toLocaleString() }}/{{ section.timing_targets.toLocaleString() }} targets matched</p>
      </article>
    </div>
    <details class="rounded-xl border border-white/10 bg-black/15 px-3 py-2.5 text-sm">
      <summary class="min-h-7 cursor-pointer leading-7 text-zinc-200 focus-visible:outline-2 focus-visible:outline-white">Section metrics and definitions</summary>
      <p class="mt-2 text-sm leading-relaxed text-zinc-400">Spread is the standard deviation of matched offsets. A positive offset is late and a negative offset is early. Unstable rate is ten times the spread.</p>
      <div class="mt-2 overflow-x-auto" tabindex="0" role="region" aria-label="Estimated section metrics">
        <table class="w-full text-left text-xs tabular-nums text-zinc-300">
          <thead><tr class="text-zinc-400"><th scope="col" class="p-2">Section</th><th scope="col" class="p-2">Estimated UR</th><th scope="col" class="p-2">Variance (ms²)</th></tr></thead>
          <tbody>
            <tr v-for="(section, index) in sections" :key="index" class="border-t border-white/10">
              <th scope="row" class="p-2 font-normal">{{ labels[index] ?? `Section ${index + 1}` }}</th><td class="p-2">{{ showNumber(section.estimated_ur) }}</td><td class="p-2">{{ showNumber(section.offset_variance_ms2) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </details>
  </section>
</template>
