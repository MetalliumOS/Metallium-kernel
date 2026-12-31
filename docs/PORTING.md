# Porting MetalliumOS to a board: what is specific to QEMU

The system is developed on QEMU `virt`. Real hardware comes through a board's overlay, in its own repository; what it has to supply is listed in
[BOARD-SYNC.md](BOARD-SYNC.md). This page says what a new board has to think about. Check every fact about a board against its documentation.

## What is portable as it is
* The architecture-neutral core: scheduler (`kernel/src/sched.rs`, `libs/metallium-sched`), capabilities, IPC and rings, memory manager policy
  (compaction, compressed swap, pager), spawn and the loader, the program manager, and the crates in `libs/`. They are `no_std`, safe Rust, and host-tested.
* The Rust target (`aarch64-unknown-none-softfloat`: no floating point in the kernel) runs on any ARMv8-A core.
* `boot.S` drops from EL2 to EL1 and takes the device tree address the firmware passes in x0. The kernel is position independent (KASLR moves it).
* DMA cache maintenance (`libs/metallium-driver-rt/src/dma.rs`, `kernel/src/cache.rs`) and a non-coherent mode (`opt/metallium/dma-noncoherent`, tested by
  `make qemu-test-noncoherent`) exist, which real hardware usually needs.
* The platform layer: `kernel/src/hal.rs` has the traits for console, interrupt controller, power and clock; `kernel/src/platform.rs` selects the machine
  (`platform/qemu_virt.rs` for QEMU). A board overlay replaces `platform.rs`.

## What is specific to QEMU's `virt` machine

| Area | Where | What it assumes | What a board needs |
|---|---|---|---|
| RAM map | `mem.rs`, `mmu.rs`, `platform::RAM_BASE`, `ram_hole` | one RAM span from `RAM_BASE`, identity-mapped for its first GiB, the rest through a TTBR1 direct map | its own base, and its holes reported by `ram_hole` |
| Load address | `linker.ld`, `kaslr.rs` (`LINK_BASE`), `boot.S` | QEMU loads the image at 0x40080000 | the board's load address |
| Console | `platform/qemu_virt/pl011.rs` | PL011 at a fixed address, polled, no setup | the board's UART, with clock and pin setup if firmware did not leave it ready |
| Interrupts | `platform/qemu_virt/gicv2.rs`, `gicv3.rs` | GICv2 or v3 at QEMU's addresses (picked from the device tree) | the board's interrupt controller |
| Cores, power | `smp.rs`, `platform/qemu_virt/psci.rs` | PSCI over HVC, core list from the device tree | often PSCI over SMC, and the board's core ids |
| Clock | PL031 RTC | an RTC at a fixed address | the board's RTC, or none (`SystemTime::now()` is `None`) |
| Test hooks | fw_cfg, semihosting exit | QEMU | nothing: with no fw_cfg every flag is off and RAM size comes from the platform |
| PCIe | `pci.rs` | a ready-made ECAM host bridge and virtio devices | a host-controller driver, if the board's devices hang off PCIe at all |
| IOMMU | `smmu.rs` (SMMUv3) | every user-space driver's DMA is confined | many SoCs have a vendor IOMMU or none. Without one a DMA-capable driver can reach all memory |
| Entropy | `rand.rs`; the virtio-rng driver is user space ([Metallium-entropy](https://github.com/MetalliumOS/Metallium-entropy)) | a virtio-rng device; `RNDR` if the CPU has it | the SoC's random generator, for ASLR/KASLR quality |
| Devices of the board's own | `obj.rs`, `devices.rs` | PCI devices in the registry | objects made in the platform's `probe_devices`, ids from the platform ranges |
| Drivers | `user/src/blk.rs`, `gpu.rs`, `kbd.rs`, `netdrv.rs` (networking repository) | virtio | one driver per board and device (see [BOARD-SYNC.md](BOARD-SYNC.md)) |

## Suggested order for a new board
1. Boot to the serial console: memory map, UART, interrupt controller, timer, PSCI. The interrupt controller and PSCI parts can be tried on QEMU with `gic-version=3`.
2. The framebuffer the firmware left (address, size, stride) with the built-in terminal, which needs only a driver that shows a rectangle (`GPU_FLUSH` / `GPU_FLUSH2`).
3. Storage (the file systems and the program manager's data partition need it), then input, then network.
4. The platform plumbing (clocks, resets, pins, supplies) that firmware did not do belongs in a user-space power service, not the kernel.

## Design points
* **No IOMMU.** Options: accept weaker confinement and say so; keep DMA-capable drivers in the trusted base; or have the kernel own the descriptor rings and
  bounce buffers, which costs copies but keeps drivers confined.
* **Core count and kinds:** `MAX_CPUS` is 32 and the scheduler knows performance and efficiency cores.
* **Timing:** QEMU's numbers say little about hardware. Measure again (`make quick-bench`, `make disk-bench`) before deciding on performance work.
* **Device registry:** `kernel/src/devices.rs` holds the drivers the kernel knows (class, PCI id, role, object set-up, tasks, capabilities). A board without PCI makes
  its objects in `probe_devices`; matching them by a device-tree compatible string instead is not built.
