<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import ReplayTrend from './ReplayTrend.vue'
import {
  formatMapTime, formatPlayedAt, formatSigned, replayDigest, showNumber,
  type ReplayMetrics, type ReplaySummary, type ReplayTrendPoint
} from '../utils/replay-display'

const props = defineProps<{ revision?: number; beatmapMd5?: string | null }>()
const emit = defineEmits<{ select: [digest: string] }>()

type Attempt = {
  replay_digest: string
  played_at: string
  score: number
  max_combo: number
  accuracy_pct: number | null
  estimated_ur?: number | null
  staged_estimated_ur?: number | null
  native_pp?: number | null
  official_pp?: number | null
}
type Period = 'daily' | 'weekly' | 'monthly'
type Trends = Partial<Record<Period, ReplayTrendPoint[]>>
type Comparison = {
  player: string
  ruleset: number
  beatmap_md5: string
  beatmap_title?: string | null
  beatmap_difficulty?: string | null
  client: string
  mods: number | { acronym: string; settings?: Record<string, unknown> }[]
  attempts: Attempt[]
  score_delta: number
  max_combo_delta: number
  accuracy_delta_pp: number | null
  trends?: Trends
  records?: Partial<Record<'accuracy_pct' | 'estimated_ur' | 'staged_estimated_ur' | 'native_pp' | 'official_pp' | 'score' | 'max_combo', { value: number; replay_digest: string; played_at: string }>>
  recurring_chokes?: { start_ms: number; end_ms: number; replays_affected: number; analyzed_replays: number }[]
}
type Session = {
  player: string
  ruleset: number
  client?: string
  start_at: string
  end_at: string
  attempts: number
  duration_minutes: number
  metrics?: ReplayMetrics
}
type Progress = {
  sample_size: number
  sample_limit?: number
  sample_at_limit?: boolean
  session_gap_minutes: number
  sessions: Session[]
  comparisons: Comparison[]
  trends?: Trends
  coverage?: { analyzed_attempts: number; sample_attempts: number }
}

type ComparisonMetric = {
  beatmap: { title?: string; difficulty?: string }
  estimatedUr?: number | null
  stagedEstimatedUr?: number | null
  officialPp?: number | null
  calculatedPp?: number | null
}
type AnalysisResult = { metric: ComparisonMetric | null; failed: boolean }
const periods: { key: Period; label: string }[] = [{ key: 'daily', label: 'Daily' }, { key: 'weekly', label: 'Weekly' }, { key: 'monthly', label: 'Monthly' }]
const progress = shallowRef<Progress | null>(null)
const loading = ref(false)
const failed = ref(false)
const group = ref('')
const trendScope = ref<'all' | 'difficulty'>('all')
const period = ref<Period>('daily')
const rangeStart = ref('')
const rangeEnd = ref('')
const rangeError = ref('')
const range = ref<{ from?: string; until?: string }>({})
const currentSession = ref('')
const detailLoading = ref(false)
const metrics = shallowRef<[AnalysisResult, AnalysisResult] | null>(null)
const analysisProgress = ref<{ complete: number; total: number } | null>(null)
const analysisStatus = ref('')
let reloadQueued = false
let work: AbortController | null = null
let dataRequest: AbortController | null = null

const comparisonKey = (value: Comparison) => JSON.stringify([value.player, value.ruleset, value.beatmap_md5, value.client, value.mods])
const sessionKey = (value: Session) => JSON.stringify([value.player, value.ruleset, value.client, value.start_at])
const current = computed(() => progress.value?.comparisons.find(value => comparisonKey(value) === group.value))
const session = computed(() => progress.value?.sessions.find(value => sessionKey(value) === currentSession.value))
const trends = computed(() => (trendScope.value === 'difficulty' ? current.value?.trends : progress.value?.trends)?.[period.value] ?? [])
const pair = computed(() => {
  const first = current.value?.attempts.at(0)
  const last = current.value?.attempts.at(-1)
  return first && last ? { first, last } : null
})
const pairKey = computed(() => pair.value ? `${pair.value.first.replay_digest}/${pair.value.last.replay_digest}` : '')
watch(pairKey, () => { metrics.value = null })
const readyToAnalyze = computed(() => !loading.value && !detailLoading.value && !analysisProgress.value)

