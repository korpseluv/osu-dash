<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, shallowRef, useId, watch } from 'vue'
import { formatMapTime, formatPlayedAt, formatSigned, recordedAccuracy, replayDigest, showNumber as number, type ReplaySummary, type ReplayAnalytics, type TimingEvent, type FailedReplayPrefix, type ReplayReconstruction as Reconstruction } from '../utils/replay-display'

import ReplayAnalyticsPanel from './ReplayAnalytics.vue'
import ReplayTimingPlot from './ReplayTimingPlot.vue'
import ReplayReconstruction from './ReplayReconstruction.vue'
import ReplayStamina from './ReplayStamina.vue'
import ReplayAim from './ReplayAim.vue'

type Frame = { time_ms: number; x: number; y: number; buttons: number }
type Counts = { great?: number; ok?: number; meh?: number; miss?: number }
type TimingSection = {
  start_ms: number
  end_ms: number
  targets: number
  unmatched: number
  estimated_ur: number | null
  mean_offset_ms: number | null
}
type Timing = {
  clock_rate?: number
  confidence?: string
  limitations?: string[]
  targets: number
  matched: number
  recorded_hits: number
  estimated_ur: number
  mean_offset_ms: number
  mean_aim_error: number
  early: number
  late: number
  events: TimingEvent[]
  sections: TimingSection[] | null
  reconstructed: Counts
  recorded: Counts
}
type Report = ReplaySummary & {
  inputs: {
    frame_count: number
    first_frame_ms: number
    last_frame_ms: number
    left_presses: number
    right_presses: number
    cursor_travel_playfield_units: number
    mean_press_interval_ms: number | null
  }
  frames?: Frame[]
  beatmap?: {
    title: string
    difficulty: string
    timing_status: string
    staged_timing_status?: string
    staged_timing?: Timing
    lazer_reconstruction?: Reconstruction
    lazer_reconstruction_status?: string
    timing?: Timing
  }
  performance?: {
    star_rating?: number
    official_pp?: number | null
    accuracy_target?: { accuracy_pct: number; pp: number }
    assumptions?: Record<string, string>
    choke_scenarios?: {
      start_ms: number
      end_ms: number
      assumed_corrected_misses: number
      baseline_pp: number
      pp: number
      delta_pp: number
    }[]
  }
  analytics?: ReplayAnalytics & { failed_prefix?: FailedReplayPrefix | null }
  failed_prefix?: FailedReplayPrefix
  analytics_status?: string
  hit_timing_unavailable_reason: string
}

const { replayDigest: attempt, drawer } = defineProps<{
  replayDigest?: string | null
  drawer?: boolean
}>()
const emit = defineEmits<{ loaded: [report: ReplaySummary] }>()
const titleId = useId()
const tabs = [
  { key: 'score', label: 'Score' },
  { key: 'timing', label: 'Timing' },
  { key: 'stamina', label: 'Stamina' },
  { key: 'choke', label: 'Choke Point' },
  { key: 'inputs', label: 'Aim & Input' },
  { key: 'judgements', label: 'Judgements' },
  { key: 'performance', label: 'Performance' }
] as const
type Tab = (typeof tabs)[number]['key']
const activeTab = ref<Tab>('timing')
const tabId = (tab: Tab) => `${titleId}-tab-${tab}`
const panelId = (tab: Tab) => `${titleId}-panel-${tab}`
const regionIndex = ref(0)
const focusFixedWindow = ref(false)
const timingZoom = ref(false)
const report = shallowRef<Report | null>(null)
const error = ref('')
const loading = ref(false)
const position = ref(0)
const cursorInspection = ref(false)
const sectionSize = ref(16)
const inspection = shallowRef<{ filter: 'breaks' | 'region'; sectionOnly: boolean } | null>(null)
const regions = computed(() => report.value?.analytics?.choke_regions ?? [])
const selectedRegion = computed(() => regions.value[regionIndex.value])

function selectTab(tab: Tab) {
  inspection.value = null
  cursorInspection.value = false
  activeTab.value = tab
}

async function jumpTo(tab: Tab) {
  activeTab.value = tab
  await nextTick()
  document.getElementById(panelId(tab))?.focus()
}

function tabKeydown(event: KeyboardEvent, tab: Tab) {
  if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return
  event.preventDefault()
  const index = tabs.findIndex(item => item.key === tab)
  const last = tabs.length - 1
  const next = event.key === 'Home' ? 0 : event.key === 'End' ? last
    : event.key === 'ArrowLeft' ? (index + last) % tabs.length : (index + 1) % tabs.length
  const nextTab = tabs[next]?.key
  if (!nextTab) return
  selectTab(nextTab)
  document.getElementById(tabId(nextTab))?.focus()
}

function selectRegion(index: number) {
  regionIndex.value = index
  focusFixedWindow.value = false
}

