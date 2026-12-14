<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import countryCodeList from 'flagpack-core/countryCodeList.json'
import BeatmapCover from '../components/BeatmapCover.vue'
import HitErrorBar from '../components/HitErrorBar.vue'
import LocalReplayAnalysis from '../components/LocalReplayAnalysis.vue'

import ReplayHistory from '../components/ReplayHistory.vue'
import ReplayProgress from '../components/ReplayProgress.vue'
import LegacyScoreHistory from '../components/LegacyScoreHistory.vue'
import { replayDigest, type ReplayCardTiming, type ReplaySummary } from '../utils/replay-display'
type UserPayload = {
  id?: number
  username: string
  avatar: string
  rank: number | null
  pp: number | null
  playcount: number | null
  country: string
  online?: boolean | null
  accuracy?: number | null
  countryRank?: number | null
  rankHistory?: number[]
  gradeCounts?: {
    ssh?: number
    ss?: number
    sh?: number
    s?: number
    a?: number
    b?: number
    c?: number
    d?: number
  }
}

type ScorePayload = {
  id: string | number
  title: string
  difficulty: string
  rank: string
  pp?: number | null
  accuracy?: number | null
  created_at?: string
  replay_id?: string | null
  replay_digest?: string | null
  mods?: number | { acronym: string }[]
  mods_list?: string[]
  beatmapset_id?: number | string | null
  beatmapsetId?: number | string | null
  beatmap?: {
    beatmapset_id?: number | string | null
    id?: number | string | null
    version?: string | null
    title?: string | null
  }
  beatmapset?: {
    id?: number | string | null
    title?: string | null
    artist?: string | null
    creator?: string | null
    covers?: Record<string, string> | null
  }
}

type MostPlayedPayload = {
  id: string | number
  title: string
  difficulty: string
  playcount: number
}

type ActivityPayload = {
  id: string | number
  type: string
  text: string
  created_at?: string
}

const runtimeConfig = useRuntimeConfig()
const appVersion = computed(() => runtimeConfig.public.gitHash || 'unknown')
const localDashboard = runtimeConfig.public.localDashboard
const isDev = import.meta.dev
const isProdBuild = !isDev
const replayRevision = ref(0)
const historyMap = ref<string | null>(null)
const progressRevision = ref(0)
type DeferredStatus = { enabled: boolean; phase: string; queued: number; analyzed: number; unavailable: number }
type ReplayRevision = { revision: number; replays_revision: number; metrics_revision: number; deferred_status?: DeferredStatus }
const deferred = ref<DeferredStatus | null>(null)
const deferredSummary = computed(() => {
  switch (deferred.value?.phase) {
    case 'waiting_for_osu': return 'Waiting for osu! to close'
    case 'process_check_unavailable': return 'Unable to detect whether osu! is running'
    case 'analyzing': return 'Analyzing a queued replay'
    default: return 'Waiting for new replay exports'
  }
})
let updates: EventSource | null = null
let lastRevision: ReplayRevision | null = null
let reconnected = false
let reconnectNeeded = false
let updateTimer: ReturnType<typeof setTimeout> | null = null
let refreshReplayList = false
let refreshProgress = false

onMounted(() => {
  if (!localDashboard || !window.EventSource) return
  updates = new EventSource('/api/replays/events')
  updates.onopen = () => { reconnected = reconnectNeeded }
  updates.onerror = () => { reconnectNeeded = lastRevision !== null }
  updates.addEventListener('revision', (event) => {
    try {
      const revision = JSON.parse((event as MessageEvent).data) as ReplayRevision
      if (!Number.isSafeInteger(revision.replays_revision) || !Number.isSafeInteger(revision.metrics_revision)) return
      refreshReplayList ||= reconnected || revision.replays_revision !== (lastRevision?.replays_revision ?? 0)
      refreshProgress ||= refreshReplayList || revision.metrics_revision !== (lastRevision?.metrics_revision ?? 0)
      lastRevision = revision
      deferred.value = revision.deferred_status ?? null
      reconnected = reconnectNeeded = false
      if (updateTimer === null && (refreshReplayList || refreshProgress)) updateTimer = setTimeout(applyRevision, 250)
    } catch { /* Ignore incomplete revision events. */ }
  })
})
onBeforeUnmount(() => {
  updates?.close()
  if (updateTimer !== null) clearTimeout(updateTimer)
})

function applyRevision() {
  if (refreshReplayList) {
    replayRevision.value += 1
    void refreshCachedProfile()
  }
  if (refreshProgress) progressRevision.value += 1
  updateTimer = null
  refreshReplayList = refreshProgress = false
}

type ApiPayload = {
  user: UserPayload | null
  recent: ScorePayload[]
  best: ScorePayload[]
  pinned: ScorePayload[]
  firsts: ScorePayload[]
  most_played: MostPlayedPayload[]
  activity: ActivityPayload[]
  last_updated?: number
  errors?: string[]
  source: 'live' | 'cached' | 'unavailable' | 'mock'
}

const { data, pending, error, refresh } = await useAsyncData<ApiPayload>(
  'osu-user', () => $fetch<ApiPayload>('/api/user'), { server: false }
)
async function refreshCachedProfile() {
  if (!data.value?.user || pending.value) return
  try {
    const cached = await $fetch<ApiPayload>('/api/user', { query: { cache_only: true } })
    if (!pending.value && cached.user) data.value = cached
  } catch { /* Preserve the available profile if the cache cannot be refreshed. */ }
}

const profile = computed(() => data.value?.source === 'mock' ? null : data.value)
const user = computed(() => profile.value?.user ?? null)
const avatarFailed = ref(false)
const avatar = computed(() => {
  const url = user.value?.avatar
  return url && !avatarFailed.value && (!localDashboard || /^\/(?!\/)/.test(url)) ? url : null
})
watch(() => [user.value?.id, user.value?.avatar, profile.value?.last_updated], () => { avatarFailed.value = false })
const profilePresence = computed(() => profile.value?.source === 'live' && user.value?.online != null
  ? (user.value.online ? 'Online' : 'Offline') : (profile.value?.source === 'cached' && user.value
    ? 'Cached profile' : user.value ? 'Presence unavailable' : 'Profile unavailable'))
const onlineDot = computed(() => profilePresence.value === 'Online'
  ? 'bg-emerald-400 shadow-[0_0_0_6px_rgba(16,185,129,0.18)]' : profilePresence.value === 'Offline'
    ? 'bg-rose-400 shadow-[0_0_0_6px_rgba(248,113,113,0.18)]' : 'bg-zinc-500')
const recent = computed(() => profile.value?.recent ?? [])
const best = computed(() => profile.value?.best ?? [])
const pinned = computed(() => profile.value?.pinned ?? [])
const firsts = computed(() => profile.value?.firsts ?? [])
const mostPlayed = computed(() => profile.value?.most_played ?? [])
const activity = computed(() => profile.value?.activity ?? [])
const errorsList = computed(() => profile.value?.errors ?? [])
const lastUpdated = computed(() => profile.value?.last_updated)
const statusMeta = computed(() => {
  const ts = lastUpdated.value
  const detail = ts && Number.isFinite(ts) ? new Date(ts).toLocaleString() : ''
  if (profile.value?.source === 'cached') return { label: 'Cached', detail, tone: 'cached' }
  if (user.value) return { label: 'Live', detail, tone: 'live' }
  return { label: pending.value ? 'Loading profile…' : 'Profile unavailable', detail: '', tone: 'unavailable' }
})

