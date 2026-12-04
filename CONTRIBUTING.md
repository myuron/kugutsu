# Contributing

## Compiler cache (kache, optional)

The devShell contains [kache](https://github.com/kunobi-ninja/kache), a Rust compiler cache shared between checkouts. It is off by default. With it on, crates compiled once in one checkout or git worktree are restored in another, so the first build in a new worktree is much faster (about 30 s instead of 2 min on a 12-core Linux machine).

### Turning it on and off

Set `RUSTC_WRAPPER=kache` for the cargo command. `nix develop` passes your environment through:

```sh
RUSTC_WRAPPER=kache nix develop --command cargo build
```

Set it per command, or `export` it only in a terminal you use for Kugutsu. Unset it to turn kache off.

For Claude Code, you can add it to `env` in `.claude/settings.local.json` of the checkout you start the session in. It then applies to the Bash tool and the hooks. A worktree has its own `.claude/settings.local.json` (Git does not copy it), so a session started in a worktree needs it there too.

This was tried without Claude Code's Bash sandbox. With the sandbox on, `nix develop` itself fails in this repository (Nix cannot read the flake from the git checkout and cannot write `~/.cache/nix`), so kache could not be tried there. kache also writes outside the checkout (its cache in `~/.cache/kache` and its daemon's Unix socket), so it may not work inside the sandbox.

Commits from before kache was added have no kache in the devShell, and cargo fails with ``could not execute process `kache rustc -vV` (never executed)``. Build them with the wrapper turned off:

```sh
RUSTC_WRAPPER= nix develop --command cargo build
```

### What not to do

- Do not set `RUSTC_WRAPPER=kache` globally, for example from your shell's rc file. kache is only on `PATH` inside the devShell, so Rust builds elsewhere would fail.
- Do not add it to `.envrc`. The file is tracked by Git, so it would turn kache on for everyone.
- Do not run `kache init`. It writes `build.rustc-wrapper` to your global Cargo config and installs a login service, which affects every Rust project.

### Checking hits and misses

Run these inside the devShell, or with `nix develop --command` in front:

```sh
kache stats --last-build
kache explain
```

`kache stats --last-build` shows how many crates came from the cache. `kache explain` shows why crates missed.

### The daemon

The first cached compile (or `kache stats`) starts a background daemon (`kache-engine daemon run`). It keeps running until you stop it:

```sh
kache daemon stop
```

The next cached compile starts it again.

Besides keeping the cache under its size limit, the daemon changes files in the `target/` directories that builds through kache used. In kache 2.1.1 these are on by default:

| What | When | Setting (value that turns it off) |
|---|---|---|
| Remove a whole `target/` | its worktree was deleted and nothing used the `target/` for a day | `cache.auto_clean_orphaned_targets` (`false`) |
| Remove build units from a `target/` | no build used them for 30 days | `cache.auto_clean_unused_units_days` (`0`) |
| Replace files in a `target/` with copy-on-write clones of identical cache entries | the machine is idle; only on Btrfs, XFS or APFS (nothing changes on ext4) | `cache.auto_share_target_files` (`false`) |
| Copy dependency units into a new `target/` | the first build of a new checkout | `cache.seed_new_targets` (`false`) |

Running builds in other worktrees, according to kache's documentation:

- Each worktree has its own `target/` (Cargo's default). kache does not support several live builds sharing one target directory.
- The daemon skips any target profile directory whose `.cargo-lock` a running build holds. Cargo holds that lock while it builds, so a build in progress in another worktree is not touched. The cleanup takes the lock itself while it removes units.
- The documentation does not say what happens in the short gaps where cargo is running but holds no lock (before the build starts, or between profiles), or whether replacing a file with a clone is atomic. kache also offers a lock that covers the whole cargo command (`kache cargo -- build`, or its cargo shim), but `RUSTC_WRAPPER` alone does not take it.

If you want to rule these out, turn the operations above off in kache's user config (`~/.config/kache/config.toml`, which applies to every project you build with kache), then restart the daemon:

```sh
kache config set --global cache.auto_clean_orphaned_targets false
kache config set --global cache.auto_clean_unused_units_days 0
kache config set --global cache.auto_share_target_files false
kache config set --global cache.seed_new_targets false
kache daemon stop
```

Restoring compiled crates from the cache keeps working with these off, so a new worktree still builds much faster than without kache. Without `cache.seed_new_targets`, its first build may take somewhat longer (not measured). To undo, delete the lines from `~/.config/kache/config.toml`.

### Cache location and size

The cache lives in `~/.cache/kache` (under `XDG_CACHE_HOME` if set; `~/Library/Caches/kache` on macOS). Its size limit defaults to 5% of the disk (at least 5 GiB, at most 100 GiB). Change it with `KACHE_MAX_SIZE`. Empty the cache with:

```sh
kache clean --cache --yes
```

Without `--yes` it asks first.

If you move the cache with `KACHE_CACHE_DIR`, pass the same value to every kache command (builds, `stats`, `daemon stop`, `clean`). Otherwise they use a different cache and daemon. Keep the path short: with a long path the daemon cannot create its Unix socket, and kache falls back to a slower mode.

See the [kache documentation](https://ninja.kunobi.com/docs/kache/getting-started/configuration) for other settings.

### Removing kache

Unsetting `RUSTC_WRAPPER` stops new builds from using kache, but a running daemon keeps maintaining the cache and the `target/` directories. To remove kache completely:

1. Unset `RUSTC_WRAPPER` (and remove it from `.claude/settings.local.json` if you added it there).
2. Empty the cache and stop the daemon:

   ```sh
   kache clean --cache --yes
   kache daemon stop
   ```

3. Delete `~/.cache/kache` (or the directory you set with `KACHE_CACHE_DIR`), and `~/.config/kache` if you changed settings with `kache config set --global`.
