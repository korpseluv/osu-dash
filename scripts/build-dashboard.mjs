import { spawnSync } from 'node:child_process'
import { copyFile, mkdir } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'

const nuxt = fileURLToPath(new URL('../node_modules/nuxt/bin/nuxt.mjs', import.meta.url))
const result = spawnSync(process.execPath, [nuxt, 'generate', ...process.argv.slice(2)], {
  env: { ...process.env, OSUDASH_STATIC_FRONTEND: '1' },
  stdio: 'inherit'
})
if (result.error) throw result.error
process.exitCode = result.status ?? 1
if (process.exitCode === 0) {
  const licenses = new URL('../.output/public/licenses/', import.meta.url)
  await mkdir(licenses, { recursive: true })
  await copyFile(new URL('../node_modules/@fontsource-variable/inter/LICENSE', import.meta.url), new URL('Inter-OFL.txt', licenses))
}
