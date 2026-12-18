## ADDED Requirements

### Requirement: Patterns travel beside the preset
The packed preset directory SHALL contain `patterns.json` beside `preset.xml`. That file SHALL list, in pad order, each group that received a pad, with that group's 16 pattern slots. An empty slot SHALL be empty in the file. A filled slot SHALL include its loop length and each event's note, velocity, start, and length. `preset.xml` SHALL NOT gain a sequencer. The source project and the host template SHALL stay unchanged.

#### Scenario: Placed group keeps its patterns
- **WHEN** a sampled group with a note in its first pattern is exported
- **THEN** `PRESETS/<project>/patterns.json` lists that group first, its first slot contains that note, and `preset.xml` has no sequencer

#### Scenario: A group without a pad is omitted
- **WHEN** a group has patterns and no samples
- **THEN** the report names that group and `patterns.json` does not give it a pad entry
