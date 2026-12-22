# Culprit

Shows what is filling your Mac's disk: which processes write the most, which
folders grow, and which process is behind each folder, over any period in the
last 30 days.

## Install

Needs Rust (rustup) and the Xcode command line tools.

```bash
./install.sh
```

This builds everything, self-tests the macOS interfaces with `culprit doctor`,
then installs `~/Applications/Culprit.app`, `/usr/local/bin/culprit` and a root
background recorder. To look around first with synthetic data:

```bash
cargo run --release -p culprit-app -- --demo
```

**Full Disk Access** is optional. Without it the recorder may not be able to
measure existing files in protected folders (Mail, Photos, other apps' data).
`culprit install` prints the steps. Rebuilding changes the binary's signature,
so macOS may ask for it again after an update.

## Use

Click or drag on the timeline to zoom. Select a process to see where it takes
space, or a folder to see what changed it. Keys: `1`–`4` pick a period, `Esc`
goes back, `⌘R` refreshes.

```bash
culprit                                # last 24 hours at a glance
culprit top --since 7d                 # processes by bytes written
culprit top --in ~/Library --since 2h  # who changed this folder
culprit folders --by docker --json     # where Docker takes space
culprit status
sudo culprit uninstall --purge
```

## How it works

| Question | Source |
|---|---|
| Bytes written per process | `proc_pid_rusage`, every 2 s |
| Which process changed which file | `/dev/fsevents` |
| How much a file grew | size index: one background scan, then `lstat` on change |
| Logs and disk images that stay open | open files of busy processes, every 30 s |
| Writes nobody is charged for | IOKit disk counters minus the above |

The recorder saves once a minute to `/Library/Application Support/Culprit`,
readable by administrators only because it contains file names. Data is per
minute for 2 days, then per hour. Changes under 256 KB a minute are counted
towards their folder instead of being listed by file.

## Limits

- History starts when the recorder does.
- **Written** and **space taken** differ on purpose: a database can write 200 GB
  and grow by nothing. Bytes written are known per process, not per file.
- A process that writes and exits within 2 seconds can be missed; its bytes then
  show up as "process unknown".
- Snapshots and purgeable space cannot be attributed. The headline says so when
  they matter. APFS clones are counted as taking no space.
- File tracking covers the internal data volume; swap is measured as a total.
- `/dev/fsevents` is not a supported public interface. If a macOS update changes
  it, `sudo culprit doctor` will say so.

## Layout

`crates/core` is portable: event decoding, attribution, storage, queries.
`crates/cli` has the recorder and commands, `crates/app` the GPUI window.