async function refresh() {
  if (loading.value) { reloadQueued = true; return }
  loading.value = true
  failed.value = false
  dataRequest = new AbortController()
  try {
    const result = await $fetch<Progress>('/api/replays/progress', {
      query: { ...range.value, ...(props.beatmapMd5 && { beatmap_md5: props.beatmapMd5 }) }, signal: dataRequest.signal
    })
    if (!Array.isArray(result.comparisons) || !Array.isArray(result.sessions)) throw new Error('Invalid progression response')
    progress.value = result
    if (!current.value) group.value = result.comparisons[0] ? comparisonKey(result.comparisons[0]) : ''
    if (!session.value) currentSession.value = result.sessions[0] ? sessionKey(result.sessions[0]) : ''
    if (!current.value) trendScope.value = 'all'
  } catch {
    if (!dataRequest.signal.aborted) failed.value = true
  } finally {
    loading.value = false
    if (reloadQueued && !dataRequest.signal.aborted) { reloadQueued = false; void refresh() }
  }
}

onMounted(refresh)
onBeforeUnmount(() => { work?.abort(); dataRequest?.abort() })
watch(() => [props.revision, props.beatmapMd5, range.value], refresh)

function applyRange() {
  rangeError.value = ''
  const from = rangeStart.value && new Date(`${rangeStart.value}T00:00:00Z`)
  const through = rangeEnd.value && new Date(`${rangeEnd.value}T00:00:00Z`)
  if ((from && !Number.isFinite(from.getTime())) || (through && !Number.isFinite(through.getTime())) || (from && through && from > through)) {
    rangeError.value = 'Enter a valid date range.'
    return
  }
  range.value = {
    from: from ? from.toISOString() : undefined,
    until: through ? new Date(through.getTime() + 86400000).toISOString() : undefined
  }
}

function resetRange() {
  rangeStart.value = rangeEnd.value = rangeError.value = ''
  range.value = {}
}

async function analyze(digest: string, signal: AbortSignal) {
  return $fetch<ReplaySummary>(`/api/replays/${digest}/analysis`, { retry: 0, signal })
}

async function compareAnalysis() {
  const selected = pair.value
  if (!selected || !readyToAnalyze.value) return
  const key = pairKey.value
  const controller = new AbortController()
  work = controller
  detailLoading.value = true
  async function get(attempt: Attempt): Promise<AnalysisResult> {
    const digest = replayDigest(attempt.replay_digest)
    if (!digest || controller.signal.aborted) return { metric: null, failed: true }
    try {
      const report = await analyze(digest, controller.signal)
      return { failed: false, metric: {
        beatmap: { title: report.beatmap?.title, difficulty: report.beatmap?.difficulty },
        estimatedUr: report.beatmap?.timing?.estimated_ur,
        stagedEstimatedUr: report.beatmap?.staged_timing?.estimated_ur,
        officialPp: report.official_score?.pp ?? report.performance?.official_pp,
        calculatedPp: report.performance?.calculated_pp
      } }
    } catch { return { metric: null, failed: true } }
  }
  try {
    const first = await get(selected.first)
    const last = await get(selected.last)
    if (pairKey.value === key && !controller.signal.aborted) metrics.value = [first, last]
  } finally {
    detailLoading.value = false
  }
}

