use crate::model::{
    clamp_note, ButtonGesture, ConnectionStatus, ControlAction, ControlId, Destination,
    EncoderKind, EncoderMapping, GroupId, HeldNote, HostConfig, InputEvent, LogLevel, MidiMessage,
    NoteScale, OutputAction, PadMode, PadType, ParamScope, ParameterState, RadioSet, SamplerCommand,
    SamplerCommandKind, ScaleName, SilkButton, TriggerPolicy, ValueFormat, VelocityCurve,
    ENCODER_COUNT, GROUP_COUNT, PAD_COUNT, SILK_BUTTON_COUNT,
};
use crate::sampler::select_zone;
use std::collections::BTreeMap;

const OPENING_FEEDBACK_WINDOW_MS: u64 = 1600;
const OPENING_FEEDBACK_GAP_MS: u64 = 200;
const RESET_FLASH_MS: u64 = 250;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogRecord {
    pub level: LogLevel,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncMode {
    Immediate,
    Bar1,
    Bar2,
    Bar4,
}

impl SyncMode {
    fn label(self) -> &'static str {
        match self {
            Self::Immediate => "immed",
            Self::Bar1 => "1 bar",
            Self::Bar2 => "2 bar",
            Self::Bar4 => "4 bar",
        }
    }

    fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Bar1,
            2 => Self::Bar2,
            3 => Self::Bar4,
            _ => Self::Immediate,
        }
    }

    fn index(self) -> i32 {
        match self {
            Self::Immediate => 0,
            Self::Bar1 => 1,
            Self::Bar2 => 2,
            Self::Bar4 => 3,
        }
    }

    /// Clock count of one sync step. Immediate is every clock.
    fn clocks(self) -> u64 {
        match self {
            Self::Immediate => 0,
            Self::Bar1 => 96,
            Self::Bar2 => 192,
            Self::Bar4 => 384,
        }
    }

    fn matches(self, tick: u64) -> bool {
        match self.clocks() {
            0 => true,
            clocks => tick % clocks == 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotPending {
    None,
    Start(u8),
    Stop,
}

struct PatternVoice {
    group: usize,
    note: u8,
    off_tick: u64,
}

pub struct Controller {
    pub(crate) config: HostConfig,
    pub(crate) active_group: GroupId,
    pub(crate) active_page: usize,
    pub(crate) octave: [i32; 8],
    setup_accum: [i32; ENCODER_COUNT],
    pub(crate) parameters: BTreeMap<(usize, u8), ParameterState>,
    pub(crate) shared: BTreeMap<(String, u8), ParameterState>,
    pub(crate) category_page: Vec<usize>,
    pub(crate) clip_layer: bool,
    pub(crate) clip_pads: [bool; PAD_COUNT],
    pub(crate) held: Vec<HeldNote>,
    pub(crate) local_voices: u32,
    pub(crate) connection: ConnectionStatus,
    pub(crate) next_voice: u64,
    pub(crate) button_on: [bool; SILK_BUTTON_COUNT],
    pub(crate) feedback_dirty: bool,
    pub(crate) force_refresh: bool,
    pub(crate) first_feedback_ms: Option<u64>,
    pub(crate) last_feedback_ms: Option<u64>,
    reset_flash_until: [Option<u64>; ENCODER_COUNT],
    lfo_phase: f64,
    lfo_last_ms: Option<u64>,
    lfo_last_sent: Option<(u8, u8)>,
    pub(crate) logs: Vec<LogRecord>,
    sync: SyncMode,
    sync_accum: i32,
    /// Musical position. MIDI Start sets this to 0. Each clock adds one while running.
    tick: u64,
    transport: bool,
    stop_all: bool,
    selected: [Option<u8>; GROUP_COUNT],
    playing: [Option<u8>; GROUP_COUNT],
    pending: [SlotPending; GROUP_COUNT],
    muted: [bool; GROUP_COUNT],
    solo: Option<GroupId>,
    solo_snapshot: Option<[bool; GROUP_COUNT]>,
    position: [u32; GROUP_COUNT],
    voices: Vec<PatternVoice>,
}

impl Controller {
    pub fn new(config: HostConfig) -> Self {
        let mut parameters = BTreeMap::new();
        for (page_index, page) in config.encoder_pages.iter().enumerate() {
            for (encoder_index, encoder) in page.encoders.iter().enumerate() {
                parameters.insert(
                    (page_index, encoder_index as u8),
                    ParameterState {
                        value: encoder.default_value,
                        source: "default",
                        time_ms: 0,
                    },
                );
            }
        }
        let mut shared = BTreeMap::new();
        for page in &config.encoder_pages {
            for (index, encoder) in page.encoders.iter().enumerate() {
                seed_shared(&mut shared, encoder, index as u8);
            }
            for profile in &page.profiles {
                for (index, encoder) in profile.encoders.iter().enumerate() {
                    seed_shared(&mut shared, encoder, index as u8 + 4);
                }
            }
        }
        let category_page: Vec<usize> = config
            .categories
            .iter()
            .filter_map(|category| category.pages.first().copied())
            .collect();
        let selected = std::array::from_fn(|group| config.patterns[group].first_filled());
        let mut button_on = [false; SILK_BUTTON_COUNT];
        let active_page = category_page.first().copied().unwrap_or(0);
        if !category_page.is_empty() {
            button_on[SilkButton::Display1.index()] = true;
            if let Some(pages) = config.categories.first().map(|category| &category.pages) {
                let position = pages.iter().position(|page| *page == active_page).unwrap_or(0);
                let last = pages.len().saturating_sub(1);
                button_on[SilkButton::DisplayLeft.index()] = position > 0;
                button_on[SilkButton::DisplayRight.index()] = position < last;
            }
        }
        Self {
            config,
            active_group: GroupId::A,
            active_page,
            octave: [0; 8],
            setup_accum: [0; ENCODER_COUNT],
            parameters,
            shared,
            category_page,
            clip_layer: false,
            clip_pads: [false; PAD_COUNT],
            held: Vec::new(),
            local_voices: 0,
            connection: ConnectionStatus::Connected,
            next_voice: 1,
            button_on,
            feedback_dirty: true,
            force_refresh: true,
            first_feedback_ms: None,
            last_feedback_ms: None,
            reset_flash_until: [None; ENCODER_COUNT],
            lfo_phase: 0.0,
            lfo_last_ms: None,
            lfo_last_sent: None,
            logs: Vec::new(),
            sync: SyncMode::Immediate,
            sync_accum: 0,
            tick: 0,
            transport: false,
            stop_all: false,
            selected,
            playing: [None; GROUP_COUNT],
            pending: [SlotPending::None; GROUP_COUNT],
            muted: [false; GROUP_COUNT],
            solo: None,
            solo_snapshot: None,
            position: [0; GROUP_COUNT],
            voices: Vec::new(),
        }
    }

    pub(crate) fn pattern_mode(&self) -> bool {
        self.button_on[SilkButton::Pattern.index()]
    }

    pub(crate) fn sync_label(&self) -> &'static str {
        self.sync.label()
    }

    pub(crate) fn group_is_muted(&self, id: GroupId) -> bool {
        self.muted[id.index()]
    }

    /// `None` is an empty slot. `Some(false)` has notes and is idle. `Some(true)` is playing or waiting to start.
    pub(crate) fn pattern_pad_state(&self, pad: usize) -> Option<bool> {
        let group = self.active_group.index();
        let filled = self.config.patterns[group].slots[pad]
            .as_ref()
            .is_some_and(|slot| !slot.events.is_empty());
        if !filled {
            return None;
        }
        let index = pad as u8;
        let waiting = matches!(self.pending[group], SlotPending::Start(slot) if slot == index);
        let playing = self.transport && self.playing[group] == Some(index);
        Some(waiting || playing)
    }

    pub fn config(&self) -> &HostConfig {
        &self.config
    }

    pub fn active_group(&self) -> GroupId {
        self.active_group
    }

    pub fn active_page(&self) -> usize {
        self.active_page
    }

    pub fn connection(&self) -> ConnectionStatus {
        self.connection
    }

    pub fn held(&self) -> &[HeldNote] {
        &self.held
    }

    pub fn local_voices(&self) -> u32 {
        self.local_voices
    }

    pub fn octave(&self, group: GroupId) -> i32 {
        self.octave[group.index()]
    }

    pub fn setup_screen(&self) -> bool {
        self.button_on[SilkButton::PadMode.index()]
    }

    pub fn setup_columns(&self) -> [String; 5] {
        let group = &self.config.groups[self.active_group.index()];
        let scale = group
            .note_scale
            .map(|scale| scale.name.screen_label())
            .unwrap_or("notes");
        let root = group.note_scale.map(|scale| scale.root).unwrap_or(group.root);
        let offset = self.octave[group.id.index()];
        let octave = if offset == 0 {
            "0".to_string()
        } else {
            format!("{offset:+}")
        };
        let pad_type = group
            .pad_type
            .map(PadType::name)
            .unwrap_or("none")
            .to_string();
        [
            format_curve(group.velocity_curve.get()),
            scale.to_string(),
            note_name(root),
            octave,
            pad_type,
        ]
    }

    pub fn parameter(&self, page: usize, encoder: u8) -> Option<&ParameterState> {
        let mapping = self.resolved_mapping(page, encoder as usize);
        if let Some(name) = &mapping.parameter {
            let slot = self.slot_for(&mapping, encoder);
            return self.shared.get(&(name.clone(), slot));
        }
        self.parameters.get(&(page, encoder))
    }

    pub fn encoder_text(&self, page: usize, index: usize) -> (String, String, String) {
        let mapping = self.resolved_mapping(page, index);
        let scope = character_slot_label(mapping.parameter.as_deref())
            .map(str::to_string)
            .unwrap_or_else(|| match mapping.scope {
                ParamScope::Global => "global".to_string(),
                ParamScope::Selected => "selected".to_string(),
                ParamScope::Slot => format!("slot {}", index + 1),
            });
        if mapping.inactive || self.blocked(&mapping) {
            if self.eq_tilt_gap(mapping.parameter.as_deref()) {
                return (String::new(), "N/A".to_string(), "N/A".to_string());
            }
            return (abbreviate_label(&mapping.label), "N/A".to_string(), scope);
        }
        let value = self.stored_value(page, index);
        let shown = match mapping.format {
            ValueFormat::OnOff if value >= 64 => "On".to_string(),
            ValueFormat::OnOff => "Off".to_string(),
            ValueFormat::Number => self.named_value(&mapping, value),
        };
        if let Some(pick) = tone_pick_parameter(mapping.parameter.as_deref()) {
            let selected = self
                .shared
                .get(&(pick.to_string(), 0))
                .map(|state| state.value)
                .unwrap_or(0);
            let (line, more) = character_tone_note(pick, selected);
            return (more.to_string(), shown, line.to_string());
        }
        if let Some((line, more)) = self.eq_caption(mapping.parameter.as_deref()) {
            let shown = if line == "RESET" {
                String::new()
            } else {
                shown
            };
            return (more.to_string(), shown, line.to_string());
        }
        (abbreviate_label(&self.dynamic_label(&mapping)), shown, scope)
    }

    pub fn character_type_help(&self) -> [(&'static str, &'static str, &'static str); 4] {
        let value = |name: &str| {
            self.shared
                .get(&(name.to_string(), 0))
                .map(|state| state.value)
                .unwrap_or(0)
        };
        [
            character_help_row("char-pick-1", value("char-pick-1")),
            character_help_row("char-pick-2", value("char-pick-2")),
            character_help_row("char-pick-3", value("char-pick-3")),
            character_help_row("char-pick-4", value("char-pick-4")),
        ]
    }

    pub fn logs(&self) -> &[LogRecord] {
        &self.logs
    }

    pub fn reload_if_idle(&mut self, config: HostConfig) -> Result<(), String> {
        if !self.held.is_empty() || self.local_voices > 0 {
            return Err(
                "configuration reload is allowed only while no notes are held and no local voices are active"
                    .to_string(),
            );
        }
        *self = Controller::new(config);
        Ok(())
    }

    pub fn handle(&mut self, event: InputEvent) -> Vec<OutputAction> {
        self.log(
            LogLevel::Debug,
            format!(
                "input control={} action={:?} value={} time_ms={}",
                event.control, event.action, event.value, event.time_ms
            ),
        );
        match event.control {
            ControlId::Group(id) if event.action == ControlAction::Press => self.select_group(id),
            ControlId::Pad(pad) => self.pad(pad, event),
            ControlId::Encoder(index) if event.action == ControlAction::Delta => {
                self.encoder(index, event.value, event.time_ms)
            }
            ControlId::PageLeft if event.action == ControlAction::Press => {
                if self.setup_screen() {
                    Vec::new()
                } else {
                    self.shift_page(-1)
                }
            }
            ControlId::PageRight if event.action == ControlAction::Press => {
                if self.setup_screen() {
                    Vec::new()
                } else {
                    self.shift_page(1)
                }
            }
            ControlId::Panic if event.action == ControlAction::Press => self.panic(),
            ControlId::OctaveUp if event.action == ControlAction::Press => self.shift_octave(1),
            ControlId::OctaveDown if event.action == ControlAction::Press => self.shift_octave(-1),
            ControlId::Button(button) => self.silk_button(button, event.action),
            ControlId::Clock if event.action == ControlAction::Press => self.on_clock(),
            ControlId::Start if event.action == ControlAction::Press => self.midi_start(),
            ControlId::Continue if event.action == ControlAction::Press => self.midi_continue(),
            ControlId::Stop if event.action == ControlAction::Press => self.midi_stop(),
            _ => Vec::new(),
        }
    }

    pub fn disconnect(&mut self) -> Vec<OutputAction> {
        let actions = self.panic();
        self.connection = ConnectionStatus::Disconnected;
        self.feedback_dirty = true;
        self.force_refresh = true;
        self.log(
            LogLevel::Error,
            "controller disconnected; notes cleared".to_string(),
        );
        actions
    }

    pub fn connect(&mut self) -> Vec<OutputAction> {
        self.connection = ConnectionStatus::Connected;
        self.feedback_dirty = true;
        self.force_refresh = true;
        self.first_feedback_ms = None;
        self.log(LogLevel::Info, "controller connected".to_string());
        self.opening_pans()
    }

    /// Centre pan on each slot. Level, filter, and pitch stay where the module saved them.
    fn opening_pans(&mut self) -> Vec<OutputAction> {
        let found: Vec<(String, u8, u8, i32)> = self
            .config
            .encoder_pages
            .iter()
            .flat_map(|page| page.encoders.iter().enumerate())
            .filter_map(|(index, encoder)| {
                if encoder.parameter.as_deref() != Some("pan") {
                    return None;
                }
                let EncoderKind::MidiCc {
                    port,
                    channel,
                    cc: Some(cc),
                } = &encoder.kind
                else {
                    return None;
                };
                if *cc != 38 {
                    return None;
                }
                let value = self
                    .shared
                    .get(&("pan".to_string(), index as u8))
                    .map(|state| state.value)
                    .unwrap_or(encoder.default_value);
                Some((port.clone(), *channel, *cc, value))
            })
            .collect();
        found
            .into_iter()
            .map(|(port, channel, cc, value)| {
                let sent = self.voiced(cc, value);
                OutputAction::Midi(MidiMessage::cc(&port, channel, cc, sent))
            })
            .collect()
    }

    pub fn shutdown(&mut self) -> Vec<OutputAction> {
        let actions = self.panic();
        self.log(LogLevel::Info, "shutdown".to_string());
        actions
    }

    pub fn abandon_unconfirmed(&mut self, pad: u8) {
        let before = self.held.len();
        self.held.retain(|note| note.pad != pad);
        if self.held.len() != before {
            self.feedback_dirty = true;
            self.log(
                LogLevel::Error,
                format!("note-on for pad {pad} was not confirmed; hold dropped"),
            );
        }
    }

    pub fn feedback_due(&mut self, now_ms: u64) -> bool {
        if self.expire_reset_flashes(now_ms) {
            self.feedback_dirty = true;
        }
        let opening = self.first_feedback_ms.is_some_and(|start| {
            now_ms.saturating_sub(start) < OPENING_FEEDBACK_WINDOW_MS
                && self
                    .last_feedback_ms
                    .is_some_and(|last| now_ms.saturating_sub(last) >= OPENING_FEEDBACK_GAP_MS)
        });
        if !self.feedback_dirty && !opening {
            return false;
        }
        if self.force_refresh {
            return true;
        }
        match self.last_feedback_ms {
            None => true,
            Some(_) if opening => true,
            Some(last) => now_ms.saturating_sub(last) >= self.config.display_interval_ms,
        }
    }

    pub fn mark_feedback_sent(&mut self, now_ms: u64) {
        self.feedback_dirty = false;
        self.force_refresh = false;
        if self.first_feedback_ms.is_none() {
            self.first_feedback_ms = Some(now_ms);
        }
        self.last_feedback_ms = Some(now_ms);
    }

    fn silk_button(&mut self, button: SilkButton, action: ControlAction) -> Vec<OutputAction> {
        if !self.config.categories.is_empty() {
            if let Some(category) = display_category(button) {
                if action == ControlAction::Press {
                    return self.select_category(category);
                }
                return Vec::new();
            }
            if button == SilkButton::Sampling && action == ControlAction::Press {
                return self.toggle_clip_layer();
            }
            if matches!(button, SilkButton::DisplayLeft | SilkButton::DisplayRight) {
                if action == ControlAction::Press && !self.setup_screen() {
                    let delta = if button == SilkButton::DisplayLeft { -1 } else { 1 };
                    return self.shift_page(delta);
                }
                return Vec::new();
            }
        }
        if self.disconnected(button.name()) {
            return vec![OutputAction::Error(
                "button ignored while the controller is disconnected".to_string(),
            )];
        }
        if button == SilkButton::Play {
            if action == ControlAction::Press {
                return self.local_play();
            }
            return Vec::new();
        }
        let changed = match button.gesture() {
            ButtonGesture::Momentary => match action {
                ControlAction::Press => self.set_button(button, true),
                ControlAction::Release => self.set_button(button, false),
                ControlAction::Delta => false,
            },
            ButtonGesture::Toggle => {
                if action == ControlAction::Press {
                    let on = !self.button_on[button.index()];
                    let changed = self.set_button(button, on);
                    if button == SilkButton::PadMode {
                        self.setup_accum = [0; ENCODER_COUNT];
                        if !on {
                            self.retarget_pad_page();
                        }
                    }
                    if button == SilkButton::Pattern {
                        self.sync_accum = 0;
                    }
                    changed
                } else {
                    false
                }
            }
            ButtonGesture::Radio(set) => {
                if action == ControlAction::Press {
                    self.select_radio(set, button)
                } else {
                    false
                }
            }
        };
        if changed {
            self.feedback_dirty = true;
        }
        if action == ControlAction::Press && !self.setup_screen() {
            match button {
                SilkButton::DisplayLeft => return self.shift_page(-1),
                SilkButton::DisplayRight => return self.shift_page(1),
                _ => {}
            }
        }
        Vec::new()
    }

    fn set_button(&mut self, button: SilkButton, on: bool) -> bool {
        let slot = &mut self.button_on[button.index()];
        if *slot == on {
            false
        } else {
            *slot = on;
            true
        }
    }

    fn select_radio(&mut self, set: RadioSet, chosen: SilkButton) -> bool {
        let mut changed = false;
        for button in SilkButton::ALL {
            if button.gesture() != ButtonGesture::Radio(set) {
                continue;
            }
            let on = button == chosen;
            if self.button_on[button.index()] != on {
                self.button_on[button.index()] = on;
                changed = true;
            }
        }
        changed
    }

    fn select_group(&mut self, id: GroupId) -> Vec<OutputAction> {
        if self.disconnected("group") {
            return vec![OutputAction::Error(
                "group change ignored while the controller is disconnected".to_string(),
            )];
        }
        let page = self.active_page;
        let release = self.release_clip_hold();
        let mut actions = Vec::new();
        if self.button_on[SilkButton::Mute.index()] {
            actions.extend(self.toggle_mute(id));
        } else if self.button_on[SilkButton::Solo.index()] {
            actions.extend(self.solo_group(id));
        }
        self.active_group = id;
        self.setup_accum = [0; ENCODER_COUNT];
        self.retarget_pad_page();
        self.feedback_dirty = true;
        self.log(
            LogLevel::Info,
            format!("group {id} selected; encoder page unchanged"),
        );
        if self.active_page != page {
            let category = self
                .category_of(self.active_page)
                .expect("pad retarget stays inside a category");
            debug_assert_eq!(self.config.categories[category].id, "PAD");
        }
        actions.extend(release);
        actions
    }

    fn shift_page(&mut self, delta: i32) -> Vec<OutputAction> {
        if self.disconnected("encoder page") {
            return vec![OutputAction::Error(
                "encoder page change ignored while the controller is disconnected".to_string(),
            )];
        }
        let count = self.config.encoder_pages.len() as i32;
        if count == 0 {
            return vec![OutputAction::Error(
                "no encoder pages are loaded".to_string(),
            )];
        }
        if let Some(category) = self.category_of(self.active_page) {
            if self.config.categories[category].id == "PAD" {
                self.retarget_pad_page();
            }
            let pages = self.pages_in(category);
            if pages.is_empty() {
                return Vec::new();
            }
            let position = pages
                .iter()
                .position(|page| *page == self.active_page)
                .unwrap_or(0);
            let next = pages[(position as i32 + delta).rem_euclid(pages.len() as i32) as usize];
            return self.show_page(next, category);
        }
        let next = (self.active_page as i32 + delta).rem_euclid(count) as usize;
        self.active_page = next;
        self.feedback_dirty = true;
        self.log(
            LogLevel::Info,
            format!("encoder page {}", self.config.encoder_pages[next].id),
        );
        Vec::new()
    }

    fn shift_octave(&mut self, delta: i32) -> Vec<OutputAction> {
        if self.disconnected("octave") {
            return vec![OutputAction::Error(
                "octave change ignored while the controller is disconnected".to_string(),
            )];
        }
        let group = self.active_group;
        self.octave[group.index()] = (self.octave[group.index()] + delta).clamp(-4, 4);
        self.feedback_dirty = true;
        Vec::new()
    }

    fn local_play(&mut self) -> Vec<OutputAction> {
        self.feedback_dirty = true;
        if self.button_on[SilkButton::Play.index()] {
            self.stop_all = true;
            if !self.transport {
                self.button_on[SilkButton::Play.index()] = false;
                self.stop_all = false;
                self.pending = [SlotPending::None; GROUP_COUNT];
            }
            return Vec::new();
        }
        self.arm_transport();
        for group in 0..GROUP_COUNT {
            if let Some(slot) = self.selected[group] {
                self.pending[group] = SlotPending::Start(slot);
            }
        }
        Vec::new()
    }

    fn pattern_pad(&mut self, pad: u8) -> Vec<OutputAction> {
        let group = self.active_group.index();
        let filled = self.config.patterns[group].slots[pad as usize]
            .as_ref()
            .is_some_and(|slot| !slot.events.is_empty());
        if filled {
            self.selected[group] = Some(pad);
            self.pending[group] = SlotPending::Start(pad);
            self.arm_transport();
        } else {
            self.pending[group] = SlotPending::Stop;
        }
        self.feedback_dirty = true;
        Vec::new()
    }

    fn arm_transport(&mut self) {
        self.transport = true;
        self.stop_all = false;
        self.button_on[SilkButton::Play.index()] = true;
        self.feedback_dirty = true;
    }

    fn edit_sync(&mut self, delta: i32) {
        self.sync_accum += delta;
        let steps = self.sync_accum / SETUP_DETENTS;
        if steps == 0 {
            return;
        }
        self.sync_accum -= steps * SETUP_DETENTS;
        let next = (self.sync.index() + steps).clamp(0, 3);
        self.sync = SyncMode::from_index(next);
        self.feedback_dirty = true;
    }

    fn on_clock(&mut self) -> Vec<OutputAction> {
        if !self.transport {
            return Vec::new();
        }
        self.tick = self.tick.saturating_add(1);
        let mut actions = self.release_due();
        let mut began = [false; GROUP_COUNT];
        if self.sync.matches(self.tick) {
            let (committed, started) = self.commit_pending();
            actions.extend(committed);
            began = started;
        }
        if !self.transport {
            return actions;
        }
        for group in 0..GROUP_COUNT {
            if began[group] {
                continue;
            }
            let Some(slot) = self.playing[group] else {
                continue;
            };
            let position = self.position[group];
            if !self.muted[group] {
                actions.extend(self.fire_at(group, slot, position));
            }
            let loop_ticks = self.loop_of(group, slot).max(1);
            self.position[group] = (position + 1) % loop_ticks;
        }
        actions
    }

    fn commit_pending(&mut self) -> (Vec<OutputAction>, [bool; GROUP_COUNT]) {
        let mut began = [false; GROUP_COUNT];
        let mut actions = Vec::new();
        if self.stop_all {
            actions.extend(self.release_pattern_notes());
            self.playing = [None; GROUP_COUNT];
            self.pending = [SlotPending::None; GROUP_COUNT];
            self.position = [0; GROUP_COUNT];
            self.stop_all = false;
            self.transport = false;
            self.button_on[SilkButton::Play.index()] = false;
            self.feedback_dirty = true;
            return (actions, began);
        }
        for group in 0..GROUP_COUNT {
            match self.pending[group] {
                SlotPending::Start(slot) => {
                    actions.extend(self.begin_slot(group, slot));
                    began[group] = true;
                }
                SlotPending::Stop => {
                    actions.extend(self.release_group(group));
                    self.playing[group] = None;
                    self.pending[group] = SlotPending::None;
                    self.feedback_dirty = true;
                }
                SlotPending::None => {}
            }
        }
        (actions, began)
    }

    fn begin_slot(&mut self, group: usize, slot: u8) -> Vec<OutputAction> {
        let mut actions = self.release_group(group);
        self.playing[group] = Some(slot);
        self.pending[group] = SlotPending::None;
        self.position[group] = 1;
        self.feedback_dirty = true;
        actions.extend(self.fire_at(group, slot, 0));
        actions
    }

    fn midi_start(&mut self) -> Vec<OutputAction> {
        let mut actions = self.release_pattern_notes();
        self.tick = 0;
        self.stop_all = false;
        self.pending = [SlotPending::None; GROUP_COUNT];
        self.playing = [None; GROUP_COUNT];
        self.arm_transport();
        for group in 0..GROUP_COUNT {
            if let Some(slot) = self.selected[group] {
                actions.extend(self.begin_slot(group, slot));
            }
        }
        actions
    }

    fn midi_continue(&mut self) -> Vec<OutputAction> {
        self.arm_transport();
        Vec::new()
    }

    fn midi_stop(&mut self) -> Vec<OutputAction> {
        let actions = self.release_pattern_notes();
        self.transport = false;
        self.stop_all = false;
        self.pending = [SlotPending::None; GROUP_COUNT];
        self.button_on[SilkButton::Play.index()] = false;
        self.feedback_dirty = true;
        actions
    }

    fn fire_at(&mut self, group: usize, slot: u8, position: u32) -> Vec<OutputAction> {
        if self.muted[group] {
            return Vec::new();
        }
        let hits = self.hits_at(group, slot, position);
        let Some((port, channel)) = self.group_output(group) else {
            return Vec::new();
        };
        let curve = self.config.groups[group].velocity_curve;
        let mut actions = Vec::new();
        for (note, velocity, length) in hits {
            let velocity = curve.apply(velocity);
            self.voices.push(PatternVoice {
                group,
                note,
                off_tick: self.tick.saturating_add(u64::from(length)),
            });
            actions.push(OutputAction::Midi(MidiMessage::pattern_note(
                &port, channel, note, velocity,
            )));
        }
        actions
    }

    fn hits_at(&self, group: usize, slot: u8, position: u32) -> Vec<(u8, u8, u32)> {
        let Some(pattern) = &self.config.patterns[group].slots[slot as usize] else {
            return Vec::new();
        };
        pattern
            .events
            .iter()
            .filter(|event| event.start == position)
            .map(|event| (event.note, event.velocity, event.length))
            .collect()
    }

    fn loop_of(&self, group: usize, slot: u8) -> u32 {
        self.config.patterns[group].slots[slot as usize]
            .as_ref()
            .map(|pattern| pattern.loop_ticks)
            .unwrap_or(1)
    }

    fn group_output(&self, group: usize) -> Option<(String, u8)> {
        match &self.config.groups[group].destination {
            Destination::Midi { port, channel } => Some((port.clone(), *channel)),
            Destination::Sampler { .. } => None,
        }
    }

    fn release_due(&mut self) -> Vec<OutputAction> {
        let tick = self.tick;
        let mut keep = Vec::new();
        let mut actions = Vec::new();
        for voice in std::mem::take(&mut self.voices) {
            if voice.off_tick <= tick {
                if let Some((port, channel)) = self.group_output(voice.group) {
                    actions.push(OutputAction::Midi(MidiMessage::note_off(
                        &port, channel, voice.note,
                    )));
                }
            } else {
                keep.push(voice);
            }
        }
        self.voices = keep;
        actions
    }

    fn release_group(&mut self, group: usize) -> Vec<OutputAction> {
        let mut keep = Vec::new();
        let mut actions = Vec::new();
        for voice in std::mem::take(&mut self.voices) {
            if voice.group == group {
                if let Some((port, channel)) = self.group_output(group) {
                    actions.push(OutputAction::Midi(MidiMessage::note_off(
                        &port, channel, voice.note,
                    )));
                }
            } else {
                keep.push(voice);
            }
        }
        self.voices = keep;
        if !actions.is_empty() {
            self.feedback_dirty = true;
        }
        actions
    }

    fn release_pattern_notes(&mut self) -> Vec<OutputAction> {
        let mut actions = Vec::new();
        for voice in std::mem::take(&mut self.voices) {
            if let Some((port, channel)) = self.group_output(voice.group) {
                actions.push(OutputAction::Midi(MidiMessage::note_off(
                    &port, channel, voice.note,
                )));
            }
        }
        actions
    }

    fn toggle_mute(&mut self, id: GroupId) -> Vec<OutputAction> {
        let index = id.index();
        self.muted[index] = !self.muted[index];
        self.feedback_dirty = true;
        if self.muted[index] {
            self.release_group(index)
        } else {
            Vec::new()
        }
    }

    fn solo_group(&mut self, id: GroupId) -> Vec<OutputAction> {
        let mut actions = Vec::new();
        if self.solo == Some(id) {
            if let Some(snapshot) = self.solo_snapshot.take() {
                for group in 0..GROUP_COUNT {
                    if snapshot[group] != self.muted[group] {
                        self.muted[group] = snapshot[group];
                        if snapshot[group] {
                            actions.extend(self.release_group(group));
                        }
                    }
                }
            }
            self.solo = None;
            self.feedback_dirty = true;
            return actions;
        }
        if self.solo_snapshot.is_none() {
            self.solo_snapshot = Some(self.muted);
        }
        let original = self.solo_snapshot.map(|flags| flags[id.index()]).unwrap_or(false);
        for group in 0..GROUP_COUNT {
            let mute = if group == id.index() { original } else { true };
            if mute && !self.muted[group] {
                actions.extend(self.release_group(group));
            }
            self.muted[group] = mute;
        }
        self.solo = Some(id);
        self.feedback_dirty = true;
        actions
    }

    fn pad(&mut self, pad: u8, event: InputEvent) -> Vec<OutputAction> {
        if pad >= PAD_COUNT as u8 {
            return vec![OutputAction::Error(format!("pad {pad} is outside 0-15"))];
        }
        if self.connection == ConnectionStatus::Disconnected {
            return vec![OutputAction::Error(
                "pad ignored while the controller is disconnected".to_string(),
            )];
        }
        match event.action {
            ControlAction::Press => {
                if event.value <= 0 {
                    return vec![OutputAction::Error(
                        "zero velocity press ignored so it cannot become a stuck note-on"
                            .to_string(),
                    )];
                }
                if self.pattern_mode() {
                    return self.pattern_pad(pad);
                }
                if self.clip_layer {
                    return self.clip_press(pad);
                }
                self.note_on(pad, event.value.clamp(1, 127) as u8, event.time_ms)
            }
            ControlAction::Release => {
                if self.pattern_mode() {
                    return Vec::new();
                }
                if self.clip_pads[pad as usize] {
                    return self.clip_release(pad);
                }
                self.note_off(pad)
            }
            ControlAction::Delta => Vec::new(),
        }
    }

    fn note_on(&mut self, pad: u8, velocity: u8, time_ms: u64) -> Vec<OutputAction> {
        let mut actions = self.note_off(pad);
        let group = self.config.groups[self.active_group.index()].clone();
        let note = self.mapped_note(&group, pad);
        match &group.destination {
            Destination::Midi { port, channel } => {
                let velocity = group.velocity_curve.apply(velocity);
                self.held.push(HeldNote {
                    pad,
                    group: group.id,
                    destination: group.destination.clone(),
                    note,
                    voice_id: None,
                    release: group.trigger,
                });
                actions.push(OutputAction::Midi(MidiMessage::note_on(
                    port, *channel, note, velocity, pad,
                )));
                self.log(
                    LogLevel::Info,
                    format!(
                        "note-on group={} pad={pad} note={note} velocity={velocity} channel={channel} port={port} time_ms={time_ms}",
                        group.id
                    ),
                );
            }
            Destination::Sampler { instrument } => match self.sample_trigger(&group, pad, note) {
                Ok(command) => {
                    let voice_id = match &command.kind {
                        SamplerCommandKind::Trigger { voice_id, .. } => *voice_id,
                        _ => 0,
                    };
                    if group.trigger == TriggerPolicy::IgnoreRelease {
                        self.local_voices = self.local_voices.saturating_add(1);
                    } else {
                        self.held.push(HeldNote {
                            pad,
                            group: group.id,
                            destination: group.destination.clone(),
                            note,
                            voice_id: Some(voice_id),
                            release: group.trigger,
                        });
                    }
                    actions.push(OutputAction::Sampler(command));
                    self.log(
                        LogLevel::Info,
                        format!(
                            "voice group={} pad={pad} note={note} instrument={instrument} time_ms={time_ms}",
                            group.id
                        ),
                    );
                }
                Err(message) => actions.push(OutputAction::Error(message)),
            },
        }
        self.feedback_dirty = true;
        actions
    }

    fn sample_trigger(
        &mut self,
        group: &crate::model::Group,
        pad: u8,
        note: u8,
    ) -> Result<SamplerCommand, String> {
        let (path, rate, choke) = match group.mode {
            PadMode::OneShot => {
                let Some(sample) = &group.samples[pad as usize] else {
                    return Err(format!(
                        "group {} pad {pad} has no sample assigned",
                        group.id
                    ));
                };
                (sample.path.clone(), 1.0, sample.choke)
            }
            PadMode::Chromatic | PadMode::Scale => {
                let Some(zone) = select_zone(&group.zones, note) else {
                    return Err(format!(
                        "group {} has no sample zone for note {note}",
                        group.id
                    ));
                };
                let rate = 2_f64.powf(f64::from(i32::from(note) - i32::from(zone.root)) / 12.0);
                (zone.path.clone(), rate, None)
            }
        };
        let voice_id = self.next_voice;
        self.next_voice = self.next_voice.saturating_add(1);
        Ok(SamplerCommand {
            kind: SamplerCommandKind::Trigger {
                voice_id,
                path,
                rate,
                choke,
            },
        })
    }

    fn note_off(&mut self, pad: u8) -> Vec<OutputAction> {
        let Some(index) = self.held.iter().position(|note| note.pad == pad) else {
            return Vec::new();
        };
        let held = self.held.remove(index);
        self.feedback_dirty = true;
        if held.release == TriggerPolicy::IgnoreRelease {
            return Vec::new();
        }
        match held.destination {
            Destination::Midi { port, channel } => {
                self.log(
                    LogLevel::Info,
                    format!(
                        "note-off group={} pad={pad} note={} channel={channel} port={port}",
                        held.group, held.note
                    ),
                );
                vec![OutputAction::Midi(MidiMessage::note_off(
                    &port, channel, held.note,
                ))]
            }
            Destination::Sampler { .. } => {
                let Some(voice_id) = held.voice_id else {
                    return Vec::new();
                };
                vec![OutputAction::Sampler(SamplerCommand {
                    kind: SamplerCommandKind::Stop { voice_id },
                })]
            }
        }
    }

    fn mapped_note(&self, group: &crate::model::Group, pad: u8) -> u8 {
        let base = if let Some(scale) = group.note_scale {
            i32::from(scale.root) + scale.name.interval(pad)
        } else {
            i32::from(group.notes[pad as usize])
        };
        clamp_note(base + self.octave[group.id.index()] * 12)
    }

    fn encoder(&mut self, index: u8, delta: i32, time_ms: u64) -> Vec<OutputAction> {
        if self.disconnected("encoder") {
            return vec![OutputAction::Error(
                "encoder ignored while the controller is disconnected".to_string(),
            )];
        }
        if index >= ENCODER_COUNT as u8 {
            return vec![OutputAction::Error(format!(
                "encoder {index} is outside 0-7"
            ))];
        }
        if self.pattern_mode() {
            if index == 0 {
                self.edit_sync(delta);
            }
            self.feedback_dirty = true;
            return Vec::new();
        }
        if self.setup_screen() {
            self.edit_setup(index, delta);
            return Vec::new();
        }
        let page_index = self.active_page;
        let mapping = self.resolved_mapping(page_index, index as usize);
        if mapping.inactive || self.blocked(&mapping) {
            self.feedback_dirty = true;
            return Vec::new();
        }
        let current = self.stored_value(page_index, index as usize);
        let value = (current + delta).clamp(mapping.min, mapping.max);
        self.store_value(page_index, index, &mapping, value, time_ms);
        self.feedback_dirty = true;
        let midi_value = clamp_note(value);
        let channel = self.midi_channel(&mapping);
        let mut actions = match mapping.kind {
            EncoderKind::MidiCc {
                port,
                cc: Some(cc),
                ..
            } => {
                let Some(channel) = channel else {
                    return Vec::new();
                };
                let sent = self.voiced(cc, value);
                vec![OutputAction::Midi(MidiMessage::cc(
                    &port, channel, cc, sent,
                ))]
            }
            EncoderKind::MidiCc { cc: None, .. }
            | EncoderKind::Unbound
            | EncoderKind::Local { .. } => Vec::new(),
            EncoderKind::Macro { targets } => targets
                .into_iter()
                .map(|target| {
                    OutputAction::Midi(MidiMessage::cc(
                        &target.port,
                        target.channel,
                        target.cc,
                        midi_value,
                    ))
                })
                .collect(),
        };
        if let Some(name) = self.reset_target(mapping.parameter.as_deref()) {
            self.reset_flash_until[index as usize] =
                Some(time_ms.saturating_add(RESET_FLASH_MS));
            actions.extend(self.centre_named(name, time_ms));
        }
        actions
    }

    pub fn reset_flashing(&self, index: usize) -> bool {
        self.reset_flash_until
            .get(index)
            .is_some_and(|until| until.is_some())
    }

    fn expire_reset_flashes(&mut self, now_ms: u64) -> bool {
        let mut expired = false;
        for slot in &mut self.reset_flash_until {
            if slot.is_some_and(|until| now_ms >= until) {
                *slot = None;
                expired = true;
            }
        }
        expired
    }

    /// A reset push is unread by the module. Centre the matching play
    /// controller here so the next turn of that encoder does not put the old
    /// value back. Kill, Open, and Slam leave the stored value alone.
    fn reset_target(&self, parameter: Option<&str>) -> Option<&'static str> {
        let target = match parameter {
            Some("eq-push-1") => "eq-a",
            Some("eq-push-2") => "eq-b",
            Some("eq-push-3") => "eq-c",
            _ => return None,
        };
        let (gesture, _) = self.eq_caption(parameter)?;
        if gesture == "RESET" {
            Some(target)
        } else {
            None
        }
    }

    fn centre_named(&mut self, name: &str, time_ms: u64) -> Vec<OutputAction> {
        let page = self.active_page;
        let Some(index) = self.config.encoder_pages[page]
            .encoders
            .iter()
            .position(|encoder| encoder.parameter.as_deref() == Some(name))
        else {
            return Vec::new();
        };
        let mapping = self.resolved_mapping(page, index);
        if self.blocked(&mapping) {
            return Vec::new();
        }
        let value = mapping.default_value.clamp(mapping.min, mapping.max);
        self.store_value(page, index as u8, &mapping, value, time_ms);
        let Some(channel) = self.midi_channel(&mapping) else {
            return Vec::new();
        };
        match mapping.kind {
            EncoderKind::MidiCc {
                port,
                cc: Some(cc),
                ..
            } => vec![OutputAction::Midi(MidiMessage::cc(
                &port,
                channel,
                cc,
                self.voiced(cc, value),
            ))],
            _ => Vec::new(),
        }
    }

    pub fn tick_lfo(&mut self, now_ms: u64) -> Vec<OutputAction> {
        let elapsed = self
            .lfo_last_ms
            .map(|last| now_ms.saturating_sub(last))
            .unwrap_or(0);
        self.lfo_last_ms = Some(now_ms);
        let hz = lfo_hz(self.shared_value("eq-lfo-rate", 0));
        if hz > 0.0 && elapsed > 0 {
            self.lfo_phase = (self.lfo_phase + hz * elapsed as f64 / 1000.0).rem_euclid(1.0);
        }
        let Some(target) = self.lfo_target() else {
            return self.release_lfo();
        };
        let mut actions = Vec::new();
        if let Some((previous, _)) = self.lfo_last_sent {
            if previous != target.cc {
                actions.extend(self.restore_cc(previous));
            }
        }
        let value = self.lfo_mix(target.cc, target.center);
        if self.lfo_last_sent == Some((target.cc, value)) {
            return actions;
        }
        self.lfo_last_sent = Some((target.cc, value));
        actions.push(OutputAction::Midi(MidiMessage::cc(
            &target.port,
            target.channel,
            target.cc,
            value,
        )));
        actions
    }

    fn voiced(&mut self, cc: u8, center: i32) -> u8 {
        let value = self.lfo_mix(cc, center);
        if self.lfo_target().is_some_and(|target| target.cc == cc) {
            self.lfo_last_sent = Some((cc, value));
        }
        value
    }

    fn lfo_mix(&self, cc: u8, center: i32) -> u8 {
        let Some(target) = self.lfo_target() else {
            return clamp_note(center);
        };
        if target.cc != cc {
            return clamp_note(center);
        }
        let depth = self.shared_value("eq-lfo-depth", 0);
        let shape = lfo_shape_index(self.shared_value("eq-lfo-shape", 0));
        let wave = lfo_wave(shape, self.lfo_phase);
        clamp_note((f64::from(center) + wave * f64::from(depth)).round() as i32)
    }

    fn lfo_target(&self) -> Option<LfoTarget> {
        let slot = lfo_dest_slot(self.shared_value("eq-lfo-dest", 0))?;
        if eq_dest_label(self.eq_mode(), slot).is_none() {
            return None;
        }
        let parameter = ["eq-a", "eq-b", "eq-c"][slot];
        let (port, channel, cc) = self.midi_target(parameter)?;
        Some(LfoTarget {
            port,
            channel,
            cc,
            center: self.shared_value(parameter, 64),
        })
    }

    fn lfo_dest_text(&self, value: i32) -> String {
        match lfo_dest_slot(value) {
            None => "None".to_string(),
            Some(slot) => eq_dest_label(self.eq_mode(), slot).unwrap_or_else(|| "N/A".to_string()),
        }
    }

    fn release_lfo(&mut self) -> Vec<OutputAction> {
        let Some((cc, _)) = self.lfo_last_sent.take() else {
            return Vec::new();
        };
        self.restore_cc(cc)
    }

    fn restore_cc(&self, cc: u8) -> Vec<OutputAction> {
        let parameter = match cc {
            51 => "eq-a",
            52 => "eq-b",
            53 => "eq-c",
            _ => return Vec::new(),
        };
        let Some((port, channel, found)) = self.midi_target(parameter) else {
            return Vec::new();
        };
        if found != cc {
            return Vec::new();
        }
        vec![OutputAction::Midi(MidiMessage::cc(
            &port,
            channel,
            cc,
            clamp_note(self.shared_value(parameter, 64)),
        ))]
    }

    fn midi_target(&self, parameter: &str) -> Option<(String, u8, u8)> {
        for page in &self.config.encoder_pages {
            for encoder in &page.encoders {
                if encoder.parameter.as_deref() != Some(parameter) {
                    continue;
                }
                if let EncoderKind::MidiCc {
                    port,
                    channel,
                    cc: Some(cc),
                } = &encoder.kind
                {
                    return Some((port.clone(), *channel, *cc));
                }
            }
        }
        None
    }

    fn shared_value(&self, name: &str, default: i32) -> i32 {
        self.shared
            .get(&(name.to_string(), 0))
            .map(|state| state.value)
            .unwrap_or(default)
    }

    pub fn panic(&mut self) -> Vec<OutputAction> {
        let mut actions = self.release_clip_hold();
        let held = std::mem::take(&mut self.held);
        self.voices.clear();
        self.local_voices = 0;
        self.feedback_dirty = true;
        let mut channels: BTreeMap<(String, u8), ()> = BTreeMap::new();
        for note in held {
            if let Destination::Midi { port, channel } = &note.destination {
                channels.insert((port.clone(), *channel), ());
                actions.push(OutputAction::Midi(MidiMessage::note_off(
                    port, *channel, note.note,
                )));
            }
        }
        for group in 0..GROUP_COUNT {
            if self.playing[group].is_some() {
                if let Some((port, channel)) = self.group_output(group) {
                    channels.insert((port, channel), ());
                }
            }
        }
        for (port, channel) in channels.keys() {
            actions.push(OutputAction::Midi(MidiMessage::all_notes_off(
                port, *channel,
            )));
        }
        actions.push(OutputAction::Sampler(SamplerCommand {
            kind: SamplerCommandKind::StopAll,
        }));
        self.log(LogLevel::Info, "panic".to_string());
        actions
    }

    fn disconnected(&self, control: &str) -> bool {
        if self.connection == ConnectionStatus::Disconnected {
            let _ = control;
            true
        } else {
            false
        }
    }

    fn log(&mut self, level: LogLevel, message: String) {
        if self.config.log_level.allows(level) {
            self.logs.push(LogRecord { level, message });
        }
    }

    fn resolved_mapping(&self, page: usize, index: usize) -> EncoderMapping {
        let page_data = &self.config.encoder_pages[page];
        if index >= 4 && !page_data.profiles.is_empty() {
            let pad_type = self.config.groups[self.active_group.index()].pad_type;
            if let Some(pad_type) = pad_type {
                if let Some(profile) = page_data
                    .profiles
                    .iter()
                    .find(|profile| profile.pad_type == pad_type)
                {
                    return profile.encoders[index - 4].clone();
                }
            }
            let mut inactive = page_data.encoders[index].clone();
            inactive.inactive = true;
            inactive.kind = EncoderKind::Unbound;
            return inactive;
        }
        page_data.encoders[index].clone()
    }

    fn slot_for(&self, mapping: &EncoderMapping, encoder: u8) -> u8 {
        match mapping.scope {
            ParamScope::Global => 0,
            ParamScope::Selected => self.active_group.index() as u8,
            ParamScope::Slot => encoder,
        }
    }

    fn stored_value(&self, page: usize, index: usize) -> i32 {
        let mapping = self.resolved_mapping(page, index);
        if let Some(name) = &mapping.parameter {
            let slot = self.slot_for(&mapping, index as u8);
            return self
                .shared
                .get(&(name.clone(), slot))
                .map(|state| state.value)
                .unwrap_or(mapping.default_value);
        }
        self.parameters
            .get(&(page, index as u8))
            .map(|state| state.value)
            .unwrap_or(mapping.default_value)
    }

    fn store_value(
        &mut self,
        page: usize,
        encoder: u8,
        mapping: &EncoderMapping,
        value: i32,
        time_ms: u64,
    ) {
        let state = ParameterState {
            value,
            source: "encoder",
            time_ms,
        };
        if let Some(name) = &mapping.parameter {
            let slot = self.slot_for(mapping, encoder);
            self.shared.insert((name.clone(), slot), state);
        } else {
            self.parameters.insert((page, encoder), state);
        }
    }

    fn midi_channel(&self, mapping: &EncoderMapping) -> Option<u8> {
        if mapping.scope == ParamScope::Selected {
            return match &self.config.groups[self.active_group.index()].destination {
                Destination::Midi { channel, .. } => Some(*channel),
                Destination::Sampler { .. } => None,
            };
        }
        match &mapping.kind {
            EncoderKind::MidiCc { channel, cc: Some(_), .. } => Some(*channel),
            _ => None,
        }
    }

    fn comp_family(&self) -> u8 {
        let value = self
            .shared
            .get(&("comp-type".to_string(), 0))
            .map(|state| state.value)
            .unwrap_or(0);
        if value < 32 {
            0
        } else if value < 64 {
            1
        } else if value < 96 {
            2
        } else {
            3
        }
    }

    fn blocked(&self, mapping: &EncoderMapping) -> bool {
        if mapping.inactive {
            return true;
        }
        if !mapping.pad_types.is_empty() {
            match self.config.groups[self.active_group.index()].pad_type {
                Some(pad_type) if mapping.pad_types.contains(&pad_type) => {}
                _ => return true,
            }
        }
        let family = self.comp_family();
        matches!(
            (family, mapping.parameter.as_deref()),
            (2, Some("comp-b")) | (3, Some("comp-b" | "comp-c" | "comp-d"))
        ) || self.eq_tilt_gap(mapping.parameter.as_deref())
    }

    fn eq_mode(&self) -> usize {
        let value = self
            .shared
            .get(&("eq-mode".to_string(), 0))
            .map(|state| state.value)
            .unwrap_or(6);
        eq_mode_index(value)
    }

    fn eq_tilt_gap(&self, parameter: Option<&str>) -> bool {
        self.eq_mode() == 5
            && matches!(parameter, Some("eq-c" | "eq-push-3"))
    }

    fn eq_caption(&self, parameter: Option<&str>) -> Option<(&'static str, &'static str)> {
        let mode = self.eq_mode();
        match parameter {
            Some("eq-mode") => Some(("EQ", "TYPE")),
            Some("eq-a") => Some(EQ_PLAY[mode][0]),
            Some("eq-b") => Some(EQ_PLAY[mode][1]),
            Some("eq-c") => Some(EQ_PLAY[mode][2]),
            Some("eq-push-1") => Some(EQ_PUSH[mode][0]),
            Some("eq-push-2") => Some(EQ_PUSH[mode][1]),
            Some("eq-push-3") => Some(EQ_PUSH[mode][2]),
            Some("eq-lfo-rate") => Some(("LFO", "SPEED")),
            Some("eq-lfo-depth") => Some(("LFO", "DEPTH")),
            Some("eq-lfo-shape") => Some(("LFO", "SHAPE")),
            Some("eq-lfo-dest") => Some(("LFO", "DEST")),
            _ => None,
        }
    }

    fn dynamic_label(&self, mapping: &EncoderMapping) -> String {
        let family = self.comp_family();
        let replacement = match (family, mapping.parameter.as_deref()) {
            (0, Some("comp-a")) => Some("Thresh"),
            (0, Some("comp-b")) => Some("Ratio"),
            (0, Some("comp-c")) => Some("Attack"),
            (0, Some("comp-d")) => Some("Rel"),
            (0, Some("comp-e")) => Some("Makeup"),
            (1, Some("comp-a")) => Some("Thresh"),
            (1, Some("comp-b")) => Some("Ratio"),
            (1, Some("comp-c")) => Some("Speed"),
            (1, Some("comp-d")) => Some("Dry"),
            (1, Some("comp-e")) => Some("Makeup"),
            (2, Some("comp-a")) => Some("Intense"),
            (2, Some("comp-c")) => Some("Speed"),
            (2, Some("comp-d")) => Some("Dry"),
            (2, Some("comp-e")) => Some("Output"),
            (3, Some("comp-a")) => Some("Thunder"),
            (3, Some("comp-e")) => Some("Output"),
            (_, Some("comp-b" | "comp-c" | "comp-d")) if family == 2 || family == 3 => Some("--"),
            _ => None,
        };
        replacement.unwrap_or(&mapping.label).to_string()
    }

    fn named_value(&self, mapping: &EncoderMapping, value: i32) -> String {
        if mapping.parameter.as_deref() == Some("comp-type") {
            return match self.comp_family() {
                0 => "Stock",
                1 => "Logical4",
                2 => "VariMu",
                _ => "Thunder",
            }
            .to_string();
        }
        if let Some(name) = character_pick_name(mapping.parameter.as_deref(), value) {
            return name.to_string();
        }
        if mapping.parameter.as_deref() == Some("eq-mode") {
            return EQ_MODE_NAMES[eq_mode_index(value)].to_string();
        }
        if mapping.parameter.as_deref() == Some("eq-lfo-rate") {
            return format_hz(lfo_hz(value));
        }
        if mapping.parameter.as_deref() == Some("eq-lfo-shape") {
            return LFO_SHAPES[lfo_shape_index(value)].to_string();
        }
        if mapping.parameter.as_deref() == Some("eq-lfo-dest") {
            return self.lfo_dest_text(value);
        }
        if mapping.parameter.as_deref() == Some("char-tone-3") {
            let pick = self
                .shared
                .get(&("char-pick-3".to_string(), 0))
                .map(|state| state.value)
                .unwrap_or(0);
            if let Some(name) = channel9_console(pick, value) {
                return name.to_string();
            }
        }
        value.to_string()
    }

    fn category_of(&self, page: usize) -> Option<usize> {
        self.config
            .categories
            .iter()
            .position(|category| category.pages.contains(&page))
    }

    fn pages_in(&self, category: usize) -> Vec<usize> {
        if self.config.categories[category].id == "PAD" {
            self.pad_pages(category)
        } else {
            self.config.categories[category].pages.clone()
        }
    }

    fn pad_pages(&self, category: usize) -> Vec<usize> {
        let Some(pad_type) = self.config.groups[self.active_group.index()].pad_type else {
            return Vec::new();
        };
        self.config.categories[category]
            .pages
            .iter()
            .copied()
            .filter(|page| {
                self.config.encoder_pages[*page]
                    .encoders
                    .iter()
                    .any(|encoder| encoder.pad_types.contains(&pad_type))
            })
            .collect()
    }

    fn retarget_pad_page(&mut self) {
        let Some(category) = self.category_of(self.active_page) else {
            return;
        };
        if self.config.categories[category].id != "PAD" {
            return;
        }
        let visible = self.pad_pages(category);
        if visible.is_empty() || visible.contains(&self.active_page) {
            self.update_page_arrows();
            return;
        }
        let page = visible[0];
        self.active_page = page;
        if category < self.category_page.len() {
            self.category_page[category] = page;
        }
        self.update_page_arrows();
    }

    fn edit_setup(&mut self, index: u8, delta: i32) {
        if delta == 0 || index >= 5 {
            self.feedback_dirty = true;
            return;
        }
        let slot = index as usize;
        self.setup_accum[slot] += delta;
        let steps = self.setup_accum[slot] / SETUP_DETENTS;
        if steps == 0 {
            self.feedback_dirty = true;
            return;
        }
        self.setup_accum[slot] -= steps * SETUP_DETENTS;
        let group_index = self.active_group.index();
        match index {
            0 => self.step_velocity(group_index, steps),
            1 => self.step_scale(group_index, steps),
            2 => self.step_root(group_index, steps),
            3 => self.step_setup_octave(group_index, steps),
            4 => self.step_pad_type(group_index, steps),
            _ => {}
        }
        self.feedback_dirty = true;
    }

    fn step_velocity(&mut self, group_index: usize, steps: i32) {
        const STEPS: [f64; 3] = [0.5, 1.0, 2.0];
        let current = self.config.groups[group_index].velocity_curve.get();
        let last = (STEPS.len() - 1) as i32;
        let index = match STEPS
            .iter()
            .position(|step| (step - current).abs() < 1e-9)
        {
            None => {
                if steps > 0 {
                    steps - 1
                } else {
                    steps + 1
                }
            }
            Some(index) => index as i32 + steps,
        };
        let next = STEPS[index.clamp(0, last) as usize];
        self.config.groups[group_index].velocity_curve = VelocityCurve::new(next).expect("step");
    }

    fn step_scale(&mut self, group_index: usize, steps: i32) {
        const NAMES: [Option<ScaleName>; 11] = [
            None,
            Some(ScaleName::Major),
            Some(ScaleName::Dorian),
            Some(ScaleName::Phrygian),
            Some(ScaleName::Lydian),
            Some(ScaleName::Mixolydian),
            Some(ScaleName::NaturalMinor),
            Some(ScaleName::Locrian),
            Some(ScaleName::MajorPentatonic),
            Some(ScaleName::MinorPentatonic),
            Some(ScaleName::Chromatic),
        ];
        let current = self.config.groups[group_index]
            .note_scale
            .map(|scale| scale.name);
        let index = NAMES
            .iter()
            .position(|name| *name == current)
            .unwrap_or(0);
        let next = NAMES[wrap_index(index, NAMES.len(), steps)];
        let root = self.config.groups[group_index]
            .note_scale
            .map(|scale| scale.root)
            .unwrap_or(self.config.groups[group_index].root);
        self.config.groups[group_index].root = root;
        self.config.groups[group_index].note_scale = next.map(|name| NoteScale { root, name });
    }

    fn step_root(&mut self, group_index: usize, steps: i32) {
        let current = self.config.groups[group_index]
            .note_scale
            .map(|scale| scale.root)
            .unwrap_or(self.config.groups[group_index].root);
        let root = (i32::from(current) + steps).clamp(0, 127) as u8;
        self.config.groups[group_index].root = root;
        if let Some(scale) = self.config.groups[group_index].note_scale.as_mut() {
            scale.root = root;
        }
    }

    fn step_setup_octave(&mut self, group_index: usize, steps: i32) {
        self.octave[group_index] = (self.octave[group_index] + steps).clamp(-4, 4);
    }

    fn step_pad_type(&mut self, group_index: usize, steps: i32) {
        const TYPES: [Option<PadType>; 5] = [
            None,
            Some(PadType::Sample),
            Some(PadType::Granular),
            Some(PadType::Clip),
            Some(PadType::Slicer),
        ];
        let current = self.config.groups[group_index].pad_type;
        let index = TYPES
            .iter()
            .position(|pad_type| *pad_type == current)
            .unwrap_or(1);
        self.config.groups[group_index].pad_type = TYPES[wrap_index(index, TYPES.len(), steps)];
    }

    fn show_page(&mut self, page: usize, category: usize) -> Vec<OutputAction> {
        let release = if page == self.active_page {
            Vec::new()
        } else {
            self.release_clip_hold()
        };
        self.active_page = page;
        self.reset_flash_until = [None; ENCODER_COUNT];
        if category < self.category_page.len() {
            self.category_page[category] = page;
        }
        self.feedback_dirty = true;
        self.update_page_arrows();
        self.log(
            LogLevel::Info,
            format!("encoder page {}", self.config.encoder_pages[page].id),
        );
        release
    }

    fn update_page_arrows(&mut self) {
        if self.config.categories.is_empty() {
            return;
        }
        let (left, right) = match self.category_of(self.active_page) {
            Some(category) => {
                let pages = self.pages_in(category);
                if pages.len() < 2 {
                    (false, false)
                } else {
                    let position = pages
                        .iter()
                        .position(|page| *page == self.active_page)
                        .unwrap_or(0);
                    let last = pages.len() - 1;
                    (position > 0, position < last)
                }
            }
            None => (false, false),
        };
        self.button_on[SilkButton::DisplayLeft.index()] = left;
        self.button_on[SilkButton::DisplayRight.index()] = right;
    }

    fn select_category(&mut self, category: usize) -> Vec<OutputAction> {
        if self.disconnected("category") {
            return vec![OutputAction::Error(
                "category change ignored while the controller is disconnected".to_string(),
            )];
        }
        let Some(mut page) = self.category_page.get(category).copied() else {
            return Vec::new();
        };
        if self.config.categories[category].id == "PAD" {
            let visible = self.pad_pages(category);
            if let Some(matched) = visible
                .iter()
                .copied()
                .find(|candidate| *candidate == page)
                .or_else(|| visible.first().copied())
            {
                page = matched;
            } else if let Some(first) = self.config.categories[category].pages.first().copied() {
                page = first;
            }
        }
        for index in 0..8 {
            self.button_on[index] = index == category;
        }
        let actions = self.show_page(page, category);
        self.log(
            LogLevel::Info,
            format!("category {}", self.config.categories[category].id),
        );
        actions
    }

    fn toggle_clip_layer(&mut self) -> Vec<OutputAction> {
        if self.clip_layer {
            self.clip_layer = false;
            return self.release_clip_hold();
        }
        let pads: Vec<u8> = self.held.iter().map(|note| note.pad).collect();
        let mut actions = Vec::new();
        for pad in pads {
            actions.extend(self.note_off(pad));
        }
        self.clip_layer = true;
        self.feedback_dirty = true;
        actions
    }

    fn clip_press(&mut self, pad: u8) -> Vec<OutputAction> {
        let fresh = !self.clip_pads.iter().any(|held| *held);
        self.clip_pads[pad as usize] = true;
        self.feedback_dirty = true;
        if fresh {
            self.roll_cc(127)
        } else {
            Vec::new()
        }
    }

    fn clip_release(&mut self, pad: u8) -> Vec<OutputAction> {
        self.clip_pads[pad as usize] = false;
        self.feedback_dirty = true;
        if self.clip_pads.iter().any(|held| *held) {
            Vec::new()
        } else {
            self.roll_cc(0)
        }
    }

    fn release_clip_hold(&mut self) -> Vec<OutputAction> {
        if !self.clip_pads.iter().any(|held| *held) {
            return Vec::new();
        }
        self.clip_pads = [false; PAD_COUNT];
        self.feedback_dirty = true;
        self.roll_cc(0)
    }

    fn roll_cc(&self, value: u8) -> Vec<OutputAction> {
        let Destination::Midi { port, channel } =
            &self.config.groups[self.active_group.index()].destination
        else {
            return Vec::new();
        };
        vec![OutputAction::Midi(MidiMessage::cc(port, *channel, 118, value))]
    }
}

fn seed_shared(
    shared: &mut BTreeMap<(String, u8), ParameterState>,
    encoder: &EncoderMapping,
    index: u8,
) {
    let Some(name) = &encoder.parameter else {
        return;
    };
    let slots: Vec<u8> = match encoder.scope {
        ParamScope::Global => vec![0],
        ParamScope::Slot => vec![index],
        ParamScope::Selected => (0..8).map(|slot| slot as u8).collect(),
    };
    for slot in slots {
        shared.entry((name.clone(), slot)).or_insert(ParameterState {
            value: encoder.default_value,
            source: "default",
            time_ms: 0,
        });
    }
}

fn tone_pick_parameter(parameter: Option<&str>) -> Option<&'static str> {
    match parameter {
        Some("char-tone-1") => Some("char-pick-1"),
        Some("char-tone-2") => Some("char-pick-2"),
        Some("char-tone-3") => Some("char-pick-3"),
        Some("char-tone-4") => Some("char-pick-4"),
        _ => None,
    }
}

