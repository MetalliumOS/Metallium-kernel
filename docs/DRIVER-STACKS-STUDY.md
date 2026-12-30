# Drivers and their stacks in HarmonyOS NEXT (HongMeng), and what fits MetalliumOS (study, 2026-12-09)

Status: **study only**, as written on 2026-12-09. Nothing here is a decision; what was built afterwards is in `docs/DRIVER-PLAN.md`.

Scope: HarmonyOS NEXT, Huawei's Linux-free system on the HongMeng kernel. **OpenHarmony is deliberately left out.** It is a different system: a
framework that runs on Linux or LiteOS, and nothing in it says how NEXT's kernel handles drivers.

## Sources, and how much they can tell

The HongMeng kernel is closed. Per DARKNAVY, it has also been encrypted in NEXT's firmware since the second half of 2024, so outsiders cannot inspect
it. What is known comes from:

1. **The paper** (primary, read in full):
   - *Microkernel Goes General: Performance and Compatibility in the HongMeng Production Microkernel*, Haibo Chen et al., OSDI 2024.
   - It describes the kernel on Kirin 9000 phones (smartphones are where it is now deployed), in cars and in routers.
   - <https://www.usenix.org/conference/osdi24/presentation/chen-haibo>
2. **DARKNAVY** (reverse engineering of NEXT Developer Preview 2, with system privileges), which names the services:
   <https://www.darknavy.org/darknavy_insight/the_most_groundbreaking_new_security_ecosystem_of_2024/>
3. **Promon** (user-space analysis on a Mate 60), whose kernel details come from the paper: <https://promon.io/security-news/harmonyos-next>
4. **DEKRA, Black Hat Europe 2025**, *Breaking the Harmony*. Mostly app security. Its one kernel slide lists "Microkernel; capability-based IPC; Linux
   ABI support + driver container model; HKIP; CC EAL 6+". It also warns "HarmonyOS NEXT ≠ OpenHarmony".
   <https://i.blackhat.com/BH-EU-25/eu-25-Wallace-Breaking-The-Harmony.pdf>
5. **Huawei's NEXT developer pages** on Vulkan, XEngine Kit and Graphics Accelerate Kit. These are rendered by script and could not be read here (one
   answered 503). What is reported about them is marked as such below.

**Not public by any of these:**
- which GPU kernel driver NEXT ships, and whether it has a native data path;
- which process runs the TCP/IP stack on phones, and its design;
- how Wi-Fi, camera and display drivers are split;
- how the user-space Vulkan/GLES driver reaches the GPU driver;
- how the compositor talks to the display.

The design document below covers what is known and says plainly where it stops.

## 1. The kernel and its services

- **Core kernel** (90k lines in a restricted subset of C, semi-formally verified): the scheduler, the serial and timer drivers, and access control.
  Everything else is a service, over a million lines in all.
- **Services on a NEXT phone** (DARKNAVY's names, consistent with the paper's phone configuration):

  | Service | Where it runs |
  |---|---|
  | `procmgr` (processes), `memmgr` (memory), `fsmgr` (file systems) | Kernel mode |
  | Network communication, and the device drivers (`devhost`) | User mode |

  DARKNAVY says this trades "a small amount of performance for improved security". The paper's phone layout:

  | Isolation class | Phone services |
  |---|---|
  | IC1: kernel space, each service its own domain | Process manager, memory manager, file system, *native* driver container |
  | IC2: user space | Linux driver container, power manager, frequency governor |

  The file system and the memory manager are **merged into one service on phones** (only there).
- **Isolation classes**, chosen per product rather than at design time:

  | Class | Where | Isolation | What runs there |
  |---|---|---|---|
  | IC0 | In the kernel | None | Only the Linux-ABI shim |
  | IC1 | Kernel space | Watchpoint domains (ARM) or PKS domains (Intel). Binary scanning plus pointer authentication (CFI) stop privileged instructions; a secure monitor guards page tables | Performance-critical, validated services |
  | IC2 | User space, ordinary address spaces | As in other microkernels | Everything else |

  IC1 halves service-to-service IPC time. **No third-party code may run in IC1**, which is why reused drivers are never placed there. Cars, routers
  and the TEE run every service in IC2.
- **IPC.** Synchronous RPC by thread migration: the kernel switches stack, instruction pointer and protection domain, without going through the
  scheduler. Arguments travel in registers, larger ones through shared memory. DARKNAVY names the kernel objects `ACTV` and `ACTVPOOL`, plausibly the
  migrating activations and their stack pools. The paper adds three things it says earlier designs missed:

  | Problem | HongMeng's answer |
  |---|---|
  | Stacks for many callers | Pre-bound in hot services (process manager, memory manager, file system); an adaptive pool elsewhere |
  | A call made when memory has run out | A reserved pool, so the kernel can still reach the memory manager to reclaim |
  | Who pays for the work | Time, energy *and* memory are charged to the program at the root of the call chain, not to the service |
