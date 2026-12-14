import { execSync } from 'node:child_process'
import tsconfigPaths from 'vite-tsconfig-paths'
import { fileURLToPath } from 'node:url'

function resolveGitHash() {
  const envHash = process.env.GIT_SHA || process.env.VERCEL_GIT_COMMIT_SHA || process.env.COMMIT_SHA || process.env.SOURCE_VERSION
  if (envHash) return String(envHash).slice(0, 7)
  try {
    return execSync('git rev-parse --short HEAD', { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim()
  } catch {
    return 'unknown'
  }
}

const appGitHash = resolveGitHash()
const localDashboard = process.env.OSUDASH_STATIC_FRONTEND === '1'

// https://nuxt.com/docs/api/configuration/nuxt-config
export default defineNuxtConfig({
  compatibilityDate: '2025-07-15',
  ssr: !localDashboard,
  // Generate only browser assets. The Rust executable owns the API.
  serverDir: localDashboard ? '.nuxt/no-server' : 'server',
  // Disable Nuxt devtools to cut down on file watchers and avoid EMFILE on macOS defaults.
  devtools: { enabled: false },
  css: ['@fontsource-variable/inter', '~/assets/css/main.css'],
  modules: localDashboard ? [] : ['@vite-pwa/nuxt'],
  devServer: {
    host: '0.0.0.0',
    port: 3000
  },
  postcss: {
    plugins: {
      '@tailwindcss/postcss': {},
      autoprefixer: {}
    }
  },
  runtimeConfig: {
    ...(!localDashboard && {
      osuClientId: process.env.NUXT_OSU_CLIENT_ID,
      osuClientSecret: process.env.NUXT_OSU_CLIENT_SECRET,
      osuTargetUser: process.env.NUXT_OSU_TARGET_USER,
      osuReplayPath: process.env.OSU_REPLAY_PATH || process.env.NUXT_OSU_REPLAY_PATH
    }),
    public: {
      ...(!localDashboard && {
        osuApiBase: process.env.NUXT_PUBLIC_OSU_API_BASE || 'https://osu.ppy.sh/api/v2',
        osuTargetUser: process.env.NUXT_PUBLIC_OSU_TARGET_USER
      }),
      localDashboard,
      gitHash: appGitHash
    }
  },
  app: {
    head: {
      title: 'osu!dash',
      meta: [
        { name: 'description', content: 'A local dashboard for osu! replay analysis and score history.' },
        { name: 'theme-color', content: '#000000' },
        { name: 'viewport', content: 'width=device-width, initial-scale=1' }
      ],
      link: [
        { rel: 'icon', type: 'image/x-icon', href: '/favicon.ico' },
        { rel: 'apple-touch-icon', href: '/favicon.ico' }
      ]
    }
  },
  pwa: {
    registerType: 'autoUpdate',
    manifest: {
      name: 'osu!dash',
      short_name: 'osu!dash',
      start_url: '/',
      display: 'standalone',
      background_color: '#000000',
      theme_color: '#000000',
      icons: [
        { src: '/icon.png', sizes: '192x192', type: 'image/png', purpose: 'any maskable' },
        { src: '/icon.png', sizes: '512x512', type: 'image/png', purpose: 'any maskable' }
      ]
    },
    workbox: {
      navigateFallback: '/',
      globPatterns: ['**/*.{js,css,html,ico,png,svg,webp,woff2}']
    }
  },
  vite: {
    plugins: [tsconfigPaths()],
    server: {
      // allow hosts for previewing the dev server through a tunnel
      // Can be set via env: `NUXT_ALLOWED_HOSTS` or `VITE_ALLOWED_HOSTS` (comma-separated).
      allowedHosts: (process.env.NUXT_ALLOWED_HOSTS || process.env.VITE_ALLOWED_HOSTS || 'osu.korpseluv.com')
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean)
    },
    resolve: {
      alias: {
        '~': fileURLToPath(new URL('.', import.meta.url)),
        '@': fileURLToPath(new URL('.', import.meta.url))
      }
    }
  },
  nitro: {
    externals: {
      // Keep native / heavy deps out of Nitro bundle
      external: ['chokidar', 'rosu-pp-js', 'osu-parsers']
    }
  }
})
