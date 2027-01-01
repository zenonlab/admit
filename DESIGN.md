# admit: the design that makes a memory freeze impossible

This file is the contract of what admit becomes. Every rule below was attacked by a concrete program that could
break it; each attack is kept, with the answer that closed it, and becomes a test. A change that breaks a rule
here is a bug, not a trade-off.

## 1. The goal
- **Never freeze**, on any machine, whatever programs run, including programs nobody has seen yet.
- **Always finish**: little memory makes work slower, never impossible. Refuse only what is physically impossible
  (the minimum of ONE job is bigger than the whole machine, even reading from disk), and say the missing number.
- **As fast as possible**: free memory that buys speed is used; memory that buys nothing is left to the file cache.
- **Same contract on Windows, Linux and macOS**, with or without swap, from 4 GB laptops to many-user servers.
- **No program name anywhere.** The operating system knows every process; admit asks it. A list of names is
  wrong the day a new program appears: it is forbidden in code, settings and tests.

## 2. Why reacting is not enough (attack 1)
A program can commit 25 GB in one call. Without swap the machine is out of commit before any watcher wakes up,
and the desktop itself can no longer allocate: frozen. **Only a limit the kernel enforces BEFORE the allocation
protects.** Reaction (a watcher) is a second layer that avoids reaching the limit, never the guarantee.

## 3. Boxes: all memory lives under a kernel cap
A box is a KIND of consumer, never a program: the desktop shell, the user's applications, a VM, a RAM disk, a
job started through admit, the system itself.
- **Invariant**: the sum of every box cap <= RAM - system reserve. Checked by the pure planner before any change.
- Caps are computed on **RAM, never RAM + swap**: swap past RAM is thrashing, a freeze in practice. Swap is only a
  cushion (it also absorbs a leaking driver or service, the one hole a box cannot hold: see 9).
