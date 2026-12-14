# Contributing to osu!dash

Thanks for helping improve osu!dash.

This project is intentionally **local-first** and **privacy-conscious**.

## Ground rules

- Do not propose features that require collecting, uploading, or sharing user replay files by default.
- Do not add telemetry/analytics without an explicit opt-in.
- Keep secrets out of code and screenshots (client id/secret, tokens, local paths).

## Development setup

Install the current stable Rust toolchain and Node.js 24.

```bash
npm ci
npm run generate
cargo run --manifest-path rust/Cargo.toml --locked -- serve --frontend-dir .output/public
```

Launch [the local dashboard](http://127.0.0.1:3000/) in a browser. Use `npm run generate` again after changing the Vue UI. See the [README](README.md) for embedded builds and platform packages.

## Project structure

- `rust/` serves the dashboard and implements replay indexing, analysis and the optional osu! API adapter.
- `app/`, `components/`, and `assets/` build the static Nuxt dashboard.
- `server/` contains the older Nitro routes, watcher and middleware.
- `data/` and `.data/` hold local inputs and outputs. Keep personal replays and profile caches out of Git.

## Making changes

1) Create a branch

```bash
git checkout -b feat/<short-name>
```

2) Keep PRs small and focused

- One feature/fix per PR
- Avoid drive-by formatting

3) Verify before opening a PR

```bash
npm run typecheck
cargo test --manifest-path rust/Cargo.toml --locked
```

## Commit style

Use clear, descriptive commits. Examples:

- `fix: disable deep-wipe in production`
- `feat: add request visit logger`

## Reporting security issues

If you find a security/privacy issue (token exposure, filesystem access, replay parsing risk), please open a **private** report if possible, or file a public issue with minimal detail and mark it as security-related.

## Code of conduct

Be respectful and constructive. If you’re unsure about scope/security, ask first in an issue.
