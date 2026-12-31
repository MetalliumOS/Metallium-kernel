# MetalliumOS

[![CI](https://github.com/MetalliumOS/Metallium-kernel/actions/workflows/ci.yml/badge.svg)](https://github.com/MetalliumOS/Metallium-kernel/actions/workflows/ci.yml)

A mobile operating system written in Rust: a capability microkernel for AArch64 with its drivers, storage, networking and sessions in user space.
It targets phones and tablets (touch first, small screens, programs that must not trust each other). The system is not tied to one device: it boots on
QEMU `virt`, and real hardware comes through a board's overlay, in its own repository.

> **Status: early.** The kernel and user space below boot and pass their tests on QEMU. The desktop, drawing and login screen are separate
> repositories (see [The pieces](#the-pieces)). It also runs on a real phone, through a board's overlay. Nothing here is audited: see [Limits](#limits).

## What is in it

- **Microkernel:** boot, MMU, per-task page tables, SMP (up to 32 cores) with fine-grained locking, a big.LITTLE-aware scheduler with real-time
  reservations, capabilities, synchronous and asynchronous IPC, shared memory, randomised address spaces (ASLR and KASLR), and an SMMUv3 IOMMU that
  confines each device to its driver's memory.
- **Drivers as confined user tasks:** virtio block, display, input, network and entropy, plus xHCI USB input. A crashed driver is restarted and its
  pages reclaimed; a hostile driver cannot make its device reach memory it was not given (tested).
- **Storage:** an EROFS system image (LZ4 and Zstandard) and a log-structured, power-cut-tested `/data` volume with an encrypted option
  (key slots, recovery key), compressed RAM and swap. A computer on the USB cable can be given the user's media folder (MTP, on a board with the USB pipes).
- **Multi-user sessions:** accounts and login (`sessiond`), per-user encrypted files, virtual terminals, and a program manager that installs,
  starts and supervises signed `.map` packages with manifest-granted rights.
- **Apps (MAR, the Metallium App Runtime):** an application SDK (and Rust `std`, in its own repository), windows drawn with the system's toolkit,
  permissions the user is asked for, intents, notifications, background tasks, services, live tiles, a clipboard and contacts, a file picker, updates with rollback.
- **No GPL code.** Everything is written from specifications and measurements: see [PROVENANCE.md](PROVENANCE.md).

## Quick start

The easiest way is the top-level [MetalliumOS](https://github.com/MetalliumOS/MetalliumOS) repository, which has this one and the others as submodules:

    git clone --recursive https://github.com/MetalliumOS/MetalliumOS
    cd MetalliumOS && make run

Or build from this repository alone, with Metallium-networking, Metallium-entropy and Metallium-graphics checked out next to it.
You need `qemu-system-aarch64`, a Rust toolchain with the `aarch64-unknown-none-softfloat` target, and `aarch64-linux-gnu-objcopy`
(more in [DEVELOPMENT.md](DEVELOPMENT.md)).

    make run          # boot in QEMU
    make run-window   # boot in a QEMU window with the built-in terminal
    make test         # host unit tests, then the QEMU integration tests

With the desktop (its lock screen is the login screen) next to this folder:

    make run-window DESKTOP=../Metallium-window-service

## The pieces

The kernel and its system programs are in this repository. The rest is separate, so each can change on its own:

| Repository | What it is |
|---|---|
| [MetalliumOS](https://github.com/MetalliumOS/MetalliumOS) | Everything pinned together as submodules: clone this one to build the whole system |
| **Metallium-kernel** (this one) | Kernel, drivers, storage, services, libraries, program manager, tools |
| [Metallium-window-service](https://github.com/MetalliumOS/Metallium-window-service) | The desktop: window protocol, compositor, the apps' UI toolkit, start screen, system UI, apps, and the lock screen, which is the login screen (first-boot setup, unlocking the data volume) |
| [Metallium-graphics](https://github.com/MetalliumOS/Metallium-graphics) | Drawing: command lists, the software renderer, surfaces and swapchains, GPU command streams |
| [Metallium-networking](https://github.com/MetalliumOS/Metallium-networking) | The IP stack, network service, virtio-net driver, HTTP client and tests |
| [Metallium-entropy](https://github.com/MetalliumOS/Metallium-entropy) | The virtio-rng driver that feeds the kernel's random generator |
| [Metallium-std](https://github.com/MetalliumOS/Metallium-std) | Rust's standard library for MetalliumOS programs (optional) |
| [Metallium-audio](https://github.com/MetalliumOS/Metallium-audio), [-camera](https://github.com/MetalliumOS/Metallium-camera), [-input](https://github.com/MetalliumOS/Metallium-input), [-qcom](https://github.com/MetalliumOS/Metallium-qcom) | Audio, camera and input stacks, and Qualcomm SoC protocol code, for boards that have the hardware |
| [Indigo-browser](https://github.com/MetalliumOS/Indigo-browser) | The browser, put into a desktop image when present |

Board overlays ([Metallium-fajita](https://github.com/MetalliumOS/Metallium-fajita) is the current one) are separate GPL-2.0-only repositories: they hold the board's drivers and platform code
([docs/BOARD-SYNC.md](docs/BOARD-SYNC.md)).

A desktop plugs in through a small contract ([docs/DESKTOP-INTERFACE.md](docs/DESKTOP-INTERFACE.md)), and its lock screen is the login screen. Without one, the
image boots to a built-in terminal (a text prompt asks for a locked data volume's passphrase) with no accounts.

## Documentation

| Document | Contents |
|---|---|
| [DEVELOPMENT.md](DEVELOPMENT.md) | Building, running, the test suites, working conventions and gotchas |
| [docs/KERNEL.md](docs/KERNEL.md) | The detailed reference: every kernel and user-space part, how it works, how it is tested, what is not done |
| [docs/ABI.md](docs/ABI.md) | System calls, capabilities, shared memory, threads, endpoints, the pager |
| [docs/PROGRAMS.md](docs/PROGRAMS.md) | The `.map` package format, the program manager, rights, signing |
| [docs/ENCRYPTION.md](docs/ENCRYPTION.md) | The encrypted data volume |
| [docs/MULTIUSER-PLAN.md](docs/MULTIUSER-PLAN.md) | Accounts, sessions and ttys |
| [docs/DESKTOP-INTERFACE.md](docs/DESKTOP-INTERFACE.md) | The contract a desktop implements, logging in included |
| [docs/DRIVER-PACKAGES.md](docs/DRIVER-PACKAGES.md) | Plan: swapping a driver without rebuilding the kernel |
| [docs/PORTING.md](docs/PORTING.md), [docs/BOARD-SYNC.md](docs/BOARD-SYNC.md) | What is portable, and what a board's overlay supplies |
| [docs/DRIVER-PLAN.md](docs/DRIVER-PLAN.md), [docs/DRIVER-STACKS-STUDY.md](docs/DRIVER-STACKS-STUDY.md) | Driver rings and fences with their measurements; a study of HarmonyOS NEXT's drivers |
| [PROVENANCE.md](PROVENANCE.md), [SECURITY.md](SECURITY.md) | Where each component comes from; security policy |

## Limits

Stated plainly, as the detailed status in [docs/KERNEL.md](docs/KERNEL.md#status-what-is-real-what-is-not) does:

- The kernel is **unaudited**. It runs on QEMU and on one phone.
- There are **no side-channel mitigations** (Spectre-style speculation, cache and TLB timing, rowhammer). Isolation is page tables, capabilities and
  the IOMMU, nothing more.
- No verified or secure boot. Real mobile hardware drivers are young (on the phone: display, touch, keys, storage, the GPU, Wi-Fi, camera, battery status, experimental audio and the modem's boot; no mobile data or sensors yet).
- The storage layer has limits: `/data` holds at most 1024 files and directories, with paths under 128 bytes, and a file is at most 16 MiB.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
