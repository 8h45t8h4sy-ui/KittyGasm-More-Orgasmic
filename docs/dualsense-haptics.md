# DualSense native HD haptics (Windows)

Independent port of Darner v2026.12.04.01, commit `9b288a707e4a0e0ced054d53d7da00178c9d0a59`, GPL-3.0-or-later. Original upstream credits are in `haptics.rs`.

The game's own PadHaptics mixer output is captured at 48 kHz and played on channels 3 and 4 of a wired DualSense's four-channel Windows audio endpoint. The speaker channels are silent. No game files are modified. Existing adaptive L2/R2 effects are independent.

- `LARP_DS_HAPTICS`: auto (unset, native wired DualSense present at launch), `1` force enable (including USB hotplug), `0` disable. Restart required to change the hook.
- `LARP_HAPTICS_GAIN_DB`: default +8 dB, clamped to -24..+20 dB; `LARP_HAPTICS_LOG=1` enables mixer/level diagnostics.
- USB, one native DualSense/Edge only; enable its audio endpoint in Windows. Bluetooth and DS4 keep normal rumble. Unsupported format, ambiguous audio endpoints or playback loss keep/restore normal rumble. No Bluetooth HD haptics is claimed.
- While the verified WASAPI stream is active, the wired pad's compatible rumble flags are cleared, not its adaptive trigger flags. The HID writer notices mode changes and retries failed output; no changes to the graphics path.

## Validation

- The mixer hook checks the known title fingerprint and exact mixer prologue; it is not installed for other title builds.
- In-game confirmation should use a wired DualSense. Check haptics alongside L2/R2 and confirm legacy rumble returns if USB audio playback disconnects.