const flagSvgs = import.meta.glob('../node_modules/flagpack-core/svg/m/*.svg', {
  eager: true,
  query: '?url',
  import: 'default'
}) as Record<string, string>
const flagMap = Object.fromEntries(
  Object.entries(flagSvgs).map(([path, url]) => {
    const match = path.match(/\/([A-Za-z]{2})\.svg$/)
    const code = match?.[1]
    return [code ? code.toUpperCase() : path, url as string]
  })
) as Record<string, string>

const countryNameMap = Object.fromEntries(
  (countryCodeList as any[]).map((entry) => {
    const code = String(entry?.alpha2 || '').toUpperCase()
    return [code, entry?.countryName || code]
  })
)

const countryCode = computed(() => (user.value?.country || '').trim().toUpperCase())
const countryFlagUrl = computed(() => {
  const code = countryCode.value
  if (!code) return ''
  return flagMap[code] ?? ''
})
const countryFlagEmoji = computed(() => countryToFlag(countryCode.value))
const countryName = computed(() => {
  const code = countryCode.value
  if (!code) return ''
  return countryNameMap[code] || code
})
const profileUrl = computed(() => {
  const u = user.value
  if (!u) return 'https://osu.ppy.sh/users'
  if (u.id != null) return `https://osu.ppy.sh/users/${u.id}`
  const name = u.username || ''
  return `https://osu.ppy.sh/users/${encodeURIComponent(name)}`
})

function countryToFlag(country?: string | null) {
  if (!country) return ''
  const cc = country.trim().toUpperCase()
  if (cc.length !== 2) return cc
  const A = 0x1F1E6
  const offset = 'A'.charCodeAt(0)
  return String.fromCodePoint(...cc.split('').map((c) => A + c.charCodeAt(0) - offset))
}

const gradeCounts = computed(() => user.value?.gradeCounts ?? {})

const gradeBadges = computed(() => [
  { label: 'SSH', value: gradeCounts.value.ssh, tone: 'badge-ss' },
  { label: 'SS', value: gradeCounts.value.ss, tone: 'badge-ss' },
  { label: 'SH', value: gradeCounts.value.sh, tone: 'badge-s' },
  { label: 'S', value: gradeCounts.value.s, tone: 'badge-s' },
  { label: 'A', value: gradeCounts.value.a, tone: 'badge-a' },
  { label: 'B', value: gradeCounts.value.b, tone: 'badge-b' },
  { label: 'C', value: gradeCounts.value.c, tone: 'badge-c' },
  { label: 'D', value: gradeCounts.value.d, tone: 'badge-d' }
])

const stats = computed(() => [
  { label: 'Performance', value: user.value?.pp != null ? `${Math.round(user.value.pp)} pp` : '—' },
  { label: 'Accuracy', value: user.value?.accuracy != null ? `${user.value.accuracy.toFixed(2)}%` : '—' },
  { label: 'Playcount', value: user.value?.playcount?.toLocaleString() ?? '—' },
  { label: 'Country Rank', value: user.value?.countryRank ? `#${user.value.countryRank.toLocaleString()} (${user.value.country})` : '—' }
])

const milestoneStatus = computed(() => {
  const rank = user.value?.rank
  if (!rank) return null
  const windowStart = Math.max(1, Math.floor(rank / 10000) * 10000)
  const distance = Math.max(0, rank - windowStart)
  const progressPercent = Math.min(100, (10000 - distance) / 100)
  return {
    label: `Toward top ${windowStart.toLocaleString()}`,
    distance,
    progressPercent
  }
})

const rankClass = (rank: string | null | undefined) => {
  const base = 'inline-flex items-center justify-center rounded-full px-3 py-1 text-xs font-semibold'
  const tone: Record<string, string> = {
    SSH: 'bg-white text-black',
    SS: 'bg-white text-black',
    SH: 'bg-zinc-200 text-black',
    S: 'bg-zinc-200 text-black',
    A: 'bg-emerald-200 text-emerald-900',
    B: 'bg-blue-200 text-blue-900',
    C: 'bg-amber-200 text-amber-900',
    D: 'bg-rose-200 text-rose-900',
    F: 'bg-rose-200 text-rose-900'
  }
  return `${base} ${tone[rank ?? ''] || 'bg-zinc-200 text-black'}`
}

const isFail = (rank: string | null | undefined) => rank === 'F'

const scoreMods = (score: ScorePayload): string[] => {
  if (score.mods_list) return score.mods_list
  if (Array.isArray(score.mods)) return score.mods.map(mod => mod.acronym)

  // Fallback: bitmask
  const mods = typeof score?.mods === 'number' ? score.mods : Number(score?.mods)
  if (!Number.isFinite(mods) || !mods) return []
  const table: Record<number, string> = {
    1: 'NF', 2: 'EZ', 4: 'TD', 8: 'HD', 16: 'HR', 32: 'SD', 64: 'DT', 128: 'RL', 256: 'HT', 512: 'NC',
    1024: 'FL', 2048: 'AT', 4096: 'SO', 8192: 'AP', 16384: 'PF'
  }
  const out: string[] = []
  Object.entries(table).forEach(([mask, label]) => {
    if (mods & Number(mask)) out.push(label)
  })
  return out.includes('NC') ? out.filter((m) => m !== 'DT') : out
}

const modBadgeClass = (mod: string) => {
  const base = 'inline-flex items-center rounded-full px-2 py-0.5 text-[10px] font-semibold border'
  const tone: Record<string, string> = {
    DT: 'border-purple-200/40 bg-purple-500/20 text-purple-100',
    NC: 'border-purple-200/40 bg-purple-500/20 text-purple-100',
    HR: 'border-red-200/40 bg-red-500/20 text-red-100',
    HD: 'border-yellow-200/40 bg-yellow-500/20 text-yellow-100',
    FL: 'border-cyan-200/40 bg-cyan-500/20 text-cyan-100',
    EZ: 'border-emerald-200/40 bg-emerald-500/20 text-emerald-100',
    HT: 'border-indigo-200/40 bg-indigo-500/20 text-indigo-100',
    NF: 'border-zinc-200/30 bg-white/10 text-zinc-200'
  }
  return `${base} ${tone[mod] || 'border-white/15 bg-white/5 text-white/80'}`
}

const rankHistory = computed(() => user.value?.rankHistory || [])

const chartRef = ref<SVGSVGElement | null>(null)
const graphHover = ref<{
  index: number
  xPercent: number
  yPercent: number
  dateLabel: string
  rankLabel: string
} | null>(null)

const firstsHighlighted = computed(() => firsts.value)
const totalPlaycount = computed(() => {
  const count = user.value?.playcount ?? 0
  return count > 0 ? count : null
})

const tabs = [
  { id: 'overview', label: 'Overview' },
  { id: 'top', label: 'Top Ranks' },
  { id: 'history', label: 'History' },
  { id: 'deep', label: 'Deep Stats' }
]

const activeTab = ref<'overview' | 'top' | 'history' | 'deep'>('overview')

// Map URL hash to a tab id. Supports '#deep-stats' and '#deep'.
const mapHashToTab = (hash: string | null) => {
  if (!hash) return null
  const h = hash.startsWith('#') ? hash.slice(1) : hash
  if (h === 'deep' || h === 'deep-stats') return 'deep'
  if (h === 'overview') return 'overview'
  if (h === 'top') return 'top'
  if (h === 'history') return 'history'
  return null
}

const setTabFromHash = () => {
  const t = mapHashToTab(typeof window !== 'undefined' ? window.location.hash : null)
  if (t) activeTab.value = t
}

