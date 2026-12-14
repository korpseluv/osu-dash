# osu!dash

osu!dash is a local replay dashboard. Its Rust executable watches replay exports, indexes distinct attempts in SQLite, and serves the embedded Nuxt dashboard on loopback. Node.js is used to build the browser assets. A packaged dashboard runs with the executable and a browser.

## Run the dashboard

Extract the archive for your platform. Run the following in a terminal in the extracted directory, then open [the local dashboard](http://127.0.0.1:3000/).

```sh
./osudash
```

On Windows use `./osudash.exe` in PowerShell. Use `osudash serve --bind 127.0.0.1:3010` if port 3000 is already occupied or a previous dashboard install controls that browser address. Use the port printed by the executable. Stop the server with Ctrl+C.

In osu!lazer, right-click a score and select **Export**. The app scans and watches the conventional `osu/exports` directory if it exists. You can point at your actual location and optionally include osu!stable replays.

```sh
./osudash serve --exports /path/to/exports --stable-replays /path/to/osu/Data/r
```

Replay files stay in place. History keeps multiple attempts on the same difficulty, and identifies exports with verified score identities or replay digests. Source files are required for new analyses. Moving or removing a source can leave its metadata searchable and its replay analysis unavailable.

| Platform | Default export directory | Default database |
| --- | --- | --- |
| macOS | `~/Library/Application Support/osu/exports` | `~/Library/Application Support/osu-dash/replays.sqlite` |
| Windows | `%APPDATA%/osu/exports` | `%APPDATA%/osu-dash/replays.sqlite` |
| Linux | `${XDG_DATA_HOME:-~/.local/share}/osu/exports` | `${XDG_CONFIG_HOME:-~/.config}/osu-dash/replays.sqlite` |

Use `--db` or `OSUDASH_DB` to choose another database. To index once without launching the dashboard, use `osudash import --once --exports /path/to/exports`. To migrate snapshots from the older Nuxt dashboard, add `--legacy-scores /path/to/score-history.json` to `osudash import --once` or `osudash serve`. The **History** tab shows imported legacy snapshots in their own section. Historical deep stats are discarded during migration.

## Replay analysis

Use **History** or **Deep Stats** to find an attempt. **Analyze replay** opens the original detail drawer. Choose **Score**, **Timing**, **Stamina**, **Choke Point**, **Aim & Input**, **Judgements**, or **Performance** to view the corresponding analysis. Use **Zoom in Timing** to inspect a choke region at its map time, and **Inspect breaks in Judgements** to view the reconstructed combo breaks. **Stamina** compares recorded tap spacing with the map’s spacing and shows estimated timing across early, middle, and late sections. Open a stream to view its recorded press counts, alternation, and timing estimates. Exact beatmaps enable modelled timing, aim, stream cadence, choke region and PP analysis where the replay and its mods are supported. To supply an exact `.osu` file or search a beatmap directory, add one of these flags when starting the dashboard.

```sh
./osudash serve --beatmap /path/to/exact-difficulty.osu --exports /path/to/exports
./osudash serve --lazer-files /path/to/osu/files --exports /path/to/exports
./osudash serve --songs /path/to/osu/Songs --stable-replays /path/to/osu/Data/r
```

The file must match the replay's beatmap checksum. Beatmap sources are read-only. The executable can discover the standard lazer `files` directory. Add `--no-lazer-files` to turn off that lookup. The **Deep Stats** view distinguishes recorded score and input data from reconstructed timing and calculated PP. Timing offsets use playback time. Chart positions and raw tap intervals use map time. There is partial circle reconstruction for supported plays. Stacking, slider-body, spinner, mod and scoring coverage vary, so the model and its limitations are included with the report. An estimated unmatched target can reflect reconstruction limits. Choke regions compare replay windows against whole-play performance and windows with similar map geometry. History groups comparable attempts only when player, ruleset, client, map checksum, and recorded mod configuration agree. Daily, weekly and monthly trends, session means, and recurring estimated choke regions show how many attempts have measurements. Opening an indexed analysis saves compatible summaries for comparisons. You can also analyze up to five recent replays at a time from History.

Generate or open a standalone report locally. Add `--frames` to include raw cursor and action history in the file, then choose **Open replay report** in **Deep Stats**. The Rust HTTP analysis route returns reduced reports for indexed replays.

```sh
./osudash analyze /path/to/replay.osr --beatmap /path/to/exact.osu --frames > replay.json
./osudash serve --replay-report /path/to/replay.json
```

### Optional background analysis and launch at login

Start the server with `--analyze-after-exit` to analyze pending indexed replays after osu! closes. An optional `--osu-process NAME` adds a process name to detect. The server checks its SQLite index at startup and after imports, and processes pending attempts in pages of up to 64. **History** shows the current page and process status. Indexed attempts and saved measurements persist across restarts. On-demand analysis remains available while osu! is open, including retrying previously unavailable attempts.

Use these commands to opt into starting the embedded dashboard at your next login, inspect your registration, or remove it.

```sh
./osudash startup install
./osudash startup status
./osudash startup remove
```

Registration is per account. The application starts with its default options and your login environment, which can differ from your terminal environment. Move the executable to its permanent location before installing. After moving it, remove and reinstall the registration. Removing the registration leaves a currently running dashboard active until you close it.

## Optional osu! profile synchronization

The default is offline. To use the osu! profile API, provide your own osu! OAuth client credentials and target user in the environment where you run the binary. Choose **Refresh** in the dashboard to request a profile update when enabled. When a matching cache is available, the dashboard can show previously fetched score and profile data. Official PP is shown separately from local PP estimates.

```sh
export OSUDASH_OSU_SYNC=1
export OSUDASH_OSU_CLIENT_ID='your-client-id'
export OSUDASH_OSU_CLIENT_SECRET='your-client-secret'
export OSUDASH_OSU_TARGET_USER='your-username-or-id'
./osudash
```

For cache-only use, leave `OSUDASH_OSU_SYNC` unset and supply the same target user. On Windows set the same environment variables with PowerShell's `$env:NAME = 'value'` syntax. Replay analysis uses local files and does not upload replay data.

## Build and verify

Install a current stable Rust toolchain and Node.js 24. From the repository root, build the static dashboard and embed it in the executable.

```sh
npm ci
npm run typecheck
npm run generate
OSUDASH_EMBED_FRONTEND=1 cargo build --manifest-path rust/Cargo.toml --locked --release
node scripts/smoke-release.mjs
```

In PowerShell, run `$env:OSUDASH_EMBED_FRONTEND = '1'` before `cargo build`. The executable is `rust/target/release/osudash` or `rust/target/release/osudash.exe`. The smoke script launches a copied binary from an empty temporary directory and tests the embedded UI assets, offline profile, replay ingestion, and history, detail, and progress endpoints with synthetic attempts.

Run `cargo test --manifest-path rust/Cargo.toml --locked` for Rust tests. GitHub Actions builds and smoke-tests archives on Linux x86_64, Windows x86_64, macOS Apple Silicon, and macOS Intel. The package job uploads workflow artifacts. The embedded Inter font is distributed under the SIL Open Font License, included as `Inter-OFL.txt` and served at `/licenses/Inter-OFL.txt`.

## Older implementations

The previous Nitro app remains available in the checkout. For Nitro, `npm run build`, `npm run dev`, and PM2 scripts use the existing server configuration. Configure `.env` for Nitro using `.env.example`. For the legacy Python replay pipeline, run `npm run setup:venv` explicitly before enabling `NUXT_ENABLE_REPLAY_WATCHER`.