fn character_slot_label(parameter: Option<&str>) -> Option<&'static str> {
    match parameter {
        Some("char-amount-1" | "char-tone-1" | "char-pick-1") => Some("Destruct"),
        Some("char-amount-2" | "char-tone-2" | "char-pick-2") => Some("Overdrive"),
        Some("char-amount-3" | "char-tone-3" | "char-pick-3") => Some("Colour"),
        Some("char-amount-4" | "char-tone-4" | "char-pick-4") => Some("Saturation"),
        _ => None,
    }
}

fn character_pick_name(parameter: Option<&str>, value: i32) -> Option<&'static str> {
    let names: &[&str] = match parameter {
        Some("char-pick-1") => &["Pockey", "DeRez", "Ring Mod", "Fracture"],
        Some("char-pick-2") => &["Tube", "Drive", "Mackity", "Huge"],
        Some("char-pick-3") => &["Channel9", "IronOxide", "ToTape", "Coils"],
        Some("char-pick-4") => &["Purest", "Spiral", "Density", "Mojo"],
        _ => return None,
    };
    let index = if value < 32 {
        0
    } else if value < 64 {
        1
    } else if value < 96 {
        2
    } else {
        3
    };
    Some(names[index])
}

const EQ_MODE_NAMES: [&str; 10] = [
    "DJ Filter",
    "Dual Cut",
    "Band Pass",
    "Mixer",
    "Tone+Filt",
    "Tilt",
    "Notch",
    "Peak",
    "Phaser",
    "Formant",
];

