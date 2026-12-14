<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import HitErrorBar from './HitErrorBar.vue'
import { formatPlayedAt, replayDigest, type ReplayCardTiming } from '../utils/replay-display'

const props = defineProps<{ revision?: number; classic?: boolean; timing?: ReadonlyMap<string, ReplayCardTiming> }>()
const emit = defineEmits<{ select: [digest: string]; filter: [checksum: string | null] }>()
const limit = 20
const offset = ref(0)
const checksum = ref<string | null>(null)
const loading = ref(false)
let reloadQueued = false
const failed = ref(false)
const items = ref<ReplayItem[]>([])

type ReplayItem = {
  replay_digest: string
  has_replay_file: boolean
  has_saved_metrics?: boolean
  played_at: string
  beatmap_md5: string
  metadata: {
    Name: string
    Player: string
    Score: number
    MaxCombo: number
    ScoreInfo?: {
      rank?: string
      mods?: { acronym: string }[]
      beatmap?: { version?: string; title?: string }
      beatmapset?: { title?: string }
    }
  }
}

const heading = computed(() => checksum.value ? 'Attempts on this difficulty' : props.classic ? 'Replays with analysis' : 'Local replay history')
const analyzedCount = computed(() => items.value.filter(item => item.has_saved_metrics).length)

async function load(pageOffset = 0, filter = checksum.value) {
  if (loading.value) return
  loading.value = true
  failed.value = false
  try {
    const page = await $fetch<{ items: ReplayItem[] }>('/api/replays', {
      query: { limit, offset: pageOffset, ...(filter && { beatmap_md5: filter }) }
    })
    if (!Array.isArray(page.items)) throw new Error('Invalid replay history response')
    items.value = page.items
    if (checksum.value !== filter) emit('filter', filter)
    checksum.value = filter
    offset.value = pageOffset
  } catch {
    failed.value = true
  } finally {
    loading.value = false
    if (reloadQueued) {
      reloadQueued = false
      void load(offset.value)
    }
  }
}

onMounted(() => load())
watch(() => props.revision, () => {
  if (loading.value) reloadQueued = true
  else void load(offset.value)
})

function replayTitle(item: ReplayItem) {
  const score = item.metadata.ScoreInfo
  return score?.beatmapset?.title || score?.beatmap?.title || item.metadata.Name || item.beatmap_md5
}

function replayDetail(item: ReplayItem) {
  const score = item.metadata.ScoreInfo
  return [score?.beatmap?.version, item.metadata.Player, formatPlayedAt(item.played_at)].filter(Boolean).join(' · ')
}

function open(item: ReplayItem) {
  const digest = replayDigest(item.replay_digest)
  if (digest) emit('select', digest)
}
</script>

