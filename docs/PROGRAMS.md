# Programs: the `.map` package, the program manager and the app runtime

A *program* is a Metallium Program Package (`.map`): one file with a manifest and the programs it runs. The *program manager*
(`progmgr`, `programs/src/bin/progmgr.rs`) installs packages, starts their *abilities* with exactly the rights the manifest
asks for, tells them when they move between foreground and background, and restarts one that crashes. Nothing here is in
the kernel: `progmgr` is an ordinary program that holds the spawn capability, and a program is an ordinary PIE ELF program
built with the `programs` crate.

## The package (`libs/metallium-map`, `tools/mkmap.py`)
Header (32 bytes: magic `METALMAP`, version 1, manifest length, file count, table length, CRC-32 of the rest), manifest,
file table, data. `Package::parse` checks sizes, the checksum, the manifest, that every path is a plain relative path
inside the package, and that every ability's entry is an ELF file. A signed package is at most 12 MiB, an unsigned one 4 MiB, with at most 64 files. (In a session the manager reads a whole package into its 8 MiB heap, `MANAGER_HEAP_PAGES` in `sessiond`: a package of more than a few MiB needs that raised, together with the session service's budget, which pays for the manager's heap and the session's pages.) It never panics (unit-tested, including every
single-byte corruption and every truncation of a package). `tools/mkmap.py` builds the packages in
`programs/packages/<id>.manifest`; `make map-check` has the Rust parser check what the Python tool built.

Manifest (`key = value`, `#` comments): `id` (1-16 of `a-z 0-9 _ - .`), `name`, `version`, `unsigned`, `heap_pages`
(1-16384, default 128), `threads` (0-8), `quota` (1-1024: the files and directories the program's own directory may hold, default 12), `class` (interactive/background/heavy), `permission` (`files`, `network`,
repeatable; `display` gives the program the display endpoint (slot 2; for a window system to use); `allfiles` gives the whole file system instead of the program's own directory (for programs that browse the whole disk); `shell` makes the program a shell client: the program manager gives it its control endpoint as slot 3; `spawn` lets the program start programs of its own, see *Starting programs* below), `spawn_pages` (with `spawn`: pages it may hand down to the programs it starts, 1-16384, default 4096), `ability = NAME ui|service bin/PROGRAM` (repeatable, up to 8).

More permissions: `notifications`, `camera`, `media` (the shared media folder), `tasks`, `location`, `microphone`, `contacts` (see *Asking the user*). More keys: `role` (`desktop`, `launcher`, `lockscreen`, `settings`, `picker`), `provides` / `uses` (services), `handles` / `sends` (intents), `task_seconds`, `default_locale`; each has its section below or in `libs/metallium-map`.

## Signing and trust (`libs/metallium-ed25519`)
A package may carry a signature block (72 bytes at the end: a key id and an Ed25519 signature of every byte before it). The system
decides whom to trust with two files of the read-only system image: `/system/etc/program-keys` (`name = <64 hex digits>`, one line per
trusted public key) and `/system/etc/program-policy` (`allow_unsigned = false`). `metallium_map::check` accepts a package only if it is
signed by a trusted key and the signature verifies, or, in developer mode (`allow_unsigned = true`), if it is unsigned *and* its
manifest says `unsigned = true`. A missing trust store trusts nobody and an unreadable policy is the strict one. The manager
checks at install *and again at every start* (the copy in `/data/programs` is on a writable partition).

`libs/metallium-ed25519` is SHA-512 and Ed25519 verification, written from FIPS 180-4 and RFC 8032 with no heap and no `unsafe`. Its
constants are generated from their definitions; it is tested against RFC 8032 vectors 1 and 2, signatures made by Python's
`cryptography` package, a check that `[L]B` is the identity, and that every changed byte of a signature, key or message is
refused (it is not constant time: verification handles only public data). `tools/mkmap.py` signs with `tools/keys/dev.seed`;
`rogue.seed` is a key the image does not trust. Both are public test keys.

## Installing
Packages of the system image are in `/system/usr/programs/<id>.map`. `INSTALL` checks one (structure, then trust) and copies it to
`/data/programs/<id>.map` (the data partition holds few files, so a package is one file, not a directory tree); the manager
re-reads `/data/programs` when it starts. The package's id must equal its file name. `UNINSTALL` refuses while an ability runs.

**A child's account.** The administrator chooses per child (Settings > Child accounts) whether it may use Developer options, install from storage or over USB, show its
files to a computer and uninstall apps, and which apps it may start. App permissions are always the account's own to change. All but the apps start switched off. The session service keeps this (`/data/limits`, which no
program reaches) and hands it to the child's manager when it signs in, so a change applies at the next sign-in. The manager refuses the install, uninstall or start
(status 18), leaves blocked apps out of the launcher's list and the installed list (Settings > Apps), and tells the session service which apps there are (`MGR_APPS`), for the administrator's switches. USB
control is off while a child is in who may neither use Developer options nor install over USB.