onMounted(() => {
  // initialize from the fragment when the component mounts
  setTabFromHash()
  window.addEventListener('hashchange', setTabFromHash)
})

onBeforeUnmount(() => {
  window.removeEventListener('hashchange', setTabFromHash)
})

// keep the URL fragment in sync with the active tab
watch(activeTab, (val) => {
  if (val !== 'history') historyMap.value = null
  const frag = val === 'deep' ? 'deep-stats' : val
  try {
    history.replaceState(null, '', `#${frag}`)
  } catch (e) {
    if (typeof window !== 'undefined') window.location.hash = `#${frag}`
  }
})

const scoreTitle = (score: ScorePayload) => score.beatmapset?.title || score.beatmap?.title || score.title || 'Unknown beatmap'
const scoreVersion = (score: ScorePayload) => score.beatmap?.version || score.difficulty
const scoreCover = (score: ScorePayload) => score.beatmapset?.id || score.beatmap?.beatmapset_id || score.beatmapset_id || score.beatmapsetId || 0
const scoreReplay = (score: ScorePayload) => replayDigest(score.replay_digest ?? score.replay_id)
const deepScores = computed(() => {
  const linked = [...recent.value, ...best.value, ...pinned.value, ...firsts.value]
    .flatMap(score => { const digest = scoreReplay(score); return digest ? [[digest, score] as const] : [] })
  return [...new Map(linked).values()].sort((first, second) =>
    Date.parse(second.created_at ?? '') - Date.parse(first.created_at ?? ''))
})
const selectedReplay = ref<string | null>(null)
const selectedScore = ref<ScorePayload | null>(null)
const analysisPanel = ref<HTMLElement | null>(null)
const drawerReport = shallowRef<ReplaySummary | null>(null)
const cardTiming = shallowRef(new Map<string, ReplayCardTiming>())
const scoreTiming = (score: ScorePayload) => cardTiming.value.get(scoreReplay(score) ?? '')

function showDrawerReport(report: ReplaySummary) {
  const digest = selectedReplay.value
  if (!digest || report.replay_digest !== digest) return
  drawerReport.value = report
  const timing = report.beatmap?.timing ?? report.beatmap?.staged_timing
  if (!timing) return
  const cached = new Map(cardTiming.value)
  cached.delete(digest)
  cached.set(digest, {
    errors: timing.events?.slice(0, 400).map(event => event.offset_ms) ?? [],
    estimatedUr: timing.estimated_ur
  })
  if (cached.size > 24) cached.delete(cached.keys().next().value!)
  cardTiming.value = cached
}
const drawerTitle = computed(() => drawerReport.value?.beatmap?.title || selectedScore.value?.title || drawerReport.value?.metadata.Name || 'Replay analysis')
const drawerDifficulty = computed(() => drawerReport.value?.beatmap?.difficulty || selectedScore.value?.difficulty)
const drawerTiming = computed(() => drawerReport.value?.beatmap?.timing ?? drawerReport.value?.beatmap?.staged_timing)
const drawerUr = computed(() => drawerTiming.value?.estimated_ur?.toFixed(1))
let detailTrigger: HTMLElement | null = null

async function selectReplay(digest: string | null, score: ScorePayload | null = null) {
  if (!digest) return
  detailTrigger = document.activeElement instanceof HTMLElement ? document.activeElement : null
  selectedScore.value = score
  drawerReport.value = null
  selectedReplay.value = digest
  await nextTick()
  analysisPanel.value?.focus()
}
async function closeDetail() {
  selectedReplay.value = null
  drawerReport.value = null
  await nextTick()
  detailTrigger?.focus()
}
function handleKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape' && selectedReplay.value) closeDetail()
}
onMounted(() => window.addEventListener('keydown', handleKeydown))
onBeforeUnmount(() => window.removeEventListener('keydown', handleKeydown))

const chartWidth = 360
const chartHeight = 140

const rankPaths = computed(() => {
  const data = rankHistory.value
  if (!data.length) return { line: '', fill: '', dots: [], viewBox: `0 0 ${chartWidth} ${chartHeight}`, points: [], width: chartWidth, height: chartHeight, ticks: [] }

  const max = Math.max(...data)
  const min = Math.min(...data)
  const spread = Math.max(1, max - min)
  const padding = 16
  const dynamicWidth = Math.max(chartWidth, padding * 2 + Math.max(1, data.length - 1) * 40)
  const dynamicHeight = chartHeight

  const scaleY = (v: number) => ((v - min) / spread) * (dynamicHeight - padding * 2) + padding

  const points = data.map((v, i) => {
    const x = data.length === 1 ? dynamicWidth / 2 : (i / (data.length - 1)) * (dynamicWidth - padding * 2) + padding
    const y = scaleY(v)
    return { x, y, index: i, value: v }
  })

  const firstPoint = points[0]
  const lastPoint = points.at(-1)
  if (!firstPoint || !lastPoint) {
    return { line: '', fill: '', dots: [], viewBox: `0 0 ${dynamicWidth} ${dynamicHeight}`, points: [], width: dynamicWidth, height: dynamicHeight, ticks: [] }
  }

  const tickCount = 5
  const tickStep = spread / Math.max(1, tickCount - 1)
  const ticks = Array.from({ length: tickCount }, (_v, idx) => {
    const raw = max - tickStep * idx
    const rounded = Math.round(raw / 1000) * 1000
    return {
      value: rounded,
      y: scaleY(rounded),
      label: formatRankCompact(rounded)
    }
  })

  const { path: line } = getSmoothPath(points)
  const fill = `${line} L${lastPoint.x.toFixed(2)},${dynamicHeight - padding} L${firstPoint.x.toFixed(2)},${dynamicHeight - padding} Z`

  const dots = [firstPoint, lastPoint].filter((p): p is typeof firstPoint => Boolean(p))
  return { line, fill, dots, viewBox: `0 0 ${dynamicWidth} ${dynamicHeight}`, points, width: dynamicWidth, height: dynamicHeight, ticks }
})

const getSmoothPath = (pts: { x: number; y: number }[]) => {
  if (pts.length < 2) return { path: '' }
  const d: string[] = []
  for (let i = 0; i < pts.length; i++) {
    const p1 = pts[i]
    if (!p1) continue
    const p0 = pts[i - 1] ?? p1
    const p2 = pts[i + 1] ?? p1
    const p3 = pts[i + 2] ?? p2
    if (i === 0) {
      d.push(`M${p1.x.toFixed(2)},${p1.y.toFixed(2)}`)
    }
    const cp1x = p1.x + (p2.x - p0.x) / 6
    const cp1y = p1.y + (p2.y - p0.y) / 6
    const cp2x = p2.x - (p3.x - p1.x) / 6
    const cp2y = p2.y - (p3.y - p1.y) / 6
    d.push(`C${cp1x.toFixed(2)},${cp1y.toFixed(2)} ${cp2x.toFixed(2)},${cp2y.toFixed(2)} ${p2.x.toFixed(2)},${p2.y.toFixed(2)}`)
  }
  return { path: d.join(' ') }
}

const formatRankCompact = (val: number) => {
  if (val >= 1000) return `${Math.round(val / 1000)}k`
  return `${val}`
}

const formatDateLabel = (date: Date) => new Intl.DateTimeFormat('en-US', { month: 'short', day: 'numeric' }).format(date)

