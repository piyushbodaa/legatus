# Contributing

Thank you for wanting to help.

## The orchestrator (`backend/`)

The orchestrator is written in Rust (`Axum`, `Tokio`, `Ratatui`, `rusqlite`).

```sh
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo run -- doctor
```

Before opening a pull request touching `backend/`:

- Ensure `cargo clippy --all-targets -- -D warnings` passes with zero warnings.
- Ensure `cargo test --all-targets` passes cleanly.
- Keep CLI drivers strictly compliant with each CLI's documented headless interface (no token extraction or binary patching).

## The website (`Legatus.piyushbodaa.com/`)

```sh
cd Legatus.piyushbodaa.com
npm install
npm run dev
```

Before you open a pull request:

- Run `npm run check` and `npm run build`. Both should finish without errors.
- Look at your change on a phone-sized screen and on a wide one.
- Turn on "reduce motion" in your system settings and look again. Scenes should change without moving.
- Keep the words honest. Do not describe a feature as working until people can use it.

By contributing, you agree that your work is released under the [MIT license](LICENSE).
