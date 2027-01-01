# admit: a memory and cores door compiled into your programs

A machine with no page file freezes when the sum of what its programs commit reaches its RAM. Watching
memory cannot prevent it: a build commits gigabytes between two looks. An addition can.

`admit` is a Rust library (std only, no daemon, no process of its own). A program that starts heavy work
calls `admit::run` instead of `Command::spawn`:

```rust
let req = admit::Request { name: "build", max_mb: 4096, priority: 1, yields: true, cores: Some((1, 16)), cores_vars: &["CARGO_BUILD_JOBS"], ..Default::default() };
let mut job = admit::run(&req, "cargo", |c| { c.args(["build", "--release"]); })?;
let status = job.wait()?;
```

The job starts only if

    memory left >= what every running job and every reserved process may still take + max_mb + floor

and then runs under a kernel hard limit of `max_mb`: over it the kernel stops that job, never the machine.
Every term is a ceiling the kernel enforces, so the addition stays true whatever the jobs do.

| | memory left | hard ceiling | waiting for room |
| --- | --- | --- | --- |
| Windows | min(commit left, RAM available) | job object `JobMemoryLimit`, kill on close | `WaitForMultipleObjects` on the holders + `FindFirstChangeNotification` on the ledger |
| Linux | `MemAvailable` less what sits in the swap (and commit left under strict overcommit) | systemd scope `MemoryMax` (execs in place) | `pidfd_open` + inotify in one `poll` |
| macOS | `kern.memorystatus_level` of `hw.memsize` | none: declared (`Job::ceiling_enforced` is false) | `kqueue` `NOTE_EXIT` + `EVFILT_VNODE` on the ledger |

A job never outlives the program that started it, however that program ends (`kill -9` included): the kernel ends it on
Windows, a keeper born with it on Linux and macOS. Dropping the `Hold` ends it too.

A waiting request wakes when a holder ends OR the ledger changes (a claim gone: the more important request started
or gave up), watched from under the machine lock so no change is missed. A claim alone, with no job
running, is waited for, never refused at once. Memory held OUTSIDE the door (programs that never asked it) is
waited for too, re-read every `OUTSIDE_RECHECK` (2 s) besides those wake-ups: no OS signals an amount a running
program gives back. A waiting request is refused only when waiting cannot help: the job plus the floor is bigger
than RAM + swap, or the memory cannot be read (`admit_decide::next`).

