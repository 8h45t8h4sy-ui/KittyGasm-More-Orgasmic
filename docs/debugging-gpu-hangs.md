# Debugging GPU hangs and device removals

How the cold-cache world-load hang (`0x887A0006`, December 2026) was found, written as a
procedure to follow the next time the game removes the GPU device, hangs, or crashes only
sometimes. The tools are the debug launcher (`tools/debug/`) and the diagnostic build
(branch `diag/dred-stopped-command`).

## The short version

1. Install the debug launcher (below) beside `CnfLauncher.exe`.
2. Run `debug-launch.cmd`, mode **warm**. If it crashes, read
   `logs\debug\summary-*.txt`: it names the command the GPU stopped at, if the build can.
3. If it only crashes after an AMD driver update or the Cache button, run mode **cold**.
4. If the summary says the command is "not named", build the diagnostic build and run
   **warm-diag** or **cold-diag**. The report then names every command and its pipeline.
5. Compare a run that crashes with one that does not, for the same moment, before you change
   any code. Each wrong guess in the 2026-12-09 hunt cost a 7-minute cold run.

## Installing the debug launcher

From the repository into a game package (the folder with `CnfLauncher.exe`):

| From | To |
|---|---|
| `tools\debug\debug-launch.cmd` | `<package>\debug-launch.cmd` |
| `tools\debug\debug-launch.ps1` | `<package>\bin\debug-launch.ps1` |
| the diagnostic build's `larp.exe` (optional) | `<package>\bin\larp-diag.exe` |

The launcher does not touch the normal launcher or `launch.ps1`. Each run reads
`bin\launch.ps1` as it is (so the normal launcher's settings, options.ini and the game folder all
apply), adds its own switches just before the game starts, and writes a temporary copy. It
removes the copy afterwards.

## The modes

| Mode | What it runs | Use it for |
|---|---|---|
| `warm` | `bin\larp.exe`, crash capture on | any crash on a normal launch |
| `cold` | as `warm`, after moving the AMD driver cache aside | crashes only after a driver update, a cache clear, or a first launch |
| `warm-diag` | `bin\larp-diag.exe` in `larp.exe`'s place | a crash whose report does not name the command |
| `cold-diag` | as `warm-diag`, cold | the same, for cold-only crashes |
| `fence-off` | as `warm`, `LARP_OPT_FENCE_WAIT=0` | an A/B of the title fence wait (flicker, stutter) |

Options, all of which work with a mode or after the menu:

- `-Workers 24` or `-Workers max`: shader compile workers (`LARP_PRELOAD_THREADS`).
- `-AllCores`: workers on every core for the whole preparation (`LARP_WORKER_PLACEMENT=off`).
  The normal launcher decides this from larp's own shader cache, so after a driver update it
  still keeps them on the E-cores. This option overrides that.
- `-Set NAME=value,NAME2=value`: any other switch (see `docs/environment-variables.md`).
- `-NoDred`: no crash capture, to time a run the way players have it.
- `-DryRun`: says what it would do and writes the generated script, and starts nothing.
- `-AmdCacheKey <key>`: see "The AMD driver cache" below.

Example: `debug-launch.cmd -Mode cold -Workers max -AllCores`.

## What a run writes

- `logs\debug\play-<mode>-<time>.log`: the whole log. A relaunch never overwrites it.
  (The normal `logs\play.log` is written anew on each launch, and an automatic relaunch
  after a crash cost one capture on 2026-12-09.)
- `logs\debug\summary-<mode>-<time>.txt`: these items:
  - the exit code (`0x887A0005` or `0x887A0006` means the device was removed);
  - when shader preparation finished and when the device was removed;
  - the first command that did not finish, and where its list stopped;
  - whether the cold-cache safeguard dropped dispatches;
  - in-play pipeline waits;
  - the first warnings.
- `data\7952987A\crashes.log`: larp's own crash report, appended on each crash. The full
  device-removed report is also there.

## Reading a device-removed report

With `LARP_D3D12_DRED=1`, the removal line in the log has three parts:

- **`breadcrumbs (done/count, list) [...]`:** one entry per command list that was in flight.
  The first entry whose `done` is less than its `count` is the list that stopped. Lists after it
  at `0/N` never started.
- **`a list stopped at command N of M (op K Name), commands A..B between its barriers`:** the
  commands between two barriers may run at the same time. Any of them may be the culprit,
  not only the first that did not finish.
- **`command N (op K Name): ... [compute <hash>] | <hash>: u4=... tables [...]`:** each command's
  pipeline, its root arguments and the views it reads. `structure at 0x...` is a ray-tracing
  structure view.

A release build names only larp's own commands. The game's commands are named only by a build
with the `diagnostics` feature (`HostList::note_op`). If the summary says "not named", that's
the reason.