- **System calls.** A shim turns Linux system calls into IPC. DARKNAVY saw two families:
  - `lsyscall`: Linux system calls in nine groups, dispatched "via a class RPC mechanism";
  - `archsyscall`: native calls (IPC, RPC).

  The shim also keeps each process's fd table and poll list in one place, so `poll`, `fork` and `ioctl` work. `ioctl` on a device is routed through
  the file-system service to the driver.
- **Address tokens and paging in the kernel.**
  - **Address tokens:** some kernel objects (page tables, the poll list, a cache of free pages) sit on their own pages, mapped read-only or read-write
    into the service that manages them.
  - **Paging in the kernel:** with those tokens, an anonymous page fault is served in the kernel from pages the memory manager handed over in advance,
    and logged for the manager. Faults became 33 to 75% faster.
- **User space observed on NEXT** (Promon): a musl fork (libc and loader in one file, `ld-musl-aarch64.so.1`), a Linux-like `/proc`, EROFS and HMDFS.

Numbers (paper):
- Phone IPC rate: 41k a second, against a router's 0.6k.
- App startup: 17% faster than an optimised Linux 5.10.
- Frame drops: 10% fewer than that Linux.

## 2. Drivers

**Why reuse:**
- A router needs fewer than 20 drivers; a phone or car more than 700.
- Huawei estimated rewriting them at more than 5,000 person-years, and some exist only as binaries.
- So NEXT runs Linux's drivers unmodified.

**Linux Driver Container (LDC)**, in user space (IC2), run by `devhost` in DARKNAVY's naming:

- **What it is:** Linux itself (4.4, 4.19 or 5.10) as a user-space runtime that supplies every kernel API a driver calls. Its scheduler is removed.
  Threads and memory come from HongMeng, so nothing is scheduled or managed twice, as it would be in a virtual machine.
- **DC-base**, a thin layer under it: a virtual architecture, a virtual timer, a virtual interrupt chip, and a linear map so that `virt_to_phys` works.
  Moving it from 4.19 to 5.10 took fewer than 100 changes.
- **Only drivers are reused**, never Linux's file systems or network stack.
- **Reused on phones:** over 700 drivers, including camera, display, audio, NPU/GPU and storage.
- **Exceptions:** drivers that use privileged instructions (`smc`, the interrupt controller) fault in user space. They are binary-patched, or ported
  into the core kernel.
- **Why user space:** "to preserve security … and avoid license contamination" (the drivers are GPL).
- **Spreading the risk:** critical drivers are put in *separate* LDCs and watched by watchdogs. Their slide: "Linux ABI + driver container model".

**Device manager:**
- **Starts the containers,** both the Linux ones and the native one.
- **Registers each device in the VFS.** An `ioctl` on `/dev/x` reaches the file-system service, which forwards it over IPC to the container that owns
  the device.

**Twin drivers** (control plane / data plane split):
- **When it is used:** a driver whose speed matters, such as app startup or the camera.
- **The split:**
  - Data path: the I/O interrupts and data handling are rewritten as a small *native* driver in the native driver container (IC1, kernel space).
  - Control path: init, suspend, resume, other interrupts and errors stay with the Linux driver.
- **Keeping them in step:**
  - At start, the Linux side passes the device's details to the native side.
  - When the Linux side changes state (a non-I/O interrupt, an error), it pushes the change over IPC.
  - The native side never changes state itself: it sends errors back.
- **Result:** the paper names only UFS storage. Block I/O was about 40% of Linux's speed without the split; with it, Linux's speed, 140% better at
  4 KiB. Every other driver is unmodified.

**DMA, faults, restarts:**
- **DMA:** confined by the SMMU, whose own driver is a separate native container.
- **Linear map:** limited to the container's own pages.
- **Restarts in the TEE:** drivers are treated as stateless and micro-rebooted in hundreds of milliseconds, where a monolithic kernel would need a
  whole reboot.
- **Restarts in the phone OS:** restarting stateful services is listed as future work.

**Huawei's lessons** (§7):
- "compatible first, then nativize gradually";
- check compatibility by large-scale testing, since a specification alone is insufficient;
- deploy early, then optimise;
- low-probability hardware faults become common at scale;
- a big kernel lock does not scale at 61k system calls a second.

## 3. The stacks above the drivers

### Graphics and Vulkan

