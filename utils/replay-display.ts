export function replayDigest(value: string | null | undefined) {
  return typeof value === 'string' && /^[a-f0-9]{64}$/.test(value) ? value : null
}

export function formatPlayedAt(value: string | null | undefined) {
  if (!value) return ''
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? '' : date.toLocaleString()
}

export function showNumber(value: number | null | undefined, digits = 1) {
  return value == null || !Number.isFinite(value) ? '—' : value.toFixed(digits)
}

export type ReplaySummary = {
  replay_digest?: string
  metrics_persisted?: boolean
  recorded_accuracy_pct?: number | null
  metadata: {
    Name: string
    PlayedAt?: string
    Player?: string
    Score: number
    Count300?: number
    Count100?: number
    Count50?: number
    CountMiss: number
    MaxCombo: number
    Ruleset?: number
    FullCombo?: boolean
    ScoreInfo?: {
      accuracy?: number
      rank?: string
      statistics?: { great?: number; ok?: number; meh?: number; miss?: number }
      mods?: { acronym: string }[]
    }
  }
  beatmap?: {
    title?: string
    difficulty?: string
    timing?: { estimated_ur?: number | null; events?: TimingEvent[] }
    staged_timing?: { estimated_ur?: number | null; events?: TimingEvent[] }
    checksum_verified?: boolean
  }
  official_score?: { accuracy?: number | null; pp?: number | null; stars?: number | null; full_combo?: boolean | null; source?: string }
  performance?: { calculated_pp?: number; fc_pp?: number; perfect_pp?: number; engine: string; official_pp?: number | null }
  performance_status?: string
  inputs?: { last_frame_ms: number }
  analytics?: ReplayAnalytics
}

export function recordedAccuracy(report: ReplaySummary) {
  const source = report.official_score?.accuracy ?? report.metadata.ScoreInfo?.accuracy
  if (typeof source === 'number' && source >= 0 && source <= 1) return source * 100
  const derived = report.recorded_accuracy_pct
  if (typeof derived === 'number' && derived >= 0 && derived <= 100) return derived
  if (report.metadata.Ruleset !== 0) return null
  const score = report.metadata
  const nativeCounts = score.ScoreInfo?.statistics
  const [great, ok, meh, miss] = nativeCounts
    ? [nativeCounts.great ?? 0, nativeCounts.ok ?? 0, nativeCounts.meh ?? 0, nativeCounts.miss ?? 0]
    : [score.Count300 ?? 0, score.Count100 ?? 0, score.Count50 ?? 0, score.CountMiss]
  const count = great + ok + meh + miss
  return count > 0 && !nativeCounts ? 100 * (6 * great + 2 * ok + meh) / (6 * count) : null
}

export type ReplayMetric = {
  start_ms: number
  end_ms: number
  targets: number
  timing_targets: number
  matched?: number | null
  unmatched?: number | null
  estimated_accuracy_pct?: number | null
  estimated_ur?: number | null
  mean_offset_ms?: number | null
  mean_aim_error?: number | null
  mean_signed_aim_offset?: number | null
  signed_aim_samples?: number
  aim_overshoots?: number
  aim_undershoots?: number
  offset_variance_ms2?: number | null
}

type ReplayTaps = {
  press_timestamps?: number
  left?: number
  right?: number
  median_interval_ms?: number | null
  interval_iqr_ms?: number | null
  intervals?: number
  percentile_sample_stride?: number
  eligible_pairs: number
  alternate_pairs: number
  within_20ms_of_expected?: number | null
}

export type ReplayStream = ReplayMetric & {
  expected_interval_ms: number
  expected_playback_interval_ms?: number | null
  taps?: ReplayTaps
  quarters?: (ReplayMetric & { taps?: ReplayTaps })[]
}

export type ReplayAnalytics = {
  clock_rate?: number | null
  cursor?: {
    sampled_velocity_p50?: number | null
    sampled_velocity_p90?: number | null
    sampled_acceleration_p50?: number | null
    sampled_acceleration_p90?: number | null
  }
  whole: ReplayMetric
  thirds: ReplayMetric[]
  stream_runs: ReplayStream[]
  short_stream_thirds?: (ReplayMetric & {
    runs: number
    median_interval_ms?: number | null
    intervals: number
    eligible_pairs: number
    alternate_pairs: number
  })[]
  choke_regions: {
    start_ms: number
    end_ms: number
    severity: number
    confidence: string
    context_windows: number
    supporting_windows: number
    peak_window: ReplayMetric
    context: Pick<ReplayMetric, 'estimated_accuracy_pct' | 'estimated_ur' | 'mean_offset_ms' | 'mean_aim_error'>
  }[]
  provenance?: Record<string, string>
}

export type TimingEvent = { time_ms: number; offset_ms: number; aim_error: number }
export type TimeRange = { start_ms: number; end_ms: number }

export function formatSigned(value: number | null | undefined, digits = 1) {
  if (value == null || !Number.isFinite(value)) return '—'
  if (Math.abs(value) < .5 * 10 ** -digits) return (0).toFixed(digits)
  return `${value < 0 ? '−' : '+'}${Math.abs(value).toFixed(digits)}`
}

export function formatMapTime(ms: number, precision = false) {
  const time = Math.max(0, Math.floor(ms / (precision ? 100 : 1000)))
  const seconds = precision ? Math.floor(time / 10) : time
  const span = `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`
  return precision ? `${span}.${time % 10}` : span
}

export type TrendMetric = 'accuracy_pct' | 'estimated_ur' | 'staged_estimated_ur' | 'native_pp' | 'official_pp'
export type ReplayMetrics = Partial<Record<TrendMetric, { samples: number; mean: number | null }>>
export type ReplayTrendPoint = {
  player: string
  ruleset: number
  client: string
  period_start: string
  attempts: number
  metrics: ReplayMetrics
}

type ModelJudgement = { result?: string; cause?: string; offset_ms?: number }
export type ReplayReconstruction = {
  status?: string
  reference_revision: string
  observed_through_map_ms: number
  counted_objects: number
  recorded: Record<string, number>
  reconstructed: Record<string, number>
  discrepancies: Record<string, number>
  estimated_max_combo?: number | null
  limitations: string[]
  combo_events: { target_index: number; judgement_map_ms: number; combo_before: number; combo_after: number }[]
  objects: (ModelJudgement & {
    target_index: number
    kind: string
    time_ms: number
    end_time_ms: number
    stack_height: number
    head?: ModelJudgement
    slider_events?: { kind: string; time_ms: number; hit?: boolean }[]
    spinner?: { spins: number; required_spins: number; bonus_spins: number }
  })[]
}

export type FailedReplayPrefix = {
  last_recorded_frame_map_ms: number
  map_objects_in_observed_span: number
  map_objects_total: number
  reconstructed_objects?: number | null
  last_reconstructed_judgement_map_ms?: number | null
  provenance: string
}

export type ReplayCardTiming = {
  errors: number[]
  estimatedUr?: number | null
}
