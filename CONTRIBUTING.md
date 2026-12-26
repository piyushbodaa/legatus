# Contributing

Thank you for wanting to help.

## Legatus itself (`backend/`)

It is written in Rust. [Its README](backend/README.md#source) says what is where.

```sh
cd backend
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo run -- drill
```

`drill` is the whole interface with simulated agents, so you can try a change without spending anything. `cargo run -- muster` shows which agent CLIs Legatus finds on your machine.

Before opening a pull request touching `backend/`:

- Ensure `cargo clippy --all-targets -- -D warnings` passes with zero warnings.
- Ensure `cargo test --all-targets` passes cleanly.
- If you changed the interface, look at it in a small window (80 by 24) and in a large one, and with `NO_COLOR=1`.
- Keep CLI drivers strictly compliant with each CLI's documented headless interface (no token extraction or binary patching). `tests/streams/` has a sample of what each one writes. Take out anything private before you add to it.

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
- A merge to `main` puts the site live. `firebase.json` has its headers and the `/install` address.
- Keep the words honest. Do not describe a feature as working until people can use it.

By contributing, you agree that your work is released under the [MIT license](LICENSE).