What is known:
- **GPU kernel driver:** the NPU/GPU kernel drivers are reused Linux drivers in the LDC (paper). Whether any has a native data path is not stated.
- **APIs:** NEXT offers OpenGL ES and Vulkan to programs. As reported (the pages could not be read here), Vulkan has been there since HarmonyOS 4.0 /
  API 10, with SPIR-V shaders, and ArkGraphics 3D needs "OpenGL ES 3.2 or later or Vulkan 1.0 or later".
- **Huawei extensions:** XEngine Kit adds GPU spatial upscaling over Vulkan (`HMS_XEG_EnumerateDeviceExtensionProperties`, HarmonyOS 6.0 SDK).
  Graphics Accelerate Kit adds Vulkan frame generation.
- **Sharing GPU memory:** NEXT's developer docs have native buffers, native windows, native images, vsync and GPU/CPU memory fences (page titles seen;
  contents not readable). So GPU memory is shared between processes as buffers with fences, and frames are paced by vsync.
- **Phone results** that touch this path: 10% fewer frame drops than Linux, and 10% lower video interrupt latency. The latency gain comes from handling
  the whole interrupt at once rather than in a second, deferred interrupt.

Not public: the user-space GL/Vulkan driver, how its commands reach the LDC's GPU driver (presumably `ioctl` through the device manager, like every
driver), the compositor, and the display path.

### Networking

What is known:
- **Location:** network communication runs in user mode on NEXT (DARKNAVY).
- **Not Linux's stack:** the LDC deliberately reuses drivers, not Linux's network stack (paper). The router configuration draws a separate
  "Network Stack" service.
- **Speed** (LMbench, Kirin 9000, against an optimised Linux 5.10), "mainly due to the simplified handling procedure":

  | Measure | Linux | HongMeng |
  |---|---|---|
  | TCP latency, 16 B | 21.2 µs | 17.2 µs |
  | TCP latency, 1K across cores | 38.0 µs | 25.7 µs |
  | TCP bandwidth | 1812 MB/s | 3109 MB/s |
  | UDP latency, 16 B | 17.8 µs | 19.5 µs (a little slower) |
- **Routers:** 30% less OS memory, so 30% more clients.

Not public: the phone's network process, its design, and the Wi-Fi driver path (the Wi-Fi driver itself is presumably one of the reused Linux
drivers).

### Storage

The best-documented stack:
- **Driver:** UFS, with a twin driver: control in the LDC, data path native.
- **File system:** in the kernel (IC1), merged with the memory manager on phones.
- **Page cache:** one shared cache instead of one in each service. Page-cache faults are 30% faster, and memory use is 37% lower (190 to 120 MB).

## 4. Against MetalliumOS

| Topic | HarmonyOS NEXT | MetalliumOS today |
|---|---|---|
| Where drivers come from | 700+ unmodified Linux drivers in user-space containers | Our own Rust drivers (`blk`, `gpu`, `kbd`, `netdrv`, xHCI, audio) |
| Isolation of a driver | User-space LDC; critical ones in separate LDCs | Each driver its own task, with only its device's capabilities (`kernel/src/devices.rs` grants) |
| Fast data paths | Twin drivers, data path native in kernel space | All in user space; network on a shared ring (`netring`) with `IRQ_RAISE` wake-ups; block over IPC |
| DMA | SMMU; its driver isolated | IOMMU stream per driver, limited to the registry's DMA objects; a fault condemns the driver |
| Reaching a driver | `ioctl` on a `/dev` node → file-system service → container | Per-class protocols (`metallium-driver-rt` `proto::{blk,gpu,input,net}`) over endpoints and shared pages |
| Restart | Micro-reboot of stateless drivers (TEE), watchdogs | Kernel restarts boot drivers; planned `drvmgr` restarts package drivers, then falls back to the embedded copy |
| Services in kernel space | Process, memory, file system, native drivers (IC1) | None: only the kernel is privileged |
| IPC | Synchronous RPC by migration; charged to the root caller; reserved pool for out-of-memory | `IPC_CALL`/`IPC_SEND`, rings, shared session pages; charged to the service |
| Network stack | Own user-mode service, not Linux's | `netd`, own user-space service, fed by `netdrv` |
| GPU / Vulkan | Reused Linux GPU driver; GLES and Vulkan; buffers with fences and vsync | virtio-gpu 2D, one scanout, shared framebuffer, software composition in Eclipse; no GL or Vulkan |

## 5. What to take, and what not

**Not this: the Linux driver container.** It is NEXT's central driver idea, and it is ruled out here:
- It runs GPL-2.0 Linux code inside the system. The project rule is no GPL-derived code, and clean-room only. Huawei itself keeps the container in
  user space partly to avoid "license contamination".
