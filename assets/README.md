# Desktop pictures

These are copied onto the boot drive as `genesis\assets` by `run.ps1`
(and from there onto a USB stick by `make-usb.ps1`). The desktop uses them
when they're there and draws its own when they aren't.

| File | What |
|---|---|
| `wallpaper-dark.jpg`, `wallpaper-light.jpg` | The Aurora wallpaper in dark and light mode, 1920x1080 (stretched to cover other screens) |
| `icons/<app>.png` | App icons, 256x256, with see-through rounded corners: `files`, `terminal`, `browser`, `notes`, `photos`, `calculator`, `monitor`, `paint`, `bounce`, `settings`, `about`, and `start` for the Start button in the dock |

They were made on 29 November 2026 with ChatGPT's image generation, from
prompts describing original designs, then cut to size: the wallpapers
cropped to 16:9 and resized to 1920x1080, and the icons cut from a sheet,
resized to 256x256 and given a smooth rounded-square mask.

Wallpapers must be baseline JPEG or PNG; icons PNG with transparency.