async function analyzeRecent() {
  if (!readyToAnalyze.value) return
  const controller = new AbortController()
  work = controller
  analysisStatus.value = ''
  analysisProgress.value = { complete: 0, total: 0 }
  try {
    const page = await $fetch<{ items: { replay_digest: string; has_replay_file: boolean; has_saved_metrics?: boolean }[] }>('/api/replays', {
      query: { limit: 25, ...(props.beatmapMd5 && { beatmap_md5: props.beatmapMd5 }) }, signal: controller.signal
    })
    const items = page.items.filter(item => item.has_replay_file && !item.has_saved_metrics && replayDigest(item.replay_digest)).slice(0, 5)
    if (!items.length) { analysisStatus.value = 'No recent unanalyzed replay files are available.'; return }
    let saved = 0
    analysisProgress.value = { complete: 0, total: items.length }
    for (const [index, item] of items.entries()) {
      if (controller.signal.aborted) break
      try {
        const report = await analyze(item.replay_digest, controller.signal)
        if (report.metrics_persisted) saved += 1
      } catch { /* Continue with the remaining local replays. */ }
      analysisProgress.value.complete = index + 1
    }
    if (controller.signal.aborted) analysisStatus.value = 'Analysis canceled.'
    else {
      analysisStatus.value = saved ? `Saved available analysis for ${saved} of ${items.length} replays.` : 'No new measurements could be saved from these replays.'
      await refresh()
    }
  } catch {
    if (!controller.signal.aborted) analysisStatus.value = 'Unable to analyze recent replay files.'
  } finally {
    analysisProgress.value = null
  }
}

function open(attempt: Attempt) {
  const digest = replayDigest(attempt.replay_digest)
  if (digest) emit('select', digest)
}

function modsLabel(mods: Comparison['mods']) {
  if (Array.isArray(mods)) return mods.map(mod => {
    const rate = mod.settings?.speed_change
    return typeof rate === 'number' ? `${mod.acronym} ${rate}×` : mod.acronym
  }).join(' ') || 'No mods'
  return mods ? `Mods ${mods}` : 'No mods'
}

function groupLabel(value: Comparison) {
  const map = [value.beatmap_title, value.beatmap_difficulty].filter(Boolean).join(' · ') || `${value.beatmap_md5.slice(0, 12)}…`
  return `${map} · ${modsLabel(value.mods)} · ${value.player} (${value.client})`
}

const mapLabel = computed(() => {
  const stored = [current.value?.beatmap_title, current.value?.beatmap_difficulty].filter(Boolean).join(' · ')
  const fromReport = metrics.value?.find(value => value.metric?.beatmap?.title)?.metric?.beatmap
  return stored || [fromReport?.title, fromReport?.difficulty].filter(Boolean).join(' · ') || current.value?.beatmap_md5
})
const records = computed(() => {
  const source = current.value?.records
  return ([['Highest accuracy (%)', 'accuracy_pct'], ['Lowest estimated UR', 'estimated_ur'], ['Lowest staged UR', 'staged_estimated_ur'], ['Highest calculated PP', 'native_pp'], ['Highest official PP', 'official_pp']] as const)
    .flatMap(([label, key]) => {
      const metric = source?.[key]
      return metric ? [{ label, metric }] : []
    })
})
const accuracyLabel = (value: number | null) => value == null ? '—' : `${showNumber(value, 2)}%`
const compareRows = computed(() => {
  const first = pair.value?.first
  const last = pair.value?.last
  if (!first || !last) return []
  const result = [
    { label: 'Score', first: first.score.toLocaleString(), last: last.score.toLocaleString(), delta: formatSigned(last.score - first.score, 0) },
    { label: 'Accuracy', first: accuracyLabel(first.accuracy_pct), last: accuracyLabel(last.accuracy_pct), delta: formatSigned(current.value?.accuracy_delta_pp, 2) },
    { label: 'Max combo', first: `${first.max_combo.toLocaleString()}×`, last: `${last.max_combo.toLocaleString()}×`, delta: formatSigned(last.max_combo - first.max_combo, 0) }
  ]
  const [left, right] = metrics.value ?? []
  for (const [label, key, savedKey] of ([
    ['Estimated UR', 'estimatedUr', 'estimated_ur'], ['Staged estimated UR', 'stagedEstimatedUr', 'staged_estimated_ur'],
    ['Calculated PP', 'calculatedPp', 'native_pp'], ['Official PP', 'officialPp', 'official_pp']
  ] as const)) {
    const a = left?.metric?.[key] ?? first[savedKey]
    const b = right?.metric?.[key] ?? last[savedKey]
    if (metrics.value || a != null || b != null) {
      result.push({ label, first: showNumber(a, 2), last: showNumber(b, 2), delta: formatSigned(a == null || b == null ? null : b - a, 2) })
    }
  }
  return result
})
</script>