- The **system reserve** is measured (peak of the system's own processes plus margin), never written by hand.
- The **desktop shell has its own box** (attack: the applications box full froze the shell living in it). The OS
  names it: Windows `GetShellWindow`, Linux systemd's `session.slice` against `app.slice`.
- **A RAM disk and a VM are boxes too** (attack: a build writing 10 GB to a driver-owned RAM disk escaped every
  process box; `vmmemWSL` is started by a service, outside the user's session). A RAM disk must be backed by a
  process (or counted at its full size); a VM gets a small default cap that grows only when the planner gives room.

| | Windows | Linux | macOS |
|---|---|---|---|
| Box | job object (`JobMemoryLimit`), nested | cgroup v2 (`memory.max`, `memory.low`) | none for an ordinary app |
| Adopt a process | `AssignProcessToJobObject` (sentinel as a service) | systemd slice / cgroup write | - |
| Pressure signal | `CreateMemoryResourceNotification` (kernel event) | PSI triggers (kernel event) | dispatch memory pressure source |
| Guarantee | admit's boxes | admit's boxes + `systemd-oomd` | the system's own compressor and swap (declared) |

Attacks measured on a real Windows desktop (2026-12-09), each one a test:
- Only the shell's descendants: the terminal, the AI client and the browser were NOT descendants (started by a
  system broker, or their parent had exited). Answer: every program of the user whose image is not in the OS's
  own directory (asked of the OS) is boxed too, with what it started (`plan::boxed`).
- One job for all: those programs were each already in a job of their own, and Windows (AssignProcessToJobObject)
  only lets a process join a job that is empty or inside its own hierarchy: one job held 3 processes (68 MB) of
  ~8 GB of applications. Answer: one box per family, nested in the program's own job, all sharing ONE total
  (`plan::split_caps`). A fixed share per family failed normal programs with room left (34 families on one
  desktop), so any one family may take all the free room; the kernel warns halfway and the room is split
  again: a runaway halves the room at each warning and is stopped when none is left. A program in no job never
  joins a box nested in a foreign job (it would die with that job). The door's own jobs are never boxed again
  and what they may still take is kept out of the room (`ADMIT_APPS_BOX` names other boxes: a test's own).
- The door's promise taken off a room already made safe (2026-12-23, a sentinel restarted beside a build): nothing
  was left, every program was capped at what it held and died at once. Answer: one pure sum (`room::Room::plan`)
  takes the promise off BEFORE the guarantee (what the session holds + the floor, bounded by the memory really
  left), and a box near its cap has the room planned again (`on_short`), never a plan older than the job it kept
  room for. Whatever the plan was worth, the last gate before the kernel (`Room::split`) gives the guarantee
  again, on what is held and left there and then; a box takes its cap from a `Room` only, never a bare number.
- A machine really short of memory: every program capped at what it held, all dead together. Answer: the one that
  holds the most stops first, alone; every other keeps half of what is left (`Room::split`).
- The shell boxed: watching the shell makes the kernel report IT as a new process, and the desktop was boxed.
  Answer: the shell and the sentinel are refused by `adopt`; a family already holding the shell is left
  uncapped (a process never leaves a job).
- Boxes lost at a restart: a kernel object's name dies with its last handle, never with its processes; a
  restarted sentinel could not reopen its boxes, which lived on with stale caps. Answer: the shell keeps a copy
  of each box's handle (the names live as long as the desktop).
- A sentinel deaf to the boxes it reopened (2026-12-23, a session refused memory with 12.9 GB free): a job keeps the
  completion port it was given and refuses another, so the kernel kept reporting to the sentinel that was gone, and
  every cap stayed frozen. Answer: the old port is taken off before ours is set (`listen`; test
  `a_replaced_sentinel_still_hears_its_boxes`), a refusal is said.
- A job of the door filling its asker's box (same day: a 4 GB virtual machine admitted from the session took that
  session's room in one allocation, faster than any warning). Answer: the job BRINGS its ceiling into the box it is
  born in, before its first instruction (`let_go`, its ledger entry already written), and every split counts it apart
  from the programs beside it (`Room::split_with`; the door's jobs are read again at each split, and once more after
  it: a job written meanwhile is never narrowed). One number per box is all the kernel offers: until the job ends,
  the programs beside it could use what it leaves free of its ceiling; the box's warning then has the room split again.

Pages of a file on a disk (2027-01-01). Attack: an AI model of 17 GB mapped from its file, in a job whose ceiling was 9:
the kernel charges those pages to the job, drops them at the ceiling and reads them again, for each word, with memory
free beside it. Answer: the caller says them (`Request::file_mb`), the scope's limit carries them on top of the ceiling,
and the door reserves them while the job runs (`Request::with_file_counted`): the kernel can take them back, but the job
reads them again at once, and a full machine then does nothing else. Left out of the addition for a few hours the same
day, a 17 GB model started on a machine without room for it. A job's use is counted without them, since the kernel calls
them available (`grow::held_mb`; a RAM disk stays counted). Tests: `file_pages`, `pages_of_a_file_on_a_disk_are_not_held_but_a_ram_disk_is`.

## 4. The sentinel (the one exception to "no daemon")
admit stays a library compiled into programs. A freeze cannot be prevented without someone holding the boxes,
so ONE sentinel per machine:
- started by the OS service manager (Windows service, systemd unit, launchd), restarted when it dies; a session
  start that does not find it says so. Windows: at logon it may be there before the desktop, it waits for it; the task
  repeats every 5 minutes, ignored while it runs (2026-12-26: born 0.5 s before the shell, it left, for four days);
- never older than its file, never replaced beside a job (2026-12-17: a stale one ran for days and removed live
  entries; 2026-12-23: one restarted by hand beside a build took every program down): the process the service
  manager starts only KEEPS the one that holds the boxes (`supervise`). It starts it again when it dies (five quick
  deaths in a row: it gives up, the service manager says so and tries later; a file moved in its folder is an install,
  never a death), and when its file is replaced, proves
  the new one (`--plan`) and starts it at the first moment no job runs through the door. An install is a file copied,
  nothing to stop. The holder ends with its keeper, so there are never two. Declared: the keeper itself is replaced
  at the next session, and nothing here kills anything but its own child. An admit of an older build still running
  (a job's own, a copy nobody refreshed) is NAMED by `admit status`: every admit program carries its build's number
  in its file, read from the file each process runs (macOS lists no process: nothing is said there);
- its own memory reserved at start, high priority: it never starves at the moment it is needed;
- adopts every process already running when it starts, then every new one (a few milliseconds before a process
  is boxed: declared hole, measured by a test);
- woken by the kernel (pressure events, process events, ledger changes), never by a timer.

## 5. When it does not fit: the order of answers
1. **Shrink the job** instead of refusing: a job declares a curve (memory per setting: parallel builds, render
   threads, AI context), learned by measurement, and gets the best setting that fits.
2. **Wait** for room (exists), with **aging**: the longer a job waits, the higher its rank; nothing waits forever.
3. **Unload, then reload**: the least important job that loses the least gives its room back: a build stops and
   resumes incrementally, an AI unloads its model and reads it again from the file, a VM saves its state to disk
   (only if allowed: `unload-to-disk`, with a write budget).
4. **Run past RAM by reading**: model weights read from their file page by page; slower, but a read never wears
   an SSD (only writes do).
5. **Refuse** only the impossible, named with the missing number.

Attacks closed here: two 5 GB jobs on 6 GB alternate forever (answer: one after the other, unload only for
something more important); a render that restarts from zero (answer: each job has a measured stop cost, the
cheapest to lose is unloaded); unloading a VM writes gigabytes (answer: `unload-to-disk rare` by default);
programs admit does not start (answer: the OS low-memory signal first, browsers drop sleeping tabs).

## 6. Arbitration: fastest finish, weighted by what matters
- Goal: the smallest sum of waiting times, each weighted by its rank (what the human waits for first).
- Each job has a **learned curve: time per memory**. The next free MB goes to the job that gains the most time per
  MB, weighted by rank; no one gains (`min-gain`) = the rest is file cache.
- A job without a curve explores a few settings on its first runs, then keeps the best (declared: the first run
  of an unseen program starts at `learn-first-mb`).
- Curves are measured continuously; old points weigh less; an outlier is dropped.
- **Lending** a box's guaranteed share: only what the kernel can take back. Linux: always (`memory.low`, oomd).
  A machine with swap: yes (the cushion absorbs the reclaim). Windows without swap: never the guaranteed share
  (attack: the borrower must be killed before the owner can allocate: a reaction, too late).
- Many users: each a weight and a guaranteed minimum; only reclaimable memory is lent beyond it.

## 7. Profiles and settings
One machine file (closed keys, an unknown key or a typo is a named refusal, a missing key is the profile's value).
The profile is detected (RAM, battery, server), then can be chosen.

| Profile | What matters | What it does |
|---|---|---|
| `desktop` (default) | what the human waits for now | shell and session protected, background uses the rest and yields |
| `dev` | fast builds and tests | high parallelism, build cache kept warm |
| `gamer` | a smooth foreground | foreground detected by the OS: background paused, not only slowed |
| `laptop` | battery and heat | on battery: less parallelism, background paused |
| `server` | throughput, many users | weight and minimum per user, no protected session |
| `ci` | one big job | the whole machine for it |
| `small` (<= 6 GB) | that everything passes | one heavy job at a time, models read from disk |

| Key | Values | Role |
|---|---|---|
| `reserve-cores` | cores | kept from every job of the door (default 0, section 10) |
| `idle-window-s`, `idle-busy-pct` | seconds, % of one core | a job under that share over that window is idle (60, 2; section 12) |
| `idle-stop` | `yes` only | idle jobs are stopped when a request waits; `no` is refused; no job is ever spared by name: a job in use is the one a live job `--needs` (section 12) |
| `backfill` | `yes`, `no` | a request waiting for memory outside the door holds back no smaller one (yes; section 12) |
| `wait-report-s` | seconds, 0 = never | a waiting request says what it waits for (60; section 12) |
| `wait-limit-s` | seconds, never 0 | a waiting request gives up past it, named, and keeps nothing (600; section 12, the Trinity: never an endless wait) |
| `hold-limit-s` | seconds, never 0 | a job held longer may be stopped by any waiting request, busy or not, whatever its rank (3600; section 12: nothing holds the room forever) |
| `profile` | the table above | starting values |
| `reserve-system` | `auto` or MB | the system's share |
| `goal` | `fastest`, `quiet`, `battery` | what is optimized |
| `priority <kind> <rank>` | kinds: interactive, ai, build, render, vm, background | order between kinds |
| `min-gain` | seconds per GB | below it, no more memory is given |
| `lend` | `never`, `with-swap`, `always` | lending a guaranteed share |
| `unload-to-disk` | `never`, `rare`, `always` + write budget | saving a VM to disk |
| `aging` | seconds | how fast a waiting job rises |
| `user <name> <weight> <min MB>` | one per user | `server` profile |
| `notify` | `never`, `on-cut`, `always` | when the human is told |
| `cap <kind> <MB>` | vm, ramdisk... | room that kind may still grow into, kept out of the applications box |
| `yield-grace` | seconds | how long a job asked to yield has before the kernel stops it |
| `reserve <process> <MB>` | one per process | a process outside admit counted at its cap |
| `floor-mb`, `learn-first-mb` | MB | kept from today's file |

Kinds are detected by the OS (foreground window, service, VM, a job started through admit), never by name.

## 8. Attacks that hold (each one a test)
Fork bomb (one cap over the whole box) · tmpfs / `/dev/shm` leak (charged to the writer's cgroup, measured
2026-12-07) · GPU memory of a model (charged to the process) · a memory-mapped file (cache, reclaimed by the
kernel) · Linux kernel memory (charged by cgroup v2) · processes started before the sentinel (adopted) ·
elevated processes (the sentinel runs as a service) · two sessions (one box each) · a job that claims to yield
and does not (stopped by the kernel after a grace) · Linux without systemd (cgroup v2 directly) · no cgroups
(said at start: not guaranteed).

## 9. Declared holes
- Windows without swap: a leaking driver or service (the system reserve, no box holds the kernel). Swap closes it.
- A process born in the shell's tree is boxed when the kernel reports it (a job completion port): milliseconds.
  One born OUTSIDE that tree (task scheduler, a service starting a user program) is boxed at the next pressure
  event or sentinel start; until then only the system reserve stands between it and the limit.
- Windows today: a VM and a RAM disk are measured inside the system's part; `cap vm|ramdisk` reserves their
  room to grow. Moving them into boxes of their own waits for the operator's decisions (RAM disk backed by a
  process, a smaller WSL cap).
- macOS: the guarantee is the system's own (compressor + swap), admit only orders the jobs.
- The first run of an unseen program has no curve: it starts at `learn-first-mb`.

- Windows, several families: between a kernel warning and the re-split (the sentinel's thread wakes on the
  port), two families growing at once can pass the total by what they grew in that time. A lost warning or birth (the
  port does not guarantee delivery) is seen by the sentinel's own look at the boxes, every 15 s (`look_again`; until
  2026-12-23 only the low-memory event caught it, which never comes while the machine has room).

## 10. Cores: the same door, never a second one
A heavy job takes memory AND cores; two doors would be two ledgers, two locks and two judges that can disagree
(the memory door admits, the core door refuses, each holding what the other waits for). So the ONE door counts
both, under the same machine lock, in the same ledger line.
- **The count**: usable cores = the machine's logical cores (asked of the OS, never written) − `reserve-cores`
  (default 0: the weight below already gives the human the cores first, and a lone build given every core is
  never slower). A job declares the cores it keeps busy as a range
  (`cores: min..max`, a build's `-j`, a render's threads); it gets what fits between them, said to it in
  `ADMIT_CORES` and in every variable the caller names (`cores_vars`: `CARGO_BUILD_JOBS`, `OMP_NUM_THREADS`;
  admit knows no tool's name).
- **Rank decides, not order**: cores held by jobs of a LOWER priority never make a job wait. Cores are not
  memory: sharing them slows, it never freezes, so the more important job starts at once and the kernel gives it
  the cores first (its weight, below). A job waits only for cores held by jobs at least as important as itself.
- **The kernel weighs it, never caps it**: a weight by rank (Linux: the scope's `CPUWeight`; Windows: the job's
  priority class, IDLE / BELOW_NORMAL / NORMAL). ⚠️ No CPU quota or rate cap: a capped job is slower even on an
  idle machine (measured on builds, 2026-12-06). macOS: no weight from the door (declared), the caller's own
  priority only.
- **Undeclared = none**: a job or a ledger line without a core count (an older reader, a long-lived server)
  counts as no core. ⚠️ NEVER as every core: a long-lived undeclared job at least as important (an AI server that
  runs for hours, mostly idle) would make every build wait for its end while it may use no processor at all.
  Cores are not memory: guessing low only slows, the kernel weight still orders the work. A caller that keeps
  cores busy declares them.
- **A short grant is said**: a job started with fewer cores than it could use here (its `max`, or every usable core)
  writes `cores <granted> <asked>` in the report its caller named (`ADMIT_WAIT_REPORT`), so a bench that cuts it at a
  limit blames the machine, not the code. A full grant writes nothing. A caller that lowers its own job count before
  asking (forge, by free memory) says it with `granted_cores`: admit stays the report's only writer.
- **Refuse only the impossible**: a minimum above the usable cores, named with both numbers.
- **Nested = the parent's cores**: a request from a process that inherited `ADMIT_CORES` (it runs inside a door job:
  a test that starts builds, forge under WSL started by forge on Windows) gets at most those cores, never waits and
  is written without cores. ⚠️ Deciding it at the door would make it wait for cores its own parent holds: forever.
- **Nested = never its own ancestors' memory**: a request skips every ledger entry of its own process chain
  (`admit_decide::ancestors`, parents checked by start time, since Windows keeps a dead parent's id). Their ceiling
  already holds the request's memory; counting it would make a build started by a test under a door job wait for
  its own grandparent's room, forever (2026-12-17). Door test case 13.

Attacks closed here: a build with `-j` = every core beside a bench VM made every step of the bench miss its time
budget (2026-12-15, a static step 5.3 s for 4.5); the operator's answer then was « the door should also look at the
cores ». Two builds each taking all cores: the second gets what is left or waits for the first, never both at once.

## 11. Built, and what is not yet
Built and tested:
- admission by addition, kernel ceiling per job, relay by rank and yield, wait on kernel events, WSL units counted
  once, `--learn` (measured peak per name, never lowered, grown at the ceiling);
- the planner (`admit_decide::plan`): caps that fit, measured reserve, curves, `allocate`, `unload_choice`,
  `lend_allowed`, `sized_for_speed`, `Room`, `descendants`, `overdue`, profiles, closed policy keys;
- `admit sentinel`: Windows boxes holding every program of the user whose image is not in the OS's own directory,
  with what it started (`plan::boxed`), one box per job family sharing one total (`split_caps`); the shell, the
  sentinel and the door's own jobs never boxed (Windows' own pieces stay outside: attack "a full box freezes
  typing"), births boxed
  through the job completion port, low/high memory events, the cap re-planned at each event and never set under
  what the box holds (`Room`: attack "a sentinel starting on a big session fails every program at once");
  Linux `user.slice` cap + oomd + PSI; no systemd = said NOT GUARANTEED; `--plan`; service files;
- a job asked to give way and still running past `yield-grace` is stopped by the kernel (`enforce_yield`);
- `admit run --learn` keeps a time-per-memory curve per name and starts the job at the size that makes it
  fastest within the free room (`sized_for_speed`): memory that buys speed is taken, memory that buys nothing
  is not;
- profile `small`: one heavy job at a time (`admit run` waits, the refusal names it).
Tested on the real OS: the shell survives a full box (Windows); a capped slice holds its processes, a RAM file
system and a fork bomb together (Linux, root CI job). On a real 32 GB Windows desktop without a page file
(2026-12-09): 62 processes in 34 families boxed, the shell outside; a never seen program asking 9000 MB in
64 MB steps was stopped at ~3200 MB (the total's free room), the machine kept 10.9 GB free, the desktop
responded throughout. Families, the shell never boxed, and boxes found again after a restart are tests.

Decided for a Windows machine with a dynamic RAM disk and WSL (applying sections 3 and 6): the RAM disk is
kept (its growth comes from builds, already counted by their `beside_mb`), WSL keeps its hypervisor cap and
returns freed memory (`autoMemoryReclaim`, WSL's default `dropCache`): both live in the system's measured part,
re-measured at every memory event.

Not built yet (each one a task, none dropped):
1. Unload and reload by kind: an AI unloading its model, a VM saving its state (`unload-to-disk`, write budget).
2. Profiles acting on running work: `gamer`/`laptop` pausing background work while a full-screen foreground
   runs (needs the OS's foreground and power events), `notify` as a desktop notification, `user` weights on
   servers.
3. Linux without systemd: cgroup v2 written directly (today: said NOT GUARANTEED).
4. Tests on a disposable session for: processes started before the sentinel, elevated processes, two sessions.

Nested jobs (measured 2026-12-17): Windows runs a job at the LOWEST priority class of its job chain, so a rank-2 job started from inside a rank-1 build runs at BelowNormal (a hosted CI runner's own job kept rank 1 at Normal). The rank is a weight, never a promotion past the parent; the door test reads the class written in the job's OWN limits, never the effective class, which the jobs above decide.

## 12. A wait that is never blind (2026-12-17)
Paid: a build waited 25 minutes at the door while what held the room did nothing (a VM between two benches, a
disk image left in a RAM disk), and its claim kept a VM that fitted from starting. Every case below is automatic,
decided by the kernel's own counts (never a list of programs), and each one has a key to turn it off.

| Attack | Answer | Test |
|---|---|---|
| A job holds memory doing nothing (a VM between benches, a model nobody asks) | ANY job (its consent is never asked since 2026-12-20; `--stops-when-idle` only says « do not restart it ») that used under `idle-busy-pct` of one core over `idle-window-s` (job object accounting, scope `cpu.stat`, WSL unit `cpu.stat` in the same read as its memory) is asked to stop by ANY waiting request, whatever both ranks, idle ones first (a job whose time is unreadable on a turn, such as a Linux scope not made yet, is read again after one window: `idle_look`; a LEASE never works: judged on its window whoever holds it, and at once when no job works: `time_worked`, `nothing_lost`); its owner starts it again when needed (`admit run` exits 5) | `is_idle`, `idle_look`, `yield_plan`, door case 10 |
| A job holds memory forever (an endless server, a hung job, a job that never opted in to anything) | held past `hold-limit-s` (its ledger entry's age, written once at admission), it is asked to stop by ANY waiting request, busy or not, whatever both ranks (idle ones first, then overtime ones); no job is ever spared by name (`hold-exempt` and `idle-stop no` are refused: an exemption is the door open to bugs and misreadings); a job in use is protected by the `--needs` of the live job that uses it, a need held no longer than its holder's `hold-limit-s`, and a plan stops only the jobs the room needs | `nothing_holds_the_room_forever_without_its_consent`, `the_hold_limit_lives_in_the_machine_file_and_no_job_is_spared_by_name`, `a_plan_never_stops_a_job_the_room_does_not_need_and_a_need_expires_with_its_holder` |
| A job asked to give way that does not | past `yield-grace` the WAITING request stops it itself, through the kernel (job object, systemd scope), once; never a lease (its memory lives outside any process: only its release command gives it back) | `an_asked_job_is_stopped_past_its_grace_never_a_lease` |
| The owner of a job is gone: killed, panicked, its hold dropped (2027-01-01, Linux: `admit run` killed, its program lived on for minutes with 19 GB) | the job ends with its owner on the three systems, for ANY program that starts one: it is the door's own guarantee, never a care of its callers. Windows: the job object (KILL_ON_JOB_CLOSE). Unix: a keeper born with the job, before its program runs, reads a pipe only the owner keeps open; the kernel closes it, the keeper ends the scope (`cgroup.kill`) and the group. No keeper = no job. Known: stopping by hand the scope the OWNER lives in ends both at once | `tests/owner.rs`: `a_killed_owner_leaves_no_job_behind`, `a_dropped_hold_ends_the_job_and_all_it_started_never_its_owner` |
| The service that started a job is stopped (Linux: the job lives in its own scope, outside that service) | the scope is bound to the service (`BindsTo`, and `StopPropagatedFrom` for a restart, which `BindsTo` lets through: 2027-01-01, 31 GB of card memory held by a job whose service had been restarted): the job stops with it, its room is free at once (2026-12-22: a VM went on alone, the next one waited 600 s for its place) | `service_of`, `links_to`, `unit_in_property` (an escaped unit name, 2026-12-27), cli `stopping_the_service_stops_the_job_it_started` |
| The stopped job ignores SIGTERM (a model server still reading its file kept 14 GB for 45 s, 2027-01-01) | the scope says `TimeoutStopSec=5`: systemd kills it after 5 s | cli `stopping_the_service_stops_the_job_it_started`, whose job is deaf to SIGTERM |
| Stopping what the request itself needs | `needs` / `--needs NAME`: its LAST resort, asked only when stopping every other allowed job would not make room (2026-12-19: an absolute ban deadlocked the door 4 h, a build waiting for the room of its own idle zone) | `yield_plan`, `own_need_is_a_last_resort_never_a_deadlock` |
| A rule that leaves a request waiting while a plan exists | every allowed subset is tried by a brute-force oracle written from this contract: a plan exists = one is given, it makes room, never a needed job, own needs only without another plan | `a_waiting_request_gets_a_plan_whenever_one_exists` |
| A job that ends only after another, at the same rank (2026-12-19: a load probe of rank 1 ended only with its bench pass, whose build of rank 1 waited for the probe's room: 4 h) | the door cannot see that relation, so its OWNER declares it by rank: a job that ends only after another ranks STRICTLY below it, and a parent hands its own rank to what it waits for (the pass's build), never to every child (inheriting through the environment would raise the probe too: the same deadlock at equal ranks). Model-checked over every 3-job configuration on 1 and 2 units: `spec/Door.tla` (`assay model spec/Door.tla`, CI job `model`); each cause of that day alone deadlocks (`DoorEqualRank.cfg`, `DoorOwnBan.cfg`) | `assay model spec/Door.tla` |
| Stopping what ANOTHER live job needs (2026-12-17: a disk lease in use by its chain, asked by a build) | a job's needs are written beside its entry (`<entry>.needs`) and read by every waiting request: needed by any live job = never asked | `is_needed`, door case 12 |
| A lease whose release fails, ended all the same (its memory then held uncounted) | the release runs while the lease is held; a failure keeps it registered and declines the ask | `admit hold` |
| Memory held outside any process (a disk image in a RAM disk) | a LEASE (`admit hold --name N --mb M [--stops-when-idle] -- <release>`): counted as held, given back by its own release command when asked; the command is the owner's, never read from the shared ledger (admitted whatever the room: its memory is already taken, waiting frees nothing and leaves it uncounted) | door case 11, `a_lease_is_admitted_whatever_the_room_a_job_is_not` |
| A job started elevated under another logon (Windows Task Scheduler, the admin door) read as dead by a plain reader, its entry removed (2026-12-17: the fake PC disk's lease stopped being counted) | refused is not dead: a process the reader may not open is identified by its start in the OS's process list, read without opening it (`NtQuerySystemInformation`); unreadable too, it stays counted. Every mark (`yield`, `wsl`, `lease`, `needs`) dies with its entry, an orphan one is swept | `same_process`, `every_mark_dies_with_its_entry_and_an_orphan_mark_is_swept`, `the_process_list_reads_the_same_start_as_opening` |
| A live job's entry removed by a reader that misjudged its process (2026-12-17: the fake PC lease, entry gone 28 s after it was written, its process alive; Windows' audit named a plain `admit` reader) | nothing guessed: the JOB holds its entry's LIFE LOCK (Windows: the entry opened with delete access, sharing read only, the handle duplicated into the child, so no one can delete it; Unix: flock on a file made before the spawn, inherited by the child, renamed onto the entry), released by the kernel when the job ends. Never the owner: a caller keeps its hold after the child exits. Held = alive, whatever the pid says; free or unreadable = the pid's answer (an entry older than the lock). A waiting request's claim is locked the same way by the asker itself (let go for the instant of each rewrite: the rename is what wakes waiters); a job asked to yield trusts the asker while one of its claims is held | `entry_alive`, `a_claim_lives_as_long_as_its_asker_holds_its_life_lock`, `an_entry_lives_exactly_as_long_as_its_job_holds_its_life_lock`, `a_held_life_lock_is_alive_whatever_the_pid_says` |
| A claim nobody can satisfy blocks smaller requests | a request the door's own jobs cannot help (`door_cannot_help`) writes its claim `^<p>o`, counted by no one (backfill) | `a_claim_waiting_only_for_outside_memory_holds_back_no_one` |
| Two requests waiting on each other's claims | the same: a hopeless claim holds nothing; a claim the door can satisfy is held only against LESS important requests (no cycle by rank) | same |
| A running job stopped at its ceiling while memory is free (a build measured on a small change, then a full one: the whole run lost, started again with more) | its OWNER asks at each turn of its watch (`Hold::grow`: forge, `admit run --learn`; never a job sized by its declaration, a VM is full by design). Past three quarters of its ceiling it gets half as much again at most, out of what nobody holds: memory left, minus what every job may still take, minus every waiting claim of AT LEAST its priority, minus the floor; under an eighth to gain, nothing. Ledger first (`<entry>.grown`), then the box it lives in, then its own limit: never less counted than given. A job that takes gigabytes between two looks still fails at its ceiling and is started again | `a_step_never_takes_what_someone_else_was_promised` (brute force), door case 14, `a_job_raised_while_it_runs_never_takes_the_room_of_its_asker`, `spec/DoorGrow.cfg` |
| An endless wait | past `wait-limit-s` the waiter gives up, says so first, its claim goes; the holder keeps the room | `a_wait_gives_up_at_its_limit_and_keeps_nothing` |
| Memory given back reaches the machine seconds AFTER a job ends, and no kernel says so (2026-12-25: read once at the end, a VM waited 60 s for free room) | every wait for memory reads the machine again every `OUTSIDE_RECHECK`, whoever holds it; a wait for cores does not (the kernel says it) | `late_memory.rs` `memory_that_comes_back_without_a_word_is_seen_while_a_job_runs` |
| A job that runs inside WSL waits for memory its own Linux already freed (2026-12-23: a build ended, the VM starting in the same Linux waited 49 s; Linux hands freed pages back to Windows over about 30 s) | when it does not fit as Windows counts, what the WSL machine holds beyond what its Linux uses is counted as left for IT alone, never more than Linux says is free, than the job asks, than half the floor; unreadable = nothing added | `memory_linux_freed_counts_for_a_job_inside_it`, `the_credit_never_passes_its_bounds`, `only_a_job_inside_wsl_that_does_not_fit_counts_what_its_linux_freed` |
| A WSL shut down to make room was woken by the request it made room for (2026-12-28: `wsl.exe -d` starts a stopped distribution, 1.2 GB taken back while the request waited) | the door asks WSL which distributions are up BEFORE any question to one, and never asks a stopped one: it holds no unit and has freed nothing | tests `a_stopped_distribution_is_never_named`, `only_a_distribution_named_whole_on_a_line_is_up` |
| A silent wait | every `wait-report-s`, one line: what is asked, since when, who holds the room | `a_long_wait_says_what_it_waits_for` |
| A job busy at first then idle | the window restarts at each busy reading: idle means quiet over the LAST window | `is_idle` |

Older readers: `^<p>i` is no rank to them, so the job counts whole and is never asked (the safe direction); a
`^<p>o` claim is dropped by them (it held nothing anyway).