const EQ_PLAY: [[(&str, &str); 3]; 10] = [
    [("FILTER", ""), ("RESONANCE", ""), ("KNEE", "")],
    [("HIGH CUT", ""), ("LOW CUT", ""), ("RESONANCE", "")],
    [("CENTRE", "FREQ"), ("WIDTH", ""), ("GAIN", "")],
    [("HIGH", ""), ("MID", ""), ("LOW", "")],
    [("HIGH", ""), ("LOW", ""), ("FILTER", "")],
    [("TILT", ""), ("HINGE FREQ", ""), ("", "")],
    [("FREQUENCY", ""), ("Q", ""), ("DEPTH", "")],
    [("FREQUENCY", ""), ("Q", ""), ("GAIN", "")],
    [("SWEEP", ""), ("DEPTH", ""), ("SPREAD", "")],
    [("VOWEL", ""), ("INTENSITY", ""), ("SHIFT", "")],
];

const EQ_PUSH: [[(&str, &str); 3]; 10] = [
    [("RESET", "FILTER"), ("RESET", "RESONANCE"), ("RESET", "KNEE")],
    [("OPEN", "HIGH CUT"), ("OPEN", "LOW CUT"), ("RESET", "RESONANCE")],
    [("RESET", "CTR FREQ"), ("OPEN", "WIDTH"), ("RESET", "GAIN")],
    [("KILL", "HIGH"), ("KILL", "MID"), ("KILL", "LOW")],
    [("KILL", "HIGH"), ("KILL", "LOW"), ("OPEN", "FILTER")],
    [("SLAM", "TILT"), ("RESET", "HINGE FREQ"), ("", "")],
    [("RESET", "FREQUENCY"), ("RESET", "Q"), ("SLAM", "DEPTH")],
    [("RESET", "FREQUENCY"), ("SLAM", "Q"), ("SLAM", "GAIN")],
    [("RESET", "SWEEP"), ("SLAM", "DEPTH"), ("SLAM", "SPREAD")],
    [("RESET", "VOWEL"), ("SLAM", "INTENSITY"), ("RESET", "SHIFT")],
];

