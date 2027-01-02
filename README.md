# tx-ide-dev

The plugins for developing [tx-ide](https://github.com/tx-devs/tx-ide) itself, one directory each.
They are not part of tx-ide: each installs into `~/.config/tx-ide/plugins/<id>/`.

| Plugin | What it is |
| --- | --- |
| [`bench/`](bench) | Isolated performance, memory and storage benchmarks of tx-ide, a live health audit, and a terminal screen for both (`tx bench`, `tx bench ui`). |
| [`dev/`](dev) | Isolated tx instances to test tx and plugin changes in, with a stand-in engine that costs nothing (`tx dev`). Brings the `one-shot-developer` agent, the `tx-dev` and `tx-issues` skills, and what the `developer` and `tx-assistant` agents have to know about working on tx-ide. |
| [`record/`](record) | Isolated VHS recordings of `tx dev` instances (`tx record`): burns a color-coded right-to-left keystroke bar into MP4/GIF outputs, builds self-contained full-width HTML review reports with `0.5x`–`4x` speed controls, runs Neon native video privacy & quality checks (`tx record check`), and uploads PR GIFs to GitHub Release storage outside git history. Ships the `tx-record` skill used by `one-shot-developer`. |

## Install

Needs Rust, tmux and git, and tx-ide itself.

```sh
./install.sh            # both; or name them: ./install.sh dev
tx update               # publishes the agents and skills of `dev`
```

Each plugin is switched on and off by itself: `tx switch bench off`.

A tx-ide that still ships `dev` keeps using its own copy, and `tx plugins` shows this one as
`also installed in …`. Run `./install --upgrade` in a tx-ide checkout that no longer has
`plugins/dev`, and this one takes over.

## After a tx-ide upgrade

The plugins build against the tx-ide commit in `Cargo.lock`. When tx-ide moves on, so should they:

```sh
cargo update -p tx-core -p tx-client -p tx-tests
./install.sh
```

Commit the new `Cargo.lock`. Without this, a dev instance can say `shipped plugins are from tx …`,
or leave out a plugin whose manifest the older `tx dev` cannot read.

## Develop

```sh
cargo test --workspace                                  # needs tmux
cargo clippy --workspace --all-targets -- -D warnings
```

Run a build without installing it: `target/debug/tx-dev create try --fake-engine`,
`target/debug/tx-bench --scale small`. To try an install, make an instance and aim at it:
`TX_APPNAME=try ./install.sh`, then `TX_APPNAME=try tx update`.

To build against a tx-ide checkout of yours, name its three packages in `.cargo/config.toml`, which
git ignores. Cargo then rewrites `Cargo.lock`: leave that change out of your commits.

```toml
[patch."https://github.com/tx-devs/tx-ide"]
tx-core = { path = "../tx-ide/tx-core" }
tx-client = { path = "../tx-ide/tx-client" }
tx-tests = { path = "../tx-ide/tx-tests" }
```

`bench` came from `Sok205/tx-plugins` and `dev` from `plugins/dev` of tx-ide, both with their
history. In the old commit messages, `tx-ide#N` and `tx-plugins#N` are issues and pull requests of
those repositories.
