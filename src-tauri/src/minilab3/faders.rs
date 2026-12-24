use super::audio;
use super::driver;
use crate::events::inbound;
use crate::shared::{DEVICES, FaderBinding, FaderMode};

use std::sync::LazyLock;

use serde::Serialize;
use tauri::Emitter;
use tokio::sync::Mutex;

#[derive(Clone, Serialize)]
pub struct FaderUpdateEvent {
	pub index: u8,
	pub percent: u8,
	pub cue: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct AudioOverview {
	pub master_percent: Option<u8>,
	pub mic_percent: Option<u8>,
	pub sessions: Vec<String>,
}

fn emit_fader_update(index: u8, percent: u8, cue: Option<String>) {
	if let Some(app) = crate::APP_HANDLE.get() {
		let _ = app.emit("minilab3_fader_update", FaderUpdateEvent { index, percent, cue });
	}
}

pub async fn get_audio_overview() -> AudioOverview {
	tokio::task::spawn_blocking(|| AudioOverview {
		master_percent: audio::get_master_volume().ok().map(|v| (v.clamp(0.0, 1.0) * 100.0).round() as u8),
		mic_percent: audio::get_mic_volume().ok().map(|v| (v.clamp(0.0, 1.0) * 100.0).round() as u8),
		sessions: audio::list_audio_sessions().unwrap_or_default(),
	})
	.await
	.unwrap_or(AudioOverview {
		master_percent: None,
		mic_percent: None,
		sessions: Vec::new(),
	})
}

pub const FADER_COUNT: usize = 4;
pub const TAKEOVER_TOLERANCE: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeoverDirection {
	Up,
	Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeoverOutcome {
	Apply,
	Cue(TakeoverDirection),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FaderTakeover {
	pub latched: bool,
	pub last_physical: Option<u8>,
}

impl FaderTakeover {
	pub fn reset(&mut self) {
		self.latched = false;
		self.last_physical = None;
	}

	pub fn evaluate(&mut self, physical: u8, target: u8, soft_takeover: bool) -> TakeoverOutcome {
		let prev = self.last_physical;
		self.last_physical = Some(physical);

		if !soft_takeover || self.latched {
			self.latched = true;
			return TakeoverOutcome::Apply;
		}

		let within_tolerance = physical.abs_diff(target) <= TAKEOVER_TOLERANCE;
		let crossed = prev.is_some_and(|p| (p < target && physical >= target) || (p > target && physical <= target));

		if within_tolerance || crossed {
			self.latched = true;
			TakeoverOutcome::Apply
		} else if physical < target {
			TakeoverOutcome::Cue(TakeoverDirection::Up)
		} else {
			TakeoverOutcome::Cue(TakeoverDirection::Down)
		}
	}
}

pub fn dial_adapter_ticks(last_physical: Option<u8>, value: u8, sensitivity: u8) -> i16 {
	let Some(prev) = last_physical else {
		return 0;
	};
	let delta = (value as i16) - (prev as i16);
	if delta == 0 {
		return 0;
	}
	delta.saturating_mul(sensitivity.max(1) as i16)
}

static FADER_STATES: LazyLock<Mutex<[FaderTakeover; FADER_COUNT]>> = LazyLock::new(|| Mutex::new([FaderTakeover::default(); FADER_COUNT]));

pub async fn on_profile_switched() {
	let mut states = FADER_STATES.lock().await;
	for state in states.iter_mut() {
		state.reset();
	}
}

pub async fn on_binding_changed(position: u8) {
	if let Some(state) = FADER_STATES.lock().await.get_mut(position as usize) {
		state.reset();
	}
}

fn binding_label(binding: &FaderBinding) -> String {
	let trimmed = binding.label.trim();
	if !trimmed.is_empty() {
		return trimmed.to_owned();
	}
	match &binding.mode {
		FaderMode::MasterVolume => "Master".to_owned(),
		FaderMode::MicVolume => "Mic".to_owned(),
		FaderMode::AppVolume { process_name } => process_name.clone(),
		FaderMode::DialAdapter { encoder_position, .. } => format!("Dial {}", encoder_position + 1),
	}
}

async fn active_fader_binding(device_id: &str, fader_idx: u8) -> Option<FaderBinding> {
	let mut locks = crate::store::profiles::acquire_locks_mut().await;
	let device = DEVICES.get(device_id)?;
	let selected = locks.device_stores.get_selected_profile(device_id).ok()?;
	let store = locks.profile_stores.get_profile_store(&device, &selected).ok()?;
	store.value.faders.get(fader_idx as usize)?.clone()
}

async fn query_audio_level(mode: &FaderMode) -> Result<Option<f32>, anyhow::Error> {
	let mode = mode.clone();
	tokio::task::spawn_blocking(move || match mode {
		FaderMode::MasterVolume => audio::get_master_volume().map(Some),
		FaderMode::MicVolume => audio::get_mic_volume().map(Some),
		FaderMode::AppVolume { process_name } => audio::get_app_volume(&process_name),
		FaderMode::DialAdapter { .. } => Ok(None),
	})
	.await?
}

async fn apply_audio_level(mode: &FaderMode, level: f32) -> Result<bool, anyhow::Error> {
	let mode = mode.clone();
	tokio::task::spawn_blocking(move || match mode {
		FaderMode::MasterVolume => audio::set_master_volume(level).map(|()| true),
		FaderMode::MicVolume => audio::set_mic_volume(level).map(|()| true),
		FaderMode::AppVolume { process_name } => audio::set_app_volume(&process_name, level),
		FaderMode::DialAdapter { .. } => Ok(false),
	})
	.await?
}

pub async fn on_fader_change(device_id: &str, fader_idx: u8, value: u8) {
	if fader_idx as usize >= FADER_COUNT {
		return;
	}
	let value = value.min(127);
	let pct = ((value as u32 * 100) / 127) as u8;
	let encoder_position = 8 + fader_idx;

	// Native Stream Deck+ Encoder slot (sliders[8..12]) takes precedence so any plugin/integration works.
	if let Some(label) = driver::get_slot_label("Encoder", encoder_position).await {
		let ticks = {
			let mut states = FADER_STATES.lock().await;
			let prev = states[fader_idx as usize].last_physical;
			states[fader_idx as usize].last_physical = Some(value);
			dial_adapter_ticks(prev, value, 1)
		};
		if ticks != 0 {
			let res = inbound::devices::encoder_change(inbound::PayloadEvent {
				payload: inbound::devices::TicksPayload {
					device: device_id.to_owned(),
					position: encoder_position,
					ticks,
				},
			})
			.await;
			if let Err(error) = res {
				log::warn!("MiniLab 3 fader encoder error: {error}");
			}
			driver::update_oled(label, format!("{pct}%"), Some(value), false).await;
		}
		emit_fader_update(fader_idx, pct, None);
		return;
	}

	let Some(binding) = active_fader_binding(device_id, fader_idx).await else {
		{
			let mut states = FADER_STATES.lock().await;
			states[fader_idx as usize].last_physical = Some(value);
		}
		emit_fader_update(fader_idx, pct, None);
		driver::update_oled(format!("Fader {}", fader_idx + 1), format!("{pct}%"), Some(value), false).await;
		return;
	};

	let label = binding_label(&binding);

	if let FaderMode::DialAdapter { encoder_position, sensitivity } = binding.mode {
		let ticks = {
			let mut states = FADER_STATES.lock().await;
			let prev = states[fader_idx as usize].last_physical;
			states[fader_idx as usize].last_physical = Some(value);
			dial_adapter_ticks(prev, value, sensitivity)
		};
		if ticks != 0 {
			let res = inbound::devices::encoder_change(inbound::PayloadEvent {
				payload: inbound::devices::TicksPayload {
					device: device_id.to_owned(),
					position: encoder_position,
					ticks,
				},
			})
			.await;
			if let Err(error) = res {
				log::warn!("MiniLab 3 fader dial adapter error: {error}");
			}
			driver::update_oled(label, format!("Dial {} ({:+})", encoder_position + 1, ticks), Some(value), false).await;
		}
		emit_fader_update(fader_idx, pct, None);
		return;
	}

	let already_latched = {
		let mut states = FADER_STATES.lock().await;
		let state = &mut states[fader_idx as usize];
		if !binding.soft_takeover || state.latched {
			state.latched = true;
			state.last_physical = Some(value);
			true
		} else {
			false
		}
	};

	if !already_latched {
		let target = match query_audio_level(&binding.mode).await {
			Ok(Some(level)) => level,
			Ok(None) => {
				driver::update_oled(label, "No audio session", None, false).await;
				return;
			}
			Err(error) => {
				log::warn!("MiniLab 3 audio query failed: {error}");
				return;
			}
		};

		let target_midi = (target.clamp(0.0, 1.0) * 127.0).round() as u8;
		let outcome = {
			let mut states = FADER_STATES.lock().await;
			states[fader_idx as usize].evaluate(value, target_midi, true)
		};

		if let TakeoverOutcome::Cue(dir) = outcome {
			let target_pct = (target.clamp(0.0, 1.0) * 100.0).round() as u8;
			let cue = match dir {
				TakeoverDirection::Up => format!("^ Move Up {pct}%->{target_pct}%"),
				TakeoverDirection::Down => format!("v Move Down {pct}%->{target_pct}%"),
			};
			emit_fader_update(fader_idx, pct, Some(cue.clone()));
			driver::update_oled(label, cue, None, false).await;
			return;
		}
	}

	let level = value as f32 / 127.0;
	match apply_audio_level(&binding.mode, level).await {
		Ok(true) => {
			emit_fader_update(fader_idx, pct, None);
			driver::update_oled(label, format!("{pct}%"), Some(value), false).await;
		}
		Ok(false) => {
			emit_fader_update(fader_idx, pct, Some("No audio session".to_owned()));
			driver::update_oled(label, "No audio session", None, false).await;
		}
		Err(error) => {
			log::warn!("MiniLab 3 audio apply failed: {error}");
		}
	}
}

/// Apply a direct UI fader drag (0..=100%) to a fader without soft-takeover gating.
pub async fn set_fader_percent(device_id: &str, fader_idx: u8, percent: u8) {
	if fader_idx as usize >= FADER_COUNT {
		return;
	}
	let pct = percent.min(100);
	let midi_val = ((pct as u32 * 127) / 100) as u8;

	// If a native Encoder action is bound on sliders[8..12], route through on_fader_change.
	if driver::get_slot_label("Encoder", 8 + fader_idx).await.is_some() {
		on_fader_change(device_id, fader_idx, midi_val).await;
		return;
	}

	let Some(binding) = active_fader_binding(device_id, fader_idx).await else {
		on_fader_change(device_id, fader_idx, midi_val).await;
		return;
	};

	let label = binding_label(&binding);
	if matches!(binding.mode, FaderMode::DialAdapter { .. }) {
		on_fader_change(device_id, fader_idx, midi_val).await;
		return;
	}

	{
		let mut states = FADER_STATES.lock().await;
		states[fader_idx as usize].latched = true;
		states[fader_idx as usize].last_physical = Some(midi_val);
	}

	let level = pct as f32 / 100.0;
	match apply_audio_level(&binding.mode, level).await {
		Ok(true) => {
			emit_fader_update(fader_idx, pct, None);
			driver::update_oled(label, format!("{pct}%"), Some(midi_val), false).await;
		}
		Ok(false) => {
			emit_fader_update(fader_idx, pct, Some("No audio session".to_owned()));
			driver::update_oled(label, "No audio session", None, false).await;
		}
		Err(error) => {
			log::warn!("MiniLab 3 UI fader apply failed: {error}");
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn soft_takeover_from_below_approaches_crosses_and_latches() {
		let mut st = FaderTakeover::default();
		assert_eq!(st.evaluate(20, 64, true), TakeoverOutcome::Cue(TakeoverDirection::Up));
		assert!(!st.latched);
		assert_eq!(st.evaluate(50, 64, true), TakeoverOutcome::Cue(TakeoverDirection::Up));
		assert!(!st.latched);
		assert_eq!(st.evaluate(70, 64, true), TakeoverOutcome::Apply);
		assert!(st.latched);
		assert_eq!(st.evaluate(30, 64, true), TakeoverOutcome::Apply);
	}

	#[test]
	fn soft_takeover_from_above_crosses_and_latches() {
		let mut st = FaderTakeover::default();
		assert_eq!(st.evaluate(110, 64, true), TakeoverOutcome::Cue(TakeoverDirection::Down));
		assert!(!st.latched);
		assert_eq!(st.evaluate(60, 64, true), TakeoverOutcome::Apply);
		assert!(st.latched);
	}

	#[test]
	fn soft_takeover_within_tolerance_latches_immediately() {
		let mut st = FaderTakeover::default();
		assert_eq!(st.evaluate(62, 64, true), TakeoverOutcome::Apply);
		assert!(st.latched);
	}

	#[test]
	fn instant_jump_bypasses_takeover_and_reset_rearms() {
		let mut st = FaderTakeover::default();
		assert_eq!(st.evaluate(10, 100, false), TakeoverOutcome::Apply);
		assert!(st.latched);

		st.reset();
		assert!(!st.latched);
		assert_eq!(st.last_physical, None);
		assert_eq!(st.evaluate(10, 100, true), TakeoverOutcome::Cue(TakeoverDirection::Up));
	}

	#[test]
	fn dial_adapter_delta_to_ticks_scales_and_clamps_sensitivity() {
		assert_eq!(dial_adapter_ticks(None, 50, 2), 0);
		assert_eq!(dial_adapter_ticks(Some(50), 50, 2), 0);
		assert_eq!(dial_adapter_ticks(Some(50), 53, 0), 3);
		assert_eq!(dial_adapter_ticks(Some(50), 53, 2), 6);
		assert_eq!(dial_adapter_ticks(Some(50), 46, 3), -12);
	}
}
