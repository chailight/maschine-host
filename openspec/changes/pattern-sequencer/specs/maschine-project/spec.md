## ADDED Requirements

### Requirement: Group pattern slots
The reader SHALL return 16 pattern slots for each group, in pattern order. A slot SHALL be empty, or a loop length in ticks plus note events. Each event SHALL have a MIDI note, a velocity, a start tick, and a length in ticks. A named scene SHALL NOT become a pattern slot. A pattern SHALL NOT be returned as a sound.

#### Scenario: Patterns stay off the sound list
- **WHEN** the example project is read
- **THEN** `Pattern 1` and `Scene 1` are not sounds, and each group has 16 pattern slots

#### Scenario: A note event is kept
- **WHEN** a group pattern's only event is note 36, velocity 100, starting at tick 0 and lasting 24 ticks, with a loop of 96 ticks
- **THEN** that slot reports those values and the other slots stay empty
