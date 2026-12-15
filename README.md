<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/wordmark-light.svg">
    <img src="assets/logo/wordmark-dark.svg" alt="WispyDiff" height="64">
  </picture>
</p>

A distraction-free, keyboard-first desktop app (macOS and Linux) for reviewing **stacked GitHub PRs**.

- Opens a whole stack of PRs and lets you review any contiguous range as one combined diff,
  with every line attributed to the PR that last touched it.
- Unified and full-file side-by-side views, syntax highlighting, usages lookup and repo-wide
  search, all computed locally in Rust and cached per commit, so switching ranges is instant.
- Draft comments offline and submit a review per PR; ask Claude Code or Codex about the code
  you're looking at, or have it write review comments, which land as drafts on the right PR.

It's a personal tool: unsigned, no telemetry. [SPEC.md](SPEC.md) describes the behaviour and
performance budgets in detail. Shortcuts are written with ⌘; on Linux use Ctrl instead.

## Requirements

- macOS or Linux, [Rust](https://rustup.rs) 1.95 or newer, and [just](https://github.com/casey/just)
- Git 2.44 or newer (older versions break repo search while offline)
- Linux only: the libraries GPUI links against, and a Vulkan driver. On Debian/Ubuntu:
  ```sh
  sudo apt install build-essential libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
    libxcb1-dev libfontconfig-dev libfreetype-dev libvulkan1 mesa-vulkan-drivers
  ```
  Ubuntu 24.04 ships Git 2.43; get a newer one from the
  [git-core PPA](https://launchpad.net/~git-core/+archive/ubuntu/ppa).
- The [GitHub CLI](https://cli.github.com), signed in (`gh auth login`); WispyDiff reads its
  token via `gh auth token`
- Optional: the `claude` or `codex` CLI on your `PATH` for the assistant panel

## Getting started

```sh
just dev     # run it (just fast: optimized, quick to link)
just build   # target/release/wispydiff; macOS also target/release/bundle/macos/WispyDiff.app
```

To keep an installed copy on the latest `main`, `just auto-update` sets up a background job
(launchd on macOS, a systemd user timer on Linux) that checks every 10 minutes, rebuilds new
commits in its own clone and installs them to `/Applications/WispyDiff.app` (macOS) or
`~/.local/bin/wispydiff` (Linux, with an app launcher entry and icons under `~/.local/share`);
restart the app to use an update. `just auto-update status` shows what's installed,
`just auto-update disable` stops it (and removes the Linux launcher entry), and `just install`
builds and installs the latest `main` once.

Switching from the old `.deb` on Linux: remove it first (`sudo apt remove wispy-diff`), otherwise
its `/usr/bin/wispydiff` and launcher entry take precedence over the auto-updated copy. Then run
`just auto-update enable`.

WispyDiff keeps its own blobless clones under `~/Library/Application Support/WispyDiff` (macOS)
or `~/.local/share/WispyDiff` (Linux) and never touches your working copies.

### Other repositories for the assistant

When a repository builds on code that isn't in it (say, plugins for a framework), commit a
`.wispy.toml` at its root and the assistant gets read-only checkouts of those repositories next to
the review, for everyone who reviews it with WispyDiff:

```toml
version = 1

[[context]]
name = "shopware-6.7"
repo = "shopware/shopware"   # GitHub (private works too), or url = "https://…" for a public repo elsewhere
ref = "6.7.x"                # branch, tag or commit; leave out for the default branch
description = "The Shopware platform the plugins run on"
paths = ["src/Core"]         # optional: only check out these folders

[[context]]
name = "shopware-6.6"
repo = "shopware/shopware"
ref = "6.6.x"
```

Each one is downloaded once (depth 1, only the files it checks out) and shared by every PR that
names it; branches are checked for new commits at most hourly. The assistant panel lists them above
the question box.

## Development

```sh
just test    # core tests and the app's headless UI tests
just bench   # performance budgets from SPEC.md (release build, real window: keep it visible)
```

CI runs `just test` on macOS and Linux for every push and PR. The performance budgets only run
locally (`just bench`), since shared runners are too noisy for timing assertions. Tests use
throwaway git repos and a fake GitHub API (`crates/wispy-fixtures`), never the real GitHub,
Claude Code or Codex.

## License

[MIT](LICENSE)
