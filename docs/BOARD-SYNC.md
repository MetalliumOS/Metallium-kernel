# Board overlays: what a board supplies

A board's drivers and platform code live in their own repository (GPL-2.0-only where drivers are ported from Linux or U-Boot), never in this tree. Every OS-level
change (kernel, programs, UI, memory policy, tests, libs) is made here and nowhere else, and nothing is copied back from a board repository.

A board's build copies this tree's `kernel/src` and `user/src` into a staging directory and lays its overlay over them: **a file in the overlay replaces the general
file of the same name**, and files only in the overlay are the board's own. The libraries come straight from `libs/`. Platform differences go through hooks (a
function in `platform.rs`, or a driver module that each platform provides), not through edited copies of shared files.

This page is the contract. When a change to the general tree changes it, update it in the same commit; `git log` has the history.

## Kernel
* `platform.rs` replaces the general selector and supplies every name it lists in its doc comment (early devices, constants, the machine's description, hooks, boot-time
  parameters), plus:
  * `coproc_start(role, id)` (`COPROC_START`: the display, audio, modem, camera and file-transfer tasks may ask; `E_NOSYS` where there is none);
  * `iommu_setup(device, op)` (`IOMMU_SETUP`, display driver only; `E_NOSYS` with nothing to set up);
  * `mem_assign(..)` (`MEM_ASSIGN`, secure-side memory ownership; `E_NOSYS` with no secure side);
  * `usb_control(arg)` (`POWER` op 3, the "USB control" switch: 0 off, 1 on, 2 ask; `E_NOSYS` with no computer on a cable to shut out);
  * `DEV_ROLE_IMAGES` (true only in debugging builds: `ROLE_IMAGE` may replace a driver's code), `DMA_LIMIT`, `ram_hole(i)` for gaps in the RAM span.
* `device_secret()` returns the chip-unique key that opens an encrypted data volume without typing (`docs/ENCRYPTION.md`), or `None`, which keeps new volumes plain.
* `linker.ld` must define `__text_end` (after `.text`) and `__ro_end` (after `.got`), page-aligned: `mmu.rs` maps the image with 4 KiB pages and does not link without them.
* `boot.S` hands `kmain` the device tree address and sets `CPACR_EL1.FPEN` to 0b01 as the general one does.
* No atomic read-modify-write before the MMU is on (see `DEVELOPMENT.md`, *Gotchas*).
* A board's own kernel objects take ids from `obj::FIRST_PLATFORM_OBJ` (52..=63) and `obj::PLATFORM_EXT_FIRST` (96 ids). Task, endpoint and object ids are 16 bits.

## Drivers (user space)
The general tree has the QEMU (virtio) or "there is none" version of each of these; a board replaces the file.

| Role | File | Endpoint | What it must do |
|---|---|---|---|
| block | `blk.rs` | `EP_BLK` | serve the request rings (`metallium_driver_rt::dring`, `blkring`), answer `BLK_ATTACH` with protocol version 2, implement `OP_FLUSH` (a real flush, or nothing if it writes through). The data partition's first sector is at byte 48 of sector 0 (`tools/mkdisk.py`) |
| 12, display | `gpu.rs` | `EP_GPU` | the display protocol (`proto::gpu`): answer `GPU_HELLO`; optional: fences and `PRESENT_ASYNC`, `GPU_FLIP` with a second buffer, per-tty buffers, `GPU_BACKLIGHT` |
| 14, input | `kbd.rs` | `EP_KBD` | `proto::input`: answer `INPUT_HELLO`, send `ev::TOUCH` words for a touch panel, handle `INPUT_ASSIGN` / `INPUT_ACTIVE` for ttys, `VIBRATE` (answer 1 with no motor) |
| 18, network | `netdrv.rs` | | the ring page of `metallium-net-ring` (networking repository), with `PROTO_VERSION` written before `READY` |
| 20, audio | `audiod.rs` | `EP_AUDIO` (21; `EP_AUDIO_CTL` 37 and `EP_AUDIO_MIC` 38 arrive on it, marked in x5) | playback, system volume, recording |
| 24, power | `powerd.rs` | `EP_POWERD` (34) | clocks, pins and supplies other drivers need first; the protocol is the board's own |
| 25, modem | `modemd.rs` | | the modem's boot and control |
| 26, firmware store | `fwd.rs` | `EP_FWD` (35) | hands signed firmware images to driver tasks; the archive format is the board's own |
| 28, camera | the board's own | `EP_CAMERA` (36) | the camera service and its frame pool (`obj::OBJ_CAMERA_POOL`) |
| 31, log keeper | `logd.rs` (general) | | the platform shares its log ring (header and text), read only |
| 29, file transfer | `mtpd.rs` (general) | | the platform supplies the USB pipes and their shared buffers |

Roles beyond the registry's (`kernel/src/devices.rs`) are started from `platform::spawn_extra_tasks`, with their register windows granted in `boot_caps`. The first
dynamic endpoint is `ipc::EP_FIRST_DYNAMIC` (39), the first program slot `task::FIRST_DYNAMIC_TASK`.

A board without an IOMMU gives every DMA-capable driver access to all of memory; see `docs/DRIVER-PACKAGES.md`.
