# KittyGasm-More Orgasmic (`v0.0.1`) (Radeon-AMD) Nvidia GPU should use Larp More Better

An AMD-friendly compatibility layer that runs an Xbox Series GDK title on Windows, with a desktop launcher.
Built on the `v2.0.3` base of [larp](https://github.com/gamingwithhomie/larp) and its GPL-3.0-or-later forks.

Website: [crabcapsul.com](https://crabcapsul.com/)

**This repository contains no game files, code or assets of the title.** You must supply your own legally owned
copy. All upstream credit belongs to the projects it is built on; see `LICENSE` and the file headers.

## What it is

- **A translator** from the console's shader format to DXIL, with clean-up passes, native ray-query translation of
  the title's 64 ray-traced lighting programs, and a pipeline cache that cycles a capped set of live pipelines to
  keep RAM down.
- **A launcher** (`CnfLauncher.exe`) that scans the PC when it opens and sets the game up for it.
- **An in-game menu** (F10) for the game's graphics, controls and overlay settings.

## Requirements

- Windows 10 or 11, 64-bit.
- A GPU with **DirectX Raytracing 1.1** (DXR tier 1.1): RX 6000 / 7000 / 9000, RTX 20 series or newer, Intel Arc.
  Cards without it (GTX, RX 5000 and older, integrated graphics) are refused at start with a clear message.
- Your own copy of the game.

## Install

1. Extract the release zip anywhere.
2. Run `CnfLauncher.exe`. The first time, its Game Setup window asks for the game folder (the one that holds
   `game_scarlett_master.exe`).
3. Pick a profile (or press **✦ Auto**) and press **Play**. The first start builds the shader cache and takes a
   while; wait for `larp prepare` to finish before judging frame rate.

More: [setup and quick start](docs/setup-and-quickstart.md), [FAQ](docs/faq.md),
[troubleshooting and crashes](docs/troubleshooting-and-crashes.md),
[environment variables](docs/environment-variables.md).

## Launcher

- **Console Profile:** Low-End (6 GB), Series S (8-12 GB), Series X (12-16 GB), PS5 Pro (Recommended) and
  Cinematic (4K), plus Custom. A profile sets the resolution, frame rate, upscaler tier, frame generation,
  sharpening and the game's quality settings.
- **Async Compute (On/Off):** off by default; steps above the default turn it on, experimentally, where the card
  and CPU can run it. It is locked off on RX 5000 / 6000 and on weak CPUs.
- **Ray Tracing Level:** Default, Low, Medium or High across the game's ray-tracing rows.
- Upscaling (FSR, DLSS) and frame generation follow the GPU. A card of 8 GB or less gets a smaller streaming
  budget and one texture level down.

## In-game menu (F10)

The Graphics page's untested settings are **locked and greyed out** by default. A launcher profile sets them;
"Unlock untested settings (experimental)" at the top of the page lets you change them, and switching it off puts
them back to the active profile's values.

## Status

This is a work in progress. Nothing in a release is guaranteed to run on every GPU: please report what you see,
with `logs\play.log` and your GPU and driver.

## License

GPL-3.0-or-later. See `LICENSE`. Third-party notices are in the files they apply to.
