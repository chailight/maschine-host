## 1. Read the patterns

- [x] 1.1 Decode each group's pattern events from the `.mxprj`, using the example project to confirm one real slot before trusting the layout. Do not invent notes when the bytes are unclear.
- [x] 1.2 Return 16 slots per group, in order. A slot is empty, or a loop length plus events with note, velocity, start tick, and length. Keep `Pattern 1` and `Scene 1` off the sound list.

## 2. Pack the patterns for the host

- [x] 2.1 Write `patterns.json` beside `preset.xml` for each group that received a pad, in pad order, with empty slots preserved.
- [x] 2.2 Leave `preset.xml` without a sequencer. Name a group that has patterns but no samples in the report, and omit it from `patterns.json`. Leave the source project and the host template unchanged.

## 3. Play from the clock

- [x] 3.1 Load `patterns.json` and select the first non-empty slot on each group. Send stored notes on that group's channel, shaped by the velocity curve, without the live scale or octave.
- [x] 3.2 Advance one tick per MIDI clock only while transport is running. A bar is 96 clocks. Start sets tick 0, lights Play, and begins the selected patterns. Continue resumes. Stop cancels a wait, sends note-off, and turns Play off.
- [x] 3.3 Local Play starts every selected non-empty pattern at the sync point, or waits if no clock has arrived. The next Play press stops every pattern at the sync point. Immediate means the next clock. 1, 2, and 4 bars wait for that boundary.

## 4. Pads, mute, and solo

- [x] 4.1 Make Pattern a toggle outside the Scene, Navigate, Duplicate, and Select radio. Mute and Solo light only while held. While Pattern mode is on, pads show empty, dim, or full for the selected group's slots and send no performance notes. A group button selects that group and retargets the pads without changing the encoder page.
- [x] 4.2 A pad with notes replaces that group's playing slot at the sync point. An empty pad requests a stop. Another group's pattern keeps playing.
- [x] 4.3 Encoder 1 steps Immediate, 1 bar, 2 bars, and 4 bars once per 20 clicks and stops at the ends. The panels show the sync. Encoders 2–8 send nothing, and encoder 1 sends no controller.
- [x] 4.4 Mute sends note-off and drops later pattern notes while the position keeps moving. Solo stores the other groups' mute state, mutes them, and restores that snapshot when the soloed group is pressed again. A second solo keeps the first snapshot. A muted selected group lamp is dim.
