# Roadmap

| Phase | Goal | Contents |
|---|---|---|
| **0. First boot** ✅ | Boots and draws on screen | UEFI boot, framebuffer console, serial log |
| **1. Kernel foundations** ✅ | A kernel that reacts | Interrupts and exceptions, crash screen, timer, keyboard, physical memory manager, page tables, guarded stacks, heap |
| **2. A real OS** ✅ | Runs programs safely | Our own bootloader, kernel in the top half, read-only kernel code, APIC, preemptive multitasking, user mode, system calls, program loader, crash isolation, multi-core, PCI, SATA disks, MBR and GPT partitions, FAT filesystem with writing, file access for apps, arguments (NVMe disks came with phase 4) |
| **3. Desktop** ✅ | Something people can use | ✅ Mouse with wheel, clock, compositor, window manager (move, resize, minimize, maximize), keyboard focus, Alt+Tab, terminal with scrollback, System Monitor, file browser, text viewer, windows for apps (graphics system calls), Paint, Bounce, our own look, Glass (a frosted menu bar with a Dynamic Island, a dock that swells under the pointer, a Start menu with search, frosted title bars, springy animations, the Aurora wallpaper, Noto Sans, one set of icons), memory for apps, a clipboard, an app toolkit (buttons, text fields, text areas, lists, dialogs), Notes, Settings (dark or light, accents, wallpapers, pointer speed, clock), redrawing only what changed, End task, Alt+F4, shut down and restart, resizable app windows, snapping, Windows-key shortcuts, file operations in Files, Photos, Calculator, a web browser with pictures (PNG, JPEG, GIF) |
| **4. Real hardware** | Runs on everyday PCs | ✅ Sound (Intel HD Audio, with a mixer), networking (Intel e1000 and Realtek RTL8111/8168, and phones' USB tethering; our own TCP/IP: ARP, IPv4, ICMP, UDP, DHCP, DNS, TCP, HTTP, and HTTPS through our own TLS 1.3 and 1.2), an account with a lock screen and hashed password, NVMe SSDs, USB keyboards and mice (xHCI), USB sticks and drives (plugged in and out while running; a GENESIS stick keeps the account), USB hubs, I2C touchpads (precision touchpads' fingers, with tap to click and two-finger scrolling), timers that work without the old PC chips (CPU crystal, HPET, ACPI PM timer), up to 16 cores, safe mounting (only GENESIS volumes are written), a USB stick maker and a dual-boot installer. ⬜ Trying it on real PCs, Wi-Fi, graphics acceleration, power management |
| **5. Compete** | A reason to switch | Run Windows apps, developer SDK and app store, GPU acceleration, safe atomic updates, our signature feature |

Phases 0 to 3 are within reach of a small team. Phases 4 and 5 are the long
haul. Hardware drivers, especially GPUs and Wi-Fi, are where most new
operating systems stall, so that is where we should plan to invest people.

[Known limits](limits.md) lists what to fix next, and [Video in
Genesis](video.md) has the plan for video, up to YouTube at 4K.
