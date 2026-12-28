# Working on Toolshed

## Builds cost more than anything else here

A cold build takes 20 to 30 CPU minutes. After it, a dev rebuild takes a few seconds, and all tests run in about 2 seconds.

- In a new worktree, run `scripts/warm-worktree.sh` first. It copies the build folder of the main checkout in about 2 seconds.
- Never point two worktrees at one `CARGO_TARGET_DIR` or `build-dir`. Cargo then runs the program of one worktree in the other.
- Check with `cargo test` alone. It builds what `cargo build` does, while `cargo check` and `cargo clippy` go through every dependency again in a new checkout. Run clippy once, at the end.
- Build with `--release` only to deploy or to measure speed. Settle changes to `Cargo.toml` profiles first, since each one rebuilds everything.
- Add all dependencies in one go, and build once before starting other worktrees.

## Several agents at once

- One worktree for each agent. In a shared checkout, everyone waits for whoever has a half-finished edit.
- Land changes to shared types first, such as `Shape`, `Kind` or `BatchSpec`, then start the agents.
- When a build fails in a file someone else is editing, do other work. Don't rebuild in a loop.
- Split the cores: with N agents, use `cargo test -j $((16 / N))`.

## Commands that can hang or repeat

- Give scripted commands `</dev/null` and `timeout`. A command that waits for input has cost 5 minutes before.
- Check screens in one run of the app that visits many pages, not one start per page.
- Use short clips and small images, unless size is what you test.
