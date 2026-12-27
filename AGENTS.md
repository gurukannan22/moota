# Working on Moota

Read `docs/ARCHITECTURE.md` before changing code. It holds the module map, the contract between
the screens and the engine, and the order of work.

## Rules that protect people's files

- Never delete or overwrite anything on the phone. Restore only adds.
- Never overwrite the last good copy on the computer. Move it to `Older versions` first.
- Never report success for something that was not copied and checked. Name it instead.
- A listing, query or transfer that ends early is an error, not a shorter result.
- Never log or report file names, messages, contacts or keys outside the backup folder.

## Code standards

- `crates/engine` holds all phone, file and format work. It knows nothing about Tauri.
- `app/src-tauri` holds thin commands: check input, call the engine, turn errors into plain words.
- `app/src` holds screens. Components get data through props; only `app/src/api.ts` calls Tauri.
- No `unwrap` or `expect` outside tests unless the line says why it cannot fail. No `any` in TypeScript.
- Add a dependency only when the plan names it or it replaces a lot of code. Prefer MIT or Apache-2.0.
  No GPL code, and nothing copied from mitunmanav/phone-backup or wa-crypt-tools.
- Comments say why, not what.

## Tests

- Every feature lands with tests for success, a refusal by the phone, and an interruption.
- Never weaken, skip or delete a test to make it pass.
- All of these must pass: `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --check`, and in `app/`: `npm run build`, `npm test`, `npm run lint`.

## Words on screen

Short, calm and specific: say what happened, then what to do. Say "Copying songs", not "Transfer in
progress". No jargon such as adb, SHA-256 or sync. Buttons start with a verb.
