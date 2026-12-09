# Metallium-OS

A mobile operating system written in Rust: a capability microkernel for AArch64 with its drivers, storage, networking and sessions in user space.
It targets phones and tablets (touch first, small screens, programs that must not trust each other). It boots today on QEMU `virt`; real boards
come through separate board-port repositories.

> **Status: early.** The kernel and user space below boot and pass their tests on QEMU. The desktop, toolkit and login screen are separate
> repositories (see [The pieces](#the-pieces)). Nothing here is audited or has run on a phone yet: see [Limits](#limits).

## Screenshots

Captured from QEMU `virt` at 1024×768, on the system as it boots today. The desktop and login screen are separate repositories: [eclipse-shell](https://github.com/anthonydarkoonx/eclipse-shell) and [metallium-greeter](https://github.com/anthonydarkoonx/metallium-greeter).

<table>
<tr><td align="center"><img src="docs/images/greeter-setup.png" width="300"><br><sub>First boot: make the administrator</sub></td><td align="center"><img src="docs/images/greeter-login.png" width="300"><br><sub>Log in</sub></td><td align="center"><img src="docs/images/greeter-personalised.png" width="300"><br><sub>Login screen in the last user's look (here: light theme)</sub></td></tr>
<tr><td align="center"><img src="docs/images/home.png" width="300"><br><sub>Start screen</sub></td><td align="center"><img src="docs/images/dropdown.png" width="300"><br><sub>Status bar dropdown</sub></td><td align="center"><img src="docs/images/programs.png" width="300"><br><sub>Program list</sub></td></tr>
<tr><td align="center"><img src="docs/images/settings.png" width="300"><br><sub>Settings</sub></td><td align="center"><img src="docs/images/personalise.png" width="300"><br><sub>Personalise</sub></td><td align="center"><img src="docs/images/terminal.png" width="300"><br><sub>Terminal, running <code>fetch</code></sub></td></tr>
</table>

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

You need `qemu-system-aarch64`, a Rust toolchain with the `aarch64-unknown-none-softfloat` target, and `aarch64-linux-gnu-objcopy`
(more in [DEVELOPMENT.md](DEVELOPMENT.md)).

    make run          # boot in QEMU
    make run-window   # boot in a QEMU window with the built-in terminal
    make test         # host unit tests, then the QEMU integration tests

With the desktop and login screen next to this folder:

    make run-window DESKTOP=../eclipse-shell GREETER=../metallium-greeter

## The pieces

The kernel and its system programs are in this repository. The rest is separate, so each can change on its own:

| Repository | What it is |
|---|---|
| **metallium-os** (this one) | Kernel, drivers, storage, services, libraries, program manager, tools |
| [eclipse-ui](https://github.com/anthonydarkoonx/eclipse-ui) | The Metro-style toolkit: protocol, client library, themes, fonts, on-screen keyboard |
| [eclipse-shell](https://github.com/anthonydarkoonx/eclipse-shell) | The desktop: start screen, program list, action centre, and Settings, Files, Terminal and other programs |
| [metallium-greeter](https://github.com/anthonydarkoonx/metallium-greeter) | The login screen: unlock the data volume, first-boot setup, log in, recovery key |
| [GlieseWM](https://github.com/anthonydarkoonx/GlieseWM) | A tiling window manager for the same desktop contract |
| [metallium-networking-userspace](https://github.com/anthonydarkoonx/metallium-networking-userspace) | The IP stack, network service, virtio-net driver, HTTP client and tests |
| [metallium-entropy-userspace](https://github.com/anthonydarkoonx/metallium-entropy-userspace) | The virtio-rng driver that feeds the kernel's random generator |

The ROCK 3C board port is a separate GPL-2.0-only repository, because its drivers are ported from Linux and U-Boot.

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

- The kernel is **unaudited**, and has only run on QEMU (the board port is early).
- There are **no side-channel mitigations** (Spectre-style speculation, cache and TLB timing, rowhammer). Isolation is page tables, capabilities and
  the IOMMU, nothing more.
- No verified or secure boot, and no real mobile hardware drivers yet (radio, camera, sensors, power management).
- User programs cannot use floating point or SIMD registers yet.
- The storage layer has limits: `/data` holds at most 1024 files and directories, with paths under 128 bytes.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
