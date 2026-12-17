# MetalliumOS

[![CI](https://github.com/MetalliumOS/Metallium-kernel/actions/workflows/ci.yml/badge.svg)](https://github.com/MetalliumOS/Metallium-kernel/actions/workflows/ci.yml)

A mobile operating system written in Rust: a capability microkernel for AArch64 with its drivers, storage, networking and sessions in user space.
It targets phones and tablets (touch first, small screens, programs that must not trust each other). It boots today on QEMU `virt`; real boards
come through separate board-port repositories.

> **Status: early.** The kernel and user space below boot and pass their tests on QEMU. The desktop, drawing and login screen are separate
> repositories (see [The pieces](#the-pieces)). It also runs on a phone, the OnePlus 6T, through [Metallium-fajita](https://github.com/MetalliumOS/Metallium-fajita). Nothing here is audited: see [Limits](#limits).

## What is in it

- **Microkernel:** boot, MMU, per-task page tables, SMP (up to 32 cores) with fine-grained locking, a big.LITTLE-aware scheduler with real-time
  reservations, capabilities, synchronous and asynchronous IPC, shared memory, randomised address spaces (ASLR and KASLR), and an SMMUv3 IOMMU that
  confines each device to its driver's memory.
- **Drivers as confined user tasks:** virtio block, display, input, network and entropy, plus xHCI USB input. A crashed driver is restarted and its
  pages reclaimed; a hostile driver cannot make its device reach memory it was not given (tested).
- **Storage:** an EROFS system image (LZ4 and Zstandard) and a log-structured, power-cut-tested `/data` volume with an encrypted option
  (key slots, recovery key), compressed RAM and swap.
- **Multi-user sessions:** accounts and login (`sessiond`), per-user encrypted files, twelve virtual terminals, and a program manager that installs,
  starts and supervises signed `.map` packages with manifest-granted rights.
- **No GPL code.** Everything is written from specifications and measurements: see [PROVENANCE.md](PROVENANCE.md).

## Quick start

The easiest way is the top-level [Metallium-OS](https://github.com/MetalliumOS/Metallium-OS) repository, which has this one and the others as submodules:

    git clone --recursive https://github.com/MetalliumOS/Metallium-OS
    cd Metallium-OS && make run

Or build from this repository alone. 
You need `qemu-system-aarch64`, a Rust toolchain with the `aarch64-unknown-none-softfloat` target, and `aarch64-linux-gnu-objcopy`
(more in [DEVELOPMENT.md](DEVELOPMENT.md)).

    make run          # boot in QEMU
    make run-window   # boot in a QEMU window with the built-in terminal
    make test         # host unit tests, then the QEMU integration tests

With the desktop and login screen next to this folder:

    make run-window DESKTOP=../Metallium-window-service GREETER=../Metallium-greeter

## The pieces

The kernel and its system programs are in this repository. The rest is separate, so each can change on its own:

| Repository | What it is |
|---|---|
| [Metallium-OS](https://github.com/MetalliumOS/Metallium-OS) | Everything pinned together as submodules: clone this one to build the whole system |
| **Metallium-kernel** (this one) | Kernel, drivers, storage, services, libraries, program manager, tools |
| [Metallium-window-service](https://github.com/MetalliumOS/Metallium-window-service) | The desktop: window protocol, compositor with blur and glass, client library, home screen |
| [Metallium-graphics](https://github.com/MetalliumOS/Metallium-graphics) | Drawing: command lists, the software renderer, surfaces and swapchains, glass |
| [Metallium-greeter](https://github.com/MetalliumOS/Metallium-greeter) | The login screen: unlock the data volume, first-boot setup, log in, recovery key |
| [Metallium-networking](https://github.com/MetalliumOS/Metallium-networking) | The IP stack, network service, virtio-net driver, HTTP client and tests |
| [Metallium-entropy](https://github.com/MetalliumOS/Metallium-entropy) | The virtio-rng driver that feeds the kernel's random generator |

The board ports ([Metallium-os-rock3c](https://github.com/MetalliumOS/Metallium-os-rock3c) for the Radxa ROCK 3C, [Metallium-fajita](https://github.com/MetalliumOS/Metallium-fajita) for the OnePlus 6T) are separate GPL-2.0-only repositories, because their drivers are ported from Linux and U-Boot.

A desktop plugs in through a small contract ([docs/DESKTOP-INTERFACE.md](docs/DESKTOP-INTERFACE.md)) and so does a login screen
([docs/GREETER-INTERFACE.md](docs/GREETER-INTERFACE.md)). Without either, the image boots to a built-in terminal and a text prompt.

## Documentation

| Document | Contents |
|---|---|
| [DEVELOPMENT.md](DEVELOPMENT.md) | Building, running, the test suites, working conventions and gotchas |
| [docs/KERNEL.md](docs/KERNEL.md) | The detailed reference: every kernel and user-space part, how it works, how it is tested, what is not done |
| [docs/ABI.md](docs/ABI.md) | System calls, capabilities, shared memory, threads, endpoints, the pager |
| [docs/PROGRAMS.md](docs/PROGRAMS.md) | The `.map` package format, the program manager, rights, signing |
| [docs/ENCRYPTION.md](docs/ENCRYPTION.md) | The encrypted data volume |
| [docs/MULTIUSER-PLAN.md](docs/MULTIUSER-PLAN.md) | Accounts, sessions and per-user encryption |
| [docs/DESKTOP-INTERFACE.md](docs/DESKTOP-INTERFACE.md), [docs/GREETER-INTERFACE.md](docs/GREETER-INTERFACE.md) | The contracts a desktop and a login screen implement |
| [docs/DRIVER-PACKAGES.md](docs/DRIVER-PACKAGES.md) | Plan: swapping a driver without rebuilding the kernel |
| [docs/PORTING.md](docs/PORTING.md), [docs/BOARD-SYNC.md](docs/BOARD-SYNC.md) | What is portable, and the log of changes shared with the board port |
| [docs/ROADMAP.md](docs/ROADMAP.md) | The early plan, kept as written |
| [PROVENANCE.md](PROVENANCE.md), [SECURITY.md](SECURITY.md) | Where each component comes from; security policy |

## Limits

Stated plainly, as the detailed status in [docs/KERNEL.md](docs/KERNEL.md#status-what-is-real-what-is-not) does:

- The kernel is **unaudited**. It runs on QEMU and on one phone (the OnePlus 6T, [Metallium-fajita](https://github.com/MetalliumOS/Metallium-fajita)); the ROCK 3C port is earlier.
- There are **no side-channel mitigations** (Spectre-style speculation, cache and TLB timing, rowhammer). Isolation is page tables, capabilities and
  the IOMMU, nothing more.
- No verified or secure boot. Real mobile hardware drivers are only starting (on the 6T: display, touch, storage, the GPU and the modem's boot; no mobile data, camera, sensors or power management yet).
- User programs cannot use floating point or SIMD registers yet.
- The storage layer has limits: `/data` holds at most 1024 files and directories, with paths under 128 bytes.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