`beside_mb` is memory the job takes OUTSIDE its processes (files it writes to a RAM disk, whose driver holds
that memory beyond the job's kernel ceiling): counted whole in the addition and the ledger while it runs.

`file_mb` is what the job reads from files it maps (an AI model bigger than the memory it asks): reserved like
`beside_mb`, when it asks and while it runs, so it waits when its file has no room. Linux charges those pages to the
job's scope, whose limit becomes `max_mb` + `file_mb`; Windows and macOS never charge them.

`wsl_unit: Some("<distro>/<unit>")` (Windows) names the systemd unit of a WSL distribution where the job's real
work runs (a VM started through `wsl.exe`, inside `systemd-run --scope --unit=<u>`, named `<u>.scope`: what `wsl.exe` starts
lives outside every unit otherwise): its use is that unit's cgroup `memory.current`, read at each decision,
never the few MB of `wsl.exe`. That memory already sits in the WSL pool, out of « memory left »: without it the job
was counted twice. Names: letters, digits, `._-` only (each one argument to `wsl.exe`, never a shell); unreadable =
the job counted whole. A separate `<entry>.wsl` file in the ledger, so an older reader counts the job whole.
Such a job also counts as left what its Linux already freed and Windows has not taken back yet (at most half the
floor, read only when the job does not fit otherwise): DESIGN.md section 12.
A job whose program IS `wsl` / `wsl.exe` and names no unit is REFUSED on Windows (`admit_decide::wsl_job_unnamed`):
its work runs where the job object cannot see, so it would always be counted twice. A wrapper (a script that
starts `wsl.exe` itself) is not seen through: it is counted whole, the safe direction.

`min_mb: Some(n)` asks for whatever fits between `n` and `max_mb`, decided under the lock (`job.hold().max_mb()`
says what it got). `job.hold().hit_ceiling()` says whether the job reached its ceiling (Windows: the kernel's peak counts the
refused commit, readable after the exit; Linux: `memory.events`, readable while it runs), so a caller can
give it more next time; `job.into_parts()` splits the `Child` from the `Hold` (ledger entry and ceiling) to
wait on one thread and watch on another.

The child reads its ceiling in `ADMIT_CEILING_MB` (Windows also lists it in `WSLENV`): a job that runs its
work where the kernel ceiling does not reach (WSL, a VM) applies the same number there.

A caller that times its children (a test bench, a build budget) names a file in `ADMIT_WAIT_REPORT`: a
request that has to wait appends `wait <id> <unix ms>` once, then `done <id> <unix ms>` when it is admitted
or gives up; a request admitted at once writes nothing. `admit_decide::waited_ms` reads it back (closed
waits whole, open ones up to now, torn lines ignored), so time spent waiting for room is never counted
against the child. The format is frozen: readers older than this crate parse it. A program that waits for
room on its own, outside `run` (an arbiter of its own, a command that makes room), declares that wait with
`admit::waiting(tag)`: `wait` when made, `done` when dropped, through the same single writer, never a line
appended by the caller. A job started with fewer cores than it could use adds `cores <granted> <asked>` (a caller
that counts its jobs itself says it with `admit::granted_cores`): a child cut at its limit was slowed by the
machine, not by its code.

Programs share the count through a ledger (one small file per running job, removed by the next reader
once its process is gone) and one machine lock held only while deciding (milliseconds).

## From any language: the `admit` program
Shell, PowerShell or a VM launcher use the SAME door through the `admit` binary (crate `admit-cli`):

```
admit run [--name N] (--max MB | --learn [--max CAP] [--again-at-ceiling]) [--min MB] [--beside MB] [--priority P] [--yields] [--no-wait] [--no-window] [--wsl-unit D/U] [--stops-when-idle] [--needs NAME]... -- <program> [args...]
admit hold --name N --mb MB [--priority P] [--stops-when-idle] -- <release command> [args...]
admit status
admit jobs [--below P]
```

`run` waits for room (unless `--no-wait`), runs the command under its ceiling and exits with its code (killed by
signal N on Unix: said on stderr, exit 128 + N); refused
= exit 4, named on stderr (every number of the addition, the door's biggest holders, and the three biggest
programs outside the door, each name summed over its processes: Windows private commit, Linux resident memory,
macOS none); bad usage = 2. With `--yields`, a more important job's ask stops the command's
whole tree and admit starts it again once the door lets it back: the caller sees one run. `--no-window`
(Windows) starts it without a console. `--wsl-unit <distro>/<unit>`: see `wsl_unit` above. `status` prints memory left, the floor and every holder, then names every running admit of an older build (its number is read from the file it runs; Windows, Linux). `jobs` prints
one line per running job, `<pid> TAB <priority> TAB <yields y|n> TAB <age s|-> TAB <name>` (a stable form for tools: a
coding-agent hook names development work left running), only those below priority P with `--below P`; a lease is
memory declared, no work running: `status` shows it, `jobs` never lists it. It answers under the machine lock, so a job
being started is listed, never missed.

## Learned size: no number written by hand
`--learn --name N` runs ANY program (a render, a converter, a test suite) without a size written by a human:
- the ceiling is half again the biggest peak the kernel measured on N's past runs
  (`admit_decide::learned_ceiling`); a first run gets the machine file's `learn-first-mb` (default 2048);
- after each run the peak is kept under N (`admit::write_learned`, one small file in `ADMIT_LEARNED`, else
  `%ProgramData%\admit\learned` / `/var/tmp/admit-learned`), NEVER lowered (`admit_decide::learned_after`):
  one small run never shrinks the room the big one needs;
- a run that fails AT its ceiling teaches "at least what it was given": the next one asks half again;
  `--again-at-ceiling` (idempotent jobs only) starts it again at once, at most 4 times;
- `--max` is then only a cap. The name is the key: letters, digits, `._-`, required, never guessed.
- Not for a WSL job (its memory lives in its scope, out of the measured peak): refused, give `--max`.
  macOS measures no peak: a learned job keeps its first size there.
- while it runs, near its ceiling, it is given the room nobody holds (`Hold::grow`), up to `--max` when given.

## Boxes and the sentinel: no freeze, whatever runs
The door counts the jobs started through it; a program started by hand (a browser, a game, a tool nobody has
seen yet) still grows freely. `admit sentinel` closes that, with NO program name anywhere (DESIGN.md is the
contract, every rule with the attack it survived):
- the user's processes live in ONE box the kernel caps (Windows: a job object fed by the shell's job completion
  port, each program boxed when the kernel reports its birth; Linux: `user.slice MemoryMax` + `systemd-oomd`);
  the desktop shell stays outside it, so a full box stops a program, never the screen;
