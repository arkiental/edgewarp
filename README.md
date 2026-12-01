# EdgeWarp

A whole-screen "reverse spotlight" for very large displays used up close, such as an 85" 8K TV on a desk.

When you sit close to a huge screen, the corners are much farther from your eyes than the middle and are seen at a
steep angle, so text there looks a lot smaller. EdgeWarp draws your whole Windows desktop **1:1 in the middle
and gradually bigger toward the edges**, so the edges read about as easily as the center. It works with
every app, because it doesn't touch apps at all.

![Control page](docs/control-page.png)

## How it works

1. A **virtual monitor** (the open-source [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver))
   becomes your main Windows desktop, at a resolution a bit smaller than the real panel
   (for example 6224×3504 for a 7680×4320 panel).
2. `edgewarp.exe` captures that desktop every frame (Windows.Graphics.Capture), stretches it with a per-axis
   lookup table in a pixel shader, and shows it fullscreen on the real display. On an RTX 4090 an 8K frame takes
   about 2 ms.
3. Because Windows really runs on the virtual desktop, **mouse and clicks need no remapping**. The cursor is kept
   on the virtual desktop, and windows that end up on the hidden part are moved back.
4. A guard process restores your normal display layout whenever the compositor stops, including if it crashes.

The warp is **per axis**: width grows with left/right distance and height with up/down distance. That is the
only shape that maps a rectangular desktop onto a rectangular screen with nothing cut off and straight lines kept
straight. `preview.html` is a browser simulator that shows the other shapes too (open it fullscreen on the display).

## Requirements

- Windows 11 (Windows 10 2004+ may work), a D3D11 GPU
- To build: Rust (MSVC toolchain)

## Install

```powershell
# 1. Install the virtual display driver (admin; downloads the signed driver and verifies its checksum)
powershell -ExecutionPolicy Bypass -File vdd.ps1 install

# 2. Build
cd edgewarp
cargo build --release
#    -> edgewarp\target\release\edgewarp.exe (copy it anywhere; settings and log are written next to it)
```

## Use

| | |
|---|---|
| Turn on / off | run `edgewarp.exe` (it toggles) |
| Off, from anywhere | **Ctrl+Alt+Shift+E** (or `edgewarp.exe off`, which is also the emergency restore) |
| Live control page | **http://127.0.0.1:47800** while it runs |
| Screenshots | **Ctrl+Alt+Shift+S** or the page button: saves *what Windows draws*, *what the screen shows* and both side by side to `Pictures\EdgeWarp Screenshots` |

The control page has a 16:9 preview with a heat map: drag the dot to move the 1× spot (where you look straight
ahead). These settings apply instantly:

- curve shape and the 1× spot
- Windows scaling
- sharpness (Catmull-Rom or bilinear)
- a heat-map / grid overlay for tuning

**Edge magnification** sets the size of the virtual desktop, so changing it switches resolution (the screen
blinks once). Settings are saved to `edgewarp.ini` next to the exe. The page only accepts requests from
localhost, and changes need a custom header, so other websites can't change anything.

Other commands: `edgewarp.exe test <folder>` warps the current screen offscreen and writes PNGs without changing
any display settings. `edgewarp.exe list` writes the display list to the log.

## Limitations

- About one frame of extra latency. The warped desktop runs at the refresh rate set in `edgewarp.ini`
  (default 60 Hz), without HDR or G-Sync. Turn it off for games.
- Magnified areas are resampled, so they're a little softer than the 1:1 center.
- Edge magnification comes in 0.25× steps (1.0–2.5× left/right, 1.0–2.0× top/bottom). The driver stops working
  with long resolution lists: 35 entries work, 80 don't.
- If the virtual display ever stops working: `vdd.ps1 restart` (admin), then start EdgeWarp again.
- Uninstall the driver with `vdd.ps1 uninstall` (admin).

## Layout

- `edgewarp/`: the Rust program (compositor, display switching, control page server; `src/panel.html` is the page)
- `preview.html`: the standalone browser simulator
- `vdd.ps1`, `driver/vdd_settings.xml`: driver install script and settings template

## Credits

Virtual monitor by [VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)
(MIT), downloaded at install time. EdgeWarp itself is MIT licensed.
