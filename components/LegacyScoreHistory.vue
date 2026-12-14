<script setup lang="ts">
import { ref, shallowRef } from 'vue'
import { formatPlayedAt, showNumber } from '../utils/replay-display'

type LegacyScore = {
  title?: string
  difficulty?: string
  rank?: string
  pp?: number
  accuracy?: number
  score?: number
  created_at?: string
  beatmap?: { title?: string; version?: string }
  beatmapset?: { title?: string }
}
const limit = 20
const offset = ref(0)
const loading = ref(false)
const failed = ref(false)
const items = shallowRef<LegacyScore[] | null>(null)

async function load(pageOffset = 0) {
  if (loading.value) return
  loading.value = true
  failed.value = false
  try {
    const page = await $fetch<{ items: LegacyScore[] }>('/api/score-history', { query: { limit, offset: pageOffset } })
    if (!Array.isArray(page.items)) throw new Error('Invalid imported history response')
    items.value = page.items
    offset.value = pageOffset
  } catch {
    failed.value = true
  } finally {
    loading.value = false
  }
}

function opened(event: Event) {
  if ((event.currentTarget as HTMLDetailsElement).open && items.value === null) void load()
}
</script>

<template>
  <details class="silky-card rounded-3xl border border-white/10 bg-white/5 p-5 sm:p-7" @toggle="opened">
    <summary class="cursor-pointer text-lg font-semibold">Imported legacy scores</summary>
    <p class="mt-2 text-sm text-zinc-400">Score snapshots imported from the older dashboard. Replay analysis is unavailable for these snapshots.</p>
    <p v-if="loading" class="mt-2 text-sm text-zinc-400" role="status">Loading imported scores…</p>
    <div v-if="failed" class="mt-2 flex gap-2 text-sm text-rose-200">
      <p role="alert">Unable to load imported scores.</p>
      <button class="underline underline-offset-2" type="button" @click="load(offset)">Retry</button>
    </div>
    <p v-if="items?.length === 0" class="mt-2 text-sm text-zinc-400">{{ offset === 0 ? 'No legacy scores have been imported.' : 'No more imported scores.' }}</p>
    <ul v-if="items?.length" class="mt-3 space-y-2">
      <li v-for="(item, index) in items" :key="index" class="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-white/10 px-3 py-2 text-sm text-zinc-300">
        <div>
          <p class="font-semibold text-white">{{ item.beatmapset?.title || item.beatmap?.title || item.title || 'Unknown beatmap' }}</p>
          <p class="text-xs text-zinc-400">{{ [item.beatmap?.version || item.difficulty, formatPlayedAt(item.created_at)].filter(Boolean).join(' · ') }}</p>
        </div>
        <div class="flex flex-wrap gap-2 text-xs">
          <span>{{ item.rank || '—' }}</span><span>{{ showNumber(item.accuracy, 2) }}%</span><span>{{ showNumber(item.pp) }} PP</span>
        </div>
      </li>
    </ul>
    <nav v-if="offset > 0 || items?.length === limit" class="mt-4 flex items-center justify-between gap-3 text-sm text-zinc-300" aria-label="Legacy score pages">
      <button type="button" class="rounded-lg border border-white/15 px-3 py-1.5 hover:bg-white/10 disabled:opacity-50" :disabled="loading || offset === 0" @click="load(offset - limit)">Previous</button>
      <span>Page {{ Math.floor(offset / limit) + 1 }}</span>
      <button type="button" class="rounded-lg border border-white/15 px-3 py-1.5 hover:bg-white/10 disabled:opacity-50" :disabled="loading || items?.length !== limit" @click="load(offset + limit)">Next</button>
    </nav>
  </details>
</template>
