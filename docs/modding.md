# Modding: getting started with ScriptHook VI

larp loads native mods from `mods\`. On its own, a mod there is raw code in the process: it has to find the game, hook it and time everything itself. [ScriptHook VI](https://github.com/modpapi/scripthook-vi) is a mod that does that work once and gives other mods an SDK. It's the GTA VI equivalent of ScriptHookV.

## What ScriptHook VI gives a mod

- Calls to game natives from C++. It has generated headers for about 6800 natives, such as `PLAYER::PLAYER_PED_ID` and `ENTITY::SET_ENTITY_COORDS`.
- Plugin script threads with `wait()`, the same model as ScriptHookV. Natives are only safe to call from such a thread.
- Calls into the game's own compiled scripts, and reads of script globals and statics.
- Entity lists, keyboard, tick and present callbacks, and HUD text in the help box and the subtitle line.
- A D3D12 overlay with a menu toolkit. Its sample trainer opens with **F4**.
- A plugin loader. Plugins are `.asi` files in `<game>\shvi\plugins\`.

## How larp starts it

The `mods\` loader runs before the game is mapped. So larp also calls `victory_on_title_mapped` on each loaded mod once the game is mapped, before any game code runs. ScriptHook VI's `shvi_core.dll` uses that call to install its hooks. It's the same call the VIctory layer makes, so the same `shvi_core.dll` works on both.

## Install

You need your own copy of build 1.0.2.1 (`game_scarlett_master.exe`). `<game>` below is the folder that holds it.

1. Build ScriptHook VI. Follow its README: `cmake -S . -B build -A x64`, `cmake --build build --config Release`, then `cmake --install build --config Release --prefix dist`.
2. Copy `dist\game\shvi\shvi_core.dll` to larp's `mods\` folder, for example `Larp\mods\shvi_core.dll`.
3. Copy the rest of `dist\game\shvi\` next to the game, as `<game>\shvi\`:
   - `<game>\shvi\natives\1794606036.json`: the native table. For the trainer's full feature set, use `nativedb\db\1794606036\native_table_full.json` from the ScriptHook VI repo as this file.
   - `<game>\shvi\plugins\*.asi`: the plugins you want, such as `trainer.asi`.
4. Start larp as usual.

To keep `shvi_core.dll` out of `mods\`, set `LARP_LOAD_DLLS` to its full path instead. Separate several DLLs with `;`.

```powershell
$env:LARP_LOAD_DLLS = "<game>\shvi\shvi_core.dll"
```

## Check that it runs

- larp's log has `victory_on_title_mapped` with the path of `shvi_core.dll`.
- `<game>\shvi\shvi.log` has the hook's scan report, the overlay lines and one `load returned 0` line per plugin.
- In game, **F4** opens the trainer.
- An empty file `<game>\shvi\overlay_test.on` draws a small magenta box in the top-left corner every frame. It's 64x32 pixels, so look closely at 4K.

## Write a plugin

A plugin is a DLL named `.asi` that exports `shvi_plugin_load`:

```c
#include <shvi/shvi.h>

static const shvi_api* g_api;

static void script_main(void* user) {
    (void)user;
    for (;;) {
        /* call natives here */
        g_api->script_wait(0);
    }
}

SHVI_PLUGIN_EXPORT int shvi_plugin_load(const shvi_api* api) {
    if (!shvi_api_compatible(api)) return SHVI_E_ABI_MISMATCH;
    g_api = api;
    return api->script_register(SHVI_THIS_MODULE, script_main, NULL);
}
```

Build it with the SDK's CMake module:

```cmake
cmake_minimum_required(VERSION 3.24)
project(my_mod LANGUAGES C CXX)
include(<scripthook-vi>/sdk/cmake/ShviMod.cmake)
shvi_add_mod(my_mod SOURCES src/main.c)
```

Then copy `my_mod.asi` to `<game>\shvi\plugins\`. The ScriptHook VI repo has three samples in `samples\`: `hello_engine` (the smallest), `menu_demo` (a menu) and `trainer`.

## Turn mods off

`LARP_NO_MODS=1` skips everything in `mods\`, ScriptHook VI included.
