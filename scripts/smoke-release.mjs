import { strict as assert } from 'node:assert'
import { spawn } from 'node:child_process'
import { copyFile, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { once } from 'node:events'
import { setTimeout as delay } from 'node:timers/promises'

const executable = process.platform === 'win32' ? 'osudash.exe' : 'osudash'
const binary = resolve(process.argv[2] ?? join('rust', 'target', 'release', executable))
const working = await mkdtemp(join(tmpdir(), 'osudash-release-'))
const map = '0123456789abcdef0123456789abcdef'
const frames = Buffer.from([
  93, 0, 0, 128, 0, 255, 255, 255, 255, 255, 255, 255, 255, 0, 24, 31, 31, 4, 88, 49, 119,
  129, 183, 159, 111, 12, 21, 127, 238, 26, 248, 218, 29, 93, 70, 102, 56, 64, 142, 44, 110,
  122, 178, 225, 153, 37, 205, 17, 188, 145, 52, 109, 78, 253, 247, 145, 178, 0
])
let child
let exited

function scoreExport(score, order) {
  const version = Buffer.alloc(4)
  version.writeInt32LE(20201226)
  const header = Buffer.alloc(24)
  header.writeUInt16LE(1)
  header.writeUInt32LE(score, 12)
  header.writeUInt16LE(1, 16)
  header.writeUInt8(1, 18)
  const timing = Buffer.alloc(12)
  timing.writeBigInt64LE(621355968000000000n + 10_000_000n * BigInt(order))
  timing.writeInt32LE(frames.length, 8)
  const identity = Buffer.alloc(8)
  identity.writeBigInt64LE(BigInt(order))
  return Buffer.concat([
    Buffer.from([0]), version,
    ...[map, 'Synthetic player', `${order}`].map(text => Buffer.concat([Buffer.from([11, text.length]), Buffer.from(text)])),
    header, timing, frames, identity
  ])
}

try {
  const exports = join(working, 'exports')
  const localBinary = join(working, executable)
  await mkdir(exports)
  await copyFile(binary, localBinary)
  await Promise.all([
    writeFile(join(exports, 'attempt-one.osr'), scoreExport(300, 1)),
    writeFile(join(exports, 'attempt-two.osr'), scoreExport(310, 2))
  ])

  const env = Object.fromEntries(Object.entries(process.env)
    .filter(([name]) => !/^(?:OSUDASH_|NUXT_|OSU_REPLAY_PATH$)/.test(name)))
  child = spawn(localBinary, ['serve', '--bind', '127.0.0.1:0', '--db', join(working, 'replays.sqlite'), '--exports', exports, '--no-lazer-files'], {
    cwd: working,
    env: { ...env, RUST_LOG: 'info', NO_COLOR: '1' },
    stdio: ['ignore', 'pipe', 'pipe']
  })
  exited = once(child, 'close')
  let logs = ''
  for (const stream of [child.stdout, child.stderr]) stream.on('data', chunk => { logs += chunk })

  let address
  for (let attempt = 0; attempt < 150 && child.exitCode == null; attempt++) {
    address = logs.match(/127\.0\.0\.1:(\d+)/)?.[0]
    if (address) break
    await delay(50)
  }
  assert.ok(address, `Embedded server did not start:\n${logs}`)
  const get = path => fetch(`http://${address}${path}`, { signal: AbortSignal.timeout(5_000) })

  const health = await get('/api/health')
  assert.equal(health.status, 200)
  assert.equal(await health.text(), 'ok')
  const document = await get('/')
  assert.equal(document.status, 200)
  const html = await document.text()
  assert.match(html, /<title>osu!dash<\/title>/)
  const entry = html.match(/(?:src|href)="(\/_nuxt\/[^" ]+\.js)"/)
  assert.ok(entry, 'The embedded index loads a JavaScript bundle')
  const asset = await get(entry[1])
  assert.equal(asset.status, 200)
  assert.match(asset.headers.get('content-type'), /javascript/)
  assert.ok((await asset.arrayBuffer()).byteLength > 0)
  const fontLicense = await get('/licenses/Inter-OFL.txt')
  assert.equal(fontLicense.status, 200)
  assert.match(await fontLicense.text(), /SIL OPEN FONT LICENSE/)

  const profile = await get('/api/user')
  assert.equal(profile.status, 200)
  assert.equal((await profile.json()).user, null, 'Profile is unavailable without an imported cache or opt-in sync')
  for (const path of ['/api/replay-analysis', '/api/avatar', '/api/osu-token', '/api/deep-wipe', '/sw.js']) {
    assert.equal((await get(path)).status, 404, path)
  }

  let page
  for (let attempt = 0; attempt < 120; attempt++) {
    const response = await get(`/api/replays?limit=20&beatmap_md5=${map}`)
    if (response.ok) page = await response.json()
    if (page?.items?.length === 2) break
    await delay(100)
  }
  assert.equal(page?.items?.length, 2, 'Distinct same-difficulty attempts are indexed')
  const [last, first] = page.items
  assert.notEqual(last.replay_digest, first.replay_digest)
  assert.equal(last.metadata.Score, 310)
  assert.equal(first.has_replay_file, true)
  const reportResponse = await get(`/api/replays/${first.replay_digest}/analysis`)
  assert.equal(reportResponse.status, 200)
  const report = await reportResponse.json()
  assert.equal(report.metadata.Player, 'Synthetic player')
  assert.equal(report.recorded_accuracy_pct, 100)
  assert.equal(report.inputs.frame_count, 3)
  assert.equal(report.frames, undefined)

  const progress = await get('/api/replays/progress?limit=100')
  assert.equal(progress.status, 200)
  const summary = await progress.json()
  const dateRange = await get('/api/replays/progress?from=1970-01-01T00%3A00%3A02Z&until=1970-01-02T00%3A00%3A00Z')
  assert.equal(dateRange.status, 200)
  assert.equal((await dateRange.json()).sample_size, 1, 'Progress filters use inclusive from and exclusive until')
  const revision = await get('/api/replays/events')
  assert.equal(revision.status, 200)
  assert.match(revision.headers.get('content-type'), /text\/event-stream/)
  const events = revision.body.getReader()
  const decoder = new TextDecoder()
  let firstEvent = ''
  while (!firstEvent.includes('\n\n')) {
    const chunk = await events.read()
    if (chunk.done) break
    firstEvent += decoder.decode(chunk.value, { stream: true })
  }
  await events.cancel()
  assert.match(firstEvent, /event: revision/)
  assert.match(firstEvent, /data:.*"replays_revision"/)
  assert.equal(summary.sample_size, 2)
  assert.equal(summary.comparisons[0]?.score_delta, 10)
  assert.equal(summary.sessions[0]?.attempts, 2)
  console.log('Embedded dashboard, offline profile, replay history, analysis, and progression passed.')
} finally {
  if (child && child.exitCode == null && child.signalCode == null) child.kill()
  if (exited) await exited
  await rm(working, { recursive: true, force: true, maxRetries: 3 })
}