fn eq_mode_index(value: i32) -> usize {
    (value.clamp(0, 127) / 13) as usize
}

struct LfoTarget {
    port: String,
    channel: u8,
    cc: u8,
    center: i32,
}

const LFO_SHAPES: [&str; 4] = ["Sine", "Triangle", "Square", "Saw"];

fn lfo_dest_slot(value: i32) -> Option<usize> {
    match value.clamp(0, 127) {
        0..=31 => None,
        32..=63 => Some(0),
        64..=95 => Some(1),
        _ => Some(2),
    }
}

fn lfo_shape_index(value: i32) -> usize {
    (value.clamp(0, 127) as usize) * LFO_SHAPES.len() / 128
}

/// Stopped at 0. Otherwise 0.1 Hz through 10 Hz, with 64 landing on 1 Hz.
fn lfo_hz(value: i32) -> f64 {
    if value <= 0 {
        return 0.0;
    }
    let t = f64::from(value.clamp(1, 127) - 1) / 126.0;
    0.1 * 100.0_f64.powf(t)
}

fn format_hz(hz: f64) -> String {
    if hz <= 0.0 {
        "0 Hz".to_string()
    } else if hz >= 9.95 {
        format!("{hz:.0} Hz")
    } else {
        format!("{hz:.1} Hz")
    }
}

