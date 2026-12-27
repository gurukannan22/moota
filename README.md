# Moota

A private desktop app that copies everything from an Android phone to a laptop over USB. This repository contains the starter Tauri shell, the release workflow and the copy engine. The app does not use the engine yet.

## Folder layout

- `Cargo.toml` — Cargo workspace root
- `crates/engine/` — copy engine: the `moota_engine` library and the `moota-cli` command
- `app/` — Tauri 2 + React + TypeScript desktop app (`src/` frontend, `src-tauri/` Rust shell)
- `.github/workflows/release.yml` — GitHub Actions build and draft release workflow

## Run locally

```sh
cd app && npm ci && npm run tauri dev
```

## Checks

Run the screen checks:

```sh
cd app && npm run lint && npm test
```

Run the Rust checks from the repository root, after `npm run build` in `app/`:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

## Make a release

1. Update the version in `app/package.json` without creating a tag:

   ```sh
   cd app && npm version <major|minor|patch|X.Y.Z> --no-git-tag-version
   ```

2. Commit the version change.
3. Create a matching tag (`vX.Y.Z`):

   ```sh
   git tag vX.Y.Z
   ```

4. Push the commit and the tag (`git push && git push origin vX.Y.Z`).
5. Wait for the `Release` workflow to finish and create a draft GitHub release.
6. Check the attached files (`.dmg`, `*-setup.exe`, and `SHA256SUMS.txt`) and press **Publish** on GitHub.

You can also run the workflow manually from GitHub Actions (`workflow_dispatch`) as a dry run to build and upload workflow artifacts without creating a release.

## Unsigned installer notes

The installers are unsigned for now (macOS uses ad-hoc signing; Windows is unsigned), so macOS and Windows will show a warning on first open.