**Sideloading.** `SIDELOAD` installs a package the system does not come with, from `/data/programs/incoming/<id>.map`, as a copy in the user's `/data/programs`: it stays
over restarts, for that user. It is checked as any install (structure, id, signature) and refused if the system image has a program of that id, if the manifest claims a
system role (`shell`, `admin`, `allfiles`, `role = ...`), if it runs, or if the installed copy has another signer. No newer version is asked for, so a developer can
put the same version in again. The package arrives through the debugging port of a board's developer build (`user/src/programs.rs`, `DevPush`); `cargo metallium
install` sends it.

**From internal storage.** Settings (Apps > Install from storage) installs a `.map` the user copied into internal storage: the media folder and the folders in it, at most
32 files of at most 4 MiB. The manager does the looking and the installing (`STORAGE_SCAN` 76, `STORAGE_TEXT` 77, `STORAGE_INFO` 78, `STORAGE_INSTALL` 79 on the control
endpoint; `ctl::storage_packages`), with the same checks as `SIDELOAD`, whatever the file is called. A file changed since it was shown is refused. The file stays.

## What an ability gets
Started from the package's bytes with `Command::image`, with: the heap limit, scheduling class and thread count of the
manifest; file-system access only with `permission = files`, and then confined to the program's own directory (below); network only with `permission = network`; slot 0, a
read-only *board* page; slot 1, a send capability to the manager's *program endpoint*. No control endpoint, and no spawn
capability unless the manifest says `permission = spawn` (below). The control endpoint (install/start/stop) is a different endpoint: only its holders can use it, and the program
endpoint refuses everything except `save`. The `probe` sample checks all of this from inside a program.

## Starting programs (`permission = spawn`)
A program that runs other programs (a terminal running command-line programs) declares `permission = spawn`. The manager then gives it:

| Slot | Capability | Rights |
|---|---|---|
| 5 | endpoint factory | create endpoints (for its children's consoles); not the right to pass it on |
| 6 | spawn | start programs; **with file access only if the program has `allfiles`**, with network only if it has `network`; not the right to pass it on |

and a budget of `spawn_pages` (default 4096) to hand down, taken from the manager's own. These are the slots `metallium-programs`' `Command`
uses, so `Command::new("ls").spawn()` works in such a program as it is. The rules:
* **Children never get more than their parent.** File access for a child needs `allfiles`, not `files`: a child started with file access
  gets a new file session that is *not* confined to the parent's directory (confinement belongs to one session, see `docs/ABI.md`
  `SCOPE`), so a confined program handing one out would escape its directory. A `files`-only program with `spawn` starts programs without
  file access. Network for a child needs `network`.
* **No grandchildren.** Neither capability carries the grant right, so the programs it starts cannot start programs of their own.
* **They are its children.** It may `WAIT` for and `KILL` them, and they end when it ends (stopped, crashed or uninstalled).
* A program may have at most 32 programs at a time (`docs/ABI.md`, *Memory limits*).

The OS console (role 13) is not a program and keeps its own spawn capability (slot 8). A desktop's shells should declare `spawn`
rather than rely on that (`docs/DESKTOP-INTERFACE.md`).

## Private storage
A program with `permission = files` has its own directory, `/data/programdata/<id>`, and for the program **that directory is `/data`**: the VFS
rewrites its paths after refusing `..`, so it cannot name another program's data, the manager's packages or anything else on the data
partition; `/system` stays readable and read-only. The directory is made when the program first starts and removed when it is
uninstalled. A program may have at most `quota` files and directories in it (default 12, at most 1024). A file holds at most 256 MiB. The manager asks
the VFS to confine the program *after the program is loaded and before it runs its first instruction* (`Command::scope`,
`metallium_loader::spawn_with`, VFS `SCOPE`, see `docs/ABI.md`), and the VFS accepts that request only from the program's parent. The `fsprog`
sample checks all of it from inside two programs with the same code.

## Lifecycle (`programs/src/ability.rs`)
`impl Ability` (the SDK above is the layer meant for applications) with `on_create(restored)`, `on_foreground`, `on_background`, `on_destroy`, `on_tick`; declare with
`ability!("name", |ctx| value)`. The manager writes the state into the program's board entry and wakes it with `WAKE_WORD`;
the ability sleeps on the entry's sequence word (`WAIT_WORD` with the tick interval as timeout), so nothing polls between
changes. A UI ability starts in the foreground; a service ability has no foreground or background. `STOP` sets the
state to *destroying*; the ability runs `on_destroy` and returns; one that has not left after 50 ticks is killed.

## The application SDK (`programs/src/app.rs`)
Applications that do not want the board and the raw calls implement `UIAbility` (interactive: `on_create`, `on_foreground`, `on_background`, `on_destroy`, `on_tick`) or `ServiceAbility` (no foreground/background) and declare themselves with `metallium_app!(Type)` / `metallium_service!(Type)` (or `(Type, |c| expression)` to build the value from the start-up `Ctx`). Every callback gets an `&AppContext`:
`identity()` (the package id and board entry), `lifecycle()` (`State`), `api_level()`, `storage()` (named blobs in the program's private `/data`: `load`, `save`, `remove`, `list`, `flush`; names are letters, digits, `.`, `_`, `-`, at most 48, never starting with a dot), `preferences()` (`get`, `set`, `remove`: `key=value` lines in the blob `preferences`), and `save_state(a, b)` / `restored_state()` (the two words the manager keeps for the next instance after a crash). Storage and preferences need `permission = files`. The example is `programs/src/bin/notes.rs` (package `notes`), checked by `progctl`. Windows and network come with the services behind them; services, intents, notifications and background tasks have their own sections below (docs: the runtime plan); `AppContext` only has what is backed by something today. `API_LEVEL` is 1 (`docs/ABI.md`, *Compatibility contracts*).

### Async tasks (`programs/src/async_rt.rs`)
`ctx.spawn(future)` (or `async_rt::spawn`) starts a task that runs on the application's own thread between the callbacks; `.await` a `JoinHandle` for its output. Futures need not be `Send`; only wakers may be used from other threads. `async_rt::sleep(ticks)`, `timeout(ticks, future)` (`Err(Elapsed)`) and `yield_now()` are the building blocks, `block_on(future)` runs a future to its end in a program that is not an ability. The ability loop runs the ready tasks before every sleep and sleeps until the next timer, the next `on_tick` or a lifecycle change from the manager, whichever is first, so an application with nothing to do does not run (the `ticker` sample's test counts polls). A wake from another thread that lands just before the sleep begins is noticed at the latest one `tick_interval` later; wakes from the application's own thread are immediate. To wait for something without blocking the thread, `.await` `async_rt::call` (an IPC reply), `async_rt::recv` (a request on an endpoint) or `wait_until` (a condition).

### Suspend, resume and saved state
A background UI ability can be suspended (`progctl suspend ID`, `resume ID`): `on_suspend` runs, then nothing: no `on_tick`, no async task, the loop sleeps until the manager changes the state; `on_resume` runs when it is brought back (into the background, or straight into the foreground, where `on_foreground` follows). After `on_suspend` the runtime tells the manager (op 20), and the manager has the kernel **freeze** the program (`FREEZE`, `docs/ABI.md`): none of its threads is scheduled, however it behaves, until the manager resumes (or stops, or kills) it; timers and replies still complete underneath, so it goes on where it was. The manager needs the `R_FREEZE` right of the admin capability (the console session gives it); without it suspension stays cooperative. **Reclaim:** a frozen program's pages can be pushed into the kernel's compressed store (`FREEZE` with `on` = 2, which refuses a program that is not frozen; from there the pager may write them to disk) and come back by themselves when it runs again. The manager does it when free memory falls under 20 % of the machine's (checked every 50 ticks, `LOW_MEMORY_PERCENT`), or on request (`progctl reclaim ID`, control op 21). A manager may freeze and reclaim only the programs it started; a session's manager gets just the `R_FREEZE` right of the admin capability from the session service (`sessiond`), so one user's manager cannot touch another's programs. Applications written for the SDK also get state restoration: `UIAbility::save_state` / `ServiceAbility::save_state` return the bytes to keep (asked when the application goes to the background, is suspended and ends), the runtime writes them to the reserved blob `_state` of the program's private directory (names starting with `_` are the runtime's; `Storage` refuses them and does not list them), and `restore_state` gets them right after `on_create` of the next instance, whether it follows a clean stop or a crash that came after a save point. The state is bounded, versioned and checksummed: the blob is `MST1`, version, length, checksum, bytes; at most 64 KiB (`STATE_MAX`; a bigger state is refused and the previous one stays); a damaged blob is dropped; the version is the application's `state_version()` (default 1) and older state goes to `restore_state_from(version, bytes)`, which drops it unless the application converts it. An application does not wait for `on_destroy`: `ctx.checkpoint()` writes the state right after the current callback (unchanged state is not written again), and `ctx.start()` says whether this instance is `Fresh`, `AfterCrash` or a `Relaunch` after an intended stop. The two words of `AppContext::save_state` (kept by the manager) remain for what must survive a crash without a save point.

## Developer tooling (`tools/cargo-metallium`)
A step-by-step first app is in the [developer portal](https://github.com/MetalliumOS/.github/tree/main/developers#readme).

`cargo metallium new NAME [--service]` makes an application crate (an app with a window, using the toolkit of the desktop checkout next to this one, or `$METALLIUM_DESKTOP_DIR`; without that checkout, or with `--service`, one without a window; an SDK application: `metallium_app!` / `metallium_service!`, a manifest in `packages/`, a `build.rs` that links with the OS checkout's `link-pie.ld`); `cargo metallium build [--fp]` builds it position independent for aarch64 (`--fp`: hardware floating point), puts `bin/ID.pie`, `packages/ID.manifest` and a `defaults` file in `target/metallium/pkg` (the directory `METALLIUM_EXTRA_PACKAGES` takes) and the signed package in `target/metallium/maps/ID.map`; `cargo metallium check` runs the system's own package reader (`metallium-map`'s `mapinfo`) over the packages; `info` says which OS checkout and key are used. The OS checkout is the one the tool is in, or `$METALLIUM_OS_DIR`; packages are signed with its dev key (`tools/keys/dev.seed`), which the image trusts. Run it directly (`tools/cargo-metallium build`) or put it on `PATH` and use `cargo metallium ...`.

To run it with the desktop: `make run-window DESKTOP=../Metallium-window-service APPS=<crate>/target/metallium/pkg` (installed, not started at boot). Without a desktop, `METALLIUM_EXTRA_PACKAGES=<crate>/target/metallium/pkg` puts it in the image's `/programs`, installed and started by default. `cargo metallium install [FILE.map]` sideloads an app onto a running phone (see *Installing*). For development of the system's own programs, a platform may give the conductor a buffer its host pushes packages into (slot 31, `user/src/programs.rs`, `DevPush`; a board's debugging builds, such as the phone's `FAJITA_USB_PUSH`): the package replaces a system program for the logged-in session until the manager next starts (a `.dev` note beside the copy), and the manager restarts the program from it. Checked end to end: a crate made by `cargo metallium new`, built outside this tree and put in an image with `METALLIUM_EXTRA_PACKAGES`, is installed and started by the manager at boot (`defaults`: `ID autostart  # smoke`), comes to the foreground, writes its `started` blob to its private directory and runs without a crash; `progctl` checks exactly that for every default program marked `# smoke` (nothing is checked, and nothing fails, in an image without such programs). To repeat it: `cargo metallium new hello2 && cd hello2 && cargo metallium build`, then `METALLIUM_EXTRA_PACKAGES=$PWD/target/metallium/pkg make DISK=/tmp/x.img kernel disk` and the QEMU suite's program-manager group.