The command number depends on the build. The same stop showed up as 124/267 in a release build,
185/384 in the diagnostic build and 125/269 in larp-amd 4.6.1, because the diagnostic build adds
marker commands.

## The diagnostic build

Branch `diag/dred-stopped-command`, which is v1.1.0 plus two commits:

- **The named report:** a port of upstream afc076923 (gamingwithhomie), which names the command
  the device stopped at.
- **`STRUCTDBG` lines:** these lines in the log record:
  - every ray-tracing structure view the title writes, and what its host slot shows;
  - every first build, and when it finished;
  - every bind of a program that reads structure views;
  - every dispatch the cold-cache safeguard drops.

Build it into its own target folder, so that the normal one is not rebuilt:

```
git worktree add ..\CNF-KittyGasm-wt\diag-dred diag/dred-stopped-command
cd ..\CNF-KittyGasm-wt\diag-dred
cargo build --offline --release -p larp --features diagnostics --target-dir <repo>\target-diagnostics
```

Copy `target-diagnostics\release\larp.exe` to `<package>\bin\larp-diag.exe`. The first build in
a new target folder is a full compile. Later ones take about 3 minutes. The diagnostic build is
slower in play (every command is noted, and the log runs to tens of MB), which does not matter
for catching a crash.

To log something new, add `structdbg_log(format_args!(...))` (in `rt.rs`, diagnostics only) and
search the log for `STRUCTDBG`. Rebase the branch onto the release being debugged first.

## The AMD driver cache

- **Where it is:** `%LOCALAPPDATA%\AMD\DxcCache\<key>.*.parc`. The key follows the name of the
  exe, which is `66eda424` for `larp.exe`. A test build under another name has a cold cache of its
  own, so swap test builds in as `larp.exe` (the debug launcher does that for `larp-diag.exe`).
- **Finding the key:** after a run, sort `DxcCache` by date. The newest `.parc` files belong to the
  exe that just ran.
- **Make it cold:** move the `<key>.*` files aside. Don't delete them: moving them back makes it
  warm again. Mode `cold` moves them to `logs\debug\amd-cache-aside-<time>\`.
- **Make it cold again:** after a cold run the cache is warm. Move it aside again before the next
  cold run.
- **Moving files from a Claude session:** in the Claude desktop app, files under
  `%LOCALAPPDATA%` that Claude moves stay in the app's private copy. Move them from a real
  terminal or from this launcher.
- **Not the same as larp's cache:** larp's own cache (`cache\pipelines\blobs-*`, and the
  launcher's Cache button) is separate. A cold *driver* cache with a warm larp cache is the state
  after a driver update. In that state, larp skips about 85,000 pipelines at preparation and makes
  them during play. That causes the "Preparing shaders" panel and short stalls in the world until
  the driver cache fills again.

## Rules that saved time

- Judge a crash on warm launches, except for deliberate cold tests.
- Give every run its own log (the debug launcher does).
- Change one thing per run, and write down what each run had: exe, switches, cache state,
  worker count. The 2026-12-09 hunt has a table of these in its handoff
  (`HANDOFF-2026-12-09.md`).
- Before you change shaders, ask what *state* the crashing run reaches that a passing run never
  does. Capping the stopped shader's loop, translating it, worker counts, and the cloud and
  fence switches all changed nothing. The difference was a ray-tracing top level that had not
  been built yet, which a warm run never binds.
- Look at upstream and the forks (larpcity/larp, iceboerg00/larp-amd) for the same report
  before writing a fix. Port with credit, re-implemented.

## The 2026-12-09 case, in brief

- **Symptom:** the first world load after an AMD driver cache rebuild removed the device
  (`0x887A0006`) 3 to 30 s into the world. This happened every time, in v1.0.9, v1.1.0 and the
  larp-amd base. Warm launches were fine.
- **Named command:** ExecuteIndirect of compute `3592426e3e9142d8`
  (`Primary_GatherVBuffer_WithFar`), never finished.
- **`STRUCTDBG`, cold:** the program and 12 others read their top levels at 03:24:50.9. The
  title's first builds of those top levels were recorded at 03:24:53.8, and the device was
  removed at 03:24:54.3.
- **`STRUCTDBG`, warm:** the builds were recorded at 03:27:42.031, before the first bind at 42.111.
  The rt report showed "to the empty one 0.00" for every program throughout.
- **Cause:** on a cold driver cache, pipelines are made on first use, so the title's first builds
  come 2.6 to 3 s after the first dispatches that trace them. `rt::structure` gave those
  dispatches larp's empty top level, and this program never ends on it.
- **Fix (`439e3f940`, `fix/cold-cache-unbuilt-top-level`):** a declared view that names a top
  level in the title's structure memory that has not been built yet drops the dispatch, as
  happens before ray tracing is ready. One frame is dropped and nothing is visible. Cold run: in
  the world, no removal.
