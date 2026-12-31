# Developing MetalliumOS

How to build, run and test the system, and the conventions that keep it working. For what the system contains, see the [README](README.md) and
[docs/KERNEL.md](docs/KERNEL.md).

## Set up

Clone the repositories side by side in one folder, because the Cargo manifests reach into each other with relative paths:

    Metallium-kernel/                this repository (the build runs from here)
    Metallium-networking/            network service and driver (required)
    Metallium-entropy/               entropy driver (required)
    Metallium-graphics/              drawing, used by the console and the desktop (required)
    Metallium-window-service/        the desktop and its lock screen, which is the login screen (optional: DESKTOP=)
    Metallium-std/                   Rust's std for programs (optional: its programs are left out without its toolchain)
    Indigo-browser/                  the browser (optional: put into a desktop image when present)

A board overlay is built from its own repository, next to these, and may need the stack repositories (Metallium-audio, -camera, -input, -qcom).

You need:

- `qemu-system-aarch64`;
- a nightly Rust toolchain with the `aarch64-unknown-none-softfloat` target: the build uses `-Z` options, and no version is pinned yet (it is
  developed on nightly 2026-10-01);
- `aarch64-linux-gnu-objcopy` and Python 3;
- `mkfs.erofs` (erofs-utils), used to build the system image and as a test oracle. `tools/mkdisk.py` has a Python fallback.
- `zstd` and `lz4` command-line tools, used by tests as oracles only.

## Build and run

    make run                  # boot on the serial console
    make run SMP=2            # number of cores (default 4; above 8 needs GIC=3)
    make run RAM_MIB=32       # RAM size, passed to the kernel through QEMU fw_cfg
    make run-window           # a QEMU window with the built-in terminal
    make run-window SCREEN=540x1170   # a phone-shaped display (default 1024x768)

A desktop is linked in at build time by pointing at its repository ([docs/DESKTOP-INTERFACE.md](docs/DESKTOP-INTERFACE.md)); its lock screen is the login
screen (accounts exist only with a desktop: without one the console starts with no login):

    make run-window DESKTOP=../Metallium-window-service

Your own apps go in with `APPS=<app>/target/metallium/pkg` (see the [developer portal](https://github.com/MetalliumOS/.github/tree/main/developers#readme)).

To build just the pieces: `make programs` (this tree's programs), `make desktop-programs DESKTOP=...`, `make desktop-lib DESKTOP=...`.

`make disk`, `make run` and the tests rewrite `disk.img` with a blank data partition. `KEEP_DATA=1` keeps the data partition (`make run-window` does so
itself), or use another file with `DISK=`. The system partition is as big as its image (whole MiB, at least 8, `tools/mkdisk.py`).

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
| `make session-test`, `login-test DESKTOP=...`, `tty-test`, `touch-test`, `volume-test`, `usb-test` | Accounts and sessions, logging in at the desktop's lock screen, the virtual terminals, touch input, the encrypted volume, USB |
| `make quick-bench`, `quick-net`, `quick-sched`, `quick-programs` | Boot, run one group of the conductor's tests, and stop |
| `make disk-bench` | Disk and file-read timings (block driver, VFS reads, cipher, LZ4, program start; plain and encrypted `/data`) on its own scratch disk `build-bench.img`: `disk.img` is never touched. Results: `docs/DRIVER-PLAN.md` |
| `make provenance-check` | Verifies the Zstandard tables against RFC 8878 (needs the network once) |

Library tests also run under Miri. The long ones run reduced there (`cfg!(miri)`).

## Conventions

- **No GPL-derived code.** Everything is written from public specifications, hardware documentation, or measurements. Do not copy from, or derive
  code from, Linux or other copyleft sources, and say where each new component comes from in [PROVENANCE.md](PROVENANCE.md). GPL tools may be used
  as black-box test oracles only (`mkfs.erofs`, `zstd`, QEMU itself).
- **A program is a `.map` package** run by the program manager; an **app** is a program with windows.
- **Board code stays out of this tree.** A board's overlay holds its drivers and platform code only; what it has to supply is in
  [docs/BOARD-SYNC.md](docs/BOARD-SYNC.md). A change to the general tree that changes that contract updates the document.
- **Small commits,** each with its tests. The kernel's `unsafe` stays in the framework modules ([docs/KERNEL.md](docs/KERNEL.md)).
- **Test what you break on purpose.** Each security fix gets a regression test that is checked to fail when the bug is put back.

## Gotchas

- **Never run two `make` jobs at once.** They share `disk.img` and ports. A killed make can leave QEMU or `tools/netpeer.py` holding ports
  18077 and 7002, so look for leftovers first.
- **When waiting for a make to end, match it exactly** (`pgrep -x make`). `pgrep -f "make qemu-test"` matches its own shell command line and
  never ends.
- **No atomic read-modify-write before the MMU is on.** With the MMU off every access is Device memory. On real hardware an atomic there can be a
  data abort, but QEMU allows it, so the QEMU suite cannot catch this. That is why `mmu::init` uses `Global::boot_get` (plain access), not the checked
  `get`. After any change to early boot, run the board's self-test.
- **Cargo caches absolute paths.** After renaming or moving the folder, `make` can fail with `cannot find linker script .../user/link.ld`. Run
  `touch user/link.ld programs/link.ld programs/link-pie.ld kernel/linker.ld` and build again.
- **QEMU's devices are cache-coherent.** DMA cache maintenance can be run under QEMU but not proven; see "DMA cache maintenance" in
  [docs/KERNEL.md](docs/KERNEL.md).
- **Some old names were kept on purpose.** The project was renamed from Metal OS to MetalliumOS in November 2026, and the crates are now `metallium-*`.
  Only names that would invalidate existing data stayed: the disk marker `METAL-OS-DISK v1` and the signed-package magic `METALMAP`.