fn lfo_wave(shape: usize, phase: f64) -> f64 {
    let phase = phase.rem_euclid(1.0);
    match shape {
        0 => (phase * std::f64::consts::TAU).sin(),
        1 => {
            if phase < 0.5 {
                phase * 4.0 - 1.0
            } else {
                3.0 - phase * 4.0
            }
        }
        2 => {
            if phase < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        _ => phase * 2.0 - 1.0,
    }
}

fn eq_dest_label(mode: usize, slot: usize) -> Option<String> {
    let (top, bottom) = EQ_PLAY[mode][slot];
    if top.is_empty() {
        return None;
    }
    if bottom.is_empty() {
        return Some(top.to_string());
    }
    if top == "CENTRE" && bottom == "FREQ" {
        return Some("CTR FREQ".to_string());
    }
    let joined = format!("{top} {bottom}");
    if joined.chars().count() <= 10 {
        Some(joined)
    } else {
        Some(top.to_string())
    }
}

fn channel9_console(pick: i32, tone: i32) -> Option<&'static str> {
    if !(0..32).contains(&pick) {
        return None;
    }
    // The firmware index is (int)((cc / 127) * 4.999): five consoles, not a sweep.
    Some(match tone {
        ..=25 => "Neve",
        26..=50 => "API",
        51..=76 => "SSL",
        77..=101 => "Teac",
        _ => "Mackie",
    })
}

fn character_tone_note(parameter: &str, value: i32) -> (&'static str, &'static str) {
    let index = if value < 32 {
        0
    } else if value < 64 {
        1
    } else if value < 96 {
        2
    } else {
        3
    };
    match (parameter, index) {
        ("char-pick-1", 0) => ("SAMPLE", "RATE"),
        ("char-pick-1", 1) => ("HARSHNESS", ""),
        ("char-pick-1", 2) => ("PITCH", "SILENCE"),
        ("char-pick-1", 3) => ("WAVE", "FOLDER"),
        ("char-pick-2", 0) => ("VALVE", "DRIVE"),
        ("char-pick-2", 1) => ("CUTS LOWS", "THINS TOP"),
        ("char-pick-2", 2) => ("INPUT", "OVERLOAD"),
        ("char-pick-2", 3) => ("HARSHNESS", ""),
        ("char-pick-3", 0) => ("CONSOLE", "STYLE"),
        ("char-pick-3", 1) => ("TAPE SPEED", ""),
        ("char-pick-3", 2) => ("BRIGHTNESS", ""),
        ("char-pick-3", 3) => ("QUALITY", ""),
        ("char-pick-4", 0) => ("DRIVE", ""),
        ("char-pick-4", 1) => ("PRESENCE", ""),
        ("char-pick-4", 2) => ("LOW CUT", ""),
        ("char-pick-4", 3) => ("FATNESS", ""),
        _ => ("", ""),
    }
}

pub fn character_help_row(
    parameter: &str,
    value: i32,
) -> (&'static str, &'static str, &'static str) {
    (
        character_pick_name(Some(parameter), value).unwrap_or(""),
        character_tone_note(parameter, value).0,
        character_tone_note(parameter, value).1,
    )
}

const SETUP_DETENTS: i32 = 20;

fn wrap_index(index: usize, len: usize, steps: i32) -> usize {
    (index as i32 + steps).rem_euclid(len as i32) as usize
}

fn note_name(note: u8) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    let octave = i32::from(note) / 12 - 1;
    format!("{}{octave}", NAMES[note as usize % 12])
}

fn format_curve(value: f64) -> String {
    if (value - value.round()).abs() < 1e-9 {
        return format!("{}", value.round() as i32);
    }
    let mut text = format!("{value:.2}");
    while text.contains('.') && text.ends_with('0') {
        text.pop();
    }
    text
}

