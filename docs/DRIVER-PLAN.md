# Driver and stack plan: rings, buffers, fences (plan, 2026-12-09)

Status: **stage 0 (measure) and the block caches are done, stage 1 (the ring library) and stage 2 (the block driver on rings) stage 3 (batching in the store and the VFS) and stage 4 (a restartable block driver) are built, as are later stages 5b-5d, 6 (network on the ring library) and 7-7c (fences, asynchronous present, second buffer); composition (stage 5) was not built. Results below.**

Background:
- `docs/DRIVER-STACKS-STUDY.md` studies how HarmonyOS NEXT / HongMeng handles drivers.
- `docs/DRIVER-PACKAGES.md` covers swapping drivers at run time. This plan does not change it.

The drivers stay our own Rust drivers, each a confined user task behind its IOMMU stream. No Linux drivers, no GPL code, no services in kernel space.

## Goal
Make drivers and the stacks above them faster where it shows, which is disk-heavy work: boot, starting programs, reading files. Give every driver class
one shape, so that network, audio and later the GPU reuse it instead of each inventing its own.

Not goals:
- making the desktop feel smoother: that is Eclipse's software compositing and the frame copy, a separate track (stage 7 only starts it);
- Wi-Fi;
- accelerated graphics in this plan (a decision at the end).

## Where things stand (facts from the code)

**Block** (`user/src/blk.rs`):
- One request at a time. A read or write is one `IPC_CALL`, after which the driver waits for the device (`wait_done`) before it takes the next.
- At most 8 sectors (4 KiB) a request, and one virtio queue slot used.
- Each client may use only its own DMA buffer, and copies through it.

**Encrypted volume** (`user/src/storage.rs` `EncDev`): a 4 KiB block is two driver calls, the 8 data sectors and then the metadata sector.

**Network** (`netdrv` ↔ `netd`): a shared `dring` page (stage 6; before it a ring of its own, `netring`) with interrupt and `IRQ_RAISE` wake-ups, and no IPC per packet.

**Display** (`user/src/gpu.rs`): virtio-gpu 2D, one scanout. Clients draw into a shared framebuffer and ask for rectangles to be presented
(`GPU_FLUSH2`). No fences and no vsync.

**Measuring:** `make quick-bench` measures IPC lock scaling. Since stage 0, `make disk-bench` measures the disk path and the kernel counts IPC per endpoint (below).

## Design: one shape for every driver

1. **Control channel and data channel.**
   - **Control** (IPC, as today): connect, configure, reset, power, information.
   - **Data:** per-client submission and completion rings in a shared page, with many requests in flight. A doorbell (`IRQ_RAISE` on the driver's
     line, as `netd` does) wakes the driver. The device's interrupt wakes the driver, and a completion wakes the client.
   - No IPC per request.
2. **Buffers by handle, not by copy.** A client's data buffers are granted to the driver and to the device's IOMMU stream once, at connect. Ring
   entries name a buffer and an offset. A client can reach only its own buffers. The kernel enforces this through the grant; the driver also checks
   the bounds.
3. **Per-client queues, served fairly.** Each client has its own ring, so the driver knows who asked for what and can take turns (round robin to start).
   A program that floods the disk cannot starve the storage server. Work is attributed to the client, not to the driver.
4. **State the driver can lose.** What is in flight lives in the rings and buffers, in pages that outlive the driver. A restarted driver reattaches and
   redoes what was in flight: reads are idempotent, and writes are covered by the storage journal.
5. **One typed, versioned protocol crate per class.** It replaces the loose `w0` constants in `proto.rs`, and the version is checked at connect.
6. **Stacks as libraries.** Storage, VFS and the network stack are `no_std` crates behind a trait, so the build can put a driver and its stack in one
   task or two. Only where the measurements show the traffic (stage 5).

## Stages
Each stage builds, boots, passes the existing QEMU checks (`make qemu-test`, the fault-injection tests `BLK_CRASH`/`BLK_EVIL`/`BLK_STALL`, the
fuzzer), and gets a line in `docs/BOARD-SYNC.md`. Host tests for every new library, Miri where it has `unsafe`.