function zoomInTiming(fixedWindow = false) {
  focusFixedWindow.value = fixedWindow
  timingZoom.value = true
  void jumpTo('timing')
}

function inspectJudgements(filter: 'breaks' | 'region') {
  inspection.value = { filter, sectionOnly: filter === 'region' || !!(timingZoom.value && regionRange.value) }
  activeTab.value = 'judgements'
}

function inspectCursorAt(ms: number) {
  seekTo(ms)
  cursorInspection.value = true
  void jumpTo('inputs')
}

let request: AbortController | null = null
let loadVersion = 0

onMounted(() => reload())
watch(() => attempt, () => { selectTab('timing'); void reload() })
onBeforeUnmount(() => request?.abort())

async function reload() {
  const digest = replayDigest(attempt)
  const version = ++loadVersion
  request?.abort()
  request = new AbortController()
  loading.value = true
  report.value = null
  error.value = ''
  try {
    const path = digest ? `/api/replays/${digest}/analysis` : '/api/replay-analysis'
    const candidate = await $fetch<Report>(path, { signal: request.signal })
    if (version === loadVersion) load(candidate)
  } catch (failure) {
    if (version !== loadVersion) return
    const status = (failure as { statusCode?: number }).statusCode
    if (!digest && status === 404) return
    error.value = status === 404 || status === 409 ? 'This replay file is unavailable or changed.'
      : status === 422 ? 'The replay could not be decoded.'
      : status === 429 || status === 503 ? 'Another replay analysis is running. Try again shortly.'
      : 'Unable to load the replay report.'
  } finally {
    if (version === loadVersion) loading.value = false
  }
}

function load(candidate: unknown) {
  if (!candidate || typeof candidate !== 'object') throw new Error('Invalid replay report.')
  const incoming = candidate as Report
  if (typeof incoming.metadata?.Name !== 'string' || !Number.isFinite(incoming.metadata?.Score) ||
      !Number.isFinite(incoming.inputs?.frame_count) || !Number.isFinite(incoming.inputs?.last_frame_ms) ||
      !Number.isFinite(incoming.inputs?.first_frame_ms) ||
      (incoming.frames !== undefined && !Array.isArray(incoming.frames)) ||
      [incoming.beatmap?.timing, incoming.beatmap?.staged_timing].some(value => value && !Array.isArray(value.events))) {
    throw new Error('Choose a JSON report generated by osu!dash.')
  }
  report.value = incoming
  emit('loaded', incoming)
  regionIndex.value = 0
  inspection.value = null
  timingZoom.value = false
  focusFixedWindow.value = false
  const firstFrame = incoming.frames?.findIndex(frame => frame.time_ms >= 0) ?? -1
  position.value = Math.max(0, firstFrame)
  cursorInspection.value = false
  sectionSize.value = 16
  if (!drawer) activeTab.value = incoming.beatmap?.staged_timing || incoming.beatmap?.timing ? 'timing' : 'inputs'
}

async function openFile(event: Event) {
  const field = event.target as HTMLInputElement
  const file = field.files?.[0]
  if (!file) return
  const version = ++loadVersion
  request?.abort()
  loading.value = false
  try {
    if (file.size > 16 * 1024 * 1024) throw new Error('The replay report is larger than 16 MB.')
    const candidate = JSON.parse(await file.text())
    if (version === loadVersion) {
      load(candidate)
      error.value = ''
    }
  } catch (failure) {
    if (version === loadVersion) error.value = failure instanceof Error ? failure.message : 'Unable to open the replay report.'
  } finally {
    field.value = ''
  }
}

const timingLimitLabels: Record<string, string> = {
  unstacked_targets: 'Target positions use the map before stacking is applied.',
  slider_bodies_excluded: 'Timing uses slider heads. Slider bodies are excluded.',
  spinner_judgements_excluded: 'Spinner outcomes are excluded from this timing estimate.',
  note_lock_unmodeled: 'The timing estimate does not simulate note lock.',
  circle_stacking_for_map_format_6_or_newer: 'Circle stacking applies where the map format supports it.',
  slider_paths_and_endpoint_stacking_unmodeled: 'Slider paths and end stacking are excluded.',
  slider_judgements_unavailable: 'Slider judgements stay unavailable in this timing estimate.',
  spinner_judgements_unavailable: 'Spinner judgements stay unavailable in this timing estimate.'
}
const frames = computed(() => report.value?.frames ?? [])
const timing = computed(() => report.value?.beatmap?.timing ?? report.value?.beatmap?.staged_timing)
const timingStatus = computed(() => report.value?.beatmap?.staged_timing && !report.value.beatmap.timing
  ? report.value.beatmap.staged_timing_status
  : report.value?.beatmap?.timing_status ?? report.value?.hit_timing_unavailable_reason)
