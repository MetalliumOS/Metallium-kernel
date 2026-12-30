# Roadmap (early plan)

This is the plan the project started from, kept as it was written (2026-11). Parts of it have since been built, and they live in separate
repositories: the desktop is [Metallium-window-service](https://github.com/MetalliumOS/Metallium-window-service) (it replaced the earlier Metro shell,
Eclipse-shell and Eclipse-ui, which are retired), drawing is [Metallium-graphics](https://github.com/MetalliumOS/Metallium-graphics), and the lock/login screen is the window
service's own (a separate greeter, Metallium-greeter, did it until 2026-12-19, and is gone). Since then a start screen with tiles, an app toolkit, a Settings app,
permission prompts and a phone port (the OnePlus 6T) have been built too; for what exists now see the [README](../README.md).

## Where this is going

**Target: mobile devices.** AArch64 phones and tablets: touch first, small screens, battery limits, many apps that must not trust each
other. QEMU `virt` is the development target; real boards come through separate board-port repositories (the ROCK 3C port is the
first example of that split).

| piece | what it is |
|---|---|
| **Shell** | A Metro-style shell: a start screen of live tiles, a typography-led design with flat colour and motion instead of chrome, swipe navigation between a start screen and an app list, an app bar and an action centre for notifications. The lock screen is not part of the shell: it will be implemented in the separate `metallium-greeter` repository, through the greeter interface (`docs/GREETER-INTERFACE.md`). Inspired by Microsoft's Metro design language; not affiliated with Microsoft. |
| **Metro GUI toolkit** | The toolkit the shell and every app use: tiles, panoramic and pivot pages, lists, app bars, text, transitions. Written for MetalliumOS from the start, on the capability IPC the kernel provides. Built on `metallium-gfx` (drawing) and `metallium-input` (touch events and the gesture recogniser: tap, context menu, pan, fling, pinch), which exist today. |
| **Settings app** | One place for every setting a mobile device has: airplane mode, Wi-Fi, Bluetooth, mobile data, display (brightness, rotation, scaling, night light), sound and haptics, notifications, battery and power saver, storage, location, accounts, screen lock and biometrics, encryption, date, time, language and keyboard, accessibility, updates and "about". |
| **Per-app capabilities** | The settings app also shows, for each app, the capabilities it was granted (files, network, camera, microphone, location, contacts, background running, and so on). A person can revoke a grant, turn it into "ask every time" or a time-limited grant, and see which apps used what and when. This builds on what the kernel already has: capability tables, `CAP_GRANT` / `CAP_REVOKE`, and the signed program package format (`docs/PROGRAMS.md`). The kernel enforces; the settings app is the human face of it. |

Apps talk to the system through capability IPC and the Metro toolkit.

### Planned kernel work

Several kernel features are ordinary things any OS needs and are not here yet. They will be added one at a time, each as its own small commit:

| feature | why a native OS wants it |
|---|---|
| floating point and SIMD in user programs | any UI or graphics code uses floats; without it such a program faults or corrupts another's registers |
| capabilities carried in IPC messages | how a service gives a client access to something (a file handle, the screen) without being wired at boot |
| waiting on several endpoints at once | one loop for a window server, file server or any service with many clients |
| `mmap` / `munmap` / `mprotect` and higher per-program limits | return memory to the system, guard pages, loading code; the limits are tunable numbers |
| a larger, richer VFS | longer paths and more entries; to be reviewed before it is taken |

### Roadmap (rough order)

1. Bring over the kernel features above, with tests.
2. A display service and a window model built for touch: surfaces, damage and input routing.
3. The Metro toolkit: text, layout, tiles, pages, transitions, and an app model that uses capabilities.
4. The shell: start screen, app list, action centre. (The lock screen comes later, in `metallium-greeter`.)
5. The settings app, then the per-app capability editor and a permission-prompt flow.
6. Mobile hardware: touch, sensors, power management, radio, camera, on a real board.

---