<template>
  <section class="silky-card min-w-0 space-y-5 rounded-3xl border border-white/10 bg-white/5 p-4 sm:p-7" aria-label="Replay progress">
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div>
        <h2 class="text-lg font-semibold text-white">Replay progress</h2>
        <p v-if="progress" class="mt-1 text-sm text-zinc-400">
          {{ progress.sample_size }} indexed attempts<template v-if="progress.coverage"> · {{ progress.coverage.analyzed_attempts }}/{{ progress.coverage.sample_attempts }} analyzed</template>
          <template v-if="progress.sample_at_limit"> · most recent {{ progress.sample_limit }}</template>
        </p>
      </div>
      <button type="button" class="min-h-9 rounded-xl border border-white/15 px-3 text-sm hover:bg-white/10 disabled:opacity-50" :disabled="loading" @click="refresh">{{ loading ? 'Loading…' : 'Refresh progress' }}</button>
    </div>
    <details class="rounded-xl border border-white/10 p-3">
      <summary class="cursor-pointer text-sm font-semibold">Date range<template v-if="range.from || range.until"> · filtered</template></summary>
      <form class="mt-3 flex flex-wrap items-end gap-3" @submit.prevent="applyRange">
        <label class="text-xs text-zinc-300">From (UTC)<input v-model="rangeStart" type="date" class="mt-1 block min-h-9 rounded-lg border border-white/15 bg-zinc-900 p-2 text-sm text-white"></label>
        <label class="text-xs text-zinc-300">Through (UTC)<input v-model="rangeEnd" type="date" class="mt-1 block min-h-9 rounded-lg border border-white/15 bg-zinc-900 p-2 text-sm text-white"></label>
        <button type="submit" class="min-h-9 rounded-lg border border-white/15 px-3 text-sm hover:bg-white/10">Apply dates</button>
        <button v-if="range.from || range.until || rangeStart || rangeEnd" type="button" class="min-h-9 px-2 text-sm text-zinc-300 underline underline-offset-2" @click="resetRange">Clear</button>
      </form>
      <p v-if="rangeError" role="alert" class="mt-2 text-sm text-rose-200">{{ rangeError }}</p>
    </details>
    <p v-if="failed" role="alert" class="text-sm text-rose-200">Unable to load replay progress.</p>
    <template v-if="progress?.sample_size">
      <div v-if="progress.coverage" class="flex flex-wrap items-center gap-3 border-y border-white/10 py-3">
        <button type="button" class="min-h-9 rounded-lg border border-white/15 px-3 text-sm hover:bg-white/10 disabled:opacity-50" :disabled="!readyToAnalyze" @click="analyzeRecent">{{ analysisProgress ? 'Analyzing recent replays…' : 'Analyze up to 5 recent replays' }}</button>
        <button v-if="analysisProgress" type="button" class="min-h-9 px-2 text-sm text-zinc-300 underline underline-offset-2" @click="work?.abort()">Cancel</button>
        <p class="text-xs text-zinc-400" role="status">{{ analysisProgress ? `${analysisProgress.complete}/${analysisProgress.total} processed` : analysisStatus }}</p>
      </div>
      <div v-if="current" class="min-w-0 space-y-3">
        <label v-if="progress.comparisons.length > 1" class="flex min-w-0 flex-wrap items-center gap-2 overflow-hidden text-sm text-zinc-300">
          Difficulty and mods
          <select v-model="group" class="min-h-9 max-w-full truncate rounded-lg border border-white/15 bg-zinc-900 p-2 text-sm" :disabled="detailLoading">
            <option v-for="entry in progress.comparisons" :key="comparisonKey(entry)" :value="comparisonKey(entry)">{{ groupLabel(entry) }}</option>
          </select>
        </label>
        <div class="flex flex-wrap items-start justify-between gap-2">
          <div class="min-w-0"><h3 class="break-all font-semibold text-white">{{ mapLabel }}</h3><p class="mt-1 text-xs text-zinc-400">{{ current.player }} · {{ current.client }} · {{ modsLabel(current.mods) }} · {{ current.attempts.length }} comparable attempts</p></div>
        </div>
        <div v-if="pair" class="overflow-x-auto rounded-xl border border-white/10">
          <table class="w-full text-left text-xs tabular-nums text-zinc-300 sm:text-sm" aria-label="First and latest attempts side by side">
            <thead class="bg-black/30 text-xs text-zinc-300">
              <tr>
                <th scope="col" class="p-2.5"><span class="sr-only">Measure</span></th>
                <th scope="col" class="p-2.5 align-top">First<small class="mt-1 block font-normal text-zinc-400">{{ formatPlayedAt(pair.first.played_at) }}</small></th>
                <th scope="col" class="p-2.5 align-top">Latest<small class="mt-1 block font-normal text-zinc-400">{{ formatPlayedAt(pair.last.played_at) }}</small></th>
                <th scope="col" class="p-2.5 align-top">Change</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="row in compareRows" :key="row.label" class="border-t border-white/10">
                <th class="p-2.5 font-normal" scope="row">{{ row.label }}</th><td class="p-2.5">{{ row.first }}</td><td class="p-2.5 text-white">{{ row.last }}</td><td class="p-2.5">{{ row.delta }}</td>
              </tr>
            </tbody>
            <tfoot><tr class="border-t border-white/10">
              <td /><td class="p-2.5"><button type="button" class="min-h-8 text-cyan-100 underline underline-offset-2" @click="open(pair.first)">Analyze replay</button></td>
              <td class="p-2.5"><button type="button" class="min-h-8 text-cyan-100 underline underline-offset-2" @click="open(pair.last)">Analyze replay</button></td><td />
            </tr></tfoot>
          </table>
        </div>
        <div class="flex flex-wrap items-center gap-3">
          <button type="button" class="min-h-9 rounded-lg border border-white/15 px-3 text-sm hover:bg-white/10 disabled:opacity-50" :disabled="!readyToAnalyze" @click="compareAnalysis">{{ detailLoading ? 'Analyzing two replays…' : metrics ? 'Refresh UR and PP comparison' : 'Compare UR and PP' }}</button>
          <span v-if="metrics?.some(value => value.failed)" class="text-xs text-amber-100" role="status">At least one replay could not be analyzed.</span>
        </div>
        <p v-if="metrics" class="text-xs text-zinc-400">Accuracy changes use percentage points. Timing and calculated PP are replay-based estimates.</p>
        <div v-if="records.length" class="rounded-xl border border-white/10 p-3">
          <h4 class="text-sm font-semibold">Observed records</h4>
          <ul class="mt-2 divide-y divide-white/10 text-xs tabular-nums text-zinc-300">
            <li v-for="entry in records" :key="entry.label" class="flex flex-wrap items-center justify-between gap-2 py-2">
              <span>{{ entry.label }}</span><span class="font-semibold text-white">{{ showNumber(entry.metric.value, 2) }}</span>
              <button v-if="replayDigest(entry.metric.replay_digest)" type="button" class="min-h-7 text-cyan-100 underline underline-offset-2" @click="emit('select', entry.metric.replay_digest)">Analyze replay<span class="sr-only"> from {{ formatPlayedAt(entry.metric.played_at) }}</span></button>
            </li>
          </ul>
        </div>
        <div v-if="current.recurring_chokes?.length" class="rounded-xl border border-amber-300/20 bg-amber-300/5 p-3">
          <h4 class="text-sm font-semibold text-amber-100">Recurring choke regions</h4>
          <ul class="mt-2 space-y-1 text-xs text-zinc-300">
            <li v-for="region in current.recurring_chokes" :key="`${region.start_ms}-${region.end_ms}`" class="flex flex-wrap justify-between gap-2">
              <span>{{ formatMapTime(region.start_ms, true) }} – {{ formatMapTime(region.end_ms, true) }}</span><span>{{ region.replays_affected }}/{{ region.analyzed_replays }} analyzed attempts</span>
            </li>
          </ul>
        </div>
        <details class="rounded-xl border border-white/10 p-3">
          <summary class="cursor-pointer text-sm font-semibold">All comparable attempts</summary>
          <div class="mt-2 max-h-80 overflow-auto">
            <table class="w-full text-left text-xs tabular-nums text-zinc-300">
              <thead><tr><th class="p-2" scope="col">Played</th><th class="p-2" scope="col">Score</th><th class="p-2" scope="col">Accuracy</th><th scope="col"><span class="sr-only">Replay</span></th></tr></thead>
              <tbody><tr v-for="attempt in current.attempts" :key="attempt.replay_digest" class="border-t border-white/10"><td class="p-2">{{ formatPlayedAt(attempt.played_at) || '—' }}</td><td class="p-2">{{ attempt.score.toLocaleString() }}</td><td class="p-2">{{ accuracyLabel(attempt.accuracy_pct) }}</td><td class="p-2"><button v-if="replayDigest(attempt.replay_digest)" type="button" class="min-h-8 text-cyan-100 underline underline-offset-2" @click="open(attempt)">Analyze replay</button></td></tr></tbody>
            </table>
          </div>
        </details>
      </div>
      <p v-else class="text-sm text-zinc-400">A comparison requires two attempts with identical player, ruleset, client, difficulty and mod settings.</p>
      <div v-if="progress.trends" class="space-y-3 border-t border-white/10 pt-5">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <h3 class="font-semibold text-white">Trends</h3>
          <div class="flex gap-1" aria-label="Trend period">
            <button v-for="entry in periods" :key="entry.key" type="button" class="min-h-9 rounded-lg border border-white/15 px-2.5 text-xs hover:bg-white/10" :class="{ 'bg-white/15 text-white': period === entry.key }" :aria-pressed="period === entry.key" @click="period = entry.key">{{ entry.label }}</button>
          </div>
        </div>
        <label v-if="current && current.trends" class="flex flex-wrap items-center gap-2 text-sm text-zinc-300">
          Scope
          <select v-model="trendScope" class="min-h-9 rounded-lg border border-white/15 bg-zinc-900 px-2 py-1 text-sm"><option value="all">All sampled attempts</option><option value="difficulty">Selected difficulty and mods</option></select>
        </label>
        <ReplayTrend :points="trends" :period="period" />
      </div>
    </template>
    <p v-else-if="progress" class="text-sm text-zinc-400">No indexed attempts are available for this selection.</p>
    <div v-if="session && progress" class="space-y-3 border-t border-white/10 pt-5">
      <h3 class="font-semibold text-white">Sessions</h3>
      <label class="flex min-w-0 flex-wrap items-center gap-2 overflow-hidden text-sm text-zinc-300">Session
        <select v-model="currentSession" class="min-h-9 max-w-full truncate rounded-lg border border-white/15 bg-zinc-900 p-2 text-sm"><option v-for="entry in progress.sessions" :key="sessionKey(entry)" :value="sessionKey(entry)">{{ formatPlayedAt(entry.start_at) }} · {{ entry.player }} · {{ entry.attempts }} attempts</option></select>
      </label>
      <p class="text-xs text-zinc-400">{{ showNumber(session.duration_minutes) }} min between the first and last indexed attempts. Gaps of more than {{ progress.session_gap_minutes }} minutes start a new estimated session.</p>
      <dl v-if="session.metrics" class="grid grid-cols-2 gap-3 rounded-xl border border-white/10 bg-black/30 p-3 text-xs sm:grid-cols-4">
        <div v-for="[label, key] in ([['Accuracy (%)', 'accuracy_pct'], ['Estimated UR', 'estimated_ur'], ['Calculated PP', 'native_pp'], ['Official PP', 'official_pp']] as const)" :key="key">
          <dt class="text-zinc-400">{{ label }}</dt><dd class="mt-1 text-lg font-semibold tabular-nums">{{ showNumber(session.metrics[key]?.mean, 2) }}</dd><dd class="mt-1 text-zinc-400">{{ session.metrics[key]?.samples ?? 0 }}/{{ session.attempts }} attempts</dd>
        </div>
      </dl>
    </div>
  </section>
</template>
