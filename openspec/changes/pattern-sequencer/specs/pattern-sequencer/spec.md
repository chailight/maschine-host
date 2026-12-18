## Purpose

Plays one extracted pattern per group from the Maschine pads, locked to an external MIDI clock, with mute, solo, and a choice of when a start or stop takes effect.

## ADDED Requirements

### Requirement: One pattern per group
Each group SHALL have 16 pattern slots, taken from the patterns written beside the packed preset. A slot SHALL be empty or a looping list of note events. Each event SHALL have a MIDI note, a velocity, a start tick, and a length in ticks. The host SHALL play at most one slot per group. The selected slot starts as the first non-empty slot, or none when every slot is empty. A pattern note SHALL be sent on that group's MIDI channel at the event's stored note and SHALL NOT be transposed by the live scale or octave. The group's velocity curve SHALL shape the event velocity. The host SHALL NOT write these patterns into the Bitbox preset and SHALL NOT record new events.

#### Scenario: First pattern is selected
- **WHEN** a group has an empty first slot and notes in the second slot
- **THEN** the second slot is selected and nothing is playing until a start is requested

#### Scenario: Stored note is not transposed
- **WHEN** a playing pattern has an event at note 36 and the group's live octave is +1
- **THEN** the host sends note 36 on that group's channel

### Requirement: Pattern pad mode
Pressing Pattern SHALL toggle Pattern mode and SHALL leave Scene, Navigate, Duplicate, and Select as they were. While Pattern mode is on, the 16 pads SHALL show the selected group's slots and SHALL NOT send that group's performance notes. An empty slot SHALL be unlit. A slot that has notes and is not the playing slot SHALL be dim. The playing slot SHALL be bright, including while its start is still waiting for the sync point. Pressing a pad that has notes SHALL select that slot and start it for that group only. Pressing an empty pad SHALL stop that group's pattern. Pressing a group button SHALL select that group, leave the encoder page unchanged, and show that group's slots. Pressing Pattern again SHALL restore performance pads.

#### Scenario: Empty slot stops the group
- **WHEN** Pattern mode is on, Group A is playing a pattern, and the player presses an empty pad
- **THEN** Group A's pattern is requested to stop and no performance note is sent

#### Scenario: Another group keeps playing
- **WHEN** Group A and Group B are both playing and the player starts a different Group A slot
- **THEN** Group B keeps its current pattern and Group A changes to the new slot

#### Scenario: Group button retargets the pads
- **WHEN** Pattern mode is showing Group A and the player presses Group B
- **THEN** the pads show Group B's slots and the encoder page is unchanged

### Requirement: Sync point
While Pattern mode is on, encoder 1 SHALL step the sync through Immediate, 1 bar, 2 bars, and 4 bars, and SHALL stop at the ends. Twenty accumulated clicks SHALL be one step, and a shorter turn SHALL leave the value unchanged. The panels SHALL show the current sync and encoder 1 SHALL send no controller. Encoders 2–8 SHALL send nothing while Pattern mode is on. A bar SHALL be 96 MIDI clocks, which is four quarters at 24 clocks per quarter. Immediate SHALL mean the next clock. A requested start or stop SHALL wait until that point. The default sync SHALL be Immediate.

#### Scenario: One bar waits
- **WHEN** the sync is 1 bar, transport is 10 clocks into a bar, and a pad starts a pattern
- **THEN** the pattern sends no note until clock 96 of that bar

#### Scenario: Short turn does not change sync
- **WHEN** the sync is Immediate and encoder 1 turns one click in Pattern mode
- **THEN** the sync stays Immediate and no controller is sent

### Requirement: Mute and solo
Holding Mute and pressing a group SHALL mute that group when it was sounding, or unmute it when it was muted. A muted pattern SHALL keep its position and SHALL send note-off for notes it had sounding, then SHALL send no further notes until unmuted. The Mute button SHALL light only while held. Holding Solo and pressing a group SHALL store the mute state of the other groups, mute those groups, and leave the chosen group's own mute unchanged. One group SHALL be soloed at a time. Soloing a second group SHALL keep the stored mute state from the first solo. Holding Solo and pressing the soloed group SHALL clear solo and restore the stored mute state. The Solo button SHALL light only while held.

#### Scenario: Mute keeps the pattern moving
- **WHEN** a pattern is playing and the player holds Mute and presses that group
- **THEN** sounding notes receive note-off, later events send nothing, and the pattern position still advances

#### Scenario: Un-solo restores mutes
- **WHEN** Group B is muted, Group A is then soloed, and the player holds Solo and presses Group A again
- **THEN** Group B is muted again and the other groups return to the mute state they had before the solo

### Requirement: Play and MIDI transport
The host SHALL follow incoming MIDI clock and SHALL NOT generate its own clock. Each clock SHALL advance the position by one tick while transport is running. Start SHALL set the position to tick 0, light Play, and begin every group's selected non-empty pattern at that tick. Continue SHALL light Play and resume from the current position. Stop SHALL cancel a pending start or stop, stop scheduling, send note-off for sounding pattern notes, and turn Play off. Pressing Play while transport is stopped SHALL light Play and start every group's selected non-empty pattern at the next sync point. Pressing Play while transport is running SHALL request a stop of every pattern at the next sync point, and Play SHALL turn off when that stop happens. Until a clock arrives, a local Play press SHALL light Play and SHALL send no pattern note.

#### Scenario: Clock advances a note
- **WHEN** transport is running, a selected pattern has one event at tick 0 lasting 24 ticks, and a clock arrives at tick 0
- **THEN** the host sends that note on the group's channel and sends note-off 24 clocks later

#### Scenario: Start resets the position
- **WHEN** the position is not zero and a MIDI Start arrives
- **THEN** the position is tick 0, Play is lit, and the selected patterns begin there

#### Scenario: Stop releases notes
- **WHEN** a pattern note is sounding and a MIDI Stop arrives
- **THEN** the host sends note-off, scheduling stops, and Play is off

#### Scenario: Local stop waits
- **WHEN** the sync is 1 bar, a pattern is playing, and the player presses Play
- **THEN** the pattern keeps sending notes until the next bar, and then Play turns off and sounding notes receive note-off