<template>
  <section class="silky-card rounded-3xl border border-white/10 bg-white/5" :class="classic ? 'p-7 backdrop-blur-xl' : 'p-5 sm:p-7'" aria-label="Local replay history">
    <div :class="classic ? 'flex flex-wrap items-center justify-between gap-4' : 'flex flex-wrap items-start justify-between gap-3'">
      <div :class="classic ? 'space-y-2' : undefined">
        <p v-if="classic" class="text-xs uppercase tracking-[0.24em] text-zinc-500">Deep Stats</p>
        <h2 class="text-lg font-semibold tracking-tight text-white">{{ heading }}</h2>
        <p v-if="checksum" class="mt-1 break-all font-mono text-xs text-zinc-400">{{ checksum }}</p>
      </div>
      <p v-if="classic" class="text-xs text-zinc-400">{{ analyzedCount }} analyzed {{ analyzedCount === 1 ? 'play' : 'plays' }} on this page</p>
      <div v-else class="flex flex-wrap gap-2">
        <button v-if="checksum" type="button" class="rounded-xl border border-white/15 px-3 py-2 text-sm hover:bg-white/10 disabled:opacity-50" :disabled="loading" @click="load(0, null)">All attempts</button>
        <button type="button" class="rounded-xl border border-white/15 px-3 py-2 text-sm hover:bg-white/10 disabled:opacity-50" :disabled="loading" @click="load()">{{ loading ? 'Loading…' : 'Refresh replays' }}</button>
      </div>
    </div>
    <p v-if="failed" role="alert" class="mt-4 text-sm text-rose-200">Unable to load replay history.</p>
    <p v-if="!items.length && !loading && !failed" class="mt-4 text-sm text-zinc-400">
      {{ offset > 0 ? 'No more attempts on this page.' : 'No replays have been indexed. Export an .osr replay from osu!lazer or configure your stable replay directory.' }}
    </p>
    <ul v-if="classic && items.length" class="mt-6 space-y-2" :aria-busy="loading">
      <li v-for="item in items" :key="item.replay_digest" class="group relative overflow-hidden rounded-2xl border border-white/10 bg-zinc-900/40 p-4 backdrop-blur transition-all duration-500 ease-out hover:-translate-y-px hover:border-white/30">
        <div class="absolute inset-0 bg-linear-to-r from-black/90 via-black/60 to-transparent" />
        <div class="relative z-10 flex items-center justify-between gap-4">
          <div class="min-w-0 flex-1 space-y-1">
            <p class="truncate text-sm font-semibold text-white" :title="replayTitle(item)">{{ replayTitle(item) }}</p>
            <p v-if="item.metadata.ScoreInfo?.beatmap?.version" class="truncate text-xs text-zinc-400">{{ item.metadata.ScoreInfo.beatmap.version }}</p>
            <p class="text-[11px] text-zinc-500">{{ formatPlayedAt(item.played_at) }}</p>
            <div v-if="timing?.get(item.replay_digest)?.errors.length" class="mt-2" title="Estimated from replay inputs">
              <HitErrorBar :hit-errors="timing.get(item.replay_digest)?.errors" />
            </div>
          </div>
          <div class="flex items-center gap-4">
            <div class="flex flex-col items-end gap-2 text-sm">
              <span v-if="item.metadata.ScoreInfo?.rank" class="inline-flex items-center justify-center rounded-full bg-zinc-200 px-3 py-1 text-xs font-semibold text-black">{{ item.metadata.ScoreInfo.rank }}</span>
              <span class="text-white font-semibold">{{ item.metadata.Score.toLocaleString() }}</span>
              <div v-if="item.metadata.ScoreInfo?.mods?.length" class="flex flex-wrap justify-end gap-1">
                <span v-for="mod in item.metadata.ScoreInfo.mods" :key="mod.acronym" class="inline-flex items-center rounded-full border border-white/15 bg-white/5 px-2 py-0.5 text-[10px] font-semibold text-white/80">{{ mod.acronym }}</span>
              </div>
              <span v-if="timing?.get(item.replay_digest)?.estimatedUr != null" class="rounded-full border border-white/20 bg-white/10 px-2 py-0.5 text-[11px] text-white/90" title="Estimated unstable rate">⚡ {{ timing.get(item.replay_digest)?.estimatedUr?.toFixed(1) }} UR</span>
            </div>
            <button v-if="item.has_replay_file && replayDigest(item.replay_digest)" type="button" class="p-2 text-zinc-500 transition-colors group-hover:text-white" :aria-label="`Analyze replay: ${replayTitle(item)}`" @click="open(item)">&gt;</button>
            <span v-else class="max-w-20 text-right text-xs text-zinc-400">Replay file unavailable</span>
          </div>
        </div>
      </li>
    </ul>
    <ul v-else-if="items.length" class="mt-4 divide-y divide-white/8 overflow-hidden rounded-xl border border-white/10" :aria-busy="loading">
      <li v-for="item in items" :key="item.replay_digest" class="grid min-w-0 items-center gap-x-4 gap-y-2 bg-zinc-900/50 px-3 py-3 odd:bg-zinc-900/25 sm:grid-cols-[minmax(0,1.3fr)_auto] sm:px-4">
        <div class="min-w-0">
          <p class="break-words text-sm font-semibold leading-snug text-white sm:truncate" :title="replayTitle(item)">{{ replayTitle(item) }}</p>
          <p class="mt-1 text-xs text-zinc-400">{{ replayDetail(item) }}</p>
        </div>
        <div class="flex flex-wrap items-center gap-2 text-xs tabular-nums text-zinc-300 sm:justify-end">
            <span v-if="item.metadata.ScoreInfo?.rank" class="rounded-full bg-white/10 px-2 py-1">{{ item.metadata.ScoreInfo.rank }}</span>
            <span v-for="mod in item.metadata.ScoreInfo?.mods" :key="mod.acronym" class="rounded-full border border-white/15 px-2 py-1">{{ mod.acronym }}</span>
          <span>{{ item.metadata.Score.toLocaleString() }} score · {{ item.metadata.MaxCombo.toLocaleString() }}×</span>
        </div>
        <div class="col-span-full flex flex-wrap items-center gap-3 text-xs">
          <button v-if="item.has_replay_file && replayDigest(item.replay_digest)" type="button" class="min-h-8 rounded-md border border-white/15 px-2.5 hover:bg-white/10 focus-visible:outline-2 focus-visible:outline-cyan-200" @click="open(item)">Analyze replay</button>
          <span v-else class="text-zinc-400">Replay file unavailable</span>
          <button v-if="!checksum && /^[a-f0-9]{32}$/.test(item.beatmap_md5)" type="button" class="text-zinc-400 underline underline-offset-2 hover:text-white disabled:opacity-50" :disabled="loading" @click="load(0, item.beatmap_md5)">Show attempts on this difficulty</button>
        </div>
      </li>
    </ul>
    <nav v-if="offset > 0 || items.length === limit" class="mt-4 flex items-center justify-between gap-3 text-sm text-zinc-300" aria-label="Replay history pages">
      <button type="button" class="rounded-lg border border-white/15 px-3 py-1.5 hover:bg-white/10 disabled:opacity-50" :disabled="loading || offset === 0" @click="load(offset - limit)">Previous</button>
      <span>Page {{ Math.floor(offset / limit) + 1 }}</span>
      <button type="button" class="rounded-lg border border-white/15 px-3 py-1.5 hover:bg-white/10 disabled:opacity-50" :disabled="loading || items.length < limit" @click="load(offset + limit)">Next</button>
    </nav>
  </section>
</template>
