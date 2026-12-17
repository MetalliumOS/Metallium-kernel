# Developing Metallium-OS

How to build, run and test the system, and the conventions that keep it working. For what the system contains, see the [README](README.md) and
[docs/KERNEL.md](docs/KERNEL.md).

## Set up

Clone the repositories side by side in one folder, because the Cargo manifests reach into each other with relative paths:

    Metallium-kernel/                this repository (the build runs from here)
    Metallium-networking/            network service and driver (required)
    Metallium-entropy/               entropy driver
    Metallium-window-service/        the desktop (optional: DESKTOP=)
    Metallium-graphics/              drawing, used by the desktop and the greeter (path dependency of the greeter)
    Metallium-greeter/               the login screen (optional: GREETER=)

You need:

- `qemu-system-aarch64`;
- a nightly Rust toolchain with the `aarch64-unknown-none-softfloat` target: the build uses `-Z` options, and no version is pinned yet (it is
  developed on nightly 2026-10-01);
- `aarch64-linux-gnu-objcopy` and Python 3;
- `mkfs.erofs` (erofs-utils), used to build the system image and as a test oracle. `tools/mkdisk.py` has a Python fallback.
- `zstd` and `lz4` command-line tools, used by tests as oracles only.

## Build and run

    make run                  # boot on the serial console
    make run SMP=2            # 1 to 4 cores
    make run RAM_MIB=32       # RAM size, passed to the kernel through QEMU fw_cfg
    make run-window           # a QEMU window with the built-in terminal
    make run-window SCREEN=540x1170   # a phone-shaped display (default 1024x768)

A desktop and a login screen are linked in at build time by pointing at their repositories
([docs/DESKTOP-INTERFACE.md](docs/DESKTOP-INTERFACE.md), [docs/GREETER-INTERFACE.md](docs/GREETER-INTERFACE.md)):

    make run-window DESKTOP=../Metallium-window-service GREETER=../Metallium-greeter

To build just the pieces: `make desktop-programs DESKTOP=...`, `make desktop-lib DESKTOP=...`, `make greeter-lib GREETER=...`.

## Tests

`make test` runs everything below that is part of the standard run. The Makefile has a comment above every target.

| Target | What it checks |
|---|---|
| `make host-test` | Host unit tests of the libraries (also `cargo test --workspace`) |
| `make qemu-test` | The QEMU integration test: the conductor's TEST lines, asserted from the console transcript |
| `make qemu-test-up` | The same on one CPU (the uniprocessor configuration) |
| `make qemu-test-noncoherent` | The SMMU declared non-coherent, so every CPU write it must see is cleaned |
| `make aslr-replay`, `kaslr`, `stack-guard`, `service-maps`, `entropy` | Address-space randomisation and stack hardening |
| `make fuzz` | Hostile system calls from a task with mixed capabilities, then a leak audit (`SEED=n`) |
| `make chaos` | A monkey kills services at random while a workload runs (`CHAOS_SEED=n`); not part of `make test` |
| `make session-test`, `greeter-test`, `tty-test`, `touch-test`, `volume-test`, `usb-test` | Accounts and login, the greeter, the virtual terminals, touch input, the encrypted volume, USB |
| `make quick-bench`, `quick-net`, `quick-sched`, `quick-programs` | Boot, run one group of the conductor's tests, and stop |
| `make disk-bench` | Disk and file-read timings (block driver, VFS reads, cipher, LZ4, program start; plain and encrypted `/data`) on its own scratch disk `build-bench.img`: `disk.img` is never touched. Results: `docs/DRIVER-PLAN.md` |
| `make provenance-check` | Verifies the Zstandard tables against RFC 8878 (needs the network once) |

Library tests also run under Miri. The long ones run reduced there (`cfg!(miri)`).

## Conventions

- **No GPL-derived code.** Everything is written from public specifications, hardware documentation, or measurements. Do not copy from, or derive
  code from, Linux or other copyleft sources, and say where each new component comes from in [PROVENANCE.md](PROVENANCE.md). GPL tools may be used
  as black-box test oracles only (`mkfs.erofs`, `zstd`, QEMU itself).
- **Say "program", not "app".** Programs are `.map` packages run by the program manager.
- **Board code stays out of this tree.** The board port holds drivers only. Changes to the general tree that the board needs are logged in
  [docs/BOARD-SYNC.md](docs/BOARD-SYNC.md).
- **Small commits,** each with its tests. The kernel's `unsafe` stays in the framework modules ([docs/KERNEL.md](docs/KERNEL.md)).
- **Test what you break on purpose.** Each security fix gets a regression test that is checked to fail when the bug is put back.

## Gotchas

- **Never run two `make` jobs at once.** They share `disk.img` and ports. A killed make can leave QEMU or `tools/netpeer.py` holding ports
  18077 and 7002, so look for leftovers first.
- **When waiting for a make to end, match it exactly** (`pgrep -x make`). `pgrep -f "make qemu-test"` matches its own shell command line and
  never ends.
- **No atomic read-modify-write before the MMU is on.** With the MMU off every access is Device memory. On the RK3566 an atomic there is a data
  abort, but QEMU allows it, so the QEMU suite cannot catch this. That is why `mmu::init` uses `Global::boot_get` (plain access), not the checked
  `get`. After any change to early boot, run the board's self-test.
- **Cargo caches absolute paths.** After renaming or moving the folder, `make` can fail with `cannot find linker script .../user/link.ld`. Run
  `touch user/link.ld programs/link.ld programs/link-pie.ld kernel/linker.ld` and build again.
- **QEMU's devices are cache-coherent.** DMA cache maintenance can be run under QEMU but not proven; see "DMA cache maintenance" in
  [docs/KERNEL.md](docs/KERNEL.md).
- **Some old names were kept on purpose.** The project was renamed from Metal OS to Metallium-OS in November 2026, and the crates are now `metallium-*`.
  Only names that would invalidate existing data stayed: the disk marker `METAL-OS-DISK v1` and the signed-package magic `METALMAP`.