## The service registry (`programs/src/services.rs`, in `progmgr`)
A program that offers a service says so in its manifest, `provides = NAME VERSION` (up to 4); one that wants to use a service says `uses = NAME MINIMUM-VERSION` (up to 8). Names are manifest identifiers, versions 1..=65535. The registry is the program manager's, and it hands out authority only along those declarations:
* **Providing.** A provider is given an endpoint factory (and nothing else of `permission = spawn`), makes the endpoint itself (`ctx.services().provide("name")`), grants the manager a copy that can send and pass on but not receive, and registers it. The manager does not take the slot number on trust (its own table also holds its control endpoint and more): it asks the kernel what the slot holds (an endpoint, with exactly send+grant) and who made it (the provider), through the admin capability it is given (`SYSINFO` pages 10 and 12). Anything else is refused (`progctl`'s `badsvc` tries every slot, and a copy with the receive right). A registration replaces the earlier one of the same name; when the provider ends, the registry forgets it and lets go of its copy.
* **Using.** `ctx.services().connect("name", min_version)` asks the manager (op 19 on the program endpoint, `w0 = 19 | min << 16`, `w1`/`w2` the name): refused (4) unless the program's manifest declares `uses` for it; unavailable (10) when nobody provides it; version (11, `w2` = the provider's) when the provider is older than the declaration or the request; otherwise the manager grants a **send-only** copy of the provider's endpoint into the caller's first free slot (`[0, slot, provider version]`). Only a program's main task may ask. The kernel enforces the rest: the client cannot receive on the endpoint, pass it on or name a service it did not declare.
* **Reconnection.** A `ServiceClient` call (`call`, or `call_async` through the executor's ring) that finds the provider gone (`-4`, or its slot revoked) lets go of the dead slot, asks the registry again once and retries; with no provider running the call answers `ServiceError::Unavailable`/`Dead` and the next call tries again.
* **Wire protocol of a service** is its own (three words in, three out); the registry checks names and versions only. Not here yet: the user's permission policy over services (like `permission` bits), an interface description language, services started on demand, and a registry that survives a restart of the manager.
Samples and tests: `echod` (provides `echo 1`), `echoc` (uses it, keeps calling, finds a restarted provider again), `notes` (declared nothing: refused), `badsvc` (cheats: refused); `progctl` checks all of it.

## Intents and notifications (`programs/src/intents.rs`, `notifications.rs`, `msg.rs`, in `progmgr`; runtime phase 4)
Programs talk to each other and to the user through the manager, along what their manifests declare.

**Manifest.** `sends = ACTION` (up to 8: the program may send that action to others), `handles = ACTION ABILITY` (up to 8: that ability of this program receives the action; the ability must exist), `permission = notifications`. Actions are manifest identifiers of up to 32 bytes (`share`, `view`, `com.example.open`).

**Messages are built over several calls**, since an endpoint carries three words: `BEGIN` (22) starts a draft for the calling task (16 drafts system-wide), `PART` (23, `w0 = 23 | field << 8 | chunk << 16`, `w1`/`w2` = 16 bytes) fills a field (action 32 bytes, target 16, data 96, title 32, text 96, two numbers), and the last call (`INTENT_SEND` 24, `NOTIFY_POST` 26) uses it. A field over its limit, a chunk that does not exist or a draft that is not there answers INVALID (14); drafts die with their task. The SDK does all this: `ctx.intents().send(&Intent::new("view").to("inbox").data("..").extras(a, b).foreground(true))`.

**Intents.** The sender must have declared the action in `sends` (or send to its own program, or be the shell); this is checked *before* anything about receivers is revealed, so a program learns nothing about who handles what. The receiver must have declared `handles`, and the ability named there is the one that gets it; `to(program)` picks the program, otherwise the first that handles the action. A program that is not running is started (`Sent { started: true }`), a suspended one is resumed (the kernel lets its threads run again), and with `foreground(true)` it is brought to the foreground before the intent arrives. Delivery is one at a time through a **mailbox** in the board page (`MAIL_BASE + entry * 224`, written by the manager only, read-only to programs); the entry's word at offset 28 counts intents, the ability reads the mailbox when it moved, calls `on_intent`, and acknowledges (op 25). Up to 8 intents wait per ability (more: BUSY 13); one that is not acknowledged within 5 s is dropped. The sender's name in `intent.from` is the manager's, `shell` for a client of the control endpoint (those need no declaration). Errors: 4 refused, 12 no handler, 13 busy, 14 invalid.

**Notifications.** `ctx.notifications().post(&Notification::new(id, "title").text("..").priority(..).ongoing(..).on_tap("action", "data"))`: the same id replaces; the tap action must be one the posting program itself handles (refused otherwise: a notification is no way to send someone else's intents). Without `permission = notifications` the post is refused (4); a user-blocked program gets BLOCKED (15). One program may have 8, the board holds 21: a new one over a limit replaces the oldest that is not ongoing (BUSY if all are ongoing). *Ongoing* notifications cannot be dismissed and go when the posting instance ends; the others stay until dismissed, cancelled, blocked or the program is uninstalled.

**The shade.** A program with `permission = shell` (and not `admin`: slot 4 is the revoke capability's) finds a second read-only page, the *notification board*, in slot 4 (`Shade::attach()`): a sequence number (odd while the manager writes), a count and 192-byte records, newest first within a priority, most important first. `Shade::snapshot()` takes a consistent copy and `Shade::wait(seen, ticks)` sleeps until it changes. Through the control endpoint it calls `dismiss` (28), `tap` (29: sends the notification's intent from the shell with the foreground, or brings the poster to the front if there is none; the notification goes unless ongoing) and `block` (30: removes an application's notifications and refuses new ones; kept in `/data/notifications.blocked`), and sends intents (22-24).

Samples and tests: `inbox` (handles intents), `intsend` (sends them, with the outcome of every refusal), `badmsg` (abuses the raw calls), `notifier` (posts), `shadecheck` (reads the board as a shade); `progctl` checks delivery, ordering, flow control, resume-with-foreground, shell intents, all the notification limits, dismiss/tap/block, ongoing cleanup and uninstall.

Not done yet: notifications and the block list's other half (per-channel settings), grouping, reply actions, notifications that survive a restart of the manager, intents that return a result, a chooser when several programs handle an action.

## Background tasks (`programs/src/tasks.rs`, in `progmgr`; runtime phase 4)

**Manifest.** `ability = NAME task ENTRY` declares a *task ability*: short work without a window that the manager runs on a schedule. A package with one must say `permission = tasks`; `task_seconds = N` (1 to 30, default 30) is how long one run may last. A task ability cannot be the package's first ability (a plain start runs that one) and cannot be named by `handles` (no intent starts a task).

**Scheduling.** Any running ability of the program calls `ctx.tasks().schedule(&Schedule::once(id, "fetch", after))` or `Schedule::every(id, "fetch", interval)` (`.first_after(s)` moves the first run), and `cancel(id)`. `Schedule::at(id, ability, unix_secs)` runs once at a wall-clock time (an alarm; it needs the clock to be set). On the wire it is `TASK_SCHEDULE` (40, program endpoint: `w0 = 40 | id << 8 | after << 16 | every << 40`, 24 bits of seconds each, the ability's name in `w1`/`w2`) and `TASK_CANCEL` (41). The manager refuses (4) a program without `permission = tasks` or whose tasks the user has switched off, answers no ability (2) for a name that is not one of its task abilities, invalid (14) for an interval under 60 s, and busy (13) for a fifth schedule; the same id replaces. Schedules are kept in `/data/tasks.sched` (with the Unix time they are due when the clock is set) and come back when the manager starts; what came due meanwhile runs soon.

**Running.** When a schedule comes due the manager starts the task ability in the background scheduling class (whatever the manifest's `class`), with the schedule's id as its second argument (`TaskRun::id`; 0 when started by hand). `TaskAbility::run` is called at the start and every `tick_interval()` until it returns `Step::Done`; then the task ends. At `task_seconds` the manager stops it: `on_cancel` runs, and a task that does not leave within half a second is killed. A run that is due while the same task still runs is skipped; at most two tasks of all programs run at once (a due one waits for a turn); a task that crashes is not restarted until its next due time. A schedule remembers its runs and what became of the last one (`LAST_DONE`, `LAST_TIMED_OUT`, `LAST_CRASHED`, `LAST_SKIPPED`, `LAST_CANCELLED`). The shell's ordinary start (op 3) refuses a task ability: only the scheduler, which keeps the time limit, starts one.

**The user's control.** Bit 7 of a program's stored policy (op 14) switches its tasks off: nothing of it is scheduled or run, and a run that is going on is stopped. `POLICY_GET` reports `permission = tasks` as declared bit 7. Uninstalling a program drops its schedules.

**Control endpoint.** `TASK_LIST` (42: the program name of schedule `w1`), `TASK_INFO` (43: `[OK, ability | id << 8 | last << 16 | runs << 24, seconds until due | interval << 32]`) and `TASK_RUN` (44: run a program's task ability now, under the same rules).

Sample and tests: `syncer` (a UI ability that schedules, and the task abilities `fetch` and `slow` in `syncjob`); `progctl` checks the refusals, a one-time run with its schedule id, the time limit and `on_cancel`, the kept schedule file, the refused plain start, a run by hand, the user's switch and uninstall; `badmsg` checks that a program without the permission is refused.

Not done yet: conditions on a run (network, charging, idle), batching runs to save power, a window of tolerance for the due time, and a Settings page for the switch.

## Resources and localisation (`programs/src/resources.rs`, `libs/metallium-map/src/l10n.rs`, in `progmgr`; runtime phase 4)

**In the package.** Everything under `res/` is a resource (at most 256 KiB together; bigger data can live elsewhere in the package, it is just not handed over this way). `res/strings.txt` holds the default strings, in the language the manifest names with `default_locale` (default `en`); `res/strings/<locale>.txt` holds a translation; `res/l10n/<locale>/<path>` is a translated version of the asset `res/<path>`. Strings files are `key = value` lines (keys `[a-z0-9_.-]`, `#` starts a comment only at the start of a line, escapes `\n`, `\t`, `\\`, `\s`), placeholders are `{name}`, plural forms are `key.one`, `key.few`, `key.many`, `key.other` (and `zero`, `two`). A locale is a tag like `de`, `de-CH`, `zh-Hant-TW`. A package whose strings do not parse, or that names a locale badly, is refused at install (`BadResource`). `tools/mkmap.py` packs `programs/packages/<id>.res/` as `res/`.

**The bundle.** When the manager starts a program it makes one shared memory object for it (shared by all its instances, freed when the last one ends): a header with the user's languages and the package's default language, then a table of its resources and their bytes. It is granted map-only into slot 28 after the program is loaded and before its first instruction (`Command::give` past slot 7; see the slot table in `docs/ABI.md`); the SDK maps it on first use and reads strings and assets in place.

**Lookup.** `ctx.resources()`: `string(key)` (the key itself when missing), `get(key)`, `format(key, &[("name", "Ana")])`, `plural(key, n)` (the category by the CLDR rules of the language the string is written in, `{n}` written as the user's locale writes numbers), `number(value, decimals)`, `asset(path)`, `locales()`, `locale()`. The user's list `de-CH,fr` becomes the chain `de-CH`, `de`, `fr`, then the defaults. Plural rules cover English-like languages, French and Portuguese, the East Slavic and Western Balkan languages, Polish, Czech and Slovak, Arabic and the languages without plural forms; number separators cover the common locales (`de-CH` writes `1’234’567.5`).

**The user's languages.** Kept in `/data/locale` (`en` when missing). A shell client sets them with `BEGIN`, the list in the data field and `LOCALE_SET` (45, control endpoint; 14 when the list is not valid; `resources::set_locales_through`, `prog locale de-CH,fr`). The manager rewrites the header of every bundle under a seqlock and wakes every running ability; the ability runtime notices the new sequence number and calls `on_locale_changed` (UIAbility and ServiceAbility).

Sample and tests: `polyglot` (strings in English, German, Swiss German, French and Russian, a translated asset) and the fixture `badres`; `progctl` checks the refused package, the default strings, the switch to `de-CH,fr` with the fallback chain, Russian plural forms, and that an invalid list is refused; the host tests of `metallium-map` cover tags, chains, the strings format, plural rules, numbers and the bundle.

Not done yet: dates and times, right-to-left layout, the system's own strings (SystemUI, Settings), a language page in Settings, resources for screen densities.

## Apps on the screen (`apps.rs`, in `progmgr` and the window service)

**One app in front.** An *app* is a program with windows (`permission = display`) that is none of the system's own (the desktop, the launcher, the lock screen). Of the apps' UI abilities in the foreground, one is *in front*: the one that came to the foreground last (it was started, brought to the foreground by the shell or an intent with `foreground`, or by the launcher). The one in front before it goes to the background by itself (it hears `on_background`). The manager tells the window service which task is in front (`MGR_SET_FRONT`, 98, on the display endpoint; 0 for none), and the window service shows only that program's app windows; with none in front the home screen shows. An app cannot put itself in front through the window service (its `FOCUS` raises it only among its own windows). Headless UI abilities (no `display`) are not apps: any number of them may be in the foreground, as before.

**Control endpoint.** `HOME` (50): the app in front goes to the background (SystemUI's home button; `ctl::home()` for a shell client). `FRONT` (55): `[OK, id, id]` of the program in front, `E_STATE` when none is.

**Recents.** `RECENT_AT` (56, launcher and desktop only): the `w1`-th running app, the one in front last first, then the ones that never were: `[OK, task, n]` (`n` its place in `APP_AT`'s order; the task names it to the window service). `APP_CLOSE` (57, the same): end the app as `STOP` does. In the SDK: `apps::recent()` (id, name, task) and `apps::close(id)`. `APP_REMOVE` (73, the same) uninstalls an app that does not run, data and all, or with `w0` bit 8 only says whether it may be (the system's own may not): `apps::remove(id)`, `apps::removable(id)`. `APP_WIDGET` (74, the same) answers what the app's `res/widget` asks of its tile (see *A tile's size*). The home screen's long press on an app offers to pin or unpin it, uninstall it, edit the home screen, and "permissions": an `app.settings` intent to Settings with the app's id, which opens that app's page.

**Program endpoint.** `TO_BACK` (51): the caller's own UI ability goes to the background (`ctx.move_to_background()`; the window SDK does this when the user goes back from an app's last screen). For the launcher and the desktop only (others get `E_REFUSED`): `APP_AT` (52, `w1 = n`) the n-th installed app (`[OK, id, id]`, `E_NOAPP` past the end; in the order of installation), `APP_NAME` (54) its manifest name (16 bytes at most), `APP_ICON` (72) its icon file, 16 bytes a call (see *An app's icon*; SDK `apps::icon(id)`), `APP_LAUNCH` (53) starts its first UI ability, or brings it to the front when it runs (also out of suspension). In the SDK: `ctx.apps().list()` and `ctx.apps().launch(id)` (`apps::list`/`apps::launch` without a context).

**Windows.** `metallium_window::os::app::open(ctx, title, view)` gives an application its main window (in Metallium-window-service): the view draws for the size it is given, and hears touches, keys and back; the window is drawn when it first shows, when its size changes, when the view says a touch or key changed it, and when the app calls `invalidate()`, never while it is hidden. Back goes to `View::back` first; when that returns false the app goes to the background. **Pull down to refresh** is the system's, the same in every app, and needs no code but `View::refresh` (load again what is shown): the page under its title (`Frame::title`), parts that scroll included, follows the finger a way and springs back, and the window service moves the drawn picture, so nothing is drawn again meanwhile. It does not start over a part scrolled away from its top, while typing or in full screen; a view that uses downward drags itself returns false from `View::can_refresh`; a page with a surface showing through it (`Frame::see_through`) does not move. The window is the whole screen, a flat black page in the system's look; what the system calls *Magic* (the wallpaper: two colours in soft pools, drifting, drawn by the window service) shows through the controls that are on or pressed, and through headings' letters. The shell's bars lie over it, and the app is told their heights. **The screen goes off** (and the session locks) after the timeout set in Settings with nobody touching it, and with the power key; nothing is drawn meanwhile, so frames are not answered until it comes back. Showing a surface (a video, a viewfinder) keeps it on. **Moving between pages:** call `AppWindow::transition` (`Forward`, or `Rise` for a dialog) where the view changes page; the window service animates it, and back does so by itself. Do not animate pages with `View::animating`. Apps draw in the system's look with `metallium_window::ui`: the look (theme) is the window service's and is read at run time, so a new look reaches every app without a new build. The controls' drawing is shared too: the program manager has the loader put the toolkit image (the `uikit` package) into every program with windows, so a change of a control's shape needs only that package (`docs/ABI.md`, Metallium-window-service's README). **There is no accent color:** what matters most on a screen is Magic. `Tone::Accent` is that button, `Frame::magic_ink` gives the colour for text or symbols you draw yourself into `Frame::list` so that the wallpaper shows through their shapes, and `Theme` has no accent or tint strength. A blit of the picture `proto::MAGIC_IMAGE` is not drawn from pixels: the window is left open to the wallpaper in the part of the screen the blit covers. **A hue** is picked with `Frame::hue_slider` (0 to 100, `ui::slider_value`). **A picture to pick** is `Frame::picture_choice(r, image, chosen, pressed)`: a picture of the window's own, framed when chosen. **A slider that moves** (a track playing, or one dragged) is `Frame::slider_fine` with `ui::slider_value_fine` (0 to 10 000), so it goes by the pixel; `Frame::slider` is for a setting of 0 to 100. Redraw it from `View::pointer` on `Phase::Move` to have it follow the finger. SystemUI's navigation bar (back, home, recents) sends home (`HOME`) and back (the window service's `BACK`, which sends the app in front a `CLOSE`).

Tests (`progctl`, with a stand-in for the window service on the display endpoint that records what the manager tells it): an app that starts is in front and the window service is told its task; a second one goes in front and the first goes to the background; bringing the first back; `HOME`; an intent with `foreground` and an app that leaves by itself; the launcher's list (apps only, not itself or headless programs) and launch; recents' order and tasks, and closing an app; an app may not list apps; the app in front ending. Samples: `wina`, `winb` (`winapp`), `lnch`; the window service's own sample is its Calculator.

SystemUI's recents (the navigation bar's button, or a swipe up from the bar; nothing happens with no app open) shows the running apps as a row of cards: sideways moves between them, a tap on a card brings its app back, a card pushed up closes its app.

Not done yet: more than one window an app, and split screen.

## Package updates and rollback (`libs/metallium-map/src/update.rs`, in `progmgr`; runtime phase 4)

**Updating.** Whoever holds the control endpoint puts the new package at `/data/programs/incoming/ID.map` and asks `UPDATE` (46; `prog update ID [PACKAGE]`). The manager refuses a program that runs (4), an update while the last one is still on trial (3), a package that is not valid (2), one for another id (14), one that fails the trust check (6, 8, 9), one signed by another key than the installed version (16: an unsigned version, allowed only in developer mode, may be replaced by any trusted signer), and a version that is not newer (11). A program from the system image is updated by an installed package over it; the system's package stays the version before.

**Surviving an interruption.** The update is a fixed sequence of steps, each one atomic on the file system (a rewritten file is committed when it is closed; a rename is one commit): keep the program's data aside (`ID.data/`, at most 4 MiB, an empty directory when it has none), write the trial note (`ID.trial`), write `ID.new`, move `ID.map` to `ID.old`, move `ID.new` to `ID.map`. A rollback writes `ID.rb` (the version being left) and goes on as a recovery does. The recovery (`update::recover_step`) looks at which files are there and does the one next step, again and again: before the installed package was moved aside an update is dropped, after it is finished; a rollback is always finished. It runs when the manager starts and before every start of a program. The host test cuts an update after every step, from every kind of starting point, and a rollback after every step of it, and checks that the result is always the old version (not on trial) or the new one (on trial), and that a rollback always brings back the version and the data from before the update; `progctl` checks three cut-short states on the real file system.

**The trial.** A new version is on trial until it has run 10 seconds (counted only while it runs). If it crashes so often meanwhile that the manager would give up on it, the manager rolls it back by itself and starts the version before in its place. `ROLLBACK` (47; `prog rollback ID`) goes back by hand: during the trial the data comes back as it was before the update (what the new version wrote is gone); after it the data stays as it is (an application's versioned saved state, `restore_state_from`, then deals with a newer format). Only one version is kept. `VERSION` (48) answers the installed version; `UPDATE_INFO` (49): bit 0 on trial, bit 1 a version to go back to, bit 2 data kept aside. An application reads its own version as `ctx.identity().version`. Uninstalling removes every version and note.

Sample and tests: `upd` (1.0.0, and in the image `upd-v2` 2.0.0, `upd-v3` 3.0.0 that crashes at once, `upd-v0` 0.9.0, all with the id `upd`).

Not done yet: updating a program that runs (stop, update, start again in one go), a package service that downloads and stages updates, delta packages, a check of the signer against a second trusted key (the test image trusts one), and keeping more than one version.

## Supervision
The manager looks after its children once per tick (10 ms). Between ticks it sleeps, except for a short while (2 ticks) after a request, when it keeps listening so that a caller asking many things in a row is answered at once. An ability that ends with a non-zero code (a fault, a panic, killed by its
limit) is restarted a tick later; `on_create` gets the two words the previous instance passed to `ability::save` (kept
in the manager's memory, so they survive a crash of the ability, not of the manager). More than 3 crashes within 10 s and
the manager gives up (`ST_FAILED`). An ability that ends with 0, or after `STOP`, is stopped and not restarted.

## Control protocol
`IPC_CALL` on the control endpoint: `w0 = op | ability << 8`, `w1`,`w2` = the id (16 bytes). Ops: INSTALL 1, UNINSTALL 2,
START 3, STOP 4, SIDELOAD 75 (status as INSTALL; 3 it runs; 16 another signer), STORAGE_SCAN to STORAGE_INSTALL 76-79 (above), STATE 5 (reply `state | restarts << 8 | running << 24`, last exit code), FOREGROUND 6, BACKGROUND 7,
LIST 8 (`w1` = index), INFO 10, SAVED 11, NAME 12, POLICY_GET 13, POLICY_SET 14, GRANT 15, SUSPEND 16 (a background UI ability goes to `ST_SUSPENDED` 6), RESUME 17 (back to the background; FOREGROUND of a suspended one resumes it into the foreground; both refuse a service ability with `E_REFUSED` and a wrong state with `E_STATE`) (see *Permission policy* below). START carries the permissions this start gives up in bits 16..22 of `w0` (bit 0 files, 1 network, 2 display, 3 shell, 4 allfiles, 5 admin, 6 spawn), STATE reports them in bits 25..31. INFO reports `spawn` in bit 32 of `w1` and `spawn_pages` from bit 33. Status in the reply's `w0`: 0 ok, 1 no such program (INSTALL: not found), 2 no such
ability (INSTALL: invalid package), 3 wrong state (INSTALL: id differs from the file name), 4 refused (INSTALL: the program
runs), 5 failed, 6 not marked unsigned, 7 all 16 board entries in use by running or restarting programs (a program that is stopped gives its entry up when another needs one). `progctl` is the command-line client
(`progctl install ID`, `start`, `stop`, `state`, `list`) and, started with no arguments, the test scenario.

## Tests
`make qemu-test` starts `progmgr` and runs `progctl`'s scenario: install five packages and refuse four flawed ones,
lifecycle callbacks, a crash and restart with saved state while another program keeps running, a memory hog that is stopped
by its limit and given up on, rights (files, control endpoint, spawn), stop, uninstall, reinstall, and a leak check
(tasks, frames, capability nodes). `make map-check` and `cargo test -p metallium-map` cover the format.

## Boot and the shell
`make run-window` does not run the test suite: the conductor starts the program manager, gives the screen task a send
capability to its control endpoint, and the screen task shows the terminal (`user/src/screen.rs`: terminal only, no windows). In the shell, `prog` runs `progctl` with that capability: `prog available` (the
packages of the system image), `prog install ID`, `prog start ID`, `prog list`, `prog state ID` (state, restarts, the two saved words:
the counter program's first word is its tick count), `program fg ID`, `program bg ID`, `prog stop ID`, `prog info ID`, `prog uninstall ID`.
`make qemu-test` still runs the whole suite and does not start the manager outside its own test.

## Not done yet
The manager is not restarted if it crashes, and what abilities `save` (and the service registry) lives in its memory. Signature checking trusts the system
image's key list: nothing yet measures that the image itself is the one that was built. There is no location service, and no package service that downloads apps
or updates. What a single part still lacks is listed at the end of its section.

## Permission policy

What a program may do is the **manifest** (the ceiling, fixed at install), less what the user has taken away. Three layers, each only able to narrow the one above:

1. **Manifest**: `permission = ...` (signed with the package).
2. **Stored policy**: `/data/programs/<id>.pol`, the permission bits the user took away: one byte in the order above (plus bit 6 spawn, bit 7 background tasks), and a second byte whose bit 0 takes the camera. It applies to every start, restarts after a crash included, and goes when the program is uninstalled. Set with `POLICY_SET` (the new bits in bits 16..23 of `w0`, the camera in bit 24), read with `POLICY_GET` (reply `stored | declared << 8 | camera taken << 16 | camera declared << 17`, and the running task or MAX).
3. **This start**: the bits in `START` (the New Task box's tick boxes). Not stored.

The program gets `manifest & !stored & !start`. Nothing can add a permission the manifest does not declare.

**Taking away and giving back, live.** The permissions that stand for a capability take effect in a running program at once: *window* is the display endpoint (slot 2), *shell* the control endpoint (slot 3), *revoke* the revoke authority (slot 4), *spawn* the spawn capability and endpoint factory (slots 6 and 5). Taking one away is the kernel's `REVOKE_OF` (a privileged program does it); giving it back is `GRANT` (the program manager hands its own copy over with `CAP_GRANT` and a destination slot, so the program finds it where it looks; it refuses unless the manifest declares the permission, the stored policy allows it and the program runs). *Files*, *network* and *all files* are sessions the kernel sets up at spawn: a change is stored and applies at the next start.

The front end is the Settings app (in Metallium-window-service), which also uninstalls apps: the manager refuses to uninstall a running program or one of the system's own (`shell`, `admin`, the Settings app, the picker). A revoke of one of the three capabilities above can be **kept off**, which stores the policy bit after the kernel has accepted the revoke. In a running program only the bits that change at once (window, shell, revoke, spawn) follow in the program manager's record of what it runs without; the others show *on until restart* / *off until restart* until the next start.

**Scrolling pages.** Put what scrolls in `Frame::scrolled(area, &mut scroll, height, draw)` and draw it all in `draw`: the app window cuts it into pieces, keeps each in a window of its own and only moves them, so do not make or move windows for it yourself. `draw` is called once for each piece, so it must draw the same thing every time and change nothing. A long page takes memory (every piece's list holds what you drew): an app with windows should ask for `heap_pages = 1024`, as `cargo metallium new` does; with too little it stops with `memory allocation of ... bytes failed` in the log. The toolkit is part of your app's own program, so a fix in it reaches your app when you build it again.

**Choosing things** (`metallium_window::ui`, `os::app`). In the page: `Frame::radio` (one of a few), `Frame::checkbox`, `Frame::dropdown` (a row showing what is chosen; on a tap ask for `Pick::List { title, items, chosen }` and the list drops down from its box, over your page, the choice coming back like any other pick) and `Frame::stepper` (minus, a number, plus; keep a `ui::Stepper` for the touches, on the places `ui::stepper_parts` names, and answer `View::animating` while one is held). As pages the toolkit shows over yours: `AppWindow::pick(tag, Pick::..)` with `Pick::Date { year, month, day, first, last }`, `Pick::Time { hour, minute }` or `Pick::Color { title, rgb }`; `View::picked(tag, Picked::..)` has the answer. Back or Cancel tells nothing. The view draws and handles nothing for a picker.

**Text and dialogs.** `Frame::paragraph` wraps text onto as many lines as it needs and returns its height; `Frame::text_fit` keeps to one line and ends it in "...". `ui::TextField::multiline(max)` is a field of several lines, drawn with `Frame::text_field` at the height you give it: Enter breaks the line, and you give it taps and keys as a one-line field. `AppWindow::dialog(tag, Dialog::new("Delete?", "It cannot be undone.").ok("Delete").cancel("Keep"))` shows a dialog box over your page, a card from the top with nothing darkened behind it (`.notice()` for a single button); `View::answered(tag, ok)` has the answer, and back answers no. `Frame::icon_button` is a button with a symbol (`Icon::Add`, `Delete`, `Search`, `Share`, `Edit`, `Close`, `Play`).

**Sheets, notices, tabs.** `AppWindow::sheet(tag, Sheet::new("Photo").icon_item(Icon::Share, "Share").item("Rename"))` slides a panel of things to do up from the bottom; `View::sheet_chosen(tag, item)` has the choice, and back or a tap outside closes it with nothing said. `AppWindow::notice("Saved")` says something short for a few seconds. Tabs work as Windows Phone's pivot: the title stays, the names stand over the pages with the chosen one first, and only the pages move, following the finger and going round. Keep a `ui::Tabs`; draw the names with `Frame::tabs(r, &["One", "Two"], &tabs)` and the pages with `Frame::pivot(area, &tabs, |f, tab| ..)`, `area` the window's whole width, drawing each page with `f.scrolled` (its own `Scroll`, the same rectangle). Give taps on the names to `tabs.tap`, and fingers on a page to `tabs.pointer` unless something there moves sideways itself; when it answers `TabTouch::Drag` or `Changed`, send your scroller a `Phase::Cancel`. Answer `View::animating` with `tabs.animating(now)`. Do not use `AppWindow::transition` for tabs: that is for opening another page. `Frame::search_box(r, &field, hint)` is a search box (`ui::search_parts` says where the field and the clearing cross are, `ui::matches(query, text)` searches), and `Frame::spinner(r)` shows work of unknown length (answer `View::animating` while it shows).

**Lists and pictures.** Each is a little state you keep, feed with touches and ask where to draw. `ui::SwipeRow` with `Frame::row_actions` and `ui::action_at`: a row swiped open shows its actions. `ui::Selection`: several things chosen at once, started from `View::long_press(x, y)` (true: you used it; no menu follows). `ui::Reorder` with `ui::handle_rect` and `Frame::drag_handle`: rows dragged into another order (`ui::reorder`). `ui::Grid`: cells in rows. `ui::HScroll` with `Frame::strip`: a strip that scrolls sideways (`ui::DragAxis` tells a sideways drag from a scroll of the page). `ui::Zoom` with `Frame::zoomed_picture`: a picture pinched, moved and double-tapped. Where a downward drag is yours, return false from `View::can_refresh`.

**Fields.** `TextField::password(max)` shows dots (`reveal(true)` shows it) and is never copied; `TextField::number(max)` and `TextField::email(max)` take only what fits and bring the number pad or the keyboard with `@`. For selecting text, on a long press call `field.select_at(r, x, y)` in `View::context_menu` and return `app::field_menu(tag, &field)` (answer it with `app::field_menu_chosen`); while `field.takes_drags(r)`, give the touches that go down on it to `field.pointer(r, id, phase, x, y)` and not to the page's scroller. The keyboard itself has word suggestions (English text fields), German, French and Spanish layouts, accents on a held letter and emoji: your app does nothing for these, and gets them as keys (`keymap::char_of` decodes a letter that is no key of a hardware keyboard).

**Languages and accessibility.** Settings > Accessibility & language has larger text, high contrast and the language of the system's words; your app follows all three by itself through `Frame`. With larger text, measure with `ui::measure` and do not assume a line's height. The system's words (dialog buttons, menus, dates) come translated; yours are yours: `const WORDS: lang::Words = &[("Open", ["Öffnen", "Ouvrir", "Abrir", "Openen"])];` and `lang::word(WORDS, "Open")` (German, French, Spanish, Dutch). Fonts have western European letters and the euro sign; the emoji the keyboard offers show in colour. There is no screen reader, right-to-left text or landscape screen.

**The time of day.** `metallium_programs::time::SystemTime` is UTC. For a time or date the user reads, move it to the zone chosen in Settings: `metallium_window::clock::local(utc_secs)`, then `clock::civil` for hours, minutes and the date. An app with windows (`os::app`) is told the zone by itself, and drawn again when it changes.

**HTTPS.** `metallium_programs::tls::TlsStream` (client code in the networking repository, `client/tls.rs`) is a TCP stream wrapped in TLS 1.2/1.3: `TlsStream::connect(host, port, timeout)` checks the server's certificate chain against the Mozilla roots, the host name and the validity dates against the wall clock (which `netd` sets from network time; with no clock every connection fails), and there is no way to switch the check off; `connect_pinned` trusts only the roots given. It reads and writes plain data (`Read`/`Write`); `fetch https://host/path` is the command-line use, and `tlstest` (QEMU group 8) checks a good certificate and a wrong name, an expired certificate and an unknown authority being refused. The cryptography is the RustCrypto provider of rustls (pure Rust, pre-release, not audited).

## Asking the user (`programs/src/permissions.rs`, in `progmgr` and SystemUI)

Seven permissions are not just declared but **asked for**: camera, photos (`media`: the shared media folder), notifications, network, location, microphone and contacts (in that order: their *consent index*, `metallium_map::ASKED`). Location has no service yet; apps can declare it (`permission = location`) and ask ahead. Contacts are kept by the program manager (see *Clipboard and contacts*). The microphone has a service: the audio service's record service (see "The microphone" below).

- An app that declares one gets it only once the user allows it. Nothing is asked until the app asks: `permissions::request(Permission::Camera)` (program endpoint `ASK`, 58) queues a question; SystemUI asks the manager for it (`PROMPT`, 59) about five times a second and shows "Allow <app> to use the camera?" over the screen; the answer goes back with `ANSWER` (60). A touch beside the question puts it away without an answer: nothing is recorded, and the next `request` asks again. `permissions::check` says where it stands without asking.
- A "no" can be asked once more (the next `request`); after the second "no" the app is refused without a question. Settings, Apps, <app> lists the asked-for permissions with a switch each (`ASK_GET` 61, `ASK_SET` 62).
- The answers are kept in `/data/programs/<id>.ask`, one byte per consent index: 0 not asked yet, 1 allowed, 2 not allowed once, 3 not allowed.
- Camera, photos, network and microphone come with a program at its start. When one of them changes while the app runs, the manager stops the app and starts it again at once (its saved state kept): in front if it was in front, otherwise in the background, so that Settings, where the switch is, stays on the screen. Notifications are checked at each post.
- **The microphone** is enforced by the kernel, not only by the SDK. The audio service takes record requests on a marked endpoint: `EP_AUDIO_MIC` (38) is a pseudo-endpoint name whose messages arrive on the audio endpoint with bit 2 set in the receiver's x5 (bit 1 is `EP_AUDIO_CTL`'s). A program gets a send capability to it in slot 17 only if it was spawned with `FLAG_AUDIO_MIC` (128), which only the program manager may pass (the same right as `FLAG_AUDIO_CTL`), and which it passes only while the program's microphone answer is "allowed". Without the slot `audio::Recorder::open` returns `Denied`; the service refuses a request that does not come marked with `NOT_YOURS`. While a program records, SystemUI shows an orange dot in the status bar (`audio::recording()`).
- The system's own programs are not asked: the shell, Settings, the picker, and programs with `admin` or `allfiles`; neither are programs without a window (there is no one to ask). They get what they declare.

## Picking and sharing files (`programs/src/picker.rs`, in `progmgr`; the picker is `Metallium-window-service/os/src/bin/picker.rs`)

An app never sees another's files, nor the shared media folder without the photos permission. It asks the system instead:

- `picker::pick_photo()` (program endpoint `PICK`, 63) starts the picker app (`role = picker`, not in the launcher or recents), which shows the user's photos. The one chosen is **copied** by the manager into the app's own folder and the app comes back to the front; `picker::picked()` (`PICKED`, 64) names the file (a plain name in its `/data`), or says nothing was chosen.
- `picker::share(name)` (`PICK` with bit 8) offers a file of the app's folder. The picker lists the apps whose manifest says `handles = share <ability>`; the file is copied into the chosen app's folder, and it gets a `share` intent whose data is the file's name.
- Only the picker may say what was chosen (`PICK_WHAT` 65, `PICK_DONE` 66, `SHARE_AT` 67). Names are plain file names (no `/`), at most 16 bytes.

## Live tiles

An app's widget is its own tile on the home screen. The app hands the system a count and up to three lines of text; the home screen draws them on the tile in the
system's look. The app draws nothing, needs no permission or manifest line, and need not run for the tile to show.

```rust
use metallium_programs::tile;

tile::set(&tile::Content { count: 3, lines: ["Buy milk".into(), "Call Sam".into()].into() });
tile::clear(); // the icon and name alone again
```

* **count**: a number in the corner, on every size of tile; 0 for none.
* **lines**: on a medium or wide tile, which turns between the icon and the lines every six seconds, sliding up. A small tile shows the count only.
* A line keeps 40 characters and the whole content 192 bytes. What does not fit the tile is cut off.
* The content is kept (per account) until the app changes it, and goes with the app when it is uninstalled. An app sets only its own tile.
* To keep a tile fresh while the app is closed, schedule a background ability with `tasks` and call `set` there.
* What is on a tile shows to whoever holds the unlocked phone: put nothing there that should need the app to be opened. Nothing of it shows on the lock screen.

`notepad` (Notes) puts the newest notes on its tile.

### A tile's size

`res/widget` in an app's package (in the sources: `packages/<id>.res/widget`) says how its home tile should be. The line is optional:

```text
size wide        # small, medium or wide: the tile is held at it
```

Without `size` the user resizes the tile as they like; with it the home screen offers no resizing. The home screen's own clock is held at wide, the largest.
Every tile is Magic: apps set no color of their own (a `tint` line from before is ignored).

## Clipboard and contacts (`programs/src/shared.rs`, in `progmgr`)

Data the system keeps for apps, sent over the program endpoint in 16-byte chunks (`PUT` 68, `GET` 69, `INFO` 70, `DELETE` 71; the module's doc comment has the layout).

- **Clipboard** (`shared::clipboard`): one text of at most 1024 bytes. Any app may put text on it; only the app in front may read it. It is kept in the manager's memory.
- **Contacts** (`shared::contacts`: `list`, `save`, `delete`): a record holds a name, a phone number and an e-mail address (at most 192 bytes), up to 500 of them, in `/data/contacts`. They need the asked-for contacts permission.

## An app's icon

An app shows its own icon on its Start tile and in the app list when its package holds `res/icon` (in the sources: `packages/<id>.res/icon`); without one it shows the
first letter of its name. The file is text, one shape a line on a 48 by 48 grid (whole numbers), drawn in order; `#` starts a comment:

```text
color RRGGBB                  # the shapes after it (before any: white, the tile's ink); `color ink` goes back
rect x y width height [radius]
circle cx cy r
ring cx cy r thickness        # r is the outer radius
line x0 y0 x1 y1 thickness    # with round ends
poly x0 y0 x1 y1 x2 y2 ...    # a filled outline, up to 24 corners
```

At most 1024 bytes and 32 shapes. A file with anything else in it is ignored. The format is read by `metallium_window::appicon`.