const dateForIndex = (idx: number) => {
  const len = rankHistory.value.length
  if (len <= 1) return new Date()
  const totalDays = 90
  const stepDays = totalDays / Math.max(1, len - 1)
  const daysAgo = (len - 1 - idx) * stepDays
  const d = new Date()
  d.setDate(d.getDate() - daysAgo)
  return d
}

const onGraphMove = (event: MouseEvent) => {
  const meta = rankPaths.value
  if (!meta.points?.length) return
  const firstPoint = meta.points[0]
  if (!firstPoint) return

  // Map client coordinates into SVG coordinate space for accurate alignment.
  let targetX = 0
  const svg = chartRef.value
  if (svg && typeof svg.getScreenCTM === 'function') {
    try {
      const pt = (svg.createSVGPoint ? svg.createSVGPoint() : (new DOMPoint() as any)) as any
      pt.x = event.clientX
      pt.y = event.clientY
      const ctm = svg.getScreenCTM()
      if (ctm) {
        const inv = ctm.inverse()
        const transformed = pt.matrixTransform(inv)
        targetX = transformed.x
      } else {
        // fallback to bounding rect ratio
        const rect = svg.getBoundingClientRect()
        const xPx = Math.min(Math.max(event.clientX - rect.left, 0), rect.width)
        const xRatio = rect.width ? xPx / rect.width : 0
        targetX = xRatio * meta.width
      }
    } catch (e) {
      const rect = svg.getBoundingClientRect()
      const xPx = Math.min(Math.max(event.clientX - rect.left, 0), rect.width)
      const xRatio = rect.width ? xPx / rect.width : 0
      targetX = xRatio * meta.width
    }
  } else {
    const rect = (event.currentTarget as HTMLElement).getBoundingClientRect()
    const xPx = Math.min(Math.max(event.clientX - rect.left, 0), rect.width)
    const xRatio = rect.width ? xPx / rect.width : 0
    targetX = xRatio * meta.width
  }

  let nearest = firstPoint
  let minDist = Math.abs(firstPoint.x - targetX)
  for (let i = 1; i < meta.points.length; i++) {
    const p = meta.points[i]
    if (!p) continue
    const dist = Math.abs(p.x - targetX)
    if (dist < minDist) {
      minDist = dist
      nearest = p
    }
  }

  const date = dateForIndex(nearest.index)
  const rankLabel = `#${(nearest.value ?? 0).toLocaleString()}`
  graphHover.value = {
    index: nearest.index,
    xPercent: (nearest.x / meta.width) * 100,
    yPercent: (nearest.y / meta.height) * 100,
    dateLabel: formatDateLabel(date),
    rankLabel
  }
}

const onGraphLeave = () => {
  graphHover.value = null
}
</script>

