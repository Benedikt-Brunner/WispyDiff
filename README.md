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
- Optional, for the assistant panel: the `claude` or `codex` CLI on your `PATH`. Without `claude`, the
  copy the Claude desktop app installs for its Code tab is used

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

### Reviewing with the assistant

Press `a` to ask about the diff. The assistant drafts verified findings and proposes less certain
comments. Click a chat action to see the full comment and the lines it refers to. Choose **Add draft**,
edit the suggestion, or dismiss it. Only accepted suggestions become drafts. The assistant can
revise its own untouched drafts. Changes to your drafts need your approval.

The assistant can read the descriptions and comments of PRs and issues on GitHub to learn what a change
is meant to do.

The assistant can queue a GitHub conversation for resolution when the code fully addresses it.
If a fix looks likely but needs confirmation, the assistant suggests resolving it and explains why.
Nothing reaches GitHub until you submit. Notes between regular assistant conversations wait for
the next question. A walkthrough agent can wake the selected conversation in the same range.

### Guided reviews

Choose **Walkthrough** in Assistant or press `Shift-W`. The planner groups the selected PRs by
change. The first block starts in the background. Open any block to review it and prepare the
next one. **All blocks** returns to the overview without stopping a running review. **Pause agents**
holds new background work.

Scroll through the diff in any order. **Context** follows the visible code and shows what relies on
it or why a design choice matters. Click a line to focus on that spot. Expand **Context** to see the
agent's suggested order, or use `Alt-↓` / `Alt-↑` in the panel to jump between notes. You can mark
a block reviewed without visiting any notes. In older blocks, choose **Get context notes** to ask
the agent for them.

A new commit stays outside your review until you choose **Load latest**.
After loading, the planner checks for indirect effects and assigns related new files to existing
blocks. Other additions stay in **New files**. Affected agents reassess findings and drafts.
Feedback-only fixes and mechanical changes keep your review mark. Significant changes reopen the block.

When every block is reviewed or skipped, **Write review summary** asks the planner for a summary per
PR. In the submit sheet, **Use walkthrough summary** copies it into the PR's summary field, where you
can edit it. The planner never picks a verdict.

Both panels share the same drafts, suggestions and resolution tools.

Use the model picker to save the current agent, model and effort for future planners or blocks.
To share language and review criteria across both CLIs, create `review.toml` beside `cache.sqlite`
in the data directory. All fields are optional. The Markdown path can be absolute or relative to
that directory. Its contents go to the selected CLI when a new session starts.

```toml
conversation_language = "German"
comment_language = "English"
instructions = "review.md"
```

Repositories can supply `review_instructions` as a string in `.wispy.toml` on the review base.
WispyDiff reads only inline text there. The app's role, approval and access rules still apply.
To change the global walkthrough turn limit, set `walkthrough.concurrency` in `prefs.json` while
the app is closed (1–12, default 3). Assistant has its own slot.

### Other repositories for the assistant

When a question depends on code that isn't in the reviewed repository (say, the framework its
plugins build on), the assistant asks to read that repository: a card in its answer names the
repository, the version and why, and you allow it with a click (or don't). It gets a read-only
checkout (depth 1, only the folders it asked for; private GitHub repositories work too) and keeps
it for that repository's later reviews. The assistant panel lists those repositories above the
question box; × next to one forgets it.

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
