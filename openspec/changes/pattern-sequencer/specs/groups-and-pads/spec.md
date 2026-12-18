## MODIFIED Requirements

### Requirement: Group and pad performance primary behavior
The system SHALL select a Group A-H when its button is pressed and SHALL leave the encoder page unchanged. While Pattern mode is engaged, that selection SHALL show the newly selected group's pattern slots on the pads.

#### Scenario: Primary operation
- **WHEN** a Group A-H button is pressed
- **THEN** the system selects that group without changing the encoder page

#### Scenario: Pattern mode follows the group
- **WHEN** Pattern mode is on and the player presses Group B
- **THEN** Group B is selected, the encoder page is unchanged, and the pads show Group B's pattern slots

### Requirement: Safety and secondary behavior
The system SHALL route a pressed pad's configured note or sample with velocity to the selected group destination while Pattern mode is off. While Pattern mode is on, a pad press SHALL NOT send that performance note. When a held pad is released after a group change, the system SHALL send note-off to the original destination and note.

#### Scenario: Pad press
- **WHEN** a pad is pressed and Pattern mode is off
- **THEN** the system routes its configured note or sample with velocity to the selected group destination

#### Scenario: Pattern pad sends no performance note
- **WHEN** Pattern mode is on and a pad is pressed
- **THEN** no performance note is sent for that pad

#### Scenario: Release after a group change
- **WHEN** a held pad is released after switching groups
- **THEN** the system sends note-off to the original destination and note