fn abbreviate_label(label: &str) -> String {
    label
        .split(' ')
        .map(|word| {
            if word.eq_ignore_ascii_case("send") {
                "snd"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn display_category(button: SilkButton) -> Option<usize> {
    match button {
        SilkButton::Display1 => Some(0),
        SilkButton::Display2 => Some(1),
        SilkButton::Display3 => Some(2),
        SilkButton::Display4 => Some(3),
        SilkButton::Display5 => Some(4),
        SilkButton::Display6 => Some(5),
        SilkButton::Display7 => Some(6),
        SilkButton::Display8 => Some(7),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{load_patterns, load_yaml};
    use crate::feedback::LedLevel;
    use crate::model::{ControlId, GroupId, PatternEvent, PatternSlot, SilkButton, VelocityCurve};

    fn config_text() -> String {
        let notes: Vec<String> = (36..52).map(|note| note.to_string()).collect();
        let notes = notes.join(", ");
        let scale = "[60, 64, 67, 72, 60, 64, 67, 72, 60, 64, 67, 72, 60, 64, 67, 72]";
        let mut groups = String::new();
        for (index, id) in ["A", "B", "C", "D", "E", "F", "G", "H"].iter().enumerate() {
            let (mode, extra, channel) = match *id {
                "B" => ("chromatic", "", 2),
                "C" => ("scale", "", 3),
                "H" => (
                    "one_shot",
                    "\n    destination: {type: sampler, instrument: clicks}\n    samples:\n",
                    20,
                ),
                _ => ("one_shot", "", (index as u8) + 1),
            };
            if *id == "H" {
                let mut samples = String::new();
                for _ in 0..16 {
                    samples.push_str("      - {path: click.wav, choke: 1}\n");
                }
                groups.push_str(&format!(
                    "  - id: H\n    label: Clicks\n    mode: one_shot\n    destination: {{type: sampler, instrument: clicks}}\n    notes: [{notes}]\n    samples:\n{samples}"
                ));
            } else if *id == "C" {
                groups.push_str(&format!(
                    "  - id: C\n    label: Scale\n    mode: {mode}\n    destination: {{type: midi, port: bitbox, channel: {channel}}}\n    notes: {scale}\n"
                ));
            } else {
                let _ = extra;
                groups.push_str(&format!(
                    "  - id: {id}\n    label: Group {id}\n    mode: {mode}\n    destination: {{type: midi, port: bitbox, channel: {channel}}}\n    notes: [{notes}]\n"
                ));
            }
        }
        let mut encoders = String::new();
        for index in 1..=8 {
            let cc = if index == 1 { "20" } else { "null" };
            encoders.push_str(&format!(
                "      - {{label: Slot {index}, type: midi_cc, port: bitbox, channel: {index}, cc: {cc}}}\n"
            ));
        }
        format!(
            "schema_version: 1\nmidi_outputs:\n  bitbox: PORT\nlog_level: debug\ndisplay:\n  min_interval_ms: 50\ngroups:\n{groups}encoder_pages:\n  - id: delay\n    label: Delay sends\n    encoders:\n{encoders}  - id: reverb\n    label: Reverb sends\n    encoders:\n{encoders}"
        )
    }

    fn controller() -> Controller {
        Controller::new(load_yaml(&config_text()).expect("config"))
    }

    fn with_slot(group: usize, pad: usize, note: u8, start: u32, length: u32, loop_ticks: u32) -> Controller {
        let mut config = load_yaml(&config_text()).expect("config");
        config.patterns[group].slots[pad] = Some(PatternSlot {
            loop_ticks,
            events: vec![PatternEvent {
                note,
                velocity: 100,
                start,
                length,
            }],
        });
        Controller::new(config)
    }

    fn clocks(host: &mut Controller, count: u64) -> Vec<[u8; 3]> {
        let mut bytes = Vec::new();
        for _ in 0..count {
            bytes.extend(midi_bytes(&host.handle(InputEvent::press(ControlId::Clock, 0, 0))));
        }
        bytes
    }

    fn midi_bytes(actions: &[OutputAction]) -> Vec<[u8; 3]> {
        actions
            .iter()
            .filter_map(|action| match action {
                OutputAction::Midi(message) => Some(message.bytes),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_loaded_pattern_waits_and_plays_the_stored_note() {
        let text = r#"{"groups":[{"slots":[{"loop":96,"events":[{"note":36,"velocity":100,"start":0,"length":24}]}]}]}"#;
        let loaded = load_patterns(text).expect("patterns");
        assert_eq!(loaded[0].first_filled(), Some(0));
        assert!(loaded[0].slots[1].is_none());
        let mut host = with_slot(0, 0, 36, 0, 24, 96);
        host.octave[0] = 2;
        let frame = crate::feedback::render(&host);
        assert_eq!(frame.leds.pads[0].level, LedLevel::Dim);
        assert!(!frame.leds.buttons[SilkButton::Play.index()]);
        let started = host.handle(InputEvent::press(ControlId::Start, 0, 1));
        assert_eq!(midi_bytes(&started), vec![[0x90, 36, 100]]);
        assert!(crate::feedback::render(&host).leds.buttons[SilkButton::Play.index()]);
        assert!(clocks(&mut host, 23).iter().all(|bytes| bytes[0] & 0xF0 != 0x80));
        let off = clocks(&mut host, 1);
        assert!(off.contains(&[0x80, 36, 0]));
    }

    #[test]
    fn pattern_notes_ignore_scale_and_use_the_velocity_curve() {
        let mut config = load_yaml(&config_text()).expect("config");
        config.groups[GroupId::C.index()].velocity_curve = VelocityCurve::new(2.0).unwrap();
        config.patterns[GroupId::C.index()].slots[0] = Some(PatternSlot {
            loop_ticks: 96,
            events: vec![PatternEvent {
                note: 40,
                velocity: 100,
                start: 0,
                length: 24,
            }],
        });
        let mut host = Controller::new(config);
        host.handle(InputEvent::press(ControlId::Group(GroupId::C), 1, 1));
        host.handle(InputEvent::press(ControlId::OctaveUp, 1, 2));
        let started = host.handle(InputEvent::press(ControlId::Start, 0, 3));
        let bytes = midi_bytes(&started);
        assert!(bytes.contains(&[0x92, 40, 79]), "{bytes:?}");
        assert!(!bytes.iter().any(|message| message[1] != 40));
    }

    #[test]
    fn one_bar_sync_holds_a_note_until_the_next_bar() {
        let mut host = with_slot(0, 0, 36, 0, 24, 96);
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Pattern), 1, 1));
        host.handle(InputEvent::delta(ControlId::Encoder(0), 19, 2));
        assert_eq!(host.sync_label(), "immed");
        host.handle(InputEvent::delta(ControlId::Encoder(0), 1, 3));
        assert_eq!(host.sync_label(), "1 bar");
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Play), 1, 4));
        assert!(crate::feedback::render(&host).leds.buttons[SilkButton::Play.index()]);
        assert!(clocks(&mut host, 10).is_empty());
        assert!(clocks(&mut host, 85).is_empty());
        let started = clocks(&mut host, 1);
        assert!(started.contains(&[0x90, 36, 100]), "{started:?}");
    }

    #[test]
    fn sync_stops_at_the_ends_and_other_encoders_send_nothing() {
        let mut host = with_slot(0, 0, 36, 0, 24, 96);
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Pattern), 1, 1));
        let down = host.handle(InputEvent::delta(ControlId::Encoder(0), -40, 2));
        assert!(down.is_empty());
        assert_eq!(host.sync_label(), "immed");
        for _ in 0..3 {
            host.handle(InputEvent::delta(ControlId::Encoder(0), 20, 3));
        }
        assert_eq!(host.sync_label(), "4 bar");
        host.handle(InputEvent::delta(ControlId::Encoder(0), 20, 4));
        assert_eq!(host.sync_label(), "4 bar");
        let other = host.handle(InputEvent::delta(ControlId::Encoder(3), 5, 5));
        assert!(other.is_empty());
        let shown = crate::feedback::render(&host);
        assert!(shown.left_text.contains("4 bar"));
        assert!(shown.screens[0].ink_count() > 0);
    }

    #[test]
    fn mute_drops_sounding_notes_and_keeps_the_position() {
        let mut config = load_yaml(&config_text()).expect("config");
        config.patterns[0].slots[0] = Some(PatternSlot {
            loop_ticks: 96,
            events: vec![
                PatternEvent { note: 36, velocity: 100, start: 0, length: 90 },
                PatternEvent { note: 38, velocity: 100, start: 48, length: 10 },
                PatternEvent { note: 40, velocity: 100, start: 0, length: 10 },
            ],
        });
        let mut host = Controller::new(config);
        let started = host.handle(InputEvent::press(ControlId::Start, 0, 1));
        assert!(midi_bytes(&started).contains(&[0x90, 36, 100]));
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Mute), 1, 2));
        let muted = host.handle(InputEvent::press(ControlId::Group(GroupId::A), 1, 3));
        assert!(midi_bytes(&muted).contains(&[0x80, 36, 0]));
        assert_eq!(
            crate::feedback::render(&host).leds.groups[0].level,
            LedLevel::Dim
        );
        let skipped = clocks(&mut host, 48);
        assert!(!skipped.iter().any(|bytes| bytes[0] & 0xF0 == 0x90));
        host.handle(InputEvent::press(ControlId::Group(GroupId::A), 1, 4));
        host.handle(InputEvent::release(ControlId::Button(SilkButton::Mute), 5));
        assert!(!crate::feedback::render(&host).leds.buttons[SilkButton::Mute.index()]);
        let mut heard = false;
        for _ in 0..96 {
            if clocks(&mut host, 1).iter().any(|bytes| *bytes == [0x90, 36, 100] || *bytes == [0x90, 40, 100]) {
                heard = true;
                break;
            }
        }
        assert!(heard);
    }

    #[test]
    fn solo_restores_the_first_snapshot() {
        let mut config = load_yaml(&config_text()).expect("config");
        for group in 0..3 {
            config.patterns[group].slots[0] = Some(PatternSlot {
                loop_ticks: 96,
                events: vec![PatternEvent { note: 36, velocity: 80, start: 0, length: 24 }],
            });
        }
        let mut host = Controller::new(config);
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Mute), 1, 1));
        host.handle(InputEvent::press(ControlId::Group(GroupId::C), 1, 2));
        host.handle(InputEvent::release(ControlId::Button(SilkButton::Mute), 3));
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Solo), 1, 4));
        host.handle(InputEvent::press(ControlId::Group(GroupId::A), 1, 5));
        host.handle(InputEvent::press(ControlId::Group(GroupId::B), 1, 6));
        host.handle(InputEvent::press(ControlId::Group(GroupId::B), 1, 7));
        host.handle(InputEvent::release(ControlId::Button(SilkButton::Solo), 8));
        assert!(!crate::feedback::render(&host).leds.buttons[SilkButton::Solo.index()]);
        host.handle(InputEvent::press(ControlId::Group(GroupId::C), 1, 9));
        assert_eq!(
            crate::feedback::render(&host).leds.groups[GroupId::C.index()].level,
            LedLevel::Dim
        );
        host.handle(InputEvent::press(ControlId::Group(GroupId::D), 1, 10));
        assert_eq!(
            crate::feedback::render(&host).leds.groups[GroupId::D.index()].level,
            LedLevel::Bright
        );
    }

    #[test]
    fn an_empty_pad_stops_one_group_and_leaves_the_other() {
        let mut host = with_slot(0, 0, 36, 0, 200, 96);
        host.config.patterns[1].slots[0] = Some(PatternSlot {
            loop_ticks: 96,
            events: vec![PatternEvent { note: 40, velocity: 100, start: 0, length: 200 }],
        });
        host.selected[1] = Some(0);
        let started = host.handle(InputEvent::press(ControlId::Start, 0, 1));
        let bytes = midi_bytes(&started);
        assert!(bytes.contains(&[0x90, 36, 100]));
        assert!(bytes.contains(&[0x91, 40, 100]));
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Pattern), 1, 2));
        let armed = host.handle(InputEvent::press(ControlId::Pad(1), 100, 3));
        assert!(midi_bytes(&armed).is_empty());
        let stopped = clocks(&mut host, 1);
        assert!(stopped.contains(&[0x80, 36, 0]), "{stopped:?}");
        assert!(!stopped.iter().any(|bytes| bytes[1] == 40 && bytes[0] & 0xF0 == 0x80));
        host.handle(InputEvent::press(ControlId::Group(GroupId::B), 1, 4));
        assert_eq!(host.active_page(), 0);
    }

    #[test]
    fn pattern_pads_send_no_performance_notes_and_scene_keeps_pattern() {
        let mut host = with_slot(0, 0, 36, 0, 24, 96);
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Pattern), 1, 1));
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Scene), 1, 2));
        let frame = crate::feedback::render(&host);
        assert!(frame.leds.buttons[SilkButton::Pattern.index()]);
        assert!(frame.leds.buttons[SilkButton::Scene.index()]);
        let pressed = host.handle(InputEvent::press(ControlId::Pad(0), 127, 3));
        assert!(midi_bytes(&pressed).is_empty());
        assert_eq!(frame.leds.pads[0].level, LedLevel::Dim);
        let waiting = crate::feedback::render(&host);
        assert_eq!(waiting.leds.pads[0].level, LedLevel::Bright);
        assert_eq!(waiting.leds.pads[1].level, LedLevel::Off);
    }

    #[test]
    fn midi_stop_releases_notes_and_cancels_a_wait() {
        let mut host = with_slot(0, 0, 36, 0, 90, 96);
        host.config.patterns[0].slots[0]
            .as_mut()
            .expect("slot")
            .events
            .push(PatternEvent {
                note: 48,
                velocity: 100,
                start: 10,
                length: 4,
            });
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Pattern), 1, 1));
        host.handle(InputEvent::delta(ControlId::Encoder(0), 20, 2));
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Play), 1, 3));
        assert!(clocks(&mut host, 10).is_empty());
        let stopped = host.handle(InputEvent::press(ControlId::Stop, 0, 4));
        assert!(midi_bytes(&stopped).is_empty());
        assert!(!crate::feedback::render(&host).leds.buttons[SilkButton::Play.index()]);
        assert!(clocks(&mut host, 100).is_empty());
        let again = host.handle(InputEvent::press(ControlId::Start, 0, 5));
        assert!(midi_bytes(&again).contains(&[0x90, 36, 100]));
        let off = host.handle(InputEvent::press(ControlId::Stop, 0, 6));
        assert!(midi_bytes(&off).contains(&[0x80, 36, 0]));
        assert!(!crate::feedback::render(&host).leds.buttons[SilkButton::Play.index()]);
        assert!(clocks(&mut host, 5).is_empty());
        host.handle(InputEvent::press(ControlId::Continue, 0, 7));
        assert!(crate::feedback::render(&host).leds.buttons[SilkButton::Play.index()]);
        let resumed = clocks(&mut host, 20);
        assert!(resumed.contains(&[0x90, 48, 100]), "{resumed:?}");
    }

    #[test]
    fn local_play_stops_on_the_bar() {
        let mut host = with_slot(0, 0, 36, 0, 200, 96);
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Pattern), 1, 1));
        host.handle(InputEvent::delta(ControlId::Encoder(0), 20, 2));
        host.handle(InputEvent::press(ControlId::Start, 0, 3));
        assert!(clocks(&mut host, 10).iter().all(|bytes| bytes[0] & 0xF0 != 0x80));
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Play), 1, 4));
        assert!(crate::feedback::render(&host).leds.buttons[SilkButton::Play.index()]);
        let waiting = clocks(&mut host, 85);
        assert!(!waiting.iter().any(|bytes| bytes[0] & 0xF0 == 0x80));
        let stopped = clocks(&mut host, 1);
        assert!(stopped.contains(&[0x80, 36, 0]), "{stopped:?}");
        assert!(!crate::feedback::render(&host).leds.buttons[SilkButton::Play.index()]);
    }

    #[test]
    fn group_selection_does_not_change_encoder_page() {
        let mut host = controller();
        host.handle(InputEvent::press(ControlId::PageRight, 1, 1));
        host.handle(InputEvent::press(ControlId::Group(GroupId::D), 1, 2));
        assert_eq!(host.active_group(), GroupId::D);
        assert_eq!(host.active_page(), 1);
    }

    #[test]
    fn display_left_wraps_and_keeps_the_other_pages_value() {
        let mut host = controller();
        host.handle(InputEvent::delta(ControlId::Encoder(0), 3, 1));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayLeft),
            1,
            2,
        ));
        assert_eq!(host.active_page(), 1);
        host.handle(InputEvent::delta(ControlId::Encoder(0), 8, 3));
        host.handle(InputEvent::release(
            ControlId::Button(SilkButton::DisplayLeft),
            4,
        ));
        assert_eq!(host.active_page(), 1);
        assert!(!crate::feedback::render(&host).leds.buttons[SilkButton::DisplayLeft.index()]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayRight),
            1,
            5,
        ));
        assert_eq!(host.active_page(), 0);
        assert_eq!(host.parameter(0, 0).unwrap().value, 3);
        assert_eq!(host.parameter(1, 0).unwrap().value, 8);
    }

    #[test]
    fn release_after_group_change_uses_the_original_note() {
        let mut host = controller();
        let on = host.handle(InputEvent::press(ControlId::Pad(0), 100, 1));
        host.handle(InputEvent::press(ControlId::Group(GroupId::B), 1, 2));
        let off = host.handle(InputEvent::release(ControlId::Pad(0), 3));
        assert_eq!(midi_bytes(&on), vec![[0x90, 36, 100]]);
        assert_eq!(midi_bytes(&off), vec![[0x80, 36, 0]]);
        assert!(host.held().is_empty());
    }

    #[test]
    fn rapid_group_changes_pair_every_note_off() {
        let mut host = controller();
        let mut ons = Vec::new();
        let mut offs = Vec::new();
        for pad in 0..7 {
            let group = GroupId::from_index(pad).unwrap();
            host.handle(InputEvent::press(ControlId::Group(group), 1, pad as u64));
            let actions = host.handle(InputEvent::press(ControlId::Pad(pad as u8), 90, pad as u64));
            ons.extend(midi_bytes(&actions));
        }
        host.handle(InputEvent::press(ControlId::Group(GroupId::H), 1, 8));
        let local = host.handle(InputEvent::press(ControlId::Pad(7), 90, 8));
        assert!(local
            .iter()
            .any(|action| matches!(action, OutputAction::Sampler(_))));
        for pad in 0..8 {
            let actions = host.handle(InputEvent::release(
                ControlId::Pad(pad as u8),
                20 + pad as u64,
            ));
            offs.extend(midi_bytes(&actions));
        }
        assert_eq!(ons.len(), 7);
        assert_eq!(offs.len(), 7);
        for (on, off) in ons.iter().zip(offs.iter()) {
            assert_eq!(on[1], off[1]);
            assert_eq!(on[0] & 0x0F, off[0] & 0x0F);
            assert_eq!(off[0] & 0xF0, 0x80);
        }
        assert!(host.held().is_empty());
        assert_eq!(host.local_voices(), 1);
        let panic = host.handle(InputEvent::press(ControlId::Panic, 1, 40));
        assert!(panic.iter().any(|action| matches!(
            action,
            OutputAction::Sampler(command) if matches!(command.kind, crate::model::SamplerCommandKind::StopAll)
        )));
        assert_eq!(host.local_voices(), 0);
    }

    #[test]
    fn scale_map_is_explicit_and_not_filled_chromatically() {
        let mut host = controller();
        host.handle(InputEvent::press(ControlId::Group(GroupId::C), 1, 1));
        let actions = host.handle(InputEvent::press(ControlId::Pad(1), 80, 2));
        assert_eq!(midi_bytes(&actions), vec![[0x92, 64, 80]]);
    }

    #[test]
    fn chromatic_octave_shifts_by_twelve() {
        let mut host = controller();
        host.handle(InputEvent::press(ControlId::Group(GroupId::B), 1, 1));
        host.handle(InputEvent::press(ControlId::OctaveUp, 1, 2));
        let actions = host.handle(InputEvent::press(ControlId::Pad(0), 70, 3));
        assert_eq!(midi_bytes(&actions)[0][1], 48);
    }

    #[test]
    fn null_cc_updates_the_value_and_sends_nothing() {
        let mut host = controller();
        let actions = host.handle(InputEvent::delta(ControlId::Encoder(1), 15, 5));
        assert!(midi_bytes(&actions).is_empty());
        assert_eq!(host.parameter(0, 1).unwrap().value, 15);
    }

    #[test]
    fn macro_sends_each_explicit_target() {
        let mut text = config_text();
        text.push_str(
            "  - id: macro\n    label: Macro\n    encoders:\n      - {label: Both, type: macro, min: 0, max: 100, default: 0, targets: [{port: bitbox, channel: 1, cc: 10}, {port: bitbox, channel: 2, cc: 11}]}\n",
        );
        for index in 2..=8 {
            text.push_str(&format!(
                "      - {{label: Unused {index}, type: unbound}}\n"
            ));
        }
        let mut host = Controller::new(load_yaml(&text).expect("macro config"));
        host.handle(InputEvent::press(ControlId::PageRight, 1, 1));
        host.handle(InputEvent::press(ControlId::PageRight, 1, 2));
        let actions = host.handle(InputEvent::delta(ControlId::Encoder(0), 40, 3));
        assert_eq!(midi_bytes(&actions), vec![[0xB0, 10, 40], [0xB1, 11, 40]]);
    }

    #[test]
    fn absolute_cc_is_clamped() {
        let mut host = controller();
        let first = host.handle(InputEvent::delta(ControlId::Encoder(0), 10, 1));
        let second = host.handle(InputEvent::delta(ControlId::Encoder(0), 500, 2));
        assert_eq!(midi_bytes(&first), vec![[0xB0, 20, 10]]);
        assert_eq!(midi_bytes(&second), vec![[0xB0, 20, 127]]);
    }

    #[test]
    fn panic_sends_note_off_and_all_notes_off() {
        let mut host = controller();
        host.handle(InputEvent::press(ControlId::Pad(0), 100, 1));
        host.handle(InputEvent::press(ControlId::Group(GroupId::B), 1, 2));
        host.handle(InputEvent::press(ControlId::Pad(1), 100, 3));
        let actions = host.handle(InputEvent::press(ControlId::Panic, 1, 4));
        let bytes = midi_bytes(&actions);
        assert!(bytes.contains(&[0x80, 36, 0]));
        assert!(bytes.contains(&[0x81, 37, 0]));
        assert!(bytes.contains(&[0xB0, 123, 0]));
        assert!(bytes.contains(&[0xB1, 123, 0]));
        assert!(host.held().is_empty());
    }

    #[test]
    fn disconnect_clears_held_notes_and_blocks_new_ones() {
        let mut host = controller();
        host.handle(InputEvent::press(ControlId::Pad(0), 100, 1));
        let actions = host.disconnect();
        assert!(midi_bytes(&actions)
            .iter()
            .any(|bytes| bytes[0] & 0xF0 == 0x80));
        assert_eq!(host.connection(), ConnectionStatus::Disconnected);
        let blocked = host.handle(InputEvent::press(ControlId::Pad(1), 100, 2));
        assert!(matches!(blocked[0], OutputAction::Error(_)));
        assert!(host.held().is_empty());
    }

    #[test]
    fn reload_waits_until_idle() {
        let mut host = controller();
        let config = host.config().clone();
        host.handle(InputEvent::press(ControlId::Pad(0), 40, 1));
        assert!(host.reload_if_idle(config.clone()).is_err());
        host.handle(InputEvent::release(ControlId::Pad(0), 2));
        assert!(host.reload_if_idle(config).is_ok());
        assert!(host.held().is_empty());
    }

    #[test]
    fn feedback_coalesces_until_the_interval_and_reconnect_forces_refresh() {
        let mut host = controller();
        assert!(host.feedback_due(0));
        host.mark_feedback_sent(0);
        host.handle(InputEvent::delta(ControlId::Encoder(1), 1, 10));
        assert!(!host.feedback_due(10));
        assert!(host.feedback_due(50));
        host.disconnect();
        assert!(host.feedback_due(51));
        host.mark_feedback_sent(51);
        host.connect();
        assert!(host.feedback_due(52));
    }

    #[test]
    fn opening_feedback_repeats_while_the_hardware_may_still_be_starting() {
        let mut host = controller();
        assert!(host.feedback_due(0));
        host.mark_feedback_sent(0);
        assert!(!host.feedback_due(199));
        assert!(host.feedback_due(200));
        host.mark_feedback_sent(200);
        assert!(host.feedback_due(1500));
        host.mark_feedback_sent(1500);
        assert!(!host.feedback_due(1800));
    }

    #[test]
    fn silk_buttons_follow_radio_toggle_and_momentary() {
        let mut host = controller();
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Scene),
            1,
            1,
        ));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Pattern),
            1,
            2,
        ));
        let frame = crate::feedback::render(&host);
        assert!(frame.leds.buttons[SilkButton::Scene.index()]);
        assert!(frame.leds.buttons[SilkButton::Pattern.index()]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Volume),
            1,
            3,
        ));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::NoteRepeat),
            1,
            4,
        ));
        let frame = crate::feedback::render(&host);
        assert!(!frame.leds.buttons[SilkButton::Volume.index()]);
        assert!(frame.leds.buttons[SilkButton::NoteRepeat.index()]);
        assert!(frame.leds.buttons[SilkButton::Pattern.index()]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display1),
            1,
            5,
        ));
        let frame = crate::feedback::render(&host);
        assert!(frame.leds.buttons[SilkButton::Display1.index()]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display1),
            1,
            6,
        ));
        let frame = crate::feedback::render(&host);
        assert!(!frame.leds.buttons[SilkButton::Display1.index()]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Control),
            1,
            7,
        ));
        assert!(crate::feedback::render(&host).leds.buttons[SilkButton::Control.index()]);
        host.handle(InputEvent::release(
            ControlId::Button(SilkButton::Control),
            8,
        ));
        assert!(!crate::feedback::render(&host).leds.buttons[SilkButton::Control.index()]);
        host.handle(InputEvent::press(ControlId::Button(SilkButton::Enter), 1, 9));
        host.handle(InputEvent::release(
            ControlId::Button(SilkButton::Enter),
            10,
        ));
        assert!(!crate::feedback::render(&host).leds.buttons[SilkButton::Enter.index()]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Restart),
            1,
            11,
        ));
        host.handle(InputEvent::release(
            ControlId::Button(SilkButton::Restart),
            12,
        ));
        assert!(!crate::feedback::render(&host).leds.buttons[SilkButton::Restart.index()]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayLeft),
            1,
            13,
        ));
        assert_eq!(host.active_page(), 1);
        assert!(crate::feedback::render(&host).leds.buttons[SilkButton::DisplayLeft.index()]);
        host.handle(InputEvent::release(
            ControlId::Button(SilkButton::DisplayLeft),
            14,
        ));
        assert_eq!(host.active_page(), 1);
        assert!(!crate::feedback::render(&host).leds.buttons[SilkButton::DisplayLeft.index()]);
        let mut seen = [false; SILK_BUTTON_COUNT];
        for button in SilkButton::ALL {
            assert!(!seen[button.index()]);
            seen[button.index()] = true;
        }
        assert!(seen.iter().all(|on| *on));
    }

    #[test]
    fn velocity_curve_and_named_scale_shape_the_note_and_pad_mode_does_not() {
        let notes = (36..52)
            .map(|note| note.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let mut groups = String::new();
        for (index, id) in GroupId::ALL.iter().enumerate() {
            let mode = if *id == GroupId::A { "scale" } else { "one_shot" };
            let pad_mode = if *id == GroupId::A {
                "    velocity_curve: 0.5\n    note_scale: {root: 48, name: natural-minor}\n"
            } else {
                ""
            };
            groups.push_str(&format!(
                "  - id: {id}\n    label: Group {id}\n    mode: {mode}\n    destination: {{type: midi, port: bitbox, channel: {}}}\n{pad_mode}    notes: [{notes}]\n",
                index + 1
            ));
        }
        let mut encoders = String::new();
        for index in 1..=8 {
            encoders.push_str(&format!(
                "      - {{label: Slot {index}, type: unbound}}\n"
            ));
        }
        let text = format!(
            "schema_version: 1\nmidi_outputs:\n  bitbox: PORT\ngroups:\n{groups}encoder_pages:\n  - id: delay\n    label: Delay\n    encoders:\n{encoders}"
        );
        let mut host = Controller::new(load_yaml(&text).expect("scale group"));
        let first = host.handle(InputEvent::press(ControlId::Pad(0), 16, 1));
        assert_eq!(midi_bytes(&first), vec![[0x90, 48, 45]]);
        host.handle(InputEvent::release(ControlId::Pad(0), 2));
        let second = host.handle(InputEvent::press(ControlId::Pad(1), 127, 3));
        assert_eq!(midi_bytes(&second), vec![[0x90, 50, 127]]);
        host.handle(InputEvent::release(ControlId::Pad(1), 4));
        let third = host.handle(InputEvent::press(ControlId::Pad(2), 127, 5));
        assert_eq!(midi_bytes(&third), vec![[0x90, 51, 127]]);
        host.handle(InputEvent::release(ControlId::Pad(2), 6));
        host.handle(InputEvent::press(ControlId::OctaveUp, 1, 7));
        let shifted = host.handle(InputEvent::press(ControlId::Pad(0), 16, 8));
        assert_eq!(midi_bytes(&shifted), vec![[0x90, 60, 45]]);
        let curve = host.config.groups[0].velocity_curve;
        let scale = host.config.groups[0].note_scale;
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::PadMode),
            1,
            9,
        ));
        assert_eq!(host.config.groups[0].velocity_curve, curve);
        assert_eq!(host.config.groups[0].note_scale, scale);
    }

    #[test]
    fn bitbox_pad_sends_the_shared_note_on_the_group_channel() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        let curve = crate::model::VelocityCurve::new(0.5).expect("curve");
        let group_a = host.handle(InputEvent::press(ControlId::Pad(0), 100, 1));
        assert_eq!(midi_bytes(&group_a), vec![[0x90, 36, curve.apply(100)]]);
        host.handle(InputEvent::release(ControlId::Pad(0), 2));
        host.handle(InputEvent::press(ControlId::Group(GroupId::B), 1, 3));
        let group_b = host.handle(InputEvent::press(ControlId::Pad(0), 90, 4));
        assert_eq!(midi_bytes(&group_b), vec![[0x91, 36, curve.apply(90)]]);
    }

    #[test]
    fn bitbox_encoder_sends_the_page_controller_on_the_slot_channel() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        let delay = host.handle(InputEvent::delta(ControlId::Encoder(0), 4, 1));
        assert_eq!(midi_bytes(&delay), vec![[0xB0, 84, 4]]);
        host.handle(InputEvent::press(ControlId::Group(GroupId::C), 1, 2));
        let selected = host.handle(InputEvent::delta(ControlId::Encoder(0), 1, 3));
        assert_eq!(midi_bytes(&selected), vec![[0xB2, 84, 1]]);
        let feedback = host.handle(InputEvent::delta(ControlId::Encoder(2), 1, 4));
        assert_eq!(midi_bytes(&feedback), vec![[0xB0, 30, 1]]);
        assert_eq!(host.active_group(), GroupId::C);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display2),
            1,
            4,
        ));
        let mix = host.handle(InputEvent::delta(ControlId::Encoder(6), 2, 5));
        assert_eq!(midi_bytes(&mix), vec![[0xB6, 84, 2]]);
        assert_eq!(host.active_group(), GroupId::C);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display5),
            1,
            6,
        ));
        let character = host.handle(InputEvent::delta(ControlId::Encoder(1), 3, 7));
        assert_eq!(midi_bytes(&character), vec![[0xB0, 15, 3]]);
    }

    #[test]
    fn pan_starts_at_centre_and_one_step_leaves_that_channel() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        let opening = host.connect();
        assert_eq!(
            midi_bytes(&opening),
            (0..8u8)
                .map(|channel| [0xB0 + channel, 38, 64])
                .collect::<Vec<_>>()
        );
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display2),
            1,
            1,
        ));
        for step in 0..4 {
            host.handle(InputEvent::press(ControlId::PageRight, 1, 2 + step));
        }
        assert_eq!(host.config.encoder_pages[host.active_page()].id, "mix-pan");
        for index in 0..8 {
            assert_eq!(host.encoder_text(host.active_page(), index).1, "64");
        }
        let turned = host.handle(InputEvent::delta(ControlId::Encoder(2), 1, 10));
        assert_eq!(midi_bytes(&turned), vec![[0xB2, 38, 65]]);
    }

    #[test]
    fn bitbox_categories_keep_the_group_and_share_a_parameter() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display2),
            1,
            1,
        ));
        let start = host.active_page();
        let mix = host.handle(InputEvent::delta(ControlId::Encoder(0), 5, 2));
        assert_eq!(midi_bytes(&mix), vec![[0xB0, 84, 5]]);
        for step in 0..6 {
            host.handle(InputEvent::press(ControlId::PageRight, 1, 3 + step));
        }
        assert_eq!(host.active_page(), start);
        assert_eq!(host.active_group(), GroupId::A);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display1),
            1,
            10,
        ));
        let shared = host.handle(InputEvent::delta(ControlId::Encoder(0), 1, 11));
        assert_eq!(midi_bytes(&shared), vec![[0xB0, 84, 6]]);
        let sample = host.handle(InputEvent::delta(ControlId::Encoder(4), 3, 12));
        assert_eq!(midi_bytes(&sample), vec![[0xB0, 86, 3]]);
        let on = host.handle(InputEvent::press(ControlId::Pad(0), 80, 13));
        assert!(on.iter().any(|action| matches!(action, OutputAction::Midi(_))));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display3),
            1,
            14,
        ));
        let off = host.handle(InputEvent::release(ControlId::Pad(0), 15));
        assert_eq!(midi_bytes(&off), vec![[0x80, 36, 0]]);
        let (_, shown, _) = host.encoder_text(host.active_page(), 0);
        host.handle(InputEvent::delta(ControlId::Encoder(0), 64, 16));
        let (_, on_text, _) = host.encoder_text(host.active_page(), 0);
        assert_eq!(shown, "Off");
        assert_eq!(on_text, "On");
    }

    #[test]
    fn granular_profile_and_clip_hold_follow_the_selected_group() {
        let mut config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        config.groups[GroupId::A.index()].pad_type = Some(crate::model::PadType::Granular);
        let mut host = Controller::new(config);
        let density = host.handle(InputEvent::delta(ControlId::Encoder(4), 2, 1));
        assert_eq!(midi_bytes(&density), vec![[0xB0, 79, 2]]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Sampling),
            1,
            2,
        ));
        let roll = host.handle(InputEvent::press(ControlId::Pad(0), 100, 3));
        assert_eq!(midi_bytes(&roll), vec![[0xB0, 118, 127]]);
        let release = host.handle(InputEvent::release(ControlId::Pad(0), 4));
        assert_eq!(midi_bytes(&release), vec![[0xB0, 118, 0]]);
        host.handle(InputEvent::press(ControlId::Pad(1), 90, 5));
        let cleared = host.handle(InputEvent::press(ControlId::Group(GroupId::B), 1, 6));
        assert_eq!(midi_bytes(&cleared), vec![[0xB0, 118, 0]]);
        assert_eq!(host.active_group(), GroupId::B);
    }

    #[test]
    fn compressor_type_renames_and_disables_the_unused_controls() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display6),
            1,
            1,
        ));
        host.handle(InputEvent::delta(ControlId::Encoder(6), 96, 2));
        let (label, shown, _) = host.encoder_text(host.active_page(), 6);
        assert_eq!(label, "Type");
        assert_eq!(shown, "Thunder");
        let (thunder, _, _) = host.encoder_text(host.active_page(), 1);
        assert_eq!(thunder, "Thunder");
        let blocked = host.handle(InputEvent::delta(ControlId::Encoder(2), 1, 3));
        assert!(midi_bytes(&blocked).is_empty());
        let (_, unavailable, _) = host.encoder_text(host.active_page(), 2);
        assert_eq!(unavailable, "N/A");
    }

    #[test]
    fn character_pick_shows_the_effect_name() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display5),
            1,
            1,
        ));
        let shown = |host: &Controller, index: usize| host.encoder_text(host.active_page(), index).1;
        let label = |host: &Controller, index: usize| host.encoder_text(host.active_page(), index).0;
        let slot = |host: &Controller, index: usize| host.encoder_text(host.active_page(), index).2;
        assert_eq!(label(&host, 0), "Amount");
        assert_eq!(slot(&host, 0), "Destruct");
        assert_eq!(slot(&host, 1), "Overdrive");
        assert_eq!(slot(&host, 2), "Colour");
        assert_eq!(slot(&host, 3), "Saturation");
        assert_eq!(slot(&host, 4), "SAMPLE");
        assert_eq!(label(&host, 4), "RATE");
        assert_eq!(slot(&host, 5), "VALVE");
        assert_eq!(label(&host, 5), "DRIVE");
        assert_eq!(slot(&host, 6), "CONSOLE");
        assert_eq!(label(&host, 6), "STYLE");
        assert_eq!(slot(&host, 7), "DRIVE");
        assert_eq!(label(&host, 7), "");
        let amount = host.active_page();
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayRight),
            1,
            2,
        ));
        let page = host.active_page();
        assert_eq!(label(&host, 0), "Type");
        assert_eq!(slot(&host, 0), "Destruct");
        assert_eq!(slot(&host, 3), "Saturation");
        assert_eq!(shown(&host, 0), "Pockey");
        assert_eq!(host.character_type_help()[0], ("Pockey", "SAMPLE", "RATE"));
        assert_eq!(host.character_type_help()[1], ("Tube", "VALVE", "DRIVE"));
        assert_eq!(host.character_type_help()[2], ("Channel9", "CONSOLE", "STYLE"));
        assert_eq!(host.character_type_help()[3], ("Purest", "DRIVE", ""));
        host.handle(InputEvent::delta(ControlId::Encoder(0), 32, 3));
        assert_eq!(shown(&host, 0), "DeRez");
        assert_eq!(host.character_type_help()[0], ("DeRez", "HARSHNESS", ""));
        assert_eq!(host.encoder_text(amount, 4).2, "HARSHNESS");
        assert_eq!(host.encoder_text(amount, 4).0, "");
        assert_eq!(shown(&host, 1), "Tube");
        assert_eq!(shown(&host, 2), "Channel9");
        assert_eq!(shown(&host, 3), "Purest");
        host.handle(InputEvent::delta(ControlId::Encoder(0), 32, 4));
        assert_eq!(shown(&host, 0), "Ring Mod");
        host.handle(InputEvent::delta(ControlId::Encoder(0), 32, 5));
        assert_eq!(shown(&host, 0), "Fracture");
        assert_eq!(host.parameter(page, 0).unwrap().value, 96);
        host.handle(InputEvent::delta(ControlId::Encoder(2), 96, 6));
        assert_eq!(shown(&host, 2), "Coils");
        assert_eq!(host.character_type_help()[2], ("Coils", "QUALITY", ""));
    }

    #[test]
    fn channel9_tone_shows_the_console() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display5),
            1,
            1,
        ));
        let shown = |host: &Controller, index: usize| host.encoder_text(host.active_page(), index).1;
        assert_eq!(shown(&host, 4), "64");
        assert_eq!(shown(&host, 6), "SSL");
        host.handle(InputEvent::delta(ControlId::Encoder(6), -39, 2));
        assert_eq!(shown(&host, 6), "Neve");
        host.handle(InputEvent::delta(ControlId::Encoder(6), 1, 3));
        assert_eq!(shown(&host, 6), "API");
        host.handle(InputEvent::delta(ControlId::Encoder(6), 25, 4));
        assert_eq!(shown(&host, 6), "SSL");
        host.handle(InputEvent::delta(ControlId::Encoder(6), 26, 5));
        assert_eq!(shown(&host, 6), "Teac");
        host.handle(InputEvent::delta(ControlId::Encoder(6), 25, 6));
        assert_eq!(shown(&host, 6), "Mackie");
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayRight),
            1,
            7,
        ));
        host.handle(InputEvent::delta(ControlId::Encoder(2), 32, 8));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayLeft),
            1,
            9,
        ));
        assert_eq!(shown(&host, 6), "102");
    }

    #[test]
    fn eq_pages_name_the_mode_and_its_controls() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display7),
            1,
            1,
        ));
        let text = |host: &Controller, index: usize| host.encoder_text(host.active_page(), index);
        assert_eq!(text(&host, 0), ("TYPE".to_string(), "DJ Filter".to_string(), "EQ".to_string()));
        assert_eq!(text(&host, 1).2, "FILTER");
        assert_eq!(text(&host, 1).0, "");
        assert_eq!(text(&host, 4), ("FILTER".to_string(), String::new(), "RESET".to_string()));
        assert_eq!(text(&host, 7).0, "Bypass");
        host.handle(InputEvent::delta(ControlId::Encoder(0), 7, 2));
        assert_eq!(text(&host, 0).1, "Dual Cut");
        host.handle(InputEvent::delta(ControlId::Encoder(0), 32, 3));
        assert_eq!(text(&host, 0).1, "Mixer");
        assert_eq!(text(&host, 1).2, "HIGH");
        assert_eq!(text(&host, 2).2, "MID");
        assert_eq!(text(&host, 3).2, "LOW");
        assert_eq!(text(&host, 4), ("HIGH".to_string(), "Off".to_string(), "KILL".to_string()));
        assert_eq!(text(&host, 5).2, "KILL");
        assert_eq!(text(&host, 5).0, "MID");
        assert_eq!(text(&host, 6).0, "LOW");
        host.handle(InputEvent::delta(ControlId::Encoder(0), 26, 4));
        assert_eq!(text(&host, 0).1, "Tilt");
        assert_eq!(text(&host, 3), (String::new(), "N/A".to_string(), "N/A".to_string()));
        assert_eq!(text(&host, 6), (String::new(), "N/A".to_string(), "N/A".to_string()));
        let silent = host.handle(InputEvent::delta(ControlId::Encoder(3), 1, 5));
        assert!(midi_bytes(&silent).is_empty());
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayRight),
            1,
            6,
        ));
        assert_eq!(host.config.encoder_pages[host.active_page()].id, "eq-slope");
        assert_eq!(text(&host, 0).0, "Slope");
        assert_eq!(text(&host, 0).1, "Off");
        assert_eq!(text(&host, 1), ("SPEED".to_string(), "1.0 Hz".to_string(), "LFO".to_string()));
        assert_eq!(text(&host, 2), ("DEPTH".to_string(), "0".to_string(), "LFO".to_string()));
        assert_eq!(text(&host, 3), ("SHAPE".to_string(), "Sine".to_string(), "LFO".to_string()));
        assert_eq!(text(&host, 4), ("DEST".to_string(), "None".to_string(), "LFO".to_string()));
    }

    #[test]
    fn the_eq_lfo_moves_the_named_control_of_the_current_mode() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display7),
            1,
            1,
        ));
        host.handle(InputEvent::delta(ControlId::Encoder(0), 98, 2));
        assert_eq!(host.encoder_text(host.active_page(), 0).1, "Phaser");
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayRight),
            1,
            3,
        ));
        let text = |host: &Controller, index: usize| host.encoder_text(host.active_page(), index);
        assert_eq!(text(&host, 4).1, "None");
        host.handle(InputEvent::delta(ControlId::Encoder(4), 32, 4));
        assert_eq!(text(&host, 4).1, "SWEEP");
        host.handle(InputEvent::delta(ControlId::Encoder(4), 32, 5));
        assert_eq!(text(&host, 4).1, "DEPTH");
        host.handle(InputEvent::delta(ControlId::Encoder(4), 32, 6));
        assert_eq!(text(&host, 4).1, "SPREAD");
        host.handle(InputEvent::delta(ControlId::Encoder(4), -64, 7));
        assert_eq!(text(&host, 4).1, "SWEEP");
        host.handle(InputEvent::delta(ControlId::Encoder(2), 127, 8));
        let held = host.tick_lfo(1_000);
        assert_eq!(midi_bytes(&held), vec![[0xB0, 51, 64]]);
        let peaked = host.tick_lfo(1_250);
        assert_eq!(midi_bytes(&peaked), vec![[0xB0, 51, 127]]);
        host.handle(InputEvent::delta(ControlId::Encoder(4), -32, 9));
        let restored = host.tick_lfo(1_260);
        assert_eq!(midi_bytes(&restored), vec![[0xB0, 51, 64]]);
    }

    #[test]
    fn a_reset_push_centres_the_matching_control() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display7),
            1,
            1,
        ));
        host.handle(InputEvent::delta(ControlId::Encoder(1), 20, 2));
        assert_eq!(host.encoder_text(host.active_page(), 1).1, "84");
        let reset = host.handle(InputEvent::delta(ControlId::Encoder(4), 1, 3));
        assert_eq!(host.encoder_text(host.active_page(), 1).1, "64");
        assert_eq!(
            midi_bytes(&reset),
            vec![[0xB0, 54, 1], [0xB0, 51, 64]]
        );
        host.handle(InputEvent::delta(ControlId::Encoder(0), 39, 4));
        assert_eq!(host.encoder_text(host.active_page(), 0).1, "Mixer");
        host.handle(InputEvent::delta(ControlId::Encoder(1), 10, 5));
        let kill = host.handle(InputEvent::delta(ControlId::Encoder(4), 1, 6));
        assert_eq!(host.encoder_text(host.active_page(), 1).1, "74");
        assert_eq!(midi_bytes(&kill), vec![[0xB0, 54, 2]]);
    }

    #[test]
    fn a_reset_push_flashes_a_square_then_goes_blank() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display7),
            1,
            1,
        ));
        let resting = crate::feedback::render(&host);
        assert!(!value_row_ink(&resting.screens[1], 0));
        host.handle(InputEvent::delta(ControlId::Encoder(4), -1, 10));
        assert!(host.reset_flashing(4));
        let flashed = crate::feedback::render(&host);
        assert!(value_mark_filled(&flashed.screens[1], 0));
        assert!(!value_row_outside_mark(&flashed.screens[1], 0));
        host.mark_feedback_sent(10);
        assert!(host.feedback_due(10 + 250));
        assert!(!host.reset_flashing(4));
        let cleared = crate::feedback::render(&host);
        assert!(!value_row_ink(&cleared.screens[1], 0));
    }

    fn value_row_ink(screen: &crate::feedback::MonoScreen, column: usize) -> bool {
        let x0 = column * 64;
        (56..64).any(|y| (x0..x0 + 64).any(|x| screen.pixels[y * screen.width + x] != 0))
    }

    fn value_mark_filled(screen: &crate::feedback::MonoScreen, column: usize) -> bool {
        let x0 = column * 64 + (64 - 8) / 2;
        (56..64).all(|y| (x0..x0 + 8).all(|x| screen.pixels[y * screen.width + x] != 0))
    }

    fn value_row_outside_mark(screen: &crate::feedback::MonoScreen, column: usize) -> bool {
        let x0 = column * 64;
        let mark = x0 + (64 - 8) / 2;
        (56..64).any(|y| {
            (x0..x0 + 64).any(|x| {
                (x < mark || x >= mark + 8) && screen.pixels[y * screen.width + x] != 0
            })
        })
    }

    #[test]
    fn category_arrow_lamps_show_whether_another_subpage_exists() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        let lit = |host: &Controller, button: SilkButton| {
            crate::feedback::render(host).leds.buttons[button.index()]
        };
        assert!(!lit(&host, SilkButton::DisplayLeft));
        assert!(!lit(&host, SilkButton::DisplayRight));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display2),
            1,
            1,
        ));
        assert!(!lit(&host, SilkButton::DisplayLeft));
        assert!(lit(&host, SilkButton::DisplayRight));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayRight),
            1,
            2,
        ));
        host.handle(InputEvent::release(
            ControlId::Button(SilkButton::DisplayRight),
            3,
        ));
        assert!(lit(&host, SilkButton::DisplayLeft));
        assert!(lit(&host, SilkButton::DisplayRight));
        for step in 0..4 {
            host.handle(InputEvent::press(
                ControlId::Button(SilkButton::DisplayRight),
                1,
                4 + step,
            ));
        }
        assert!(lit(&host, SilkButton::DisplayLeft));
        assert!(!lit(&host, SilkButton::DisplayRight));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayRight),
            1,
            9,
        ));
        assert!(!lit(&host, SilkButton::DisplayLeft));
        assert!(lit(&host, SilkButton::DisplayRight));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display3),
            1,
            10,
        ));
        assert!(!lit(&host, SilkButton::DisplayLeft));
        assert!(!lit(&host, SilkButton::DisplayRight));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display5),
            1,
            11,
        ));
        assert!(!lit(&host, SilkButton::DisplayLeft));
        assert!(lit(&host, SilkButton::DisplayRight));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayRight),
            1,
            12,
        ));
        assert!(lit(&host, SilkButton::DisplayLeft));
        assert!(!lit(&host, SilkButton::DisplayRight));
    }

    #[test]
    fn pad_mode_screen_edits_the_selected_group_and_filters_the_pages() {
        let config = load_yaml(include_str!("../docs/example-config.yaml")).expect("bitbox");
        let mut host = Controller::new(config);
        let perform = host.active_page();
        host.handle(InputEvent::press(ControlId::Group(GroupId::C), 1, 1));
        let curve = host.config.groups[GroupId::C.index()].velocity_curve;
        let scale = host.config.groups[GroupId::C.index()].note_scale;
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::PadMode),
            1,
            2,
        ));
        assert!(host.setup_screen());
        assert!(!host.clip_layer);
        assert_eq!(host.active_page(), perform);
        assert_eq!(host.config.groups[GroupId::C.index()].velocity_curve, curve);
        assert_eq!(host.config.groups[GroupId::C.index()].note_scale, scale);
        assert_eq!(
            host.setup_columns(),
            [
                "0.5".to_string(),
                "aeolian".to_string(),
                "C3".to_string(),
                "0".to_string(),
                "sample".to_string()
            ]
        );
        let shown = crate::feedback::render(&host);
        assert!(shown.leds.buttons[SilkButton::PadMode.index()]);
        assert!(shown.screens[1].ink_count() > 0);
        assert!(shown.left_text.contains("PAD MODE"));
        assert!(shown.left_text.contains("Scale map"));
        assert!(shown.left_text.contains("aeolian"));
        assert!(shown.screens[0].ink_count() > 0);

        host.handle(InputEvent::press(ControlId::Group(GroupId::A), 1, 3));
        assert!(host.setup_screen());
        assert_eq!(host.active_page(), perform);
        assert_eq!(host.setup_columns()[1], "notes");
        assert_eq!(host.setup_columns()[2], "C2");
        assert_eq!(host.setup_columns()[3], "0");
        assert_eq!(host.setup_columns()[4], "sample");

        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Scene),
            1,
            4,
        ));
        let lamps = crate::feedback::render(&host);
        assert!(lamps.leds.buttons[SilkButton::PadMode.index()]);
        assert!(lamps.leds.buttons[SilkButton::Scene.index()]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Pattern),
            1,
            5,
        ));
        let lamps = crate::feedback::render(&host);
        assert!(lamps.leds.buttons[SilkButton::PadMode.index()]);
        assert!(lamps.leds.buttons[SilkButton::Scene.index()]);
        assert!(lamps.leds.buttons[SilkButton::Pattern.index()]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Pattern),
            1,
            6,
        ));
        assert!(!host.pattern_mode());

        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::PadMode),
            1,
            6,
        ));
        assert!(!host.setup_screen());
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display2),
            1,
            7,
        ));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayRight),
            1,
            8,
        ));
        let mix_page = host.active_page();
        let arrows = crate::feedback::render(&host);
        assert!(arrows.leds.buttons[SilkButton::DisplayLeft.index()]);
        assert!(arrows.leds.buttons[SilkButton::DisplayRight.index()]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::PadMode),
            1,
            9,
        ));
        assert!(host.setup_screen());
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::DisplayRight),
            1,
            10,
        ));
        assert_eq!(host.active_page(), mix_page);
        let held = crate::feedback::render(&host);
        assert!(held.leds.buttons[SilkButton::DisplayLeft.index()]);
        assert!(held.leds.buttons[SilkButton::DisplayRight.index()]);
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::PadMode),
            1,
            11,
        ));
        assert!(!host.setup_screen());
        assert_eq!(host.active_page(), mix_page);
        let restored = crate::feedback::render(&host);
        assert!(restored.screens[1].ink_count() > 0);
        assert!(!restored.leds.buttons[SilkButton::PadMode.index()]);

        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display1),
            1,
            10,
        ));
        host.config.groups[GroupId::A.index()].velocity_curve =
            VelocityCurve::new(0.75).unwrap();
        host.handle(InputEvent::press(ControlId::Group(GroupId::A), 1, 11));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::PadMode),
            1,
            12,
        ));
        host.handle(InputEvent::delta(ControlId::Encoder(0), 1, 13));
        assert_eq!(
            host.config.groups[GroupId::A.index()].velocity_curve,
            VelocityCurve::new(0.75).unwrap()
        );
        host.handle(InputEvent::delta(ControlId::Encoder(0), 19, 14));
        assert_eq!(
            host.config.groups[GroupId::A.index()].velocity_curve,
            VelocityCurve::new(0.5).unwrap()
        );
        host.handle(InputEvent::delta(ControlId::Encoder(0), -20, 140));
        assert_eq!(
            host.config.groups[GroupId::A.index()].velocity_curve,
            VelocityCurve::new(0.5).unwrap()
        );
        host.handle(InputEvent::delta(ControlId::Encoder(0), 20, 141));
        assert_eq!(
            host.config.groups[GroupId::A.index()].velocity_curve,
            VelocityCurve::new(1.0).unwrap()
        );
        host.handle(InputEvent::delta(ControlId::Encoder(0), 20, 142));
        assert_eq!(
            host.config.groups[GroupId::A.index()].velocity_curve,
            VelocityCurve::new(2.0).unwrap()
        );
        host.handle(InputEvent::delta(ControlId::Encoder(0), 20, 143));
        assert_eq!(
            host.config.groups[GroupId::A.index()].velocity_curve,
            VelocityCurve::new(2.0).unwrap()
        );
        host.handle(InputEvent::delta(ControlId::Encoder(0), -20, 16));
        assert_eq!(
            host.config.groups[GroupId::A.index()].velocity_curve,
            VelocityCurve::new(1.0).unwrap()
        );
        let straight = host.handle(InputEvent::press(ControlId::Pad(0), 16, 15));
        assert_eq!(midi_bytes(&straight), vec![[0x90, 36, 16]]);
        host.handle(InputEvent::release(ControlId::Pad(0), 16));

        host.handle(InputEvent::press(ControlId::Group(GroupId::C), 1, 17));
        host.config.groups[GroupId::C.index()].note_scale = None;
        host.handle(InputEvent::delta(ControlId::Encoder(1), 1, 18));
        assert!(host.config.groups[GroupId::C.index()].note_scale.is_none());
        let names = [
            Some(ScaleName::Major),
            Some(ScaleName::Dorian),
            Some(ScaleName::Phrygian),
            Some(ScaleName::Lydian),
            Some(ScaleName::Mixolydian),
            Some(ScaleName::NaturalMinor),
            Some(ScaleName::Locrian),
            Some(ScaleName::MajorPentatonic),
            Some(ScaleName::MinorPentatonic),
            Some(ScaleName::Chromatic),
            None,
        ];
        for (step, expected) in names.into_iter().enumerate() {
            host.handle(InputEvent::delta(
                ControlId::Encoder(1),
                20,
                19 + step as u64,
            ));
            assert_eq!(
                host.config.groups[GroupId::C.index()]
                    .note_scale
                    .map(|scale| scale.name),
                expected
            );
        }
        host.handle(InputEvent::delta(ControlId::Encoder(1), 20, 30));
        assert_eq!(
            host.config.groups[GroupId::C.index()].note_scale,
            Some(NoteScale {
                root: 48,
                name: ScaleName::Major,
            })
        );
        let rooted = host.handle(InputEvent::press(ControlId::Pad(0), 127, 31));
        assert_eq!(midi_bytes(&rooted), vec![[0x92, 48, 127]]);
        host.handle(InputEvent::release(ControlId::Pad(0), 32));

        host.handle(InputEvent::press(ControlId::Group(GroupId::A), 1, 33));
        host.handle(InputEvent::delta(ControlId::Encoder(1), 1, 34));
        assert!(host.config.groups[GroupId::A.index()].note_scale.is_none());
        host.handle(InputEvent::delta(ControlId::Encoder(1), 20, 35));
        assert_eq!(
            host.config.groups[GroupId::A.index()].note_scale,
            Some(NoteScale {
                root: 36,
                name: ScaleName::Major,
            })
        );
        let drum = host.handle(InputEvent::press(ControlId::Pad(0), 100, 36));
        assert_eq!(midi_bytes(&drum), vec![[0x90, 36, 100]]);
        host.handle(InputEvent::release(ControlId::Pad(0), 37));
        let second = host.handle(InputEvent::press(ControlId::Pad(1), 100, 38));
        assert_eq!(midi_bytes(&second), vec![[0x90, 38, 100]]);
        host.handle(InputEvent::release(ControlId::Pad(1), 39));
        host.handle(InputEvent::delta(ControlId::Encoder(3), 20, 40));
        let raised = host.handle(InputEvent::press(ControlId::Pad(0), 100, 41));
        assert_eq!(midi_bytes(&raised), vec![[0x90, 48, 100]]);
        host.handle(InputEvent::release(ControlId::Pad(0), 42));
        host.handle(InputEvent::press(ControlId::Group(GroupId::B), 1, 43));
        host.handle(InputEvent::delta(ControlId::Encoder(1), 1, 44));
        assert!(host.config.groups[GroupId::B.index()].note_scale.is_none());
        host.handle(InputEvent::delta(ControlId::Encoder(1), 20, 45));
        let chromatic = host.handle(InputEvent::press(ControlId::Pad(0), 127, 46));
        assert_eq!(midi_bytes(&chromatic), vec![[0x91, 36, 127]]);
        host.handle(InputEvent::release(ControlId::Pad(0), 47));
        let degree = host.handle(InputEvent::press(ControlId::Pad(1), 127, 48));
        assert_eq!(midi_bytes(&degree), vec![[0x91, 38, 127]]);
        host.handle(InputEvent::release(ControlId::Pad(1), 49));

        host.handle(InputEvent::press(ControlId::Group(GroupId::C), 1, 50));
        host.config.groups[GroupId::C.index()].note_scale = Some(NoteScale {
            root: 48,
            name: ScaleName::NaturalMinor,
        });
        host.octave[GroupId::C.index()] = 0;
        host.handle(InputEvent::delta(ControlId::Encoder(2), 1, 51));
        assert_eq!(host.config.groups[GroupId::C.index()].note_scale.unwrap().root, 48);
        host.handle(InputEvent::delta(ControlId::Encoder(2), 20, 52));
        assert_eq!(host.config.groups[GroupId::C.index()].note_scale.unwrap().root, 49);
        assert_eq!(host.setup_columns()[2], "C#3");
        let moved = host.handle(InputEvent::press(ControlId::Pad(0), 127, 53));
        assert_eq!(midi_bytes(&moved), vec![[0x92, 49, 127]]);
        host.handle(InputEvent::release(ControlId::Pad(0), 54));
        host.config.groups[GroupId::C.index()].note_scale.as_mut().unwrap().root = 48;
        host.config.groups[GroupId::C.index()].root = 48;
        host.handle(InputEvent::delta(ControlId::Encoder(3), 1, 55));
        assert_eq!(host.octave(GroupId::C), 0);
        host.handle(InputEvent::delta(ControlId::Encoder(3), 20, 56));
        assert_eq!(host.octave(GroupId::C), 1);
        assert_eq!(host.setup_columns()[3], "+1");
        let shifted = host.handle(InputEvent::press(ControlId::Pad(0), 127, 57));
        assert_eq!(midi_bytes(&shifted), vec![[0x92, 60, 127]]);
        host.handle(InputEvent::release(ControlId::Pad(0), 58));

        host.handle(InputEvent::press(ControlId::Group(GroupId::A), 1, 59));
        let types = [
            Some(PadType::Granular),
            Some(PadType::Clip),
            Some(PadType::Slicer),
            None,
            Some(PadType::Sample),
        ];
        for (step, expected) in types.into_iter().enumerate() {
            let stored = host.parameter(perform, 4).map(|state| state.value);
            let silent = host.handle(InputEvent::delta(
                ControlId::Encoder(4),
                20,
                60 + step as u64,
            ));
            assert!(midi_bytes(&silent).is_empty());
            let untouched = host.handle(InputEvent::delta(
                ControlId::Encoder(5),
                20,
                70 + step as u64,
            ));
            assert!(midi_bytes(&untouched).is_empty());
            assert_eq!(host.parameter(perform, 4).map(|state| state.value), stored);
            assert_eq!(host.config.groups[GroupId::A.index()].pad_type, expected);
        }
        host.handle(InputEvent::press(ControlId::Group(GroupId::B), 1, 71));
        host.handle(InputEvent::press(ControlId::Group(GroupId::A), 1, 72));
        assert_eq!(
            host.config.groups[GroupId::A.index()].pad_type,
            Some(PadType::Sample)
        );
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::PadMode),
            1,
            73,
        ));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display1),
            1,
            74,
        ));
        assert_eq!(
            [
                host.encoder_text(host.active_page(), 4).0,
                host.encoder_text(host.active_page(), 5).0,
                host.encoder_text(host.active_page(), 6).0,
                host.encoder_text(host.active_page(), 7).0,
            ],
            [
                "Reverse".to_string(),
                "Sustain".to_string(),
                "Loop mode".to_string(),
                "Crossfade".to_string()
            ]
        );

        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::PadMode),
            1,
            75,
        ));
        host.handle(InputEvent::delta(ControlId::Encoder(4), 20, 76));
        assert_eq!(
            host.config.groups[GroupId::A.index()].pad_type,
            Some(PadType::Granular)
        );
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::PadMode),
            1,
            77,
        ));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display8),
            1,
            78,
        ));
        assert_eq!(
            host.config.encoder_pages[host.active_page()].id,
            "pad-granular"
        );
        assert_eq!(host.encoder_text(host.active_page(), 0).0, "Density");

        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::PadMode),
            1,
            79,
        ));
        for step in 0..3 {
            host.handle(InputEvent::delta(ControlId::Encoder(4), 20, 80 + step));
        }
        assert!(host.config.groups[GroupId::A.index()].pad_type.is_none());
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::PadMode),
            1,
            84,
        ));
        host.handle(InputEvent::press(
            ControlId::Button(SilkButton::Display8),
            1,
            85,
        ));
        let blocked = host.handle(InputEvent::delta(ControlId::Encoder(0), 1, 86));
        assert!(midi_bytes(&blocked).is_empty());
        assert_eq!(host.encoder_text(host.active_page(), 0).1, "N/A");
    }

    #[test]
    fn hid_assignment_drives_group_pad_release_encoder_and_sampler() {
        let map = crate::hidmap::Assignment::load_yaml(include_str!("../docs/hid-assignment.yaml"))
            .unwrap();
        let mut host = controller();
        let page = host.active_page();
        let mut idle = vec![0x20, 0, 0x00];
        idle.resize(65, 0);
        idle[25] = 0;
        idle[26] = 0xC0;
        let mut pressed = idle.clone();
        pressed[25] = 0xFC;
        pressed[26] = 0xC3;
        pressed[57] = 0xFC;
        pressed[58] = 0xC3;
        let pad = crate::hidmap::events_from_reports(&map, Some(&idle), &pressed, 10);
        let on = host.handle(pad[0]);
        assert_eq!(midi_bytes(&on), vec![[0x90, 36, pad[0].value as u8]]);
        let group = crate::hidmap::events_from_reports(
            &map,
            Some(&[0x01, 0, 0, 0, 0]),
            &[0x01, 0, 0, 0, 0x02],
            11,
        );
        host.handle(group[0]);
        assert_eq!(host.active_group(), GroupId::B);
        assert_eq!(host.active_page(), page);
        let release = crate::hidmap::events_from_reports(&map, Some(&pressed), &idle, 12);
        let off = host.handle(release[0]);
        assert_eq!(midi_bytes(&off), vec![[0x80, 36, 0]]);
        let turned = crate::hidmap::events_from_reports(
            &map,
            Some(&[0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0x4D, 0x03]),
            &[0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0x51, 0x03],
            13,
        );
        let cc = host.handle(turned[0]);
        assert_eq!(midi_bytes(&cc), vec![[0xB0, 20, 1]]);
        assert_eq!(host.parameter(0, 0).unwrap().value, 1);
        host.handle(
            crate::hidmap::events_from_reports(
                &map,
                Some(&[0x01, 0, 0, 0, 0]),
                &[0x01, 0, 0, 0, 0x80],
                14,
            )[0],
        );
        let local =
            host.handle(crate::hidmap::events_from_reports(&map, Some(&idle), &pressed, 15)[0]);
        assert!(local
            .iter()
            .any(|action| matches!(action, OutputAction::Sampler(_))));
    }
}