- the cap = RAM - the system's measured part - the shell's measured peak - `cap vm|ramdisk`; RAM, never RAM +
  swap (thrashing is a freeze too);
- under the kernel's pressure event (Windows `CreateMemoryResourceNotification`, Linux PSI) the fewest yielding
  jobs that matter less give way (`admit::ask_to_yield`), never a kill by the sentinel;
- `admit sentinel --plan` prints the decision and changes nothing. The planner (`admit_decide::plan`) also shares
  free memory by learned time-per-memory curves (`allocate`), picks who unloads (`unload_choice`), and reads
  profiles and policy keys (`profile`, `reserve-system`, `goal`, `priority`, `min-gain`, `lend`,
  `unload-to-disk`, `aging`, `notify`, `user`, `cap`, `yield-grace`) from the machine file.
- Service files: `service/admit-sentinel.service` (systemd), `service/admit-sentinel.xml` (Windows logon task,
  restarted on failure). macOS: no box exists for an ordinary app; its compressor and swap are the guarantee.

## Relay: priority and yield
`priority` says how much a job matters (0 background work nobody waits for, 1 builds, 2 what the human waits
for, such as a local AI's answer); `yields: true` says its owner restarts it when asked (it loses only time).
A waiting request that does not fit:
- asks the fewest running jobs that yield AND matter less to give way: the least important first, then the
  youngest (`admit_decide::yield_plan`); never anyone when even all of them would not make room;
- writes a claim beside the ledger while it waits, held against every LESS important request, so neither the
  job that gave way nor a newcomer takes the room first (equal priorities queue on the kernel's wake-ups);
- starts on the kernel's wake-up once room is there, and withdraws its asks if room came without them.

The owner of a yielding job is WOKEN when asked (`admit::LedgerWake`: an ask is a ledger write, the kernel
signals it; never a fixed look), reads `hold.asked_to_yield()`, stops the job, drops the
hold, and starts it again with `wait: true`: the door lets it back once the more important job is done.
A ledger line written before ranks reads as priority 0, never asked: mixed versions stay safe.

A job that ends only after another (a load probe that runs as long as its bench) MUST rank strictly below it, and
a parent gives its own rank to what it waits for (its build), never to every child: the door cannot see that
relation, and at equal ranks neither gives way (DESIGN.md section 12, model-checked in `spec/`).

## Cores, through the same door
A request may declare the cores it keeps busy, `cores: Some((min, max))` (a build's job count, a render's threads).
Under the same lock and ledger reading as the memory, it gets what fits between them: the machine's logical cores
(asked of the OS) minus `reserve-cores`, minus what jobs AT LEAST AS IMPORTANT already hold. Cores held by less
important jobs never make it wait: sharing cores slows, it never freezes, and the kernel weighs every job by its
rank (Linux: the scope's `CPUWeight`; Windows: the job's priority class, IDLE / BELOW_NORMAL / NORMAL). There is no
hard CPU cap: a capped job is slower even on an idle machine. The job reads what it got in `ADMIT_CORES` (also
carried to WSL through `WSLENV`); `Hold::cores` says it. A request without `cores` never waits for cores, and
other requests count it as none (a long-lived server must not stop every build; the kernel weight still orders it). A minimum above the machine is refused by name
(`Error::Cores`). A program that reads its job count under its own name gets it there too: `cores_vars:
&["CARGO_BUILD_JOBS"]` (the caller names them; admit knows none). CLI: `admit run --cores N|MIN-MAX [--cores-var NAME]...`; `admit status` lists each job's cores.

## The machine file
`%ProgramData%\admit\machine.conf` (Windows), `/etc/admit.conf` (Unix), or the file `ADMIT_MACHINE_CONF`
names. Absent: a floor of an eighth of the machine's RAM, at least 384 MB (a quarter of the RAM under 1.5 GB), at most
3072 MB, and no reserve.

    floor-mb 4096                 # kept for the human's own programs
    learn-first-mb 1024           # the first ceiling of a learned job (admit run --learn)
    reserve vmmemWSL 10240        # a process that grows outside admit up to a cap the kernel enforces
    reserve RamDyn.exe 12288      # (a VM capped by its hypervisor, a RAM disk capped by its size)
    reserve-cores 2               # cores never given to a job of the door (default 0)
    idle-window-s 60              # a job quiet this long ...
    idle-busy-pct 2               # ... under this share of one core is idle (DESIGN.md section 12)
    idle-stop yes                 # idle jobs are stopped when a request waits (no is refused, no job spared by name)
    backfill yes                  # a request waiting for memory outside the door holds back no smaller one
    wait-report-s 60              # a waiting request says what it waits for (0 = never)
    wait-limit-s 600              # a waiting request gives up past it (never 0: no endless wait)
    hold-limit-s 3600             # a job held longer may be stopped by any waiting request (never 0)

A reserved process counts its cap minus what it already holds (Windows: a process no handle opens, such as a
VM or a RAM disk running as SYSTEM, is read through the Process performance counters). An unknown key, a repeated `floor-mb` / `learn-first-mb` / `reserve-cores` or a
bad number is refused by name, never defaulted.

## Idle jobs, leases, backfill: a wait that is never blind
Nothing holds the room forever: ANY job that used under `idle-busy-pct` of one core over `idle-window-s` (the
kernel's processor time of its job object or scope), or that has held its entry longer than `hold-limit-s`, is
asked to stop by any waiting request, whatever its rank and without its consent; past `yield-grace` the waiting
request stops it through the kernel. No job is ever spared by name (`hold-exempt` is refused), only the stops the
room needs are made, and no live job's `--needs` is ever overridden. It is spared while ANY live job `--needs` it (a job's needs are written beside its ledger entry; the waiting request's own needs go last, only when nothing else makes room); `admit run` then exits 5 and the owner starts it again when needed.
`admit hold` registers a lease: memory held outside any process, counted as held, released by its own command
when asked. A request only memory outside the door can satisfy holds back no smaller one (`backfill`). A wait
reports itself every `wait-report-s`. Every automation has its key; DESIGN.md section 12.

## What it does not cover
Programs that do not call `admit` and have no reserve line (a browser, a game) are covered by the floor
only. On macOS the addition holds at start but no per-job ceiling exists for a user process.

## Tests
`cargo test` runs the pure decisions and, on the real OS, a refusal, a holder counted by the next door,
waiting that ends when the holder exits, and a job stopped by its ceiling while one under it finishes.
The `door` test never hangs in silence: past 120 s it names the numbered case it is in and the ledger, then
ends red. The root + systemd ceiling job of the CI (`linux-ceiling`) can be replayed from a Windows machine:
`forge --linux build --tests -q -p admit` builds inside the Linux distribution (target in
memory), then the `door` binary runs as root with `ADMIT_REQUIRE_CEILING=1`.
The waiting rules are also model-checked with TLC (`spec/Door.tla`, every configuration of 3 jobs on 1 and 2
units): `assay model spec/Door.tla` (contract C37 of assay: the jar from `TLA2TOOLS` or assay's state folder, Java 11 or later;
CI job `model`, TLC pinned by digest; the bench step `models` reruns it when the door's code changes).
Today's rules pass; each negative check, one per cause of the 2026-12-19 deadlock, MUST fail.
