# Driver and stack plan: rings, buffers, fences (plan, 2026-12-09)

Status: **plan only**. Nothing here is built.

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

**Network** (`netdrv` ↔ `netd`): already a shared ring (`netring`) with interrupt and `IRQ_RAISE` wake-ups, and no IPC per packet.

**Display** (`user/src/gpu.rs`): virtio-gpu 2D, one scanout. Clients draw into a shared framebuffer and ask for rectangles to be presented
(`GPU_FLUSH2`). No fences and no vsync.

**Measuring:** `quick-bench` measures IPC lock scaling only. Nothing measures disk throughput, boot time or program start.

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

## Decisions needed (not taken)
1. **Order.** Proposed: 0 → 1 → 2 → 3, then 4, 6, 7. Stage 5 only if stage 0 shows it pays. Stage 7 could come earlier if the desktop matters more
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