| Stage | Work | Acceptance |
|---|---|---|
| **0. Measure** (first, and it decides the rest) | (a) A per-endpoint call counter in the kernel, read by a new `SYSINFO` query and shown by a small program (or `fetch`). (b) A `make disk-bench` mode, like `quick-bench`: raw block throughput through the driver, read and write, 4 KiB and 64 KiB; a large file read through VFS → storage → block, encrypted and plain; time from boot to the greeter; time to start a program. (c) The same read split into time in the driver, the cipher, decompression (EROFS, zstd) and VFS/storage. | Numbers written into this file. A clear answer to "where does a file read spend its time?". If the cipher or decompression dominates, stages 2–3 drop in priority and that cost is looked at first. |
| **1. Ring library** | `metallium-driver-rt::dring`: single-producer single-consumer rings in a shared page; fixed-size entries (op, buffer handle, offset, length, sector or cookie, status); doorbell and completion wake-up helpers; the client id carried in each entry. `netring` stays as it is for now. | Host tests including wrap-around, full and empty rings, and a hostile peer writing garbage indices (the driver must clamp, never trust). Miri clean. |
| **2. Block on rings** | `blk.rs`: control requests over IPC; data over one ring per client. Up to the virtio queue's depth in flight, requests up to 64 KiB (scatter over the client's buffer), completions batched, a per-request watchdog (replaces `wait_done`'s single deadline), clients served round robin. The storage server uses the ring. `EncDev` sends data and metadata as one request (two descriptors). The old `BLK_READ`/`BLK_WRITE` stay until every client has moved, then go. | Every fault test still passes (a stalled request is caught per request; `BLK_EVIL` still faults in the IOMMU). Stage 0's numbers run again: raw throughput and encrypted file reads clearly up (expected: several times for raw block, from about 40% to near the device's speed in HongMeng's comparable case); boot and program start reported, whatever they show. |
| **3. Storage and VFS batching** | Read-ahead in storage for sequential reads; multi-block requests from the VFS down (one request for a 64 KiB read, not sixteen). | Stage 0 file-read numbers up again; no change to the `/data` format. |
| **4. Restartable block driver** | The kernel restarts a dead block driver as now, but the rings and client buffers survive: the new driver reattaches and redoes what was in flight. The storage server waits for it instead of failing the request. | New QEMU test: crash the driver (`BLK_CRASH`) with reads and writes in flight; no client sees an error, the data on disk checks out. |
| **5. Composition (only if stage 0 shows it pays)** | A build option that puts two coupled services in one task: candidates are storage + VFS and `netdrv` + `netd`. The separate build stays the default for tests. | Same tests in both builds; the counter and timings show the gain, or the option is not kept. |
| **6. Network onto the ring library; typed protocols** | `netdrv`/`netd` use `dring` (no speed goal: one ring implementation instead of two). Protocol crates with versions for `blk` and `net`, then `gpu` and `input`. | Network tests (`make quick-net`) pass; a client built against a different protocol version is refused at connect with a clear error. |
| **7. Fences, and buffers for the display** | A fence: a small kernel object one task signals and others wait on or poll (one `IRQ_WAIT`-like call). Eclipse's window buffers get a "finished" fence and a queue of two or three; the display driver presents on a tick (vsync-like) and signals a "shown" fence. | Programs draw without tearing; Eclipse never waits on a program that has not finished a frame. Same frame rate or better. This is the base a GPU path would need. |

## Stage 0 results (2026-12-09)

**What was built** (measurement only; no behaviour changed):
- **Per-endpoint counters.** Each kernel endpoint counts synchronous calls, all messages and sends refused because its queue was full (`ipc::Stats`, kept inside the endpoint under its own lock, so counting is a plain increment). `SYSINFO` page 21 reads them (`arg` = endpoint; Admin capability needed, like the other pages that show what tasks do). Documented in `docs/ABI.md`.
- **`make disk-bench`** (conductor mode `only=17`, `user/src/diskbench.rs`). Two boots on its own scratch disk `build-bench.img`, never `disk.img`: a plain `/data`, then an encrypted one. It measures the block driver on its own, whole-file reads through the VFS, the cipher and LZ4 on their own, and starting a program, and prints the IPC calls per operation next to each time.

**Checks:** `make qemu-test` passes (268 checks, ALL PASS); an A/B of `make quick-bench` with and without the counters is within its usual noise (one pair 24.5k against 25.9k round trips/s, two pairs 48k against 49k, four pairs 66k against 63k).

**Caveat first: every number is QEMU in software emulation (TCG), one run of each, on a busy desktop.** An IPC round trip costs about 71 us here; on real hardware it is a few us. Device time under QEMU is the host's file cache, not flash. So read the *proportions between CPU costs* and the *call counts* as solid, and the absolute times and the device share as QEMU's. Everything must be measured again on the ROCK 3C before decisions that depend on the device.

| Measured | Plain `/data` | Encrypted `/data` |
|---|---|---|
| Block driver, empty request (IPC only, no device) | 71 us | 74 us |
| Block read, 512 B / 4 KiB | 126 / 129 us | 131 / 145 us |
| Block write, 4 KiB | 822 us | 794 us |
| File read, `/data`, 256 KiB (calls per read: vfs / lfs / blk) | 29.7 ms (8.6 MB/s); 72 / 128 / 128 | 58.8 ms (4.4 MB/s); 72 / 128 / 256 |
| File write, `/data`, 256 KiB | 107 ms (2.4 MB/s) | 173 ms (1.5 MB/s) |
| File read, system image, LZ4 text, 230 KiB (vfs / rofs / blk) | 26.3 ms (8.8 MB/s); 65 / 64 / 128 | 28.1 ms; same counts |
| File read, system image, program, 77 KiB | 9.3 ms; 24 / 23 / 46 | 9.8 ms |
| Cipher, one 4 KiB block: seal / open | 72 / 67 us | 80 / 59 us |
| LZ4 decode, 16 KiB of text | 133 us (120 MB/s) | 133 us |
| Starting a program (`hello`): SPAWN / run to exit | 299 / 528 us | 312 / 474 us |
| Reading that program's 77 KiB image through the VFS | 10.9 ms | 13.3 ms |
| Boot until the conductor runs | 103 ms | 102 ms |

**Where does a file read spend its time?** In IPC round trips and the device waits behind them. A simple model reproduces the measurements: a call to the block driver costs 129 us (71 of IPC plus about 58 for the device), any other service call 71 us.
- **`/data` read, plain:** 72 x 71 + 128 x 71 + 128 x 129 = 30.7 ms; measured 29.7 ms.
- **System-image read:** 65 x 71 + 64 x 71 + 128 x 129 = 25.6 ms; measured 26.3 ms. The rest, about 0.7 ms (3%), is LZ4 and copying.
- **`/data` read, encrypted:** 47.2 ms from the same model, against 58.8 ms measured. The extra 11.6 ms is the cipher (64 blocks at about 60 us = 3.8 ms, 6%) and about 8 ms I cannot attribute yet.

So decompression is under 5% and the cipher about 6%: **the CPU-bound parts the plan worried about are not the problem, and stages 2 to 3 keep their priority.** The cost is the *number* of IPC calls: about 5 per 4 KiB block read from `/data` (1 vfs, 2 lfs, 2 blk).

**Findings that change the plan:**
1. **Two block-driver calls per 4 KiB, even for a plain file.** *Confirmed, and fixed (see "Block caches" below).* There were two causes. The system-image reader had a one-block cache and a compressed file needs an index block and a data block alternately, so each fetch evicted the other. For `/data`, the VFS hands a client 3,840 bytes per call (a page less its 256-byte header) while the store's blocks are 4,096, so nearly every chunk starts in the block the previous one ended in, and that block was fetched twice.
2. **Encryption costs a second driver call per block**, the metadata sector. In the encrypted read that is 128 extra calls, 16.5 ms of the 58.8 ms. Stage 2's single request (data and metadata in one) would recover most of it.
3. **The VFS and the stores are chatty with each other.** 200 of the 328 IPC calls in a plain `/data` read are vfs to lfs, not driver traffic. That makes stage 5 (running coupled services in one task) look worth doing, not just conceivable: it would remove those hops without touching the drivers.
4. **Starting a program is 0.8 ms; reading its image is 11 ms.** The image read (about 24 calls per 77 KiB) is what a program start spends its time on, so stages 2 and 3 help program start more than anything in the loader.
5. **Writes are about six times slower than reads** per 4 KiB (about 800 us against 129 us). Not explained: it may be QEMU's own write path. Check on the board before building anything around it.
6. **A block read costs the same at 512 B and 4 KiB** (126 and 129 us). The request count matters, not the bytes, which is the argument for bigger requests in stage 2.

**What `disk-bench` cannot measure yet:** a raw 64 KiB block read (the driver takes at most 8 sectors and has one 4 KiB buffer per client), zstd decoding on its own (no encoder in the image to make a sample; the LZ4 file stands in), and time to the login screen (the log has no timestamps; boot until the conductor runs is the proxy). Stage 2 makes the first one possible.

## Stage 5 evaluation: composition (2026-12-10)

Stage 5 says to build it only if the numbers show it pays. I measured instead of building (`make disk-bench`, QEMU TCG, one run each, after stages 1 to 4).

| Read | Time | VFS to store calls | Time they cost at 73 us each | Share |
|---|---|---|---|---|
| `/data` 256 KiB, plain | 10.8 ms | 69 (lfs) | 5.0 ms | about 45% |
| `/data` 256 KiB, encrypted | 15.8 ms | 69 (lfs) | 5.0 ms | about 32% |
| system image, cold file | 5.4 ms | 25 (rofs) | 1.8 ms | about 34% |
| write 256 KiB to `/data` | 122 ms | 196 (lfs) | 14 ms | about 12% (the device and the sync dominate) |

**What composition would save:** under QEMU, a third to a half of a read. That is real, but it is the QEMU IPC cost (73 us a call; a few us on the board). On the ROCK 3C the same 69 calls cost a few hundred us of a read that is dominated by flash, so the gain there is small and unmeasured.

**What it would cost:**
- Fault isolation between the VFS and the store. The store restarts on its own today, and the VFS notices through the epoch (`LFS_EPOCH`) and refuses a sync across a restart. In one task a store fault takes the VFS and every open file with it.
- Two servers in one task need two endpoints waited on at once. The store also has other clients (the sessions service locks domains by calling it, compaction), so it would still need its own endpoint. The VFS to store hop is then a function call only for the VFS, and the store's state has two entry points.
- Every restart test (`BLK_CRASH`, the store-crash tests, chaos) would need a second build to be meaningful.

**Decision: composition is not built.** Rule from the plan: the gain must show in the counter and the timings, and here it shows only under QEMU, for a price paid in isolation.

**What does the same job and keeps isolation:** a bigger transfer unit between the VFS and the stores. Both ends use one 4 KiB page, so a 256 KiB read is 69 calls. A 16 KiB shared buffer for the VFS to store link (as stage 2 did for the block driver) would make it about 18, saving about 3.7 ms of the 10.8 under QEMU, and it also helps on the board whatever the IPC cost. The client to VFS link has the same limit (3,840 bytes a call) and would need the same. Proposed as stage 5b, below the network stage in priority unless desktop startup times say otherwise.

## Stage 5b: runs from the store to the VFS (2026-12-10)

- **What:** the VFS-to-store link is now six pages: the page it always had, four bulk pages (16 KiB), and a page whose first word is the store's *generation*. A new store call `LFS_READ_RUN` (VFS only; anyone else gets status 9) reads up to 16 KiB into the bulk pages. A reader that continues where its last read ended asks for a run once and answers the following 3,840-byte reads itself.
- **Why it is safe:** the store changes the generation at every request that is not a read (the rule that drops its own last-block cache: a write, a delete, a lock or unlock of the volume or a user's domain, a passphrase change), and starts a restarted store above any earlier value. The VFS reads the word, with no call, before it serves from a run. A lock by the sessions service, which calls the store directly, ends the run.
- **Tests:** `LFS_READ_RUN` is refused to the conductor; a run is dropped when the file is written meanwhile (with the generation check removed that test fails, so it does guard the rule).

| QEMU TCG, one run each | Before | After |
|---|---|---|
| `/data` 256 KiB read, plain | 10.8 ms, 69 store calls | 9.3 ms, 18 |
| `/data` 256 KiB read, encrypted | 15.8 ms | 13.6 ms |

The gain is smaller than the 3.7 ms the call count predicts: the bytes are now copied once more (bulk page to the run to the client page), and the runs are single measurements on a noisy host.

**Checks:** `qemu-test` (all pass), `session-test` plain and encrypted, `volume-test`, `table-test`, `qemu-test-encrypted`, chaos seeds 4 to 6, fuzz seeds 1 and 2.

**Not done:** the system image (`rofs`) has the same 25 calls per program image and was left alone (its image never changes, so a VFS-side run would need no generation, but it is a separate change); the client-to-VFS chunk is still 3,840 bytes (it needs bigger session pages); the board's store has no VFS link yet.

## Stage 6: the network on the ring library, and protocol versions (2026-12-10)

**The network ring.** `netdrv` and `netd` no longer have a ring implementation of their own: `metallium-net-ring` (networking repository) is now only the numbers both sides agree on, and the rings are `dring`. `netd` is the client, the driver the server, class `NET_CLASS` = 2.
- Submission ring (netd to driver): `OP_TX` (transmit slot, length; answered by a completion with the same cookie) and `OP_RX_RELEASE` (a receive slot netd has finished with; no completion).
- Completion ring (driver to netd): the transmit completions, and `OP_RX` for a received frame, which answers no request.
- **The one real difference:** the old design had four rings of 64 entries, the new one has a pair of 32. The completion ring is shared by transmit completions and received frames, so the driver pushes a received frame only while the free space is more than the transmits still in flight; a completion therefore always has room. A frame that finds none goes straight back to the device, as one the stack was too slow for always did. `netd` keeps the receive slots it could not return yet (the submission ring was full) and tries again next round.
- **What got safer on the way:** the driver now remembers which receive slots netd holds and which transmit slots are in flight, so a netd that releases a slot twice or sends a slot already in flight is refused (before, a double release would have put one buffer twice into the device's queue). The transmit range is checked with `Entry::span` and `tx_slot`.
- **Driver restart:** the driver makes the ring page afresh (`dring::init`), then bumps the epoch word; `netd` sees the epoch change and opens the new page. The words after the rings (MAC, ready, epoch, poll time, protocol version) moved to `0xA00`, where `dring` leaves the page free.
- **Speed:** unchanged, as the plan expected (`nettest`: echo 14.2 to 14.3 MiB/s, download 18.5 to 18.6, upload 19.5 to 20.1).

**Protocol versions.** `proto::blk::VERSION` and `metallium_net_ring::PROTO_VERSION` (both 1), next to the ring format's own version in `dring`'s header.
- **Block:** the `BLK_ATTACH` call carries the client's version; a driver of another version answers `ATTACH_VERSION` with its own and attaches nothing. `BlkRing` remembers this: every `run` then fails at once with `Error::Version(driver's version)` and sends nothing, and the storage server prints "refusing the block driver: it speaks protocol version X, this build speaks Y".
- **Network:** the driver writes its version before it says it is up; `netd` compares and, on a mismatch, prints "refusing the network driver: ..." and stops, instead of reading rings it does not understand. The ring's own class and format are checked the same way.
- **Tests:** a new QEMU check (a client of version 2 is refused with the driver's version, one of ours is attached, a refused client sends nothing); host tests for `tx_slot`, the layout and the version rule. A refused *network* driver is not tested end to end: it needs a second build with another version.

**Checks:** `qemu-test` (all pass, `nettest` included), `session-test` plain and encrypted, `volume-test`, `table-test`, `qemu-test-encrypted`, chaos seeds 1 to 7 (the network driver was killed two or three times in each, and the network test, which checks the data, passed every time), fuzz seeds 1 and 2.

**Display and input (2026-12-10, later).** `GPU_HELLO` (38) and `INPUT_HELLO` (76): a call with the client's protocol version (`proto::gpu::VERSION`, `proto::input::VERSION`, both 1) answered `0` and the driver's version, or `HELLO_VERSION` (2) and the driver's version for another; both drivers answer anyone, on any tty. `metallium_driver_rt::hello(ep, op, version)` makes the call and returns `Hello::Ok`, `Refused(driver's version)` or `Down` (no answer: not there, or too old to know the call). Tests: `qemu-test` (display) and `make tty-test` (input; the conductor has the input endpoint only in that mode).
- **Not adopted yet:** Eclipse (the compositor) pins an older `metallium-driver-rt` by git revision, so it does not call the hello ops; it should, at start, once its pin moves past this commit (and say "refusing the display driver: ..." on `Refused`). Until then the check exists and is tested, and nothing relies on it.

**Not done:** the board's own network driver still uses the old four rings (see BOARD-SYNC).

## Stage 7: fences (2026-12-10)

**What the stage found before any code.** The plan asked for "Eclipse's window buffers get a 'finished' fence and a queue of two or three; the display driver presents on a tick". Reading the compositor (the Eclipse repositories) shows most of that exists: each window has **two buffers**, the program draws into the one that is not on screen and commits it (`COMMIT`), the compositor composes from committed buffers only, and a program that asked gets `FRAME_DONE` once its frame is shown. So Eclipse never waits for a program, and a program cannot tear a window. What is left is the compositor's own present: it blocks on one `GPU_FLUSH2` call per two rectangles (the driver waits for the device each time) and draws into the single scanout buffer; the host decides when it scans out, so there is no vsync to wait for. Making that asynchronous needs a second scanout buffer and a "shown" signal, and would change nothing a user sees under QEMU. **Decision (yours, 2026-12-10): build the fence and leave the display alone.**

**The fence** (`kernel/src/fence.rs`; `FENCE_CREATE`, `FENCE_SIGNAL`, `FENCE_WAIT`, `FENCE_POLL`, `docs/ABI.md`): a 64-bit counter that only goes up. A task raises it with a capability that has the signal right and others wait for a value with one that has the wait right, so the task that shows a frame can hand out copies that only wait. It lives as long as the capability it was made under (it is a child node of it, as an endpoint is): revoking that capability or the end of its program destroys it and wakes the waiters with an error. Waiting reuses `WAIT_WORD`'s sleeping state (a key no word address can have), so timeouts, kills and the scheduler needed nothing new. A fence is for when the two sides do not trust each other; a word in shared memory with `WAIT_WORD` does the same job when they do (that is what the driver rings use).

**Tests** (`qemu-test`, in the conductor, with the test server as the other task): made at 5, a lower signal leaves it and a higher one raises it; a wait for a value already reached returns at once and one that never comes times out after the time given (6 ticks measured 6); a task asleep on a fence wakes when another raises it (20 ticks measured 20); a copy that only waits cannot signal (`E_PERM`); revoking the fence wakes a sleeper with "destroyed" and a wait on it afterwards finds no capability. **Not tested:** the limit of eight fences per program (the conductor has only six free capability slots, so the test would stop at the slot limit first).

**What uses it:** nothing yet. It is the primitive a GPU path or an asynchronous present would build on (a frame number, signalled by the display driver when the host has it); no such code exists, and adding one without a consumer that needs it was left out.

## Stage 5c: runs from the system image to the VFS (2026-12-11)

Stage 5b's runs, for `/system`. The VFS-to-rofs object now has the same bulk pages (page 0 plus four, no generation page: the image is read-only, so a run
never goes stale). `ROFS_READ_RUN` (33, VFS only) returns up to 16 KiB at once; the VFS asks for one only when a read continues the one before it, and keeps
the run by path. Result (single QEMU runs, busy host): rofs calls per program image (77 KiB) 23 → 8, per cold file 25 → 8.9, for the 230 KiB compressed
file 64 → 19; time per program image 3.4 → 2.6 ms, per big file 9.6 → 6.6 ms. The client-to-VFS calls are unchanged (24 and 65 per read), because the
client still moves 3,840 bytes per call: that is the remaining cost, and the next place to look.

## Stage 5d: a bigger file session for programs (2026-12-11)

The 3,840-byte limit of one client-to-VFS call came from the session being one page. A program's session is now one object of `FS_SESSION_PAGES` = 5
pages (`obj.rs`; `make_sessions` takes a stride), mapped as one block, so data simply carries on past the first page: no new operation. The VFS keeps
the region of all sessions in the big window (`0xA000_0000`: 255 sessions of 5 pages do not fit the small one) and clamps each request to the size of the
caller's own session (the console and the conductor stay at one page). The program library asks `SYSINFO` 18 how many pages it has, and falls back to
one on a kernel that says nothing. Cost: 4 more pages per session, so 20 KiB each (about 5 MiB at the most, 255 sessions). The session pages are zeroed
whole when a program takes one. Tests: `fsprog` (bit 9: a 30,000-byte file written and read back whole, a system file over 40,000 bytes read whole),
inside the program manager scenario; the whole `qemu-test`, `session-test`, `volume-test`, `tty-test`, `chaos`, `fuzz`, `greeter-test` and `scale` pass.

**Measured** (`make disk-bench`, new program `fsbench`: it reads or writes through its own file session and times itself; `set_io_limit` in the program
library gives the old 3,840 bytes per call for comparison; two QEMU runs on a busy host, each a single reading per phase):

| through a program's session | 3,840 bytes per call | whole session (20,224) |
|---|---|---|
| read the 230 KiB compressed system file | 6.8 / 7.1 ms | 3.4 / 3.7 ms |
| read a 160 KiB file of `/data` | 6.4 / 8.8 ms | 3.1 / 5.9 ms |
| write 160 KiB to `/data` | 71.5 / 73.4 ms | 63.3 / 65.8 ms |

Reads take about half the time. Writes gain about a tenth: the 2.2 to 2.5 MiB/s is the store's block writes (the unexplained slowness noted since stage 0),
not the calls, so the write path is the next thing to look at, not the session.

## Why block writes are slow (2026-12-11)

Found, and fixed below. A 4 KiB write took about 820 us and a read about 140 us. The same benchmark on a host disk that is RAM (`/tmp`) gives 156 us for
both, and on the project's ext4 disk a plain `pwrite` costs 2 us while a `pwrite` opened `O_DSYNC` costs 823 us: the same as the guest's write. The
cause is the device's feature negotiation: the block driver accepts neither `VIRTIO_BLK_F_FLUSH` nor `CONFIG_WCE`, so QEMU treats the disk as having no
write cache and makes every write durable on the host before it answers (a flush to the NVMe each time). Real hardware that has a volatile write cache
behaves the opposite way (a write is fast and lost on power failure unless flushed), so the fix has to be the proper one and not only a faster setting:
negotiate FLUSH, add a flush request to the ring protocol (and the one-at-a-time call), and make the log-structured store order its commits (`metallium-lfs`
`commit`: data and index blocks, flush, checkpoint, flush). Until it does, every write is as safe as the host's disk makes it, which is why nothing has
been lost; the crash tests cannot show a missing flush (killing QEMU does not lose the host's cache), so that change needs care in review more than in tests.
Expected gain on this host: block writes about 5x, and the 160 KiB file write from about 65 ms towards 15 ms.

### Flush (done, 2026-12-11)

- The block driver asks for `VIRTIO_BLK_F_FLUSH` and says so at start (`write cache with flush` or `no write cache`). The ring protocol has `OP_FLUSH` (3); the
  block protocol version is 2, so a driver or client that does not know the operation is refused at attach, loudly, and not by a request that fails later.
  A flush must be sent when the writes before it have been *answered*: the driver does not order a flush against requests still in flight. On a disk with
  no write cache the driver answers at once.
- `metallium-lfs`: `BlockDev::flush` (default: nothing, for a disk that is durable at every write). `write_checkpoint` flushes before the checkpoint (the blocks
  it names are on the disk first) and after it (a block the commit freed may be written over only once the new checkpoint is). The encrypted volume's header
  and a new passphrase are flushed too.
- Tests: a RAM disk with a volatile cache (`CacheDisk`) keeps the flushed blocks and any subset of the unflushed ones; the store is made to mount at every
  write of a commit under ten such subsets and must show all of the commit or none. The control run, where the disk ignores flushes, does fail, so the
  test would notice a missing flush. Another test counts two flushes per commit and none when nothing is staged. In QEMU: the ring flush is answered
  alone and after a write, and a flush that names a sector is refused. What no test can show is the second flush (the block reuse one): it is there by the
  reasoning above.
- Measured (single runs): block write 4 KiB 818 → 162 us (reads 150 us); a 160 KiB write through a program's session 65 → 19 ms (whole session) and 71 →
  27 ms (3,840 per call). `session-test` (plain and encrypted), `volume-test`, `table-test`, `qemu-test` (plain and encrypted), `tty-test`, `chaos` (seeds 3
  and 11), `fuzz` (seed 3), `greeter-test` and the host tests pass.
- Not done: the one-request-at-a-time call (`BLK_WRITE`) has no flush (only the test conductor uses it); the ROCK 3C block driver is not on rings at all.

## Stage 7b: the compositor uses the fence (2026-12-11)

Stage 7 built the fence and left the display alone. This is the first user, and it is an *asynchronous present*, not double buffering: Eclipse still draws into the one
scanout buffer, so the overlap is only what it can do without drawing: serving its programs' requests, input and timers while the host copies the frame.

- Display protocol (additions, `GPU_VERSION` stays 1: an older driver answers an unknown op with an error and ignores the flag, which is how a client finds out):
  `GPU_FENCE` (39) tells the driver which slot of its table holds a fence it may raise (the caller first gives it a copy with only the signal right); only the test
  conductor and consoles (roles 13, 22) may. `PRESENT_ASYNC` (bit 16 of w0 of `GPU_FLUSH2`): with a fence the driver checks the rectangles, answers `[0, n, 0]` with the
  frame's number and then copies and flushes, and raises the fence to `n`; without a fence the flag is ignored and the reply is `[status, 0, 0]` as always. A fence that
  cannot be raised (revoked) is dropped by the driver; a restarted driver has none. Both ends fall back to the old, synchronous present by themselves.
- Eclipse (`eclipse-os`): at start it makes a fence from the console's factory (slot 9), gives the display driver a signal-only copy, and says on the console
  `presents are asynchronous` (or `synchronous: <why>`). It waits for the last frame's number (at most 200 ms) *before drawing* the next frame, and if the fence does not come it revokes it,
  says so, and presents synchronously from then on.
- Tests: the conductor's display test: without a fence the flag is ignored; a slot that is not a fence is refused; a fence is taken; three async presents come back
  numbered 1, 2, 3 (an off-screen rectangle is refused and uses no number) and the fence reaches 3; after the fence is revoked the driver answers when done. In the
  interactive boot of `GREETER_MANAGER=1 make greeter-test GREETER=../Metallium-greeter DESKTOP=../Eclipse-shell` Eclipse really starts, takes the fence
  (`presents are asynchronous`) and shows no fallback message. Not measured: no frame time was timed (the host decides when it scans out, and nothing in the test
  drives continuous animation); the claim is only that the compositor no longer waits for the copy while it has other work, and that nothing got slower or broke.
- Board: the ROCK 3C display driver (`overlay/user/gpu.rs`) ignores the flag and has no `GPU_FENCE` (it answers an unknown op with an error), so Eclipse there says
  `synchronous` and presents as before.

## Stage 7c: a second scanout buffer (2026-12-11)

Stage 7b let the compositor go on while the host copies a frame, but it still drew into the buffer being copied, so it could do only what does not draw. With two buffers it draws the
next frame while the host copies the last.

- Kernel: object 31 (`OBJ_GPU_FB_BACK`, 3 MiB, made only where sessions run: the desktop's boot), in the display driver's slot 10 and the screen task's slot 14; the driver backs it
  as virtio resource 13.
- Display protocol (additions; the version stays 1): `GPU_FLIP` (40): the caller names the buffer it drew in (`0`, or `BACK_BUFFER` = 12) and up to two rectangles; the driver copies them to
  the host and shows that buffer (`SET_SCANOUT` and a whole flush when the screen was showing the other one). The caller also passes the driver's *generation*, a number new at every start:
  with another (or 0) the driver does nothing and answers `[4, generation]`, because a restarted driver's host copy of the twin is gone, and the caller then draws and sends the whole
  screen. `PRESENT_ASYNC` works as for `GPU_FLUSH2`. Callers: the screen task (role 13) and the conductor. `GPU_ACTIVE`'s third word says which resource tty 0 shows (1 or 13). A plain
  `GPU_FLUSH`/`GPU_FLUSH2` of buffer 0 from anyone (the greeter after the desktop ended) first takes the screen back to buffer 0 (the whole of it is copied and shown), and `GPU_SCANOUT(0)`
  shows whichever of the two was last shown.
- Eclipse (`eclipse-os`, `flip.rs`): the buffer not on the screen is a frame behind, so before drawing, what the last frame changed is copied into it from the front one; the host's copy
  is a frame behind too, so what is sent is the last frame's rectangles and this one's, merged to at most two (the bounding box if more). The first frame, and any frame after a
  restart of the driver, is the whole screen. No fence wait is needed: the driver does one request at a time, so it has finished the frame before when it takes the next. If the
  second buffer or the call is not there, Eclipse presents as in stage 7b (one buffer, a fence); if the fence is not there either, as before that.
- Tests: host tests of the copy and of the rectangle merging; in `make tty-test` a flip without the generation is refused with it, a flip names its buffer and the driver shows it (13), a
  bad buffer or rectangle is refused, a flip back shows 1, and a plain present of buffer 0 takes the screen back. The interactive boot (`GREETER_MANAGER=1 make greeter-test
  GREETER=../Metallium-greeter DESKTOP=../Eclipse-shell`) starts Eclipse with `two scanout buffers`; screenshots from QMP of the start screen, of the pointer moved over it and of a page
  after a tap show the pictures whole and a single pointer (no stale one from the other buffer); the greeter after the desktop ended is shown whole (the reclaim). A tap on Terminal
  shows an empty page there with one buffer as well as with two: that is the harness, not the flips. Not measured: no frame time (nothing here drives continuous animation).
- Cost: 3 MiB more on a machine that runs sessions. Board: the ROCK 3C display driver has none of it (Eclipse there presents as before).

## Block caches (2026-12-09)

The cheap win from finding 1, before any ring work.
- **System image (`rofs`):** the reader's one-block cache became eight blocks (32 KiB), round robin. The image never changes, so there is nothing to invalidate.
- **Data store (`lfs`):** the store server keeps the last block it answered and serves a repeat read of it without going to the driver. It drops it on *every* request that is not a plain read: a write, a delete, a lock or unlock of the volume or of a user's domain, a passphrase change; a restarted store starts without one; the "fail the next read" test hook bypasses it. **Why it lives in the store and not in the VFS:** the session service locks users' encryption domains by calling the store directly, so a block cached in the VFS could stay readable after its domain was locked. In the store, every such call passes by and clears it.
- **Guard:** the existing session test (`make session-test`) reads a user's file, logs the user out (locking the domain) and expects the next read to fail. I removed the invalidation on purpose and it went red ("after her logout her files cannot be read by anyone": FAIL), then green again with the code restored.

| Same benchmark, QEMU TCG, one run each | Before | After |
|---|---|---|
| System image, 40 different files read once (cold), per file | 10.5 ms, 39.75 block calls | 5.8 ms, 3.75 block calls |
| System image, one compressed 230 KiB file read repeatedly (warm: it now fits in the cache) | 26.9 ms, 128 block calls | 9.8 ms, 0 |
| `/data` 256 KiB read, plain | 30.5 ms, 128 block calls | 22.6 ms, 64 |
| `/data` 256 KiB read, encrypted | 55.5 ms, 256 block calls | 34.6 ms, 128 |

The cold line is the honest one for the system image (the repeated read is warm for a cache that holds a whole small file). `/data` has no warm effect: it keeps one block, and a block is read once per pass. The `/data` saving matches the model: 64 fewer block calls at 129 us is 8.3 ms; measured 7.9 ms (plain) and 20.9 ms for 128 fewer (encrypted).

**Checks:** `make qemu-test` (268, ALL PASS), `session-test`, `session-test-encrypted`, `volume-test`, `table-test` and `qemu-test-encrypted`: all pass.

**What is left of finding 1:** a `/data` read still makes 2 lfs calls and 72 vfs calls for 64 blocks (the 3,840-byte chunk: the boundary block is asked of the store twice, now answered from its cache). A transfer unit that is a whole number of blocks removes them. That is stage 3 (multi-block requests from the VFS down), and it is now the largest single item: 200 of the 328 IPC calls.

## Stage 1: the ring library (2026-12-09)

`metallium-driver-rt::dring` (`libs/metallium-driver-rt/src/dring.rs`), no system calls inside it. One 4 KiB page per client and driver holds two rings of 32 entries (submission, completion) of 32-byte entries (`cookie`, `arg`, `offset`, `len`, `op`, `flags`, `buf`, `status`), each index in its own cache line.
- **Trust model:** each side keeps its own index privately and only publishes it; it reads only the peer's index, and only if the number in flight is at most 32 (else `Corrupt`, nothing read, the driver drops that client). Entries are copied out once, field by field. `Entry::span(buf_len)` is the single buffer range check (overflow-safe); the client id of a request is stamped by `Server::take` from the ring it came from, never read from the page.
- **Wake-ups, without losing one:** `Consumer::prepare_wait` marks "about to sleep" and looks again; `Producer::push` reports `wake: true` once if the mark was set. The caller rings the doorbell (`IRQ_RAISE` for a driver, `WAIT_WORD`/`WAKE_WORD` or a message for a client). Batches use `push_quiet` + `kick`.
- **Restart:** `Client::open` / `Server::open` resume from the published indices, so a restarted driver sees the requests it had not taken, and the client can tell by cookie what was taken but not completed.
- **Not yet:** buffer registration (the `buf` handle table) and the doorbell wiring are stage 2; `netring` is unchanged.

**Tests (all pass):** 14 for `dring` among 18 in the crate: order across tens of thousands of wrap-arounds, full/empty, a hostile producer index (five claims) and consumer index, overwriting one's own published index changes nothing, 200,000 random entries never give a range outside the buffer, garbage entries, header checks, driver restart, the wake handshake, and two two-thread stress tests (300,000 requests through the doorbell handshake never sleep through a push; full duplex with 32 outstanding). **Miri:** the 14 pass with no undefined behaviour (it caught a pointer-provenance mistake in my test helpers, not in the library).

## Stage 2: the block driver on rings (2026-12-09)

**What is built**
- Each client's driver buffer is one object of 17 pages: 16 of data (64 KiB) and the page of its rings. (The old one-request calls still use the first page of it.)
- `user/src/blk.rs`: the queue has 32 descriptors; nine requests run at once on the device; clients' rings are served round robin; every entry is validated (op, buffer handle, range in the data area, range on the disk) before it goes near the device; every request has its own deadline (the driver restarts, as before, if the device is silent past it); completions go back in batches and the client is woken with one `WAKE_WORD` if it sleeps. The one-request calls (`BLK_READ`/`BLK_WRITE`, and the test tools) first wait for the rings to drain.
- `metallium_driver_rt::blkring`: the client side. `run(&[Req])` puts a batch in the ring, sends one plain `BLK_KICK` message, and sleeps in `WAIT_WORD` until everything is done. If the driver is silent for eight seconds it starts the rings over and asks again once.
- The storage servers use it. `rofs` reads the image in 32 KiB windows (one request each) and keeps four. The encrypted volume reads and writes a block and its metadata sector as one nine-sector request instead of two.

**Measured** (QEMU TCG, one run each; the device is the host's page cache, so these show the software path, not a disk)

| Raw block reads | Per request | Throughput |
|---|---|---|
| 4 KiB, one call at a time (old) | 132 us | 30 MiB/s |
| 4 KiB through a ring, one at a time | 151 us | 26 MiB/s |
| 4 KiB x 16 in one batch | 28 us | 137 MiB/s |
| 32 KiB x 2 in one batch | 95 us | 331 MiB/s |
| 64 KiB, one request | 197 us | 317 MiB/s |

| Files through the VFS | Stage 0 | After caches | After rings |
|---|---|---|---|
| System image, 40 files cold, per file | 10.5 ms | 5.8 ms | 5.35 ms |
| `/data` 256 KiB read, plain | 29.7 ms | 22.6 ms | 23.1 ms |
| `/data` 256 KiB read, encrypted | 58.8 ms | 34.6 ms | 28.2 ms |
| Program start (hello, 77 KiB through the VFS) | 11 ms read, 0.8 ms start | | 5.9 ms read, 0.75 ms start |

**What this says**
- The driver itself is now fast once it is given work in batches: **10 times** the old throughput for large and batched reads.
- **A single request waited on is not faster; it is 15% slower** (kick message, sleep, wake instead of one call). The rings pay off only for callers that have more than one request to give. That is why the file numbers barely moved: the store reads one 4 KiB block per request, each waiting on the one before, and the VFS asks the store for 3,840 bytes at a time. Only the encrypted volume gained clearly (one request instead of two per block: -19%), and the system image a little (windows).
- So the gain the rings make possible is real, but it is collected by **stage 3** (multi-block requests from the VFS down: the store would read a whole file's run of blocks in one request) and by readahead in the store. That is now the next stage, with the numbers above as its baseline: the block driver is no longer the limit.

**Checks:** `make qemu-test` 278 PASS (nine rings tests: batches; a write on a ring read back with the plain call; 64 KiB in one request; 80 requests through a 32-entry ring; six kinds of malformed request; a garbage index in the client's own ring; a request the device never answers, caught by the per-request watchdog; a kick sent as a call), `session-test` (plain and encrypted), `volume-test`, `table-test`, `qemu-test-encrypted`, `chaos` (seeds 1-3, the monkey kills the block driver among others) and `fuzz` (seeds 1-4). The fuzzer found one bug of mine: a `BLK_KICK` sent as a call was never answered, so the caller waited for ever; it is answered now and has a test.

**Not done from the stage 2 row:** the old `BLK_READ`/`BLK_WRITE` calls stay (the test conductor and `make disk-bench` still use them, and they are what the board overlays implement); round-robin fairness has no test of its own; completions are woken one slot at a time, not once per batch of completions.

## Stage 3: batching in the store and the VFS (2026-12-09)

Stage 2 showed the driver is no longer the limit once it is given more than one request; this stage gives it more.
- **`LFS_READ` (new store operation):** a byte range of a file's blocks in one call (`key` of the first block, offset and length of at most 4096 bytes, running into the next block if need be; holes read as zeros). The VFS uses it for every read, so a 3,840-byte chunk is one call to the store instead of one or two. The store does the same per-block work as for `LFS_GET` (same function, `fetch_block`: domain lock check, unsealing, the last-block cache, the "fail the next read" hook), so a locked domain still answers "locked" and an I/O error is never taken for a hole. The range may not run into reserved keys or past the file's own keys.
- **Read-ahead in the store's device:** a read that is not in the window fetches the next 32 KiB from where it starts, in one request (a 4 KiB block, or in an encrypted volume a 4608-byte block with its metadata). It holds the bytes as the disk has them (ciphertext for an encrypted volume, never a user's files), every write drops it, a restarted store starts without one.
- **Not done:** a larger transfer between a client and the VFS (the 3,840-byte chunk is the page less its header, and the pages are single, per session); the system image already reads whole windows and one call per chunk.

| Files through the VFS, 256 KiB read | Stage 0 | After rings | Now |
|---|---|---|---|
| `/data` plain | 29.7 ms | 23.1 ms | 12.5 ms |
| `/data` encrypted | 58.8 ms | 28.2 ms | 17.0 ms |
| IPC calls per read (lfs / vfs) | 128 / 72 | 128 / 72 | 69 / 72 |

Plain reads are **2.4 times** and encrypted reads **3.5 times** faster than at the start; the rest of a read is IPC (141 calls at about 70 us) and the cipher (about 6% of the encrypted read). The system image (compressed, 230 KiB) reads in 9.4 ms against 26.3 ms at the start. Writes were not touched (about 2.2 MiB/s; unexplained 6 times slowdown over reads, still open).

**Checks:** the whole set as for stage 2, plus three new `LFS_READ` tests (a range over a block and a hole, malformed ranges, an I/O error is an error and the next read recovers). The suite's pass gate now fails on any `TEST` line that says FAIL: until now it only looked at a list of named tests, so one of my own new tests failed and the run still printed "ALL PASS".

## Stage 4: a restartable block driver (2026-12-09)

The rings and the data areas were already the kernel's objects, not the driver's, so they survive a crash; what was missing was telling the client quickly and redoing exactly what was lost.
- **Who is the driver now:** the new call `BLK_ATTACH` makes the driver attach to the caller's rings if it has not and answers with its *instance*, a number that is new at every start. A client waiting for completions asks every 100 ms; if the instance changed, the driver was restarted.
- **What is redone:** only the requests the old driver had *taken* (the submission ring's consumer index is past them) and not completed. Requests it had not yet taken are still in the ring and the new driver finds them from the published indices; completions it had already published are still in the completion ring. The data of a write is still in the client's area, which the client does not touch until the batch ends, so repeating a request is safe. **The rings are never reset**: an earlier idea (start the page over) would have let a driver and a client disagree about indices and read a zeroed entry as a completion.
- **The storage server waits:** it sees no error. A batch lives through up to eight restarts (the kernel stops restarting a task that dies five times in a row anyway). A driver that is alive and silent is a different case: the client gives up after eight seconds, after the driver's own five-second watchdog would have restarted it.
- **A bug chaos found in my first version:** after a restart the client sent again every request the old driver had taken and the client had not yet seen complete, without first reading the completions the old driver had already published. A request that had in fact finished was run a second time, later, into a data area the client had meanwhile used for something else: files read back as bytes that matched no version (chaos seed 4, one run in several; seeds 1 to 3 and the stage 3 code were clean). Now the completion ring is read first, and every cookie carries the number of its batch, so an answer that arrives late is never taken for one of the current batch.
- **Tests:** `BLK_CRASH_ARM` (conductor only) makes the driver crash the moment ring requests are in flight. (1) A batch of four reads and four writes: no error, the reads are right, the disk holds the writes. (2) The store: eight blocks put, the sync (the driver dies while it writes the log) succeeds, every block reads back.

## Decisions needed (not taken)
1. **Order.** Proposed: 0 (done) → 1 → 2 → 3, then 4, 6, 7. Stage 0 says stage 5 pays (finding 3): move it up, after 3. The block caches (finding 1) are done. Stage 7 could come earlier if the desktop matters more
   than the disk.
2. **Request size and queue depth limits** for block (proposed: 64 KiB and the device's queue size). Bigger means more memory pinned per client.
3. **Accelerated graphics** (virtio-gpu 3D with a port of Mesa's MIT-licensed drivers, or a software Vulkan) is many weeks. Does it become a stage
   after 7, or stay out?
4. **The board** (ROCK 3C) has its own drivers in the GPL repository. Do they move to the ring shape too, and when? It has no IOMMU, so buffer grants
   there need the bounce-buffer question from `DRIVER-PACKAGES.md` decision 2.

## Risks
- **Stage 0 may show the driver is not the bottleneck.** Then the speed gain is smaller than hoped: the plan still unifies the drivers, but stages 2–3
  move down the list.
- **Shared rings are a new surface between client and driver.** A hostile client can write any index or length. The driver must treat every field
  as untrusted, which is what stage 1's hostile-peer tests are for.
- **More requests in flight means more ways to get a crash wrong.** This is why the restart test is its own stage (4), and the fault tests run in
  every stage.
