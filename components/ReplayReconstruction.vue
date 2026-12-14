<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import { formatMapTime, formatSigned, type ReplayReconstruction, type TimeRange } from '../utils/replay-display'

const props = defineProps<{
  reconstruction?: ReplayReconstruction
  status?: string
  range?: TimeRange | null
  recordedCombo: number
  inspection?: { filter: 'breaks' | 'region'; sectionOnly: boolean } | null
}>()
const filter = ref('all')
const objectsPane = ref<HTMLDetailsElement | null>(null)
const modelLimitLabels: Record<string, string> = {
  reconstructed_outcomes_are_estimates: 'Individual outcomes are estimated from recorded inputs.',
  slider_tracking_depends_on_playback_sampling: 'Sparse input samples can affect slider tracking.',
  combo_order_depends_on_playback_sampling_for_simultaneous_judgements: 'Simultaneous judgements can occur in a different order than shown.',
  spinner_rotation_depends_on_playback_sampling: 'Sparse input samples can affect counted spinner rotations.',
  spun_out_spinner_judgements_unavailable: 'Spun Out spinner outcomes are unavailable.',
  classic_note_lock_approximates_drawable_lifetimes: 'Classic note lock uses approximate object lifetimes.'
}
const outcomeLabels: Record<string, string> = {
  replay_press: 'Matched a recorded press',
  classic_slider_subjudgements: 'Estimated from the Classic slider components',
  spinner_rotation: 'Estimated from recorded cursor rotation',
  hit_window_expired: 'The hit window expired',
  sample_dependent: 'May vary with input sampling'
}
const sectionOnly = ref(false)
const inspected = ref<number | null>(null)
const page = ref(0)
const pageSize = 25
watch(() => [props.reconstruction, props.range, filter.value, sectionOnly.value], () => {
  page.value = 0
  inspected.value = null
})
const fields: [string, string][] = [
  ['Great', 'great'], ['OK', 'ok'], ['Meh', 'meh'], ['Miss', 'miss'], ['Slider ticks / repeats hit', 'large_tick_hit'],
  ['Slider ticks / repeats missed', 'large_tick_miss'], ['Slider ends hit', 'slider_tail_hit'], ['Slider ends missed', 'slider_tail_miss'],
  ['Spinner spins', 'small_bonus'], ['Spinner bonus spins', 'large_bonus']
]
watch(() => props.inspection, async request => {
  if (!request) return
  filter.value = request.filter === 'breaks' ? 'breaks' : 'all'
  sectionOnly.value = request.sectionOnly
  await nextTick()
  if (objectsPane.value) objectsPane.value.open = true
  objectsPane.value?.focus()
}, { immediate: true })
const breakEvents = computed(() => (props.reconstruction?.combo_events ?? [])
  .filter(event => event.combo_before > 0 && event.combo_after === 0))
const breaks = computed(() => new Set(breakEvents.value.map(event => event.target_index)))
const scopedBreaks = computed(() => {
  const range = props.range
  if (!sectionOnly.value || !range) return breaks.value
  return new Set(breakEvents.value.filter(event =>
    event.judgement_map_ms >= range.start_ms && event.judgement_map_ms <= range.end_ms)
    .map(event => event.target_index))
})
const kinds = [['all', 'All objects'], ['circle', 'Circles'], ['slider', 'Sliders'], ['spinner', 'Spinners'], ['breaks', 'Modelled combo breaks']]
const objects = computed(() => (props.reconstruction?.objects ?? []).filter(object => {
  if (filter.value === 'breaks') return scopedBreaks.value.has(object.target_index)
  return (filter.value === 'all' || object.kind === filter.value) &&
    (!sectionOnly.value || !props.range || (object.end_time_ms >= props.range.start_ms && object.time_ms <= props.range.end_ms))
}))
const visible = computed(() => objects.value.slice(page.value * pageSize, (page.value + 1) * pageSize))
const comboByObject = computed(() => {
  const combo = new Map<number, { before: number; after: number }>()
  for (const event of props.reconstruction?.combo_events ?? []) {
    const prior = combo.get(event.target_index)
    combo.set(event.target_index, { before: prior?.before ?? event.combo_before, after: event.combo_after })
  }
  return combo
})
</script>