const regionRange = computed(() => focusFixedWindow.value ? worstWindow.value : selectedRegion.value)
const canInspect = computed(() => !!report.value?.beatmap?.lazer_reconstruction?.objects.length)
const exactBeatmap = computed(() => report.value?.beatmap?.checksum_verified === true)
const failedPrefix = computed(() => report.value?.analytics?.failed_prefix ?? report.value?.failed_prefix)
const comboBreaks = computed(() => report.value?.beatmap?.lazer_reconstruction?.combo_events
  .filter(event => event.combo_before > 0 && event.combo_after === 0)
  .map(event => event.judgement_map_ms))
const accuracy = computed(() => report.value ? recordedAccuracy(report.value) : null)
const officialPP = computed(() => report.value?.official_score?.pp ?? report.value?.performance?.official_pp)
const stars = computed(() => report.value?.performance?.star_rating ?? report.value?.official_score?.stars)
const playedAt = computed(() => formatPlayedAt(report.value?.metadata.PlayedAt))
const current = computed(() => frames.value[position.value])
const trail = computed(() => frames.value.slice(Math.max(0, position.value - 45), position.value + 1)
  .map(frame => `${frame.x},${frame.y}`).join(' '))
const lastTime = computed(() => Math.max(1, report.value?.inputs.last_frame_ms ?? 1, timing.value?.events.at(-1)?.time_ms ?? 1, report.value?.analytics?.whole.end_ms ?? 1))
const offsetRange = computed(() => (timing.value?.events ?? []).reduce((max, event) => Math.max(max, Math.abs(event.offset_ms)), 25))
const x = (ms: number) => 12 + 496 * Math.max(0, ms) / lastTime.value
const countsLabels = [['Great', 'great'], ['OK', 'ok'], ['Meh', 'meh'], ['Miss', 'miss']] as const
const recorded = computed(() => report.value?.metadata.ScoreInfo?.statistics)
const windows = computed(() => (timing.value?.sections ?? []).filter(section => section.targets === sectionSize.value))
const worstWindow = computed(() => windows.value.reduce<TimingSection | undefined>((worst, section) =>
  !worst || section.unmatched > worst.unmatched ||
  (section.unmatched === worst.unmatched && (section.estimated_ur ?? 0) > (worst.estimated_ur ?? 0)) ? section : worst, undefined))
const sectionHasSignal = computed(() => Boolean(worstWindow.value && (
  worstWindow.value.unmatched > 0 || (worstWindow.value.estimated_ur ?? 0) > (timing.value?.estimated_ur ?? 0)
)))
const bins = computed(() => {
  const counts = Array.from({ length: 25 }, () => 0)
  for (const event of timing.value?.events ?? []) {
    const slot = Math.min(24, Math.max(0, Math.floor(12.5 * (1 + event.offset_ms / offsetRange.value))))
    counts[slot] = (counts[slot] ?? 0) + 1
  }
  return counts
})
const maxBin = computed(() => Math.max(1, ...bins.value))
const taps = computed(() => {
  const result: { ms: number; interval: number; left: boolean; right: boolean }[] = []
  let previous = frames.value[0]
  let last: number | undefined
  for (let index = 1; index < frames.value.length; index++) {
    const next = frames.value[index]
    if (!next || !previous) break
    const left = Boolean(next.buttons & 5) && !(previous.buttons & 5)
    const right = Boolean(next.buttons & 10) && !(previous.buttons & 10)
    if ((left || right) && next.time_ms !== last) {
      if (last !== undefined) result.push({ ms: next.time_ms, interval: next.time_ms - last, left, right })
      last = next.time_ms
    }
    previous = next
  }
  return result
})
const tapRange = computed(() => taps.value.reduce((max, tap) => Math.max(max, tap.interval), 1))
const seconds = (ms: number) => formatMapTime(ms, true)

function seekTo(ms: number) {
  let index = frames.value.findIndex(frame => frame.time_ms >= ms)
  if (index < 0) index = frames.value.length - 1
  position.value = Math.max(0, index)
}
</script>