- Even kept in a separate repository (as the board's GPL drivers are), it means maintaining a Linux tree and a C toolchain.

So every driver here is our own. The aim is a small set done well, plus a structure that makes each new one cheap and safe.

**Not this either: services in kernel space (IC1).** That needs per-service hardware domains (watchpoints, pointer authentication, a secure monitor),
a large and risky kernel project, done to save half of an IPC. Measure first (item 2).

**Worth taking, in order of value for the effort:**

1. **Split control and data paths, in user space.** Keep set-up, reset, power and errors in the driver's slow path. Put the data path on a ring in
   shared memory with interrupt wake-ups, instead of an IPC per request.

   The network path already works this way. **Block is the candidate**, exactly as UFS was for Huawei: `blk.rs` → storage → VFS is IPC per request
   today. Huawei's own numbers say this split alone went from 40% to 100% of Linux.
2. **Measure IPC frequency before making IPC faster.** Their main finding: the cost is the *number* of calls and state kept twice, more than the cost
   of one call. Add a per-endpoint call counter (in `SYSINFO` or `fetch`) and read it during a desktop session and a program start.
3. **Merging coupled services as a build option.** NEXT merges the file system and memory manager on phones only, and keeps them separate elsewhere.
   Our candidates are storage + VFS and `netdrv` + `netd`. Do it only where item 2 shows the traffic, and keep the separate build for tests and for
   builds that put security first.
4. **Charge work to the caller.** NEXT charges time, energy and memory to the program at the root of a call chain. Ours charges the service, so a
   program that hammers the VFS hides behind it. Matters as soon as programs compete.
5. **A reserved path when memory runs out.** They found that the call to the memory manager made out of memory also fails, and keep a reserved pool
   for it. Worth a chaos or fuzz case against our pager (`kernel/src/pager.rs`).
6. **Spread the risk and restart stateless drivers quickly.** NEXT has separate containers for critical drivers and micro-reboots of stateless ones.
   We already have one task per driver and kernel restarts. What to add: timing of how fast each driver is back, and a list of which drivers are
   stateless and so safe to restart blind.
7. **Large-scale compatibility testing over specifications** (their lesson). For us, that means growing the QEMU checks and the fuzzer with every
   driver, which is already the habit.

## 6. A graphics path toward Vulkan, given the above

What NEXT has, and we would need in some form:

| Layer | Role |
|---|---|
| GPU kernel driver | Contexts, buffer objects, command submission, fences |
| Shareable buffers | GPU memory shared between processes |
| Frame pacing | Fences and vsync |
| User-space driver | Gives programs Vulkan and GLES |

In order:

1. **Buffers with fences and vsync, still in software.** Programs draw into buffers they hand to Eclipse with a "finished" fence. Eclipse composes and
   presents on a vsync tick. Eclipse's window buffers are most of this already; the fence and a queue of more than one buffer are missing.
2. **GPU commands in QEMU.** virtio-gpu's 3D mode passes GL (virgl) or Vulkan (Venus) commands to the host's GPU. Our driver would need contexts,
   resources, command submission and fences. Programs would need Mesa's virgl or Venus user-space driver, which is MIT-licensed, ported to our ABI.
   That is many weeks.
3. **Vulkan without a GPU.** A software Vulkan (Mesa's lavapipe, MIT, needs LLVM) or a smaller CPU renderer of our own behind a Vulkan-like API.
4. **The board's Mali GPU.** The kernel driver available is GPL, so it would belong in the board's GPL repository, if anywhere.

## 7. Networking, given the above

Our shape already matches NEXT's: our own stack in a user-space service, separate from the NIC driver, joined by a ring. Their speed came from a
"simplified handling procedure", not a faster IPC. The next step is the measurement in §5 item 2 on `netd` ↔ `netdrv`, then trimming the per-packet
path. Wi-Fi would be a large driver-and-protocol project; nothing on QEMU `virt` needs it.

## 8. Decisions this would need (not taken)

1. Is a GPL Linux driver container ever acceptable, even in a separate repository? The recommendation is **no**.
2. Which first:
   - performance: the IPC counter, then the block data path on a ring; or
   - graphics: buffers, fences and vsync.
3. Is accelerated graphics in QEMU (virtio-gpu 3D plus a Mesa port) a goal, given its size?
4. Should the restart work (stateless list, restart timing) go into the `drvmgr` plan (`docs/DRIVER-PACKAGES.md` 3b-iii) before it is built?

The plan that follows from this study: `docs/DRIVER-PLAN.md`.