<template>
  <section v-if="reconstruction || status" class="min-w-0 space-y-3" aria-label="Estimated lazer judgements">
    <h3 class="font-semibold text-white">Estimated lazer judgements</h3>
    <p v-if="status" class="mt-2 text-sm leading-relaxed text-zinc-400">{{ status }}</p>
    <template v-if="reconstruction">
      <p class="mt-2 text-xs text-zinc-400">Observed input through {{ formatMapTime(reconstruction.observed_through_map_ms, true) }} · {{ reconstruction.counted_objects }} reconstructed objects · {{ breaks.size }} objects with modelled combo breaks</p>
      <p v-if="reconstruction.status === 'partial_reconstruction'" class="mt-2 text-xs text-zinc-400">Model counts cover available outcomes. Whole-play differences and maximum combo are unavailable. The combo trace ends before the first unavailable object.</p>
      <div class="mt-3 overflow-x-auto" tabindex="0" role="region" aria-label="Recorded and estimated judgements">
        <table class="w-full text-left text-xs tabular-nums text-zinc-300">
          <thead><tr><th class="p-2" scope="col">Judgement</th><th class="p-2" scope="col">Recorded</th><th class="p-2" scope="col">Reconstructed</th><th class="p-2" scope="col">Difference</th></tr></thead>
          <tbody>
            <tr v-for="[label, key] in fields" :key="key" v-show="reconstruction.recorded[key] != null || reconstruction.reconstructed[key] != null" class="border-t border-white/10">
              <th class="p-2 font-normal" scope="row">{{ label }}</th><td class="p-2">{{ reconstruction.recorded[key] ?? '—' }}</td><td class="p-2">{{ reconstruction.reconstructed[key] ?? '—' }}</td><td class="p-2">{{ formatSigned(reconstruction.discrepancies[key], 0) }}</td>
            </tr>
            <tr class="border-t border-white/10"><th class="p-2 font-normal" scope="row">Max combo</th><td class="p-2">{{ recordedCombo }}</td><td class="p-2">{{ reconstruction.estimated_max_combo ?? '—' }}</td><td class="p-2">{{ formatSigned(reconstruction.estimated_max_combo == null ? null : reconstruction.estimated_max_combo - recordedCombo, 0) }}</td></tr>
          </tbody>
        </table>
      </div>
      <details ref="objectsPane" tabindex="-1" class="mt-4 border-t border-white/10 pt-2">
        <summary class="min-h-8 cursor-pointer text-sm leading-8 text-zinc-200 focus-visible:outline-2 focus-visible:outline-white">Inspect individual objects</summary>
      <div class="mt-2 flex flex-wrap items-center gap-3 text-xs text-zinc-300">
        <label class="flex items-center gap-2">Objects
          <select v-model="filter" class="min-h-9 rounded-lg border border-white/15 bg-zinc-900 p-2"><option v-for="[key, label] in kinds" :key="key" :value="key">{{ label }}</option></select>
        </label>
        <label v-if="range" class="flex min-h-9 items-center gap-2"><input v-model="sectionOnly" type="checkbox" class="accent-amber-200"> Highlighted section</label>
      </div>
      <p v-if="!visible.length" class="mt-2 text-sm text-zinc-400">No objects in this selection.</p>
      <div v-else class="mt-2 max-h-96 overflow-auto text-xs text-zinc-300" tabindex="0" role="region" aria-label="Object estimates">
        <table class="w-full text-left tabular-nums">
          <thead class="sticky top-0 bg-zinc-950"><tr><th class="p-2" scope="col">Map time</th><th class="p-2" scope="col">Object</th><th class="p-2" scope="col">Result</th><th class="p-2" scope="col">Playback offset (ms)</th><th scope="col"><span class="sr-only">Details</span></th></tr></thead>
          <tbody>
            <template v-for="object in visible" :key="object.target_index">
              <tr class="border-t border-white/10">
                <td class="p-2">{{ formatMapTime(object.time_ms, true) }}</td><td class="p-2 capitalize">{{ object.kind }}</td><td class="p-2 capitalize">{{ object.result || object.head?.result || '—' }}</td><td class="p-2">{{ formatSigned(object.offset_ms ?? object.head?.offset_ms) }}</td>
                <td class="p-2"><button type="button" class="min-h-8 whitespace-nowrap text-cyan-100 underline underline-offset-2" :aria-expanded="inspected === object.target_index" @click="inspected = inspected === object.target_index ? null : object.target_index">{{ inspected === object.target_index ? 'Close details' : 'Details' }}</button></td>
              </tr>
              <tr v-if="inspected === object.target_index" class="bg-white/5">
                <td colspan="5" class="space-y-2 p-3">
                  <p v-if="object.cause || object.head?.cause">{{ outcomeLabels[object.cause || object.head?.cause || ''] ?? (object.cause || object.head?.cause)?.replaceAll('_', ' ') }}</p>
                  <p v-if="comboByObject.has(object.target_index)">Model combo · {{ comboByObject.get(object.target_index)?.before }} → {{ comboByObject.get(object.target_index)?.after }}</p>
                  <p v-if="object.kind !== 'spinner'">Stack height · {{ object.stack_height }}</p>
                  <p v-if="object.spinner">Spinner · {{ object.spinner.spins }}/{{ object.spinner.required_spins }} required rotations · {{ object.spinner.bonus_spins }} bonus spins</p>
                  <ul v-if="object.slider_events?.length" class="max-h-40 space-y-0.5 overflow-auto" aria-label="Slider events">
                    <li v-for="(event, index) in object.slider_events" :key="index" class="capitalize">{{ formatMapTime(event.time_ms, true) }} · {{ event.kind }} · {{ event.hit == null ? 'unavailable' : event.hit ? 'hit' : 'miss' }}</li>
                  </ul>
                </td>
              </tr>
            </template>
          </tbody>
        </table>
      </div>
      <div v-if="objects.length > pageSize" class="mt-3 flex flex-wrap items-center justify-between gap-2 text-xs text-zinc-300">
        <button type="button" class="min-h-9 rounded-lg border border-white/15 px-3 disabled:opacity-50" :disabled="page === 0" @click="page--; inspected = null">Previous</button>
        <span>{{ page * pageSize + 1 }}–{{ Math.min(objects.length, (page + 1) * pageSize) }} of {{ objects.length }}</span>
        <button type="button" class="min-h-9 rounded-lg border border-white/15 px-3 disabled:opacity-50" :disabled="(page + 1) * pageSize >= objects.length" @click="page++; inspected = null">Next</button>
      </div>
      </details>
      <details v-if="reconstruction.limitations.length" class="mt-3 border-t border-white/10 pt-3 text-xs text-zinc-400">
        <summary class="cursor-pointer">Model limitations and reference</summary>
        <ul class="mt-2 list-disc space-y-0.5 pl-4"><li v-for="item in reconstruction.limitations" :key="item">{{ modelLimitLabels[item] ?? item.replaceAll('_', ' ') }}</li></ul>
        <p v-if="reconstruction.reference_revision" class="mt-2 break-all">osu!lazer ruleset revision {{ reconstruction.reference_revision }}</p>
      </details>
    </template>
  </section>
</template>