<template>
  <section class="min-w-0 space-y-4" :class="drawer ? '' : 'silky-card rounded-3xl border border-white/10 bg-white/5 p-4 sm:p-7'" :aria-labelledby="drawer ? undefined : titleId">
    <div v-if="!drawer" class="flex flex-wrap items-start justify-between gap-4">
      <div class="min-w-0">
        <h2 :id="titleId" class="break-words text-xl font-semibold tracking-tight text-white sm:text-2xl">{{ report?.beatmap?.title || 'Local replay analysis' }}</h2>
        <p v-if="report" class="mt-1 break-words text-sm text-zinc-300">{{ report.beatmap?.difficulty || report.metadata.Name }}<template v-if="stars != null"> · {{ number(stars, 2) }} {{ report.performance?.star_rating == null ? 'base stars' : 'stars' }}</template></p>
        <div v-if="report && (exactBeatmap || report.metadata.ScoreInfo?.mods?.length)" class="mt-2 flex flex-wrap items-center gap-1.5 text-xs text-zinc-300">
          <span v-for="mod in report.metadata.ScoreInfo?.mods" :key="mod.acronym" class="rounded-full border border-white/15 bg-white/5 px-2 py-0.5">{{ mod.acronym }}</span>
          <span v-if="exactBeatmap" class="text-zinc-400">Exact beatmap matched</span>
        </div>
        <p v-if="!report && !loading" class="mt-1 text-sm text-zinc-400">Select a replay from the list or open a JSON report generated by osu!dash.</p>
      </div>
      <label class="cursor-pointer rounded-xl border border-white/15 px-3 py-2 text-sm text-white hover:bg-white/10 focus-within:ring-2 focus-within:ring-cyan-300">
        Open replay report
        <input type="file" accept=".json,application/json" class="sr-only" @change="openFile">
      </label>
    </div>
    <p v-if="loading" role="status" class="text-sm text-zinc-400">{{ attempt ? 'Analyzing replay…' : 'Loading replay report…' }}</p>
    <div v-if="error" class="flex flex-wrap items-center gap-2 text-sm text-red-300">
      <p role="alert">{{ error }}</p>
      <button v-if="attempt && !loading" type="button" class="underline underline-offset-2" @click="reload">Retry replay analysis</button>
    </div>


    <div v-if="drawer || report" class="flex flex-wrap items-center gap-2 text-sm text-white/80" role="tablist" aria-label="Replay analysis categories">
      <button
        v-for="tab in tabs" :id="tabId(tab.key)" :key="tab.key" type="button" role="tab"
        class="min-h-8 rounded-full border px-3 py-1 transition focus-visible:outline-2 focus-visible:outline-white"
        :class="activeTab === tab.key ? 'border-white/40 bg-white/10 text-white' : 'border-white/10 bg-transparent text-zinc-400 hover:text-white'"
        :aria-selected="activeTab === tab.key" :aria-controls="panelId(tab.key)" :tabindex="activeTab === tab.key ? 0 : -1"
        @click="selectTab(tab.key)" @keydown="tabKeydown($event, tab.key)"
      >{{ tab.label }}</button>
    </div>
    <div v-for="tab in tabs" :id="panelId(tab.key)" :key="tab.key" :hidden="activeTab !== tab.key || !report" role="tabpanel" :aria-labelledby="tabId(tab.key)" tabindex="0" class="min-w-0 rounded-md focus-visible:outline-2 focus-visible:outline-white">
    <template v-if="report && activeTab === tab.key">
      <section v-if="activeTab === 'score'" class="min-w-0 space-y-4" aria-label="Recorded score">
        <div>
          <h3 class="text-lg font-semibold tracking-tight text-white">Recorded score</h3>
          <p class="mt-1 text-sm text-zinc-400">From the replay export<template v-if="playedAt"> · {{ playedAt }}</template></p>
        </div>
        <dl class="grid grid-cols-2 gap-2 sm:grid-cols-5">
          <div class="min-w-0 rounded-xl border border-white/10 bg-black/20 px-3 py-2">
            <dt class="text-xs text-zinc-400">Score</dt><dd class="mt-0.5 font-semibold tabular-nums text-white">{{ report.metadata.Score.toLocaleString() }}</dd>
          </div>
          <div v-if="report.metadata.ScoreInfo?.rank" class="min-w-0 rounded-xl border border-white/10 bg-black/20 px-3 py-2">
            <dt class="text-xs text-zinc-400">Grade</dt><dd class="mt-0.5 font-semibold text-white">{{ report.metadata.ScoreInfo.rank }}</dd>
          </div>
          <div v-if="accuracy != null" class="min-w-0 rounded-xl border border-white/10 bg-black/20 px-3 py-2">
            <dt class="text-xs text-zinc-400">Accuracy</dt><dd class="mt-0.5 font-semibold tabular-nums text-white">{{ number(accuracy, 2) }}%</dd>
          </div>
          <div class="min-w-0 rounded-xl border border-white/10 bg-black/20 px-3 py-2">
            <dt class="text-xs text-zinc-400">Misses</dt><dd class="mt-0.5 font-semibold tabular-nums text-white">{{ recorded?.miss ?? report.metadata.CountMiss }}</dd>
          </div>
          <div class="min-w-0 rounded-xl border border-white/10 bg-black/20 px-3 py-2">
            <dt class="text-xs text-zinc-400">Max combo</dt><dd class="mt-0.5 font-semibold tabular-nums text-white">{{ report.metadata.MaxCombo }}<template v-if="report.official_score?.full_combo ?? report.metadata.FullCombo"> FC</template></dd>
          </div>
        </dl>
        <div class="rounded-xl border border-white/10 bg-white/5 px-3 py-2.5 text-sm text-zinc-300">
          <p v-if="exactBeatmap">Exact beatmap verified against the replay checksum.</p>
          <p v-else>{{ report.beatmap ? 'This report has no beatmap verification status.' : 'An exact beatmap is required for map-based analysis.' }}</p>
          <p v-if="report.metadata.ScoreInfo?.mods?.length" class="mt-1">Mods · {{ report.metadata.ScoreInfo.mods.map(mod => mod.acronym).join(', ') }}</p>
          <p v-if="stars != null" class="mt-1">{{ number(stars, 2) }} {{ report.performance?.star_rating == null ? 'base stars' : 'calculated stars' }}</p>
          <p v-if="report.official_score?.source === 'osu_api_cache' && report.official_score.accuracy != null" class="mt-1">Accuracy from the matching cached osu! score.</p>
        </div>

      <div v-if="failedPrefix" class="rounded-xl border border-amber-300/20 bg-amber-300/5 p-3 text-sm text-zinc-300">
        <h3 class="font-semibold text-amber-100">Failed attempt · recorded prefix</h3>
        <p class="mt-1">Input ends at {{ seconds(failedPrefix.last_recorded_frame_map_ms) }}. The observed span covers {{ failedPrefix.map_objects_in_observed_span }}/{{ failedPrefix.map_objects_total }} map objects.</p>
        <p v-if="failedPrefix.last_reconstructed_judgement_map_ms != null" class="mt-1 text-xs text-zinc-400">Latest reconstructed judgement at {{ seconds(failedPrefix.last_reconstructed_judgement_map_ms) }}.</p>
        <p class="mt-1 text-xs text-zinc-400">{{ failedPrefix.provenance }}</p>
      </div>

      </section>


      <section v-else-if="activeTab === 'timing'" class="min-w-0 space-y-4" aria-label="Estimated timing">
        <h3 class="text-lg font-semibold tracking-tight text-white">Timing</h3>
        <template v-if="timing">
          <p v-if="timing.clock_rate && timing.clock_rate !== 1" class="text-sm text-zinc-400">{{ timing.clock_rate }}× playback</p>
          <dl class="grid grid-cols-2 gap-3 text-white sm:grid-cols-4">
            <div><dt class="text-xs text-zinc-400">Estimated UR</dt><dd class="text-xl font-semibold">{{ number(timing.estimated_ur) }}</dd></div>
            <div><dt class="text-xs text-zinc-400">Timing bias</dt><dd class="text-xl font-semibold tabular-nums">{{ formatSigned(timing.mean_offset_ms) }} ms</dd></div>
            <div><dt class="text-xs text-zinc-400">Early / late</dt><dd class="text-xl font-semibold">{{ timing.early }} / {{ timing.late }}</dd></div>
            <div><dt class="text-xs text-zinc-400">Matched targets</dt><dd class="text-xl font-semibold">{{ timing.matched }} / {{ timing.targets }}</dd></div>
          </dl>


          <p v-if="regionRange" class="flex flex-wrap items-center justify-between gap-2 text-sm text-zinc-300">
            <span>Highlighted section {{ seconds(regionRange.start_ms) }}–{{ seconds(regionRange.end_ms) }}</span>
            <button type="button" class="min-h-9 text-cyan-100 underline underline-offset-2 focus-visible:outline-2 focus-visible:outline-white" @click="jumpTo('choke')">Compare in Choke Point</button>
          </p>
          <ReplayTimingPlot v-if="timing.events.length" v-model:zoomed="timingZoom" :events="timing.events" :duration="lastTime" :selection="regionRange" :combo-breaks="comboBreaks" :partial-combo-trace="report.beatmap?.lazer_reconstruction?.status === 'partial_reconstruction'" @inspect-breaks="inspectJudgements('breaks')" />
          <p v-else class="rounded-xl border border-white/10 p-4 text-sm text-zinc-400">No matched hit offsets are available to plot.</p>
          <details v-if="timing.events.length" class="rounded-xl border border-white/10 p-3">
            <summary class="min-h-8 cursor-pointer text-sm font-semibold leading-8 text-white focus-visible:outline-2 focus-visible:outline-white">Hit error distribution</summary>
            <div class="mt-2 sm:max-w-md">
            <figure class="min-w-0 rounded-xl border border-white/10 bg-black/25 p-3">
              <svg viewBox="0 0 200 100" class="mt-2 w-full" role="img" aria-label="Distribution of estimated hit errors">
                <rect v-for="(count, index) in bins" :key="index" :x="index * 8" :y="100 - count / maxBin * 98" width="6" :height="count / maxBin * 98" :fill="index < 12 ? '#67e8f9' : index > 12 ? '#fcd34d' : '#fafafa'" />
              </svg>
              <div class="flex justify-between text-xs text-zinc-400"><span>−{{ number(offsetRange, 1) }} ms</span><span>0</span><span>+{{ number(offsetRange, 1) }} ms</span></div>
            </figure>

            </div>
          </details>
            <details v-if="timingStatus || timing.limitations?.length" class="mt-3 border-t border-white/10 pt-2">
              <summary class="min-h-8 cursor-pointer text-sm leading-8 text-zinc-300 focus-visible:outline-2 focus-visible:outline-white">What the timing model covers</summary>
              <p v-if="timingStatus" class="mt-1 text-sm leading-relaxed text-zinc-400">{{ timingStatus }}</p>
              <ul v-if="timing.limitations?.length" class="mt-2 list-disc space-y-1 pl-4 text-sm text-zinc-400">
                <li v-for="limit in timing.limitations" :key="limit">{{ timingLimitLabels[limit] ?? limit.replaceAll('_', ' ') }}</li>
              </ul>
            </details>

        </template>
        <p v-else class="rounded-xl border border-white/10 p-4 text-sm text-zinc-400">{{ report.beatmap?.staged_timing_status || timingStatus || 'Hit timing is unavailable for this replay.' }}</p>
      </section>

      <ReplayStamina v-else-if="activeTab === 'stamina'" :analytics="report.analytics" :duration-ms="lastTime" />

      <div v-else-if="activeTab === 'choke'" class="min-w-0 space-y-4">
        <ReplayAnalyticsPanel v-if="report.analytics" :analytics="report.analytics" :selected="regionIndex" :duration="lastTime" :can-inspect="canInspect" @select="selectRegion" @timing="zoomInTiming()" @judgements="selectRegion(regionIndex); inspectJudgements('region')" />
        <section v-else aria-label="Choke Point">
          <h3 class="text-lg font-semibold tracking-tight text-white">Choke Point</h3>
          <p class="mt-2 text-sm text-zinc-400">{{ report.analytics_status || 'Choke comparisons are unavailable for this report.' }}</p>
        </section>
            <div v-if="timing?.sections?.length" class="min-w-0 rounded-xl border border-white/10 p-3">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <h3 class="text-sm font-semibold text-white">Fixed-size window comparison</h3>
                <select v-model.number="sectionSize" aria-label="Section size" class="rounded-lg border border-white/15 bg-zinc-900 p-1 text-xs text-zinc-200">
                  <option :value="16">16 targets</option><option :value="32">32 targets</option>
                </select>
              </div>
              <template v-if="worstWindow && sectionHasSignal">
                <p class="mt-3 text-sm text-white">{{ seconds(worstWindow.start_ms) }} to {{ seconds(worstWindow.end_ms) }}</p>
                <p class="text-xs text-zinc-400">{{ worstWindow.unmatched }}/{{ worstWindow.targets }} unmatched · {{ number(worstWindow.estimated_ur) }} estimated UR ({{ number(timing.estimated_ur) }} overall)</p>
                <div class="mt-2 flex flex-wrap gap-3 text-sm">
                  <button type="button" class="min-h-9 text-cyan-100 underline underline-offset-2" @click="zoomInTiming(true)">Zoom in Timing</button>
                  <button v-if="frames.length" type="button" class="min-h-9 text-cyan-100 underline underline-offset-2" @click="inspectCursorAt(worstWindow.start_ms)">Inspect in Aim &amp; Input</button>
                </div>
              </template>
              <p v-else class="mt-3 text-xs text-zinc-400">No timing or matching outlier was detected in the available windows.</p>
            </div>

      </div>

      <section v-else-if="activeTab === 'inputs'" class="min-w-0 space-y-3" aria-label="Recorded input">
        <div>
          <h3 class="text-lg font-semibold tracking-tight text-white">Aim &amp; Input</h3>
          <p class="mt-1 text-sm text-zinc-400">Recorded input totals from the replay. Press spacing uses map time.</p>
        </div>
        <dl class="grid grid-cols-2 gap-3 rounded-xl border border-white/10 bg-black/20 p-3 text-white sm:grid-cols-4">
          <div><dt class="text-xs text-zinc-400">Left / right presses</dt><dd class="font-semibold">{{ report.inputs.left_presses.toLocaleString() }} / {{ report.inputs.right_presses.toLocaleString() }}</dd></div>
          <div v-if="report.inputs.mean_press_interval_ms != null"><dt class="text-xs text-zinc-400">Average press spacing</dt><dd class="font-semibold tabular-nums">{{ number(report.inputs.mean_press_interval_ms) }} ms</dd></div>
          <div><dt class="text-xs text-zinc-400">Cursor travel</dt><dd class="font-semibold">{{ Math.round(report.inputs.cursor_travel_playfield_units).toLocaleString() }} <span class="block text-xs font-normal text-zinc-400">playfield units</span></dd></div>
          <div><dt class="text-xs text-zinc-400">Frames</dt><dd class="font-semibold">{{ report.inputs.frame_count.toLocaleString() }}</dd></div>
        </dl>
        <ReplayAim v-if="report.analytics" :analytics="report.analytics" :selected="regionIndex" />
        <p v-else class="text-sm text-zinc-400">Aim estimates are unavailable for this report.</p>
        <details :open="cursorInspection || undefined" class="rounded-xl border border-white/10 bg-black/15 p-3">
          <summary class="min-h-8 cursor-pointer text-sm font-semibold leading-8 text-white focus-visible:outline-2 focus-visible:outline-white">Cursor and press timeline</summary>
          <div v-if="current" class="mt-2 grid gap-3 md:grid-cols-2">
          <figure class="rounded-xl border border-white/10 bg-black/25 p-3">
            <figcaption class="flex justify-between text-sm text-zinc-300"><span>Recorded cursor path</span><span>{{ seconds(current.time_ms) }}</span></figcaption>
            <svg viewBox="0 0 512 384" class="mt-2 w-full max-h-72 overflow-hidden rounded border border-white/10" role="img" aria-label="Recorded cursor and recent movement on the osu! playfield">
              <polyline :points="trail" fill="none" stroke="#67e8f9" stroke-width="2" />
              <circle :cx="current.x" :cy="current.y" r="6" :fill="current.buttons & 15 ? '#fcd34d' : '#67e8f9'" />
            </svg>
            <input v-model.number="position" type="range" min="0" :max="frames.length - 1" class="mt-3 w-full accent-cyan-300" aria-label="Scrub replay cursor">
          </figure>
          <figure class="rounded-xl border border-white/10 bg-black/25 p-3">
            <figcaption class="text-sm text-zinc-300">Tapping intervals over time</figcaption>
            <svg viewBox="0 0 520 144" class="mt-2 w-full" role="img" aria-label="Intervals between distinct recorded press timestamps in map time">
              <line :x1="x(current.time_ms)" :x2="x(current.time_ms)" y1="8" y2="136" stroke="#71717a" />
              <circle v-for="tap in taps" :key="tap.ms" :cx="x(tap.ms)" :cy="136 - 125 * tap.interval / tapRange" r="2" :fill="tap.left ? '#67e8f9' : '#fcd34d'" />
            </svg>
            <div class="flex justify-between text-xs text-zinc-400"><span>Map time</span><span>0–{{ tapRange }} ms between presses</span></div>
          </figure>
          </div>
          <p v-else class="mt-2 text-sm text-zinc-400">The timeline needs raw frames. Open a full replay report exported with <code class="break-all">osudash analyze --frames</code>.</p>
        </details>
      </section>


      <section v-else-if="activeTab === 'judgements'" class="min-w-0 space-y-4" aria-label="Judgements">
        <h3 class="text-lg font-semibold tracking-tight text-white">Judgements</h3>
        <p v-if="regionRange" class="text-sm text-zinc-400">Selected section {{ seconds(regionRange.start_ms) }}–{{ seconds(regionRange.end_ms) }} <button type="button" class="ml-2 min-h-9 text-cyan-100 underline underline-offset-2 focus-visible:outline-2 focus-visible:outline-white" @click="jumpTo('choke')">Open Choke Point</button></p>
        <ReplayReconstruction :reconstruction="report.beatmap?.lazer_reconstruction" :status="report.beatmap?.lazer_reconstruction_status" :range="regionRange" :recorded-combo="report.metadata.MaxCombo" :inspection="inspection" />
        <details v-if="timing" class="rounded-xl border border-white/10 p-3">
          <summary class="min-h-8 cursor-pointer text-sm font-semibold leading-8 focus-visible:outline-2 focus-visible:outline-white">Compare recorded totals with timing matches</summary>
            <div class="min-w-0 rounded-xl border border-white/10 p-3">
              <p class="mt-1 text-sm text-zinc-400">An approximate timing match is a separate estimate from the object model.</p>
              <table class="mt-2 w-full text-left text-xs text-zinc-300">
                <thead><tr><th>Judgement</th><th>Recorded</th><th>Reconstruction</th></tr></thead>
                <tbody>
                  <tr v-for="[label, key] in countsLabels" :key="key">
                    <th scope="row" class="py-1 font-normal">{{ label }}</th>
                    <td>{{ timing.recorded[key] ?? '—' }}</td>
                    <td>{{ timing.reconstructed[key] ?? '—' }}</td>
                  </tr>
                </tbody>
              </table>
              <p class="mt-2 text-xs text-zinc-400">Only modelled targets contribute to the estimated column. Unmatched targets may reflect reconstruction limits.</p>
            </div>

        </details>
        <div v-if="!report.beatmap?.lazer_reconstruction && !timing" class="rounded-xl border border-white/10 p-4">
          <p v-if="!report.beatmap?.lazer_reconstruction_status" class="text-sm text-zinc-400">Estimated judgements are unavailable for this report.</p>
          <h4 class="my-2 text-sm font-semibold">Recorded judgements</h4>
          <dl class="grid grid-cols-2 gap-3 text-sm sm:grid-cols-4">
            <div><dt class="text-zinc-400">Great</dt><dd class="font-semibold">{{ recorded?.great ?? report.metadata.Count300 ?? '—' }}</dd></div>
            <div><dt class="text-zinc-400">OK</dt><dd class="font-semibold">{{ recorded?.ok ?? report.metadata.Count100 ?? '—' }}</dd></div>
            <div><dt class="text-zinc-400">Meh</dt><dd class="font-semibold">{{ recorded?.meh ?? report.metadata.Count50 ?? '—' }}</dd></div>
            <div><dt class="text-zinc-400">Miss</dt><dd class="font-semibold">{{ recorded?.miss ?? report.metadata.CountMiss }}</dd></div>
          </dl>
        </div>
      </section>

      <section v-else-if="activeTab === 'performance'" class="min-w-0 space-y-4" aria-label="Performance estimates">
        <div>
          <h3 class="text-lg font-semibold tracking-tight text-white">Performance</h3>
          <p class="mt-1 text-sm text-zinc-300">Official PP · {{ officialPP == null ? 'Unavailable' : `${number(officialPP, 2)} pp` }}<template v-if="report.official_score?.source === 'osu_api_cache'"> · exact score from osu! cache</template></p>
        </div>
        <template v-if="report.performance">
          <p class="text-sm text-zinc-400">Local estimates use the replay and its exact beatmap.</p>
        <dl class="mt-3 grid grid-cols-2 gap-3 text-white sm:grid-cols-4">
          <div><dt class="text-xs text-zinc-400">Calculated play</dt><dd class="font-semibold">{{ number(report.performance.calculated_pp) }} pp</dd></div>
          <div><dt class="text-xs text-zinc-400">Hypothetical FC</dt><dd class="font-semibold">{{ number(report.performance.fc_pp) }} pp</dd></div>
          <div><dt class="text-xs text-zinc-400">Perfect play</dt><dd class="font-semibold">{{ number(report.performance.perfect_pp) }} pp</dd></div>
          <div v-if="report.performance.accuracy_target"><dt class="text-xs text-zinc-400">{{ number(report.performance.accuracy_target.accuracy_pct, 0) }}% accuracy FC</dt><dd class="font-semibold">{{ number(report.performance.accuracy_target.pp) }} pp</dd></div>
        </dl>
        <details v-if="report.performance.choke_scenarios?.length" class="mt-4 border-t border-white/10 pt-3 text-sm">
          <summary class="cursor-pointer font-semibold">Choke improvement scenarios</summary>
          <p class="mt-2 text-xs text-zinc-400">Each model replaces assumed misses in one estimated section. Scenarios are independent.</p>
          <div class="mt-2 overflow-x-auto">
            <table class="w-full text-left text-xs tabular-nums text-zinc-300">
              <thead><tr><th class="p-2" scope="col">Map time</th><th class="p-2" scope="col">Assumed misses corrected</th><th class="p-2" scope="col">Model PP</th><th class="p-2" scope="col">Change</th></tr></thead>
              <tbody><tr v-for="scenario in report.performance.choke_scenarios" :key="`${scenario.start_ms}-${scenario.end_ms}`" class="border-t border-white/10"><th class="p-2 font-normal" scope="row">{{ seconds(scenario.start_ms) }}–{{ seconds(scenario.end_ms) }}</th><td class="p-2">{{ scenario.assumed_corrected_misses }}</td><td class="p-2">{{ number(scenario.pp, 2) }}</td><td class="p-2">{{ formatSigned(scenario.delta_pp, 2) }}</td></tr></tbody>
            </table>
          </div>
        </details>
        <details class="mt-4 border-t border-white/10 pt-3 text-sm">
          <summary class="cursor-pointer font-semibold">Calculation assumptions</summary>
          <ul v-if="report.performance.assumptions" class="mt-2 list-disc space-y-1 pl-4 text-xs text-zinc-400">
            <li v-for="(assumption, kind) in report.performance.assumptions" :key="kind">{{ assumption }}</li>
          </ul>
          <p v-else class="mt-2 text-xs text-zinc-400">FC assumes every miss becomes a Great and every slider part is hit. Existing OK and Meh judgements are kept.</p>
          <p class="mt-2 text-xs text-zinc-400">{{ report.performance.engine }}</p>
        </details>

        </template>
        <p v-else class="rounded-xl border border-white/10 p-4 text-sm text-zinc-400">{{ report.performance_status || 'Local PP estimates are unavailable for this report.' }}</p>
      </section>
    </template>
    </div>
  </section>
</template>
