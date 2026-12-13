# sai

**Your Claude Code conversations, on every machine you use.**

Claude Code keeps each conversation only on the machine where it ran. Switch from your laptop to a server and the conversation stays behind. `sai` is a terminal UI that shows the Claude Code conversations on all your machines, and moves them between machines over plain `ssh`, so `claude --resume` on the other machine picks up where you left off.

It also cleans up: archive or delete old conversations, find the ones whose project folder is gone, and search everything you and Claude wrote, on every machine at once.

https://github.com/user-attachments/assets/69f8466b-0823-410e-ba4e-6ac0d40dc766

## Install

Linux and macOS.

With Homebrew:

```sh
brew install apurbapokharel/tap/sai
```

With the install script:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/apurbapokharel/seamless-ai-anywhere/releases/latest/download/sai-installer.sh | sh
```

With Cargo:

```sh
cargo install --git https://github.com/apurbapokharel/seamless-ai-anywhere --locked
```

Prebuilt binaries are on the [releases page](https://github.com/apurbapokharel/seamless-ai-anywhere/releases).

## Start

```sh
sai
```

`sai` shows three columns: your machines, the selected machine's projects and conversations as a folder tree, and a preview of the conversation under the cursor. Press `?` for every key.

Your machines come from the hosts in your `~/.ssh/config`. Press `n` to add a machine by `user@host:port` or to pick an ssh host. Remote machines need nothing installed: `sai` uses only `sh`, `grep` and `tar` there.

## What it does

- **See everything.** All conversations on a machine, grouped by project, newest first. Projects whose folder no longer exists are marked `✗`. Conversations open in a running Claude are marked `●`.
- **Resume.** `Enter` opens the conversation in `claude --resume`, locally or over ssh, and you come back to `sai` when Claude exits.
- **Transfer.** `t` copies or moves conversations to any machine and project folder you pick, even from one server to another. The files go where Claude Code expects them.
  - A newer copy replaces an older one. An older copy over a newer one asks first.
  - If the two copies went in different directions, `sai` keeps both. The incoming one gets a new id and the title `sai-movefrom-<machine>-<title>`.
  - A move copies, checks the copy, then archives the source.
- **Memory.** In a transfer, `space` also copies the project's memory. For a file that differs you see a diff and choose: keep both, keep the target's, merge with Claude, or merge it yourself in your editor. You see a merge before it is saved, and both originals are archived first.
- **Archive and delete.** `a` hides a conversation from `claude --resume` and can be undone with `u`. `d` deletes for good after a confirmation. Select many with `space`, or every conversation of missing projects with `M`.
- **Search.** `/` searches what you typed and what Claude replied, on every machine at once. Act on a result directly: resume, transfer, archive or delete.
- **Connections.** `s` opens an ssh shell on a machine. `c` connects and `C` drops the connection.

## Safety

- `sai` never stores a password. ssh asks for it, once per machine per session (ssh connection sharing).
- `sai` never edits the hosts you wrote in `~/.ssh/config`. Its own hosts go in `~/.ssh/config.d/sai.conf`, and it asks before it adds the `Include` line (with a backup first).
- `sai` never changes what is in a conversation. The one exception is the new id of a kept-both copy.
- `sai` refuses to transfer, archive or delete a conversation that is open in a running Claude.
- Nothing is overwritten without being archived first. Archives are in `~/.local/share/sai/archive/` on each machine.
- Data goes through the machine that runs `sai`. Your servers never connect to each other.

## Status

`sai` works with Claude Code only. Windows is not supported.

Support for other agents (Codex, Gemini CLI, opencode) and an agent picker for the memory merge are open for contributions: see the [help wanted issues](https://github.com/apurbapokharel/seamless-ai-anywhere/issues?q=is%3Aissue+is%3Aopen+label%3A%22help+wanted%22). Pull requests are welcome.

## License

MIT or Apache-2.0, at your choice.
