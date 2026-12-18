## Why

The Maschine project already holds a pattern for each group, and the transfer currently skips those patterns. The host needs to play one pattern per group from the controller, locked to an external MIDI clock, without giving up live pad playing outside that mode.

## What Changes

- The project reader returns up to 16 patterns for each group. A pattern is a loop of note events, not a sound. Scenes stay out.
- The packed preset keeps those patterns beside `preset.xml` for the host. The Bitbox preset itself does not gain a sequencer.
- Pattern toggles a pad mode for the selected group. A dim pad has a pattern, a bright pad is the one playing, and an unlit pad is empty. A pad starts that group's pattern, or stops it when the slot is empty. Group buttons retarget that display.
- Start and stop wait for Immediate, 1 bar, 2 bars, or 4 bars. Encoder 1 sets that while Pattern mode is on.
- Mute, held with a group button, keeps the pattern running and drops its MIDI notes. Solo, held with a group button, mutes the other groups and restores their previous mute state when that solo ends.
- Play lights and starts each group's selected pattern, and stops them all on the next press, using the same wait. Incoming MIDI clock, Start, Continue, and Stop drive the musical position.

## Capabilities

### New Capabilities

- `pattern-sequencer`: Play one pattern per group from the pads, with mute, solo, quantized start and stop, and external MIDI clock and transport.

### Modified Capabilities

- `maschine-project`: Return each group's pattern slots and note events, and keep patterns out of the sound list.
- `bitbox-preset-export`: Write the extracted patterns next to the packed preset for the host.
- `groups-and-pads`: While Pattern mode is on, pads select patterns instead of sending the group's performance notes. A group button still selects that instrument.
- `display-feedback`: Pattern pad lamps, a dim muted group, and the Pattern, Play, Mute, and Solo lamps follow this mode. Pattern, Mute, and Solo leave the Scene radio.

## Impact

- The Maschine project reader and the packed-preset export.
- Host playback, pad and group handling, and the lamps for pads, groups, Pattern, Play, Mute, and Solo.
- A MIDI input path for clock and transport. The host still sends notes on each group's channel and does not generate its own clock.