<template>
  <div class="min-h-screen bg-black text-white" :inert="selectedReplay != null">
    <div class="mx-auto flex min-h-screen max-w-5xl flex-col items-center justify-center px-6 py-12">
      <div class="w-full space-y-8">
        <div
          v-if="isProdBuild"
          class="silky-in rounded-2xl border border-orange-400/35 bg-orange-500/10 px-5 py-4 text-orange-50 backdrop-blur"
          style="--i: 0"
        >
          <div class="flex flex-wrap items-start justify-between gap-3">
            <div class="min-w-0">
              <p class="text-sm font-semibold tracking-tight">osu!dash is still in development</p>
              <p class="mt-1 text-xs leading-relaxed text-orange-100/90">
                The dashboard runs locally. osu! profile synchronization is optional.
              </p>
            </div>
            <!-- <span class="inline-flex items-center rounded-full border border-orange-300/30 bg-orange-400/10 px-3 py-1 text-[11px] font-semibold text-orange-100">
              Production Build
            </span> -->
          </div>
        </div>

        <div class="silky-card silky-in rounded-3xl border border-white/10 bg-white/5 p-8 backdrop-blur-xl" style="--i: 0">
          <div class="flex flex-col gap-6 lg:flex-row lg:items-center lg:justify-between">
            <div class="flex items-center gap-4">
              <div class="relative h-20 w-20 overflow-hidden rounded-full border border-white/15 bg-black shadow-[0_0_40px_rgba(255,255,255,0.06)]">
                <img v-if="avatar" :src="avatar" :alt="user?.username || ''" class="h-full w-full object-cover" @error="avatarFailed = true" />
                <span v-else-if="user" aria-hidden="true" class="grid h-full place-items-center text-2xl font-semibold text-zinc-400">{{ user.username.slice(0, 1).toUpperCase() }}</span>
                <span
                  class="absolute bottom-1 right-1 h-3 w-3 rounded-full"
                  :class="onlineDot"
                />
              </div>
              <div class="space-y-1">
                <div class="flex flex-wrap items-center gap-2">
                  <h1 class="text-3xl font-semibold tracking-tight flex items-center gap-2">
                    <a v-if="user" :href="profileUrl" target="_blank" rel="noreferrer" class="hover:underline decoration-white/30">
                      {{ user.username }}
                    </a>
                    <span v-else>osu!dash</span>
                    <span v-if="countryFlagUrl || countryFlagEmoji" class="relative inline-flex items-center group">
                      <img
                        v-if="countryFlagUrl"
                        :src="countryFlagUrl"
                        :alt="countryName || countryCode || 'Country flag'"
                        class="h-7 w-10 rounded-lg border border-white/25 shadow-sm shrink-0"
                        loading="lazy"
                      />
                      <span v-else-if="countryFlagEmoji" aria-hidden="true" class="text-xl leading-none">{{ countryFlagEmoji }}</span>
                      <span
                        v-if="countryName"
                        class="pointer-events-none absolute left-1/2 top-full z-20 mt-2 -translate-x-1/2 translate-y-1 whitespace-nowrap rounded-lg border border-white/20 bg-black/90 px-4 py-2 text-[12px] font-semibold text-white opacity-0 shadow-[0_10px_30px_rgba(0,0,0,0.5)] backdrop-blur transition-all duration-150 group-hover:translate-y-0 group-hover:opacity-100"
                      >
                        {{ countryName }}
                      </span>
                    </span>
                  </h1>
                  
                </div>
                <!-- <p class="text-sm text-zinc-500">Single target profile; live only.</p> -->
              </div>
            </div>
            <div class="flex flex-col items-end gap-2 text-right">
              <div class="inline-flex items-center gap-2 rounded-full border border-white/15 bg-white/5 px-3 py-1 text-[13px] text-zinc-200 transition-all duration-500 ease-out hover:border-white/30">
                <span
                  class="h-2 w-2 rounded-full"
                  :class="onlineDot"
                />
                <span>{{ profilePresence }}</span>
              </div>
            </div>
          </div>

          <div class="mt-8 grid gap-6 lg:grid-cols-[1.1fr,0.9fr]">
            <div class="space-y-4">
              <p class="text-sm text-zinc-400">Global Rank</p>
              <p class="text-6xl font-semibold tracking-tighter text-white">{{ user?.rank ? `#${user.rank.toLocaleString()}` : '—' }}</p>
              <!-- <p class="text-sm text-zinc-500">Precision-cut hero card with breathable spacing.</p> -->
            </div>
            <div class="space-y-3">
              <p class="text-sm text-zinc-400">Next milestone</p>
              <div class="relative isolate rounded-full border border-white/10 bg-zinc-950/60 p-1.5 transition-all duration-500 ease-out hover:border-white/20">
                <div class="relative h-7 overflow-hidden rounded-full bg-zinc-950/80">
                  <div
                    class="absolute inset-y-0 left-0 z-0 rounded-full bg-white/35 transition-all duration-700 ease-out"
                    :style="{ width: `${(milestoneStatus?.progressPercent ?? 0).toFixed(1)}%` }"
                  />
                  <div class="pointer-events-none absolute inset-0 z-10 flex items-center justify-between px-5 text-sm font-semibold text-zinc-200 drop-shadow-[0_1px_1px_rgba(0,0,0,0.65)]">
                    <span>{{ milestoneStatus?.label || 'Rank unavailable' }}</span>
                    <span v-if="milestoneStatus">{{ milestoneStatus.distance.toLocaleString() }} to go</span>
                  </div>
                </div>
              </div>
              <p class="text-xs text-zinc-500">Progress measured within the current 10k window.</p>
            </div>
          </div>
        </div>

        <Transition name="silky-fade">
          <div
            v-if="errorsList.length"
            class="silky-in rounded-2xl border border-amber-400/40 bg-amber-500/10 px-4 py-3 text-sm text-amber-100"
            style="--i: 0.5"
          >
            <p class="font-semibold">Some data failed to load:</p>
            <ul class="mt-2 space-y-1 text-amber-200">
              <li v-for="err in errorsList" :key="err">• {{ err }}</li>
            </ul>
          </div>
        </Transition>

        <div class="grid gap-4 md:grid-cols-4">
          <div
            v-for="(stat, idx) in stats"
            :key="stat.label"
            class="silky-card silky-in rounded-2xl border border-white/10 bg-zinc-900/60 p-5 text-left"
            :style="{ '--i': idx + 1 }"
          >
            <p class="text-xs uppercase tracking-[0.24em] text-zinc-500">{{ stat.label }}</p>
            <p class="mt-3 text-2xl font-semibold tracking-tight text-white">{{ stat.value }}</p>
          </div>
        </div>

        <div class="flex flex-row flex-wrap gap-2">
              <div
            v-for="badge in gradeBadges"
            :key="badge.label"
            class="silky-in rounded-full px-3 py-1 text-xs font-slim transition-all duration-500 ease-out"
              :class="[
              badge.tone === 'badge-ss' ? 'bg-white/6 text-white ring-2 ring-amber-200/20 shadow-[0_0_10px_rgba(255,255,255,0.06)]' : '',
              badge.tone === 'badge-s' ? 'bg-white/6 text-white ring-2 ring-white/10 shadow-[0_0_8px_rgba(255,255,255,0.04)]' : '',
              badge.label === 'F' ? 'line-through opacity-60 border border-white/20 text-white' : '',
              !['badge-ss','badge-s'].includes(badge.tone) && badge.label !== 'F' ? 'border border-white/30 text-white' : ''
            ]"
          >
            <span class="inline-flex items-baseline gap-1 leading-none">
              <span class="text-sm font-semibold">{{ badge.label }}</span>
              <span aria-hidden="true">·</span>
                <span class="text-sm font-light text-zinc-300">{{ badge.value?.toLocaleString() ?? '—' }}</span>
            </span>
          </div>
        </div>

        <div class="silky-in rounded-2xl border border-white/10 bg-zinc-950/80 p-2 backdrop-blur" style="--i: 4">
          <div class="flex rounded-2xl bg-zinc-900 p-1 text-sm font-semibold max-[360px]:flex-wrap">
            <button
              v-for="tab in tabs"
              :key="tab.id"
              type="button"
              :aria-pressed="activeTab === tab.id"
              class="flex-1 rounded-2xl px-4 py-2 transition-all duration-300 max-[360px]:basis-[45%] max-[360px]:px-2"
              :class="activeTab === tab.id ? 'bg-white text-black shadow' : 'text-zinc-400 hover:text-white'"
              @click="activeTab = tab.id as typeof activeTab"
            >
              {{ tab.label }}
            </button>
          </div>
        </div>

        <div v-if="activeTab === 'overview'" class="space-y-6">
          <div class="silky-card rounded-3xl border border-white/10 bg-white/5 p-7 backdrop-blur-xl">
            <div class="flex flex-wrap items-center justify-between gap-4">
              <div class="space-y-2">
                <!-- <p class="text-xs uppercase tracking-[0.24em] text-zinc-500">Rank history</p> -->
                <p class="text-lg font-semibold tracking-tight text-white">Rank history</p>
                <!-- <p class="text-sm text-zinc-400">White line, no clutter; draws on load.</p> -->
              </div>
            </div>
            <div class="relative mt-6 overflow-hidden rounded-2xl border border-white/10 bg-black/40 p-4">
              <div class="relative flex" @mousemove="onGraphMove" @mouseleave="onGraphLeave">
                <div class="absolute left-0 top-0 bottom-8 w-12">
                  <div
                    v-for="tick in rankPaths.ticks"
                    :key="tick.value"
                    class="absolute right-2 text-[11px] text-zinc-500"
                    :style="{ top: `${(tick.y / rankPaths.height) * 100}%`, transform: 'translateY(-50%)' }"
                  >
                    {{ tick.label }}
                  </div>
                </div>
                <div class="ml-12 flex-1">
                  <div class="relative">
                    <svg ref="chartRef" :viewBox="rankPaths.viewBox" class="h-44 w-full text-white pointer-events-none">
                      <defs>
                        <linearGradient id="rank-fill" x1="0" x2="0" y1="0" y2="1">
                          <stop offset="0%" stop-color="white" stop-opacity="0.12" />
                          <stop offset="100%" stop-color="white" stop-opacity="0" />
                        </linearGradient>
                      </defs>
                      <path v-if="rankPaths.fill" :d="rankPaths.fill" fill="url(#rank-fill)" fill-opacity="0.6" />
                      <path v-if="rankPaths.line" :d="rankPaths.line" fill="none" stroke="white" stroke-width="6" class="rank-line" />
                      <g v-if="rankPaths.dots?.length">
                        <circle
                          v-for="(dot, idx) in rankPaths.dots"
                          :key="idx"
                          :cx="dot.x"
                          :cy="dot.y"
                          r="5"
                          class="fill-white/90"
                        />
                        <circle
                          v-for="(dot, idx) in rankPaths.dots"
                          :key="`glow-${idx}`"
                          :cx="dot.x"
                          :cy="dot.y"
                          r="12"
                          class="fill-white/25 blur-sm"
                        />
                      </g>
                    </svg>

                    <div v-if="graphHover" class="pointer-events-none absolute inset-0">
                      <div
                        class="absolute top-0 bottom-0 border-l border-dashed border-white/60"
                        :style="{ left: `${graphHover.xPercent}%` }"
                      />
                      <div
                        class="absolute -translate-y-1/2 transform"
                        :class="graphHover.xPercent > 50 ? '-translate-x-full -ml-2' : 'translate-x-2'"
                        :style="{ left: `${graphHover.xPercent}%`, top: `${graphHover.yPercent}%` }"
                      >
                        <div class="rounded-lg border border-white/10 bg-black/90 px-3 py-2 text-xs text-white shadow-lg backdrop-blur">
                          <p class="font-semibold">{{ graphHover.rankLabel }}</p>
                          <p class="text-[11px] text-zinc-300">{{ graphHover.dateLabel }}</p>
                        </div>
                      </div>
                    </div>
                  </div>
                </div>
              </div>
              <div class="mt-4 flex items-center justify-between px-2 text-[11px] text-zinc-600">
                <span>90 Days Ago</span>
                <span>45 Days Ago</span>
                <span>Today</span>
              </div>
              <p v-if="!rankPaths.line" class="text-xs text-zinc-500">No rank history available.</p>
            </div>
          </div>

          <div v-if="firstsHighlighted.length" class="silky-card rounded-3xl border border-white/20 bg-white/5 p-6 backdrop-blur">
            <p class="text-xs uppercase tracking-[0.24em] text-zinc-500">Pinned scores</p>
            <div class="mt-4 grid gap-3 md:grid-cols-2">
              <div
                v-for="score in firstsHighlighted"
                :key="score.id"
                class="relative rounded-2xl border border-yellow-200/60 bg-zinc-900/50 p-4 shadow-[0_0_30px_rgba(255,255,255,0.2)]"
              >
                <button
                  v-if="localDashboard && scoreReplay(score)"
                  class="absolute right-3 top-3 inline-flex h-8 w-8 items-center justify-center rounded-full border border-white/15 bg-white/5 text-zinc-500 backdrop-blur transition hover:border-white/60 hover:text-white hover:shadow-[0_0_14px_rgba(255,255,255,0.6)] cursor-pointer"
                  aria-label="Open deep stats"
                  @click.stop="selectReplay(scoreReplay(score), score)"
                >
                  >
                </button>
                <p class="truncate text-sm font-semibold text-white">{{ score.title }}</p>
                <p class="truncate text-xs text-zinc-500">{{ score.difficulty }}</p>
                <div class="mt-3 flex items-center gap-3 text-sm">
                  <span :class="rankClass(score.rank)">{{ score.rank || '—' }}</span>
                  <span class="text-white font-semibold">{{ score.pp != null ? `${Math.round(score.pp)} pp` : '—' }}</span>
                </div>
              </div>
            </div>
          </div>

          <div class="silky-card rounded-3xl border border-white/10 bg-white/5 p-7 backdrop-blur-xl">
            <div class="flex flex-wrap items-center justify-between gap-4">
              <div class="space-y-2">
                <p class="text-lg font-semibold tracking-tight text-white">Recent plays</p>
                <p class="text-xs text-zinc-500">Archived Plays: {{ profile ? recent.length : '—' }}</p>
              </div>
            </div>
            <div class="mt-6 max-h-150 space-y-2 overflow-y-auto pr-1">
              <div v-if="!recent.length" class="flex flex-wrap items-center justify-between gap-2 text-sm text-zinc-400">
                <p>{{ profile?.user ? 'No recent plays.' : 'Recent profile plays are unavailable.' }}</p>
                <button v-if="localDashboard" type="button" class="rounded-xl border border-white/15 px-3 py-2 text-sm text-white hover:bg-white/10" @click="activeTab = 'history'">Open replay history</button>
              </div>
              <div
                v-for="score in recent"
                :key="score.id"
                class="group relative overflow-hidden rounded-2xl border border-white/10 bg-zinc-900/40 p-4 backdrop-blur transition-all duration-500 ease-out hover:-translate-y-px hover:border-white/30"
                :class="isFail(score.rank) ? 'opacity-60' : ''"
              >
                <div class="absolute inset-0 opacity-20">
                  <BeatmapCover
                    :id="scoreCover(score)"
                    :alt="scoreTitle(score)"
                  />
                </div>
                <div class="absolute inset-0 bg-linear-to-r from-black/90 via-black/60 to-transparent" />
                <div class="relative z-10 flex items-center justify-between gap-4">
                  <div class="min-w-0 flex-1 space-y-1">
                    <p class="truncate text-sm font-semibold text-white">{{ scoreTitle(score) }}</p>
                    <p class="truncate text-xs text-zinc-400">{{ scoreVersion(score) }}</p>
                    <p class="text-[11px] text-zinc-500">{{ score.created_at ? new Date(score.created_at).toLocaleString() : '' }}</p>
                    <div v-if="scoreTiming(score)?.errors.length" class="mt-2" title="Estimated from replay inputs">
                      <HitErrorBar :hit-errors="scoreTiming(score)?.errors" />
                    </div>
                  </div>
                  <div class="flex items-center gap-4">
                    <div class="flex flex-col items-end gap-2 text-sm">
                    <span :class="rankClass(score.rank)">{{ score.rank || '—' }}</span>
                    <span class="text-white font-semibold" :class="isFail(score.rank) ? 'line-through text-zinc-600' : ''">
                      {{ score.pp != null ? `${Math.round(score.pp)} pp` : '—' }}
                    </span>
                    <div v-if="scoreMods(score).length" class="flex flex-wrap justify-end gap-1">
                      <span v-for="m in scoreMods(score)" :key="m" :class="modBadgeClass(m)">{{ m }}</span>
                    </div>
                      <span v-if="scoreTiming(score)?.estimatedUr != null" class="rounded-full border border-white/20 bg-white/10 px-2 py-0.5 text-[11px] text-white/90" title="Estimated unstable rate">⚡ {{ scoreTiming(score)?.estimatedUr?.toFixed(1) }} UR</span>
                    </div>
                    <button
                      v-if="localDashboard && scoreReplay(score)"
                      class="text-zinc-500 group-hover:text-white transition-colors p-2 cursor-pointer"
                      aria-label="Open deep stats"
                      @click.stop="selectReplay(scoreReplay(score), score)"
                    >
                      >
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </div>

          <div v-if="pinned?.length" class="silky-card rounded-3xl border border-white/15 bg-white/5 p-7 shadow-[0_0_35px_rgba(255,255,255,0.2)] backdrop-blur-xl">
            <div class="flex flex-wrap items-center justify-between gap-4">
              <div class="space-y-1">
                <p class="text-xs uppercase tracking-[0.24em] text-zinc-400">Pinned Trophies</p>
                <p class="text-lg font-semibold tracking-tight text-white">Your showcase picks</p>
              </div>
            </div>
            <div class="mt-6 grid grid-cols-1 gap-4 md:grid-cols-2">
              <div
                v-for="score in pinned"
                :key="score.id"
                class="group relative overflow-hidden rounded-2xl border border-white/20 bg-zinc-900/60 p-4 shadow-[0_0_25px_rgba(255,255,255,0.25)] backdrop-blur transition-all duration-500 ease-out hover:-translate-y-1 hover:border-white/40"
              >
                <button
                  v-if="localDashboard && scoreReplay(score)"
                  class="absolute right-3 top-3 inline-flex h-8 w-8 items-center justify-center rounded-full border border-white/15 bg-white/5 text-zinc-500 backdrop-blur transition hover:border-white/60 hover:text-white hover:shadow-[0_0_14px_rgba(255,255,255,0.6)] cursor-pointer"
                  aria-label="Open deep stats"
                  @click.stop="selectReplay(scoreReplay(score), score)"
                >
                  >
                </button>
                <BeatmapCover
                  :id="scoreCover(score)"
                  :alt="score.title"
                />
                <div class="absolute inset-0 bg-linear-to-r from-black/85 via-black/65 to-transparent" />
                <div class="relative z-10">
                  <div class="flex items-start justify-between gap-3">
                    <div class="min-w-0 space-y-1">
                      <p class="truncate text-sm font-semibold text-white">{{ score.title }}</p>
                      <p class="truncate text-xs text-zinc-400">{{ score.difficulty }}</p>
                    </div>
                    <span :class="rankClass(score.rank)">{{ score.rank || '—' }}</span>
                  </div>
                  <div class="mt-3 flex items-center justify-between gap-3">
                    <span class="text-2xl font-semibold text-white">{{ score.pp != null ? `${Math.round(score.pp)} pp` : '—' }}</span>
                    <span class="text-xs text-zinc-500">{{ score.created_at ? new Date(score.created_at).toLocaleDateString() : '' }}</span>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </div>

        <div v-else-if="activeTab === 'top'" class="space-y-6">
          <div class="silky-card rounded-3xl border border-white/10 bg-white/5 p-7 backdrop-blur-xl">
            <div class="flex flex-wrap items-center justify-between gap-4">
              <div class="space-y-2">
                <p class="text-xs uppercase tracking-[0.24em] text-zinc-500">Top plays</p>
                <p class="text-lg font-semibold tracking-tight text-white">High-score snapshots</p>
              </div>
            </div>
            <div class="mt-6 space-y-2">
              <p v-if="!best.length" class="text-sm text-zinc-400">{{ profile?.user ? 'No top plays.' : 'Top plays are unavailable.' }}</p>
              <div
                v-for="score in best"
                :key="score.id"
                class="relative flex items-center justify-between rounded-2xl border border-white/10 bg-zinc-900/40 px-4 py-3 backdrop-blur transition-all duration-500 ease-out hover:translate-x-1 hover:border-white/30"
              >
                <button
                  v-if="localDashboard && scoreReplay(score)"
                  class="absolute right-3 top-1/2 -translate-y-1/2 inline-flex h-8 w-8 items-center justify-center rounded-full border border-white/15 bg-white/5 text-zinc-500 backdrop-blur transition hover:border-white/60 hover:text-white hover:shadow-[0_0_14px_rgba(255,255,255,0.6)] cursor-pointer"
                  aria-label="Open deep stats"
                  @click.stop="selectReplay(scoreReplay(score), score)"
                >
                  >
                </button>
                <div class="min-w-0 pr-3">
                  <p class="truncate text-sm font-semibold text-white">{{ score.title }}</p>
                  <p class="truncate text-xs text-zinc-500">{{ score.difficulty }}</p>
                </div>
                <div class="flex items-center gap-4 text-sm">
                  <span :class="rankClass(score.rank)">{{ score.rank || '—' }}</span>
                  <span class="text-white font-semibold">{{ score.pp != null ? `${Math.round(score.pp)} pp` : '—' }}</span>
                </div>
              </div>
            </div>
          </div>
        </div>

        <div v-else-if="activeTab === 'history'" class="space-y-6">
          <div class="silky-card rounded-3xl border border-white/10 bg-white/5 p-7 backdrop-blur-xl">
            <div class="flex flex-wrap items-center justify-between gap-4">
              <div class="space-y-2">
                <p class="text-xs uppercase tracking-[0.24em] text-zinc-500">Most played</p>
                <p class="text-lg font-semibold tracking-tight text-white">Maps you grind the most</p>
              </div>
            </div>
            <div class="mt-6 space-y-3">
              <p v-if="!mostPlayed.length" class="text-sm text-zinc-400">{{ profile?.user ? 'No most-played maps.' : 'Most-played maps are unavailable.' }}</p>
              <div
                v-for="mp in mostPlayed"
                :key="mp.id"
                class="space-y-1 rounded-2xl border border-white/10 bg-zinc-900/40 p-4 backdrop-blur"
              >
                <div class="flex items-center justify-between text-sm text-white">
                  <span class="truncate">{{ mp.title }} <span class="text-zinc-500">{{ mp.difficulty }}</span></span>
                  <span class="text-zinc-300">
                    {{ mp.playcount.toLocaleString() }} plays<template v-if="totalPlaycount"> · {{ ((mp.playcount / totalPlaycount) * 100).toFixed(1) }}%</template>
                  </span>
                </div>
                <div v-if="totalPlaycount" class="h-2 rounded-full bg-zinc-800">
                  <div
                    class="h-full rounded-full bg-white transition-all duration-500 ease-out"
                    :style="{ width: `${Math.min(100, (mp.playcount / totalPlaycount) * 100).toFixed(1)}%` }"
                  />
                </div>
              </div>
            </div>
          </div>

          <div class="silky-card rounded-3xl border border-white/10 bg-white/5 p-7 backdrop-blur-xl">
            <div class="flex flex-wrap items-center justify-between gap-4">
              <div class="space-y-2">
                <p class="text-xs uppercase tracking-[0.24em] text-zinc-500">Activity</p>
                <p class="text-lg font-semibold tracking-tight text-white">Timeline of recent events</p>
              </div>
            </div>
            <div class="mt-6 space-y-4">
              <p v-if="!activity.length" class="text-sm text-zinc-400">{{ profile?.user ? 'No recent activity.' : 'Profile activity is unavailable.' }}</p>
              <div class="relative pl-6">
                <div class="absolute left-2 top-0 bottom-0 w-px bg-white/20" />
                <div
                  v-for="ev in activity"
                  :key="ev.id"
                  class="relative mb-5 last:mb-0"
                >
                  <span class="absolute -left-4 top-1/2 -translate-y-1/2 h-3 w-3 rounded-full border border-white bg-black" />
                  <div class="rounded-xl border border-white/10 bg-white/5 px-3 py-2 backdrop-blur">
                    <p class="text-sm text-white">{{ ev.text }}</p>
                    <p class="text-xs text-zinc-500">{{ ev.created_at ? new Date(ev.created_at).toISOString().slice(0, 10) : '' }}</p>
                  </div>
                </div>
              </div>
            </div>
          </div>

          <ReplayHistory v-if="localDashboard" :revision="replayRevision" @select="selectReplay" @filter="historyMap = $event" />
          <div v-if="deferred?.enabled" class="rounded-2xl border border-white/10 bg-zinc-950/80 px-4 py-3 text-sm text-zinc-300" aria-live="polite">
            <span class="font-semibold text-white">{{ deferredSummary }}</span>
            <span class="ml-2 text-xs tabular-nums text-zinc-400">{{ deferred.queued }} queued · {{ deferred.analyzed }} analyzed · {{ deferred.unavailable }} unavailable</span>
          </div>
          <ReplayProgress v-if="localDashboard" :revision="progressRevision" :beatmap-md5="historyMap" @select="selectReplay" />
          <LegacyScoreHistory v-if="localDashboard" />
        </div>

        <div v-else-if="activeTab === 'deep'" class="space-y-6">
          <div v-if="deepScores.length || !localDashboard" class="silky-card rounded-3xl border border-white/10 bg-white/5 p-7 backdrop-blur-xl">
            <div class="flex flex-wrap items-center justify-between gap-4">
              <div class="space-y-2">
                <p class="text-xs uppercase tracking-[0.24em] text-zinc-500">Deep Stats</p>
                <p class="text-lg font-semibold tracking-tight text-white">Replays with analysis</p>
              </div>
              <p class="text-xs text-zinc-400">{{ deepScores.length }} linked {{ deepScores.length === 1 ? 'replay' : 'replays' }}</p>
            </div>
            <div class="mt-6 space-y-2">
              <div
                v-for="score in deepScores"
                :key="scoreReplay(score) || score.id"
                class="group relative overflow-hidden rounded-2xl border border-white/10 bg-zinc-900/40 p-4 backdrop-blur transition-all duration-500 ease-out hover:-translate-y-px hover:border-white/30 cursor-pointer"
                role="button"
                tabindex="0"
                @click="selectReplay(scoreReplay(score), score)"
                @keyup.enter.self="selectReplay(scoreReplay(score), score)"
                @keydown.space.self.prevent="selectReplay(scoreReplay(score), score)"
              >
                <div class="absolute inset-0 opacity-20">
                  <BeatmapCover
                    :id="scoreCover(score)"
                    :alt="scoreTitle(score)"
                  />
                </div>
                <div class="absolute inset-0 bg-linear-to-r from-black/90 via-black/60 to-transparent" />

                <div class="relative z-10 flex items-center justify-between gap-4">
                  <div class="min-w-0 flex-1 space-y-1">
                    <p class="truncate text-sm font-semibold text-white">
                      {{ scoreTitle(score) }}
                    </p>
                    <p class="truncate text-xs text-zinc-400">
                      {{ scoreVersion(score) }}
                    </p>
                    <p class="text-[11px] text-zinc-500">{{ score.created_at ? new Date(score.created_at).toLocaleString() : '' }}</p>
                    <div v-if="scoreTiming(score)?.errors.length" class="mt-2" title="Estimated from replay inputs">
                      <HitErrorBar :hit-errors="scoreTiming(score)?.errors" />
                    </div>
                  </div>
                  <div class="flex items-center gap-4">
                    <div class="flex flex-col items-end gap-2 text-sm">
                      <span :class="rankClass(score.rank)">{{ score.rank || '—' }}</span>
                      <span class="text-white font-semibold">{{ score.pp != null ? `${Math.round(score.pp)} pp` : '—' }}</span>
                      <div v-if="scoreMods(score).length" class="flex flex-wrap justify-end gap-1">
                        <span v-for="m in scoreMods(score)" :key="m" :class="modBadgeClass(m)">{{ m }}</span>
                      </div>
                      <span v-if="scoreTiming(score)?.estimatedUr != null" class="rounded-full border border-white/20 bg-white/10 px-2 py-0.5 text-[11px] text-white/90" title="Estimated unstable rate">⚡ {{ scoreTiming(score)?.estimatedUr?.toFixed(1) }} UR</span>
                    </div>
                    <button
                      v-if="localDashboard && scoreReplay(score)"
                      class="text-zinc-500 group-hover:text-white transition-colors p-2"
                      aria-label="Open deep stats"
                      @click.stop="selectReplay(scoreReplay(score), score)"
                    >
                      >
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </div>
          <ReplayHistory v-if="localDashboard" :classic="!deepScores.length" :timing="cardTiming" :revision="replayRevision" @select="selectReplay" />
          <LocalReplayAnalysis />
        </div>

        <div class="silky-in rounded-2xl border border-white/10 bg-zinc-950/80 p-3 backdrop-blur" style="--i: 5">
          <div class="flex flex-wrap items-center justify-between gap-3 text-xs text-zinc-300">
            <div class="flex flex-wrap items-center gap-3 min-w-0">
              <div class="inline-flex items-center gap-2 min-w-0">
                <span class="h-2.5 w-2.5 rounded-full shrink-0 pulse-dot" :class="statusMeta.tone === 'live' ? 'bg-emerald-400' : statusMeta.tone === 'cached' ? 'bg-sky-400' : 'bg-zinc-500'" />
                <div class="flex flex-col sm:flex-row sm:items-center sm:gap-1 min-w-0">
                  <span class="font-semibold whitespace-nowrap">{{ statusMeta.label }}</span>
                  <span class="text-[11px] text-zinc-200/80 truncate max-w-[18ch] sm:max-w-[28ch]">{{ statusMeta.detail }}</span>
                </div>
              </div>
              <button
                class="inline-flex items-center gap-2 rounded-full border border-white/15 bg-white/10 px-3 py-1 text-xs text-zinc-200 transition-all duration-300 hover:border-white/30 hover:text-white disabled:opacity-60 shrink-0 cursor-pointer"
                :disabled="pending"
                @click="() => refresh()"
                aria-label="Refresh profile"
              >
                <svg v-if="pending" class="animate-spin h-4 w-4" fill="none" viewBox="0 0 24 24"><circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4"></circle><path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8v4l3-3-3-3v4a8 8 0 00-8 8h4z"></path></svg>
                <span>{{ pending ? 'Refreshing…' : 'Refresh' }}</span>
              </button>
            </div>
            <div class="flex items-center gap-3 flex-wrap justify-end text-zinc-400 sm:text-right text-left">
              <span class="text-xs">osu!dash: {{ appVersion }}</span>
              <span v-if="isDev && !localDashboard" class="text-[11px]">Dev Mode: Cache Bypassed</span>
            </div>
          </div>
        </div>

        <Transition name="silky-fade">
          <div v-if="error" class="silky-in rounded-2xl border border-white/15 bg-zinc-900/80 px-4 py-3 text-sm text-rose-200" style="--i: 5">
            Unable to load the profile from the dashboard server.
          </div>
        </Transition>
      </div>
    </div>
  </div>

  <Transition name="silky-slide">
    <div v-if="selectedReplay" class="fixed inset-0 z-50 flex items-stretch justify-end bg-black/80 backdrop-blur-md grayscale" role="dialog" aria-modal="true" aria-label="Replay detail" @click.self="closeDetail">
      <div ref="analysisPanel" tabindex="-1" class="relative h-full w-full max-w-5xl overflow-y-auto border-l border-white/10 bg-zinc-950/95 px-6 py-8 shadow-2xl">
        <div class="mb-6 flex items-start justify-between gap-4">
          <div class="min-w-0 space-y-2 pr-12">
            <p class="break-words text-lg font-semibold text-white">{{ drawerTitle }}</p>
            <p class="break-words text-sm text-zinc-400">{{ drawerDifficulty }}</p>
            <div class="flex flex-wrap items-center gap-2">
              <span :class="rankClass(selectedScore?.rank)">{{ selectedScore?.rank || '—' }}</span>
              <span class="text-white font-semibold">{{ selectedScore?.pp != null ? `${Math.round(selectedScore.pp)} pp` : '—' }}</span>
              <div v-if="selectedScore && scoreMods(selectedScore).length" class="flex flex-wrap items-center gap-1">
                <span v-for="m in scoreMods(selectedScore)" :key="m" :class="modBadgeClass(m)">{{ m }}</span>
              </div>
            </div>
            <div class="inline-flex items-center gap-2 rounded-full border border-white/15 bg-white/10 px-3 py-1 text-xs text-white/90">
              <span>⚡ {{ drawerUr ?? '—' }} UR</span>
              <span v-if="drawerUr != null" class="text-zinc-300">· Estimated</span>
            </div>
          </div>
          <button
            class="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-full border border-white/20 bg-white/10 text-white transition hover:border-white/40"
            @click="closeDetail"
            aria-label="Close detail"
          >
            ✕
          </button>
        </div>

        <LocalReplayAnalysis :replay-digest="selectedReplay" drawer @loaded="showDrawerReport" />
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.silky-slide-enter-active,
.silky-slide-leave-active {
  transition: transform 0.35s ease, opacity 0.35s ease;
}

.silky-slide-enter-from,
.silky-slide-leave-to {
  transform: translateX(20px);
  opacity: 0;
}

.pulse-dot {
  position: relative;
}

.pulse-dot::after {
  content: '';
  position: absolute;
  inset: -2px;
  border-radius: 9999px;
  border: 1px solid currentColor;
  opacity: 0.5;
  animation: pulse-ring 2.4s ease-out infinite;
}

@keyframes pulse-ring {
  0% { transform: scale(1); opacity: 0.5; }
  35% { transform: scale(1.8); opacity: 0.15; }
  100% { transform: scale(2.6); opacity: 0; }
}
</style>
